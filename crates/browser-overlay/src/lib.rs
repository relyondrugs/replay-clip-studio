//! Web-page sources: one hidden, private browser view per source on its own
//! thread. Pages get no app access, devices, downloads, pop-ups or saved logins,
//! and stay on the site that was entered. Nothing runs until a page is in use.
#![cfg(windows)]
mod png_stream;
use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use replay_release_engine::gate::browser_frames::{BrowserFrameTicket, BrowserSnapshot};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    num::NonZeroIsize,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    thread::JoinHandle,
    time::Duration,
};
use webview2_com::{
    CapturePreviewCompletedHandler, CoTaskMemPWSTR, LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NavigationStartingEventHandler,
};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};
use windows_core::{Interface, PWSTR, w};
use wry::{
    NewWindowResponse, PermissionResponse, Rect, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
    dpi::{PhysicalPosition, PhysicalSize},
};

const MAX_PAGES: usize = 16;

/// Accepts a plain web address and returns it in normal form.
pub fn check_url(text: &str) -> Result<String, String> {
    let u = url::Url::parse(text.trim())
        .ok()
        .filter(|u| {
            text.len() <= 4096
                && matches!(u.scheme(), "http" | "https")
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
        })
        .ok_or("Enter a web address that starts with https:// or http://")?;
    Ok(u.into())
}

#[derive(Clone, PartialEq, Eq)]
pub struct Page {
    pub id: String,
    pub url: String,
    pub css: String,
    pub width: u32,
    pub height: u32,
}
pub struct Finished {
    pub ticket: BrowserFrameTicket,
    pub result: Result<BrowserSnapshot, String>,
    /// Worth telling the person, unlike "still loading".
    pub fatal: bool,
}
enum Command {
    Capture(Page, BrowserFrameTicket),
    Retain(HashSet<String>),
}

