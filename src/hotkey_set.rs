//! All global shortcuts on one small thread. Modified and function keys use
//! RegisterHotKey; plain keys use a keyboard hook that only looks and never
//! swallows, so they still type. Nothing is logged and other keys are ignored.
use crate::hotkey::{Binding, Hotkey, WM_HOTKEY};
use std::{
    cell::RefCell,
    ffi::c_void,
    io,
    ptr::null_mut,
    sync::mpsc,
    thread::{self, JoinHandle},
};

#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    x: i32,
    y: i32,
    private: u32,
}
#[repr(C)]
struct KeyEvent {
    vk: u32,
    scan: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;
#[link(name = "user32")]
unsafe extern "system" {
    fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
    fn PostThreadMessageW(id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn SetWindowsHookExW(kind: i32, f: HookProc, module: *mut c_void, thread: u32) -> *mut c_void;
    fn UnhookWindowsHookEx(hook: *mut c_void) -> i32;
    fn CallNextHookEx(hook: *mut c_void, code: i32, w: usize, l: isize) -> isize;
    fn GetAsyncKeyState(vk: i32) -> i16;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}
const WM_QUIT: u32 = 0x0012;
/// Plain-key press or release: WPARAM is the index, LPARAM is 1 for a press.
const WM_PLAIN: u32 = 0x8000 + 0x51;

struct Watched {
    vk: u32,
    index: usize,
    down: bool,
    /// Hold to talk also works while sprinting or crouching.
    hold: bool,
}
thread_local! {
    static WATCHED: RefCell<Vec<Watched>> = const { RefCell::new(Vec::new()) };
}
unsafe extern "system" fn hook(code: i32, w: usize, l: isize) -> isize {
    if code == 0 && l != 0 {
        // SAFETY: Windows supplies a KBDLLHOOKSTRUCT for HC_ACTION.
        let vk = unsafe { (*(l as *const KeyEvent)).vk };
        WATCHED.with(|list| {
            let Ok(mut list) = list.try_borrow_mut() else {
                return;
            };
            let Some(k) = list.iter_mut().find(|k| k.vk == vk) else {
                return;
            };
            let press = matches!(w as u32, 0x100 | 0x104);
            if press == k.down {
                return; // auto-repeat
            }
            let held = |vk| unsafe { GetAsyncKeyState(vk) } < 0;
            let not_with: &[i32] = if k.hold { &[0x12, 0x5b, 0x5c] } else { &[0x10, 0x11, 0x12, 0x5b, 0x5c] };
            if press && not_with.iter().any(|v| held(*v)) {
                return; // Ctrl+K is not K
            }
            k.down = press;
            unsafe {
                PostThreadMessageW(GetCurrentThreadId(), WM_PLAIN, k.index, press as isize);
            }
        });
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

/// Each binding is paired with `hold`: true also reports the release, which
/// needs a single key without Ctrl, Alt or Shift (used by push-to-talk).
pub struct HotkeySet {
    thread: u32,
    worker: Option<JoinHandle<()>>,
}
impl HotkeySet {
    /// Registers each binding and reports the ones Windows refused, by index.
    pub fn start(
        bindings: Vec<(Binding, bool)>,
        handler: impl Fn(usize, bool) + Send + 'static,
    ) -> io::Result<(Self, Vec<(usize, String)>)> {
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("studio-hotkeys".into())
            .spawn(move || {
                let mut m = Msg::default();
                unsafe { PeekMessageW(&mut m, null_mut(), 0, 0, 0) };
                let mut errors = vec![];
                let mut keys = vec![];
                let mut plain: Vec<Watched> = vec![];
                for (index, (b, hold)) in bindings.iter().enumerate() {
                    if let Err(e) = b.validate() {
                        errors.push((index, e.to_string()));
                    } else if *hold && b.modifiers != 0 {
                        errors.push((index, "Hold to talk needs a single key".into()));
                    } else if *hold || b.passthrough() {
                        if plain.iter().any(|k| k.vk == b.vk) {
                            errors.push((index, "Already used by another action".into()));
                        } else {
                            plain.push(Watched {
                                vk: b.vk,
                                index,
                                down: false,
                                hold: *hold,
                            });
                        }
                    } else {
                        match unsafe { Hotkey::register(null_mut(), index as i32 + 1, *b) } {
                            Ok(h) => keys.push((index, h)),
                            Err(e) if e.raw_os_error() == Some(1409) => {
                                errors.push((index, "Another program already uses it".into()))
                            }
                            Err(e) => errors.push((index, e.to_string())),
                        }
                    }
                }
                let mut installed = null_mut();
                if !plain.is_empty() {
                    let indices: Vec<_> = plain.iter().map(|k| k.index).collect();
                    WATCHED.set(plain);
                    installed = unsafe { SetWindowsHookExW(13, hook, null_mut(), 0) };
                    if installed.is_null() {
                        let e = io::Error::last_os_error().to_string();
                        errors.extend(indices.into_iter().map(|i| (i, e.clone())));
                    }
                }
                if tx
                    .send((unsafe { GetCurrentThreadId() }, errors))
                    .is_ok()
                {
                    while unsafe { GetMessageW(&mut m, null_mut(), 0, 0) } > 0 {
                        if m.message == WM_PLAIN {
                            handler(m.wparam, m.lparam != 0);
                        } else if m.message == WM_HOTKEY
                            && let Some((i, _)) = keys
                                .iter()
                                .find(|(_, h)| h.matches(m.message, m.wparam, m.lparam))
                        {
                            handler(*i, true);
                        }
                    }
                }
                if !installed.is_null() {
                    unsafe { UnhookWindowsHookEx(installed) };
                }
            })?;
        let (thread, errors) = rx
            .recv()
            .map_err(|_| io::Error::other("Shortcut worker stopped"))?;
        Ok((
            Self {
                thread,
                worker: Some(worker),
            },
            errors,
        ))
    }
}
impl Drop for HotkeySet {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
        if let Some(w) = self.worker.take()
            && w.thread().id() != thread::current().id()
        {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Posts messages to our own thread only; no keystroke is generated.
    #[test]
    fn routes_messages_and_reports_duplicates() {
        let (tx, rx) = mpsc::channel();
        let plain = Binding::parse("Num7").unwrap();
        let (set, errors) = HotkeySet::start(vec![(plain, true), (plain, false)], move |i, down| {
            tx.send((i, down)).unwrap()
        })
        .unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, 1);
        for down in [1, 0] {
            assert_ne!(
                unsafe { PostThreadMessageW(set.thread, WM_PLAIN, 0, down) },
                0
            );
        }
        let wait = std::time::Duration::from_secs(2);
        assert_eq!(rx.recv_timeout(wait).unwrap(), (0, true));
        assert_eq!(rx.recv_timeout(wait).unwrap(), (0, false));
        drop(set);
        assert!(rx.recv_timeout(wait).is_err());
    }
}