pub struct Host {
    tx: Option<mpsc::Sender<Command>>,
    results: mpsc::Receiver<Finished>,
    thread: u32,
    worker: Option<JoinHandle<()>>,
    profiles: PathBuf,
}
impl Host {
    pub fn start(profiles: PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(&profiles).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::channel();
        let (done, results) = mpsc::channel();
        let (id_tx, id_rx) = mpsc::sync_channel(1);
        let root = profiles.clone();
        let worker = std::thread::Builder::new()
            .name("studio-web".into())
            .spawn(move || run(rx, done, id_tx, root))
            .map_err(|e| e.to_string())?;
        let thread = id_rx
            .recv()
            .map_err(|_| "Web pages are not available on this PC")?;
        Ok(Self {
            tx: Some(tx),
            results,
            thread,
            worker: Some(worker),
            profiles,
        })
    }
    fn send(&self, c: Command) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(c);
            unsafe {
                let _ = PostThreadMessageW(self.thread, WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }
    pub fn capture(&self, page: Page, ticket: BrowserFrameTicket) {
        self.send(Command::Capture(page, ticket));
    }
    pub fn retain(&self, ids: HashSet<String>) {
        self.send(Command::Retain(ids));
    }
    pub fn try_result(&self) -> Option<Finished> {
        self.results.try_recv().ok()
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.tx = None;
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_NULL, WPARAM(0), LPARAM(0));
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        // The browser lets go of its private profile a moment after it closes.
        let dir = self.profiles.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            for _ in 0..20 {
                if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    }
}

fn run(
    rx: mpsc::Receiver<Command>,
    done: mpsc::Sender<Finished>,
    ready: mpsc::SyncSender<u32>,
    root: PathBuf,
) {
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return;
        }
        let mut m = MSG::default();
        // Create this thread's queue before anyone can post to it.
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        let _ = ready.send(GetCurrentThreadId());
        let mut pages: HashMap<String, Result<Surface, String>> = HashMap::new();
        let mut serial = 0u64;
        'all: loop {
            loop {
                match rx.try_recv() {
                    Ok(Command::Retain(keep)) => pages.retain(|id, _| keep.contains(id)),
                    Ok(Command::Capture(page, ticket)) => {
                        let same = match pages.get(&page.id) {
                            Some(Ok(s)) => s.page == page,
                            Some(Err(_)) => true, // failed once; choose it again to retry
                            None => false,
                        };
                        let mut fatal = false;
                        if !same {
                            pages.remove(&page.id);
                            serial += 1;
                            let made = if pages.len() >= MAX_PAGES {
                                Err("Too many web pages".into())
                            } else {
                                Surface::open(&root.join(serial.to_string()), page.clone())
                            };
                            fatal = made.is_err();
                            pages.insert(page.id.clone(), made);
                        }
                        let held = ticket.clone();
                        let r = match pages.get(&page.id) {
                            Some(Ok(s)) => s.capture(ticket, done.clone()),
                            Some(Err(e)) => Err((e.clone(), fatal)),
                            None => Err(("Page closed".into(), false)),
                        };
                        if let Err((e, fatal)) = r {
                            let _ = done.send(Finished {
                                ticket: held,
                                result: Err(e),
                                fatal,
                            });
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => break 'all,
                }
            }
            if !GetMessageW(&mut m, None, 0, 0).as_bool() {
                break;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        pages.clear();
        CoUninitialize();
    }
}

struct Window(HWND);
impl Window {
    fn new(w: u32, h: u32) -> Result<Self, String> {
        unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?.into();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance,
                lpszClassName: w!("ReplayWebSource"),
                ..Default::default()
            });
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("ReplayWebSource"),
                w!("Replay web source"),
                WS_POPUP,
                0,
                0,
                w as i32,
                h as i32,
                None,
                None,
                Some(instance),
                None,
            )
            .map(Self)
            .map_err(|e| e.to_string())
        }
    }
}
impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = Win32WindowHandle::new(
            NonZeroIsize::new(self.0.0 as isize).ok_or(HandleError::Unavailable)?,
        );
        // SAFETY: the window lives as long as `self`, on this thread.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(raw)) })
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Load {
    Loading,
    Ready,
    Failed,
    Reported,
}
struct Surface {
    page: Page,
    view: WebView, // closes before its window
    _window: Window,
    load: Rc<Cell<Load>>,
    busy: Rc<Cell<bool>>,
}
fn allowed(u: &str) -> bool {
    u == "about:blank" || check_url(u).is_ok()
}
impl Surface {
    fn open(profile: &Path, page: Page) -> Result<Self, String> {
        let text = |e: &dyn std::fmt::Display| e.to_string();
        std::fs::create_dir(profile).map_err(|e| text(&e))?;
        let mut context = WebContext::new(Some(profile.to_owned()));
        let window = Window::new(page.width, page.height)?;
        let origin = url::Url::parse(&page.url).map_err(|e| text(&e))?.origin();
        let load = Rc::new(Cell::new(Load::Loading));
        let (navigating, loaded) = (load.clone(), load.clone());
        let css = serde_json::to_string(&page.css).map_err(|e| text(&e))?;
        let init = format!(
            "(()=>{{const install=()=>{{if(document.head){{const s=document.createElement('style');\
             s.textContent={css};document.head.append(s)}}}};if(document.readyState==='loading')\
             document.addEventListener('DOMContentLoaded',install,{{once:true}});else install();}})()"
        );
        let view = WebViewBuilder::new_with_web_context(&mut context)
            .with_incognito(true)
            .with_devtools(false)
            .with_focused(false)
            .with_autoplay(false)
            .with_background_color((0, 0, 0, 0))
            .with_bounds(Rect {
                position: PhysicalPosition::new(0, 0).into(),
                size: PhysicalSize::new(page.width, page.height).into(),
            })
            .with_navigation_handler(move |u| {
                let ok = u == "about:blank"
                    || allowed(&u) && url::Url::parse(&u).is_ok_and(|v| v.origin() == origin);
                if ok {
                    navigating.set(Load::Loading);
                }
                ok
            })
            .with_initialization_script(&init)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_permission_handler(|_| PermissionResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_browser_accelerator_keys(false)
            .with_general_autofill_enabled(false)
            .with_additional_browser_args(
                "--disable-gpu --force-color-profile=srgb --disable-extensions --disable-sync \
                 --no-first-run --mute-audio --disable-background-timer-throttling \
                 --disable-renderer-backgrounding",
            )
            .build_as_child(&window)
            .map_err(|e| text(&e))?;
        unsafe {
            let core = view.webview();
            let settings = core.Settings().map_err(|e| text(&e))?;
            settings
                .SetIsWebMessageEnabled(false)
                .and_then(|_| settings.SetAreHostObjectsAllowed(false))
                .and_then(|_| settings.SetAreDefaultScriptDialogsEnabled(false))
                .and_then(|_| settings.SetAreDevToolsEnabled(false))
                .and_then(|_| settings.SetAreDefaultContextMenusEnabled(false))
                .map_err(|e| text(&e))?;
            let mut token = 0;
            core.add_FrameNavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(|_, a| {
                    if let Some(a) = a {
                        let mut uri = PWSTR::null();
                        a.Uri(&mut uri)?;
                        if !allowed(&CoTaskMemPWSTR::from(uri).to_string()) {
                            a.SetCancel(true)?;
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(|e| text(&e))?;
            let newer: ICoreWebView2_18 = core.cast().map_err(|e| text(&e))?;
            newer
                .add_LaunchingExternalUriScheme(
                    &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, a| {
                        if let Some(a) = a {
                            a.SetCancel(true)?;
                        }
                        Ok(())
                    })),
                    &mut token,
                )
                .map_err(|e| text(&e))?;
            core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        let mut ok = std::mem::zeroed();
                        a.IsSuccess(&mut ok)?;
                        loaded.set(if ok.as_bool() {
                            Load::Ready
                        } else {
                            Load::Failed
                        });
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(|e| text(&e))?;
        }
        view.load_url(&page.url).map_err(|e| text(&e))?;
        Ok(Self {
            page,
            view,
            _window: window,
            load,
            busy: Rc::default(),
        })
    }
    fn capture(
        &self,
        ticket: BrowserFrameTicket,
        done: mpsc::Sender<Finished>,
    ) -> Result<(), (String, bool)> {
        let quiet = |s: &str| Err((s.to_owned(), false));
        match self.load.get() {
            Load::Ready => (),
            Load::Failed => {
                self.load.set(Load::Reported);
                return Err(("the page could not be loaded".into(), true));
            }
            _ => return quiet("Still loading"),
        }
        if self.busy.get() || ticket.dimensions() != (self.page.width, self.page.height) {
            return quiet("Not ready for another picture");
        }
        self.busy.set(true);
        let held = ticket.clone();
        let (stream, output) = png_stream::start(ticket);
        let busy = self.busy.clone();
        let callback = CapturePreviewCompletedHandler::create(Box::new(move |hr| {
            busy.set(false);
            let result = hr
                .map_err(|e| e.to_string())
                .and_then(|_| png_stream::finish(&output));
            let _ = done.send(Finished {
                ticket: held,
                result,
                fatal: false,
            });
            Ok(())
        }));
        unsafe {
            self.view.webview().CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &callback,
            )
        }
        .map_err(|e| {
            self.busy.set(false);
            (e.to_string(), false)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_plain_web_addresses_are_accepted() {
        assert_eq!(check_url(" https://example.com ").unwrap(), "https://example.com/");
        for u in [
            "file:///C:/x",
            "javascript:alert(1)",
            "https://user:pw@example.com",
            "example.com",
            "https://",
        ] {
            assert!(check_url(u).is_err(), "{u}");
        }
    }
}
