//! Small Windows shell pieces: tray icon, Recycle Bin, file picker, folder watch,
//! startup entry, single instance and the clip sound. Nothing here records.
#![cfg(windows)]
use std::{
    cell::RefCell,
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::*,
        Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT},
        Storage::FileSystem::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW, Registry::*, Threading::*},
        UI::{Shell::Common::COMDLG_FILTERSPEC, Shell::*, WindowsAndMessaging::*},
    },
    core::{HRESULT, PCWSTR, Ref, Result as W, implement, w},
};

mod program_icon;
pub mod camera;
pub mod setup;
pub mod sign;
pub use program_icon::program_icon;

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
fn other<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

// ---------------------------------------------------------------- clip sound
/// Every clip sound: the name in the settings file, the name people see, the sound.
/// The first one is the default.
pub const CLIP_SOUNDS: [(&str, &str); 5] = [
    ("original", "Original"),
    ("chime", "Chime"),
    ("shutter", "Shutter"),
    ("pop", "Pop"),
    ("thump", "Thump"),
];
/// An unknown name plays the default.
pub fn play_clip_sound(key: &str) {
    #[repr(align(4))]
    struct Wave<T: ?Sized>(T);
    macro_rules! wave {
        ($file:literal) => {{
            static W: &Wave<[u8]> = &Wave(*include_bytes!($file));
            &W.0
        }};
    }
    let sound: &'static [u8] = match key {
        "chime" => wave!("../../../assets/sounds/chime.wav"),
        "shutter" => wave!("../../../assets/sounds/shutter.wav"),
        "pop" => wave!("../../../assets/sounds/pop.wav"),
        "thump" => wave!("../../../assets/sounds/thump.wav"),
        _ => wave!("../../../assets/clip-sound.wav"),
    };
    // SAFETY: static memory outlives asynchronous playback.
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(sound.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

// ----------------------------------------------------------- single instance
/// The first copy owns the name; a later copy asks it to come forward and exits.
pub struct SingleInstance {
    event: HANDLE,
    owner: bool,
}
unsafe impl Send for SingleInstance {}
impl SingleInstance {
    pub fn open(name: &str) -> io::Result<Self> {
        let n = wide(format!("Local\\{name}"));
        unsafe {
            let event = CreateEventW(None, false, false, PCWSTR(n.as_ptr())).map_err(other)?;
            let owner = GetLastError() != ERROR_ALREADY_EXISTS;
            Ok(Self { event, owner })
        }
    }
    pub fn is_owner(&self) -> bool {
        self.owner
    }
    pub fn signal_owner(&self) -> io::Result<()> {
        unsafe { SetEvent(self.event).map_err(other) }
    }
    /// Reports each later launch. The thread lives as long as the process.
    pub fn watch(self, notify: impl Fn() + Send + 'static) -> io::Result<()> {
        std::thread::Builder::new()
            .name("studio-instance".into())
            .spawn(move || {
                let me = self;
                while unsafe { WaitForSingleObject(me.event, INFINITE) } == WAIT_OBJECT_0 {
                    notify();
                }
            })
            .map(|_| ())
    }
}
impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

// -------------------------------------------------------------------- window
/// Centers a window on the main monitor when no monitor shows any of it.
pub fn bring_on_screen(hwnd: usize) {
    use windows::Win32::Graphics::Gdi::*;
    let h = HWND(hwnd as *mut _);
    unsafe {
        if !MonitorFromWindow(h, MONITOR_DEFAULTTONULL).is_invalid() {
            return;
        }
        let main = MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY);
        let mut m = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut r = RECT::default();
        if !GetMonitorInfoW(main, &mut m).as_bool() || GetWindowRect(h, &mut r).is_err() {
            return;
        }
        let w = m.rcWork;
        let x = w.left + ((w.right - w.left) - (r.right - r.left)).max(0) / 2;
        let y = w.top + ((w.bottom - w.top) - (r.bottom - r.top)).max(0) / 2;
        let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

// ------------------------------------------------------------------- startup
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
/// Adds or removes this user's sign-in entry. Called only from the setting itself.
pub fn set_start_with_windows(name: &str, command: Option<&str>) -> io::Result<()> {
    let name = wide(name);
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyW(HKEY_CURRENT_USER, RUN, &mut key)
            .ok()
            .map_err(other)?;
        let r = match command {
            Some(c) => {
                let v = wide(c);
                let bytes = std::slice::from_raw_parts(v.as_ptr().cast(), v.len() * 2);
                RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes)).ok()
            }
            None => match RegDeleteValueW(key, PCWSTR(name.as_ptr())) {
                ERROR_FILE_NOT_FOUND => Ok(()),
                e => e.ok(),
            },
        };
        let _ = RegCloseKey(key);
        r.map_err(other)
    }
}

// ----------------------------------------------------------- reading only
fn reg_open(machine: bool, key: &str) -> Option<HKEY> {
    let root = if machine {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    };
    let (key, mut h) = (wide(key), HKEY::default());
    unsafe { RegOpenKeyExW(root, PCWSTR(key.as_ptr()), None, KEY_READ, &mut h) }
        .is_ok()
        .then_some(h)
}
/// One text value, from this PC's or this user's settings.
pub fn reg_text(machine: bool, key: &str, name: &str) -> Option<String> {
    let h = reg_open(machine, key)?;
    let (name, mut buf) = (wide(name), [0u16; 2048]);
    let mut bytes = size_of_val(&buf) as u32;
    let ok = unsafe {
        let r = RegGetValueW(
            h,
            None,
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        );
        let _ = RegCloseKey(h);
        r.is_ok()
    };
    let n = buf.iter().position(|c| *c == 0)?;
    (ok && n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
}
/// Tells Windows' list of apps about a new version, when this folder is the installed one.
pub fn set_installed_version(folder: &Path, version: &str) {
    const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\ReplayClipStudio";
    let here = reg_text(false, KEY, "InstallLocation").is_some_and(|p| Path::new(&p) == folder);
    if !here || reg_text(false, KEY, "DisplayVersion").as_deref() == Some(version) {
        return;
    }
    let (path, text) = (wide(KEY), wide(version));
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), &mut key).is_ok() {
            let bytes = std::slice::from_raw_parts(text.as_ptr().cast(), text.len() * 2);
            let _ = RegSetValueExW(key, w!("DisplayVersion"), None, REG_SZ, Some(bytes));
            let _ = RegCloseKey(key);
        }
    }
}
/// Names one level below `key`.
pub fn reg_children(machine: bool, key: &str) -> Vec<String> {
    let mut out = vec![];
    let Some(h) = reg_open(machine, key) else {
        return out;
    };
    for i in 0..2000 {
        let mut buf = [0u16; 256];
        let mut n = buf.len() as u32;
        let name = Some(windows::core::PWSTR(buf.as_mut_ptr()));
        if unsafe { RegEnumKeyExW(h, i, name, &mut n, None, None, None, None) }.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..n as usize]));
    }
    unsafe {
        let _ = RegCloseKey(h);
    }
    out
}

// ---------------------------------------------------------------------- tray
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Save,
    Stop,
    Exit,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    pub ready: bool,
    pub capturing: bool,
    pub recording: bool,
}
impl TrayState {
    fn tip(self) -> &'static str {
        match (self.recording, self.ready, self.capturing) {
            (true, ..) => "Replay Clip Studio - Recording",
            (_, true, _) => "Replay Clip Studio - Replay ready",
            (_, _, true) => "Replay Clip Studio - Starting",
            _ => "Replay Clip Studio - Idle",
        }
    }
}
const TRAY: u32 = WM_APP + 0x233;
const UPDATE: u32 = WM_APP + 0x234;
const TELL: u32 = WM_APP + 0x235;
/// Text for the next notification, for this program's own tray thread only.
static NEWS: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);
struct TrayLocal {
    notify: Box<dyn Fn(TrayEvent)>,
    state: TrayState,
    icon: HICON,
    taskbar: u32,
    added: Arc<AtomicBool>,
}
thread_local!(static LOCAL: RefCell<Option<TrayLocal>> = const { RefCell::new(None) });

/// The icon and its menu live on their own thread, so they keep working while
/// the main window is unloaded.
pub struct Tray {
    hwnd: isize,
    added: Arc<AtomicBool>,
    last: TrayState,
    worker: Option<JoinHandle<()>>,
}
impl Tray {
    /// `rgba` is a 32x32 picture.
    pub fn start(
        rgba: [u8; 4096],
        notify: impl Fn(TrayEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let added = Arc::new(AtomicBool::new(false));
        let flag = added.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("studio-tray".into())
            .spawn(move || unsafe {
                let made = (|| -> W<HWND> {
                    let instance = GetModuleHandleW(None)?.into();
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(tray_proc),
                        hInstance: instance,
                        lpszClassName: w!("ReplayClipStudioTray"),
                        ..Default::default()
                    };
                    RegisterClassW(&class);
                    let mut bgra = rgba;
                    for p in bgra.chunks_exact_mut(4) {
                        p.swap(0, 2);
                    }
                    let icon = CreateIcon(
                        Some(instance),
                        32,
                        32,
                        1,
                        32,
                        [0u8; 128].as_ptr(),
                        bgra.as_ptr(),
                    )?;
                    LOCAL.set(Some(TrayLocal {
                        notify: Box::new(notify),
                        state: TrayState::default(),
                        icon,
                        taskbar: RegisterWindowMessageW(w!("TaskbarCreated")),
                        added: flag,
                    }));
                    let hwnd = CreateWindowExW(
                        WS_EX_TOOLWINDOW,
                        w!("ReplayClipStudioTray"),
                        w!("Replay Clip Studio"),
                        WS_POPUP,
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        Some(instance),
                        None,
                    )?;
                    show_icon(hwnd, NIM_ADD, None);
                    Ok(hwnd)
                })();
                let ok = made.is_ok();
                let _ = tx.send(made.map(|h| h.0 as isize).map_err(other));
                let mut m = MSG::default();
                while ok && GetMessageW(&mut m, None, 0, 0).as_bool() {
                    DispatchMessageW(&m);
                }
            })?;
        let hwnd = rx.recv().map_err(other)??;
        Ok(Self {
            hwnd,
            added,
            last: TrayState::default(),
            worker: Some(worker),
        })
    }
    /// False means Windows has no icon to click, so the window must not hide.
    pub fn available(&self) -> bool {
        self.added.load(Ordering::Acquire)
    }
    /// A Windows notification; clicking it opens the window. Windows itself holds
    /// it back while a full screen game is in front.
    pub fn tell(&self, title: &str, text: &str) {
        *NEWS.lock().unwrap() = Some((title.to_owned(), text.to_owned()));
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), TELL, WPARAM(0), LPARAM(0));
        }
    }
    pub fn update(&mut self, s: TrayState) {
        if s != self.last {
            self.last = s;
            let bits = s.ready as usize | (s.capturing as usize) << 1 | (s.recording as usize) << 2;
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as _)), UPDATE, WPARAM(bits), LPARAM(0));
            }
        }
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
fn show_icon(hwnd: HWND, action: NOTIFY_ICON_MESSAGE, news: Option<&(String, String)>) {
    LOCAL.with(|l| {
        let l = l.borrow();
        let Some(l) = l.as_ref() else { return };
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: l.icon,
            ..Default::default()
        };
        for (a, c) in d.szTip.iter_mut().zip(l.state.tip().encode_utf16()) {
            *a = c;
        }
        if let Some((title, text)) = news {
            d.uFlags |= NIF_INFO;
            d.dwInfoFlags = NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
            // The last place stays zero.
            let n = d.szInfoTitle.len() - 1;
            for (a, c) in d.szInfoTitle[..n].iter_mut().zip(title.encode_utf16()) {
                *a = c;
            }
            let n = d.szInfo.len() - 1;
            for (a, c) in d.szInfo[..n].iter_mut().zip(text.encode_utf16()) {
                *a = c;
            }
        }
        let ok = unsafe { Shell_NotifyIconW(action, &d) }.as_bool();
        if action == NIM_ADD {
            l.added.store(ok, Ordering::Release);
        }
    });
}
fn send(e: TrayEvent) {
    LOCAL.with(|l| {
        if let Some(l) = l.borrow().as_ref() {
            (l.notify)(e)
        }
    });
}
unsafe extern "system" fn tray_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            UPDATE => {
                LOCAL.with(|l| {
                    if let Some(l) = l.borrow_mut().as_mut() {
                        l.state = TrayState {
                            ready: wp.0 & 1 != 0,
                            capturing: wp.0 & 2 != 0,
                            recording: wp.0 & 4 != 0,
                        };
                    }
                });
                show_icon(h, NIM_MODIFY, None);
            }
            TELL => {
                let news = NEWS.lock().unwrap().take();
                show_icon(h, NIM_MODIFY, news.as_ref());
            }
            TRAY if lp.0 as u32 == NIN_BALLOONUSERCLICK => send(TrayEvent::Open),
            TRAY if lp.0 as u32 == WM_LBUTTONUP => send(TrayEvent::Open),
            TRAY if lp.0 as u32 == WM_RBUTTONUP => {
                let state =
                    LOCAL.with(|l| l.borrow().as_ref().map(|l| l.state).unwrap_or_default());
                let Ok(menu) = CreatePopupMenu() else {
                    return LRESULT(0);
                };
                for (id, text, on) in [
                    (1, w!("Open Replay Clip Studio"), true),
                    (2, w!("Save clip"), state.ready),
                    (3, w!("Stop capture"), state.capturing),
                    (4, w!("Exit"), true),
                ] {
                    let _ = AppendMenuW(menu, if on { MF_STRING } else { MF_GRAYED }, id, text);
                }
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let _ = SetForegroundWindow(h);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                    p.x,
                    p.y,
                    None,
                    h,
                    None,
                );
                let _ = DestroyMenu(menu);
                match cmd.0 {
                    1 => send(TrayEvent::Open),
                    2 => send(TrayEvent::Save),
                    3 => send(TrayEvent::Stop),
                    4 => send(TrayEvent::Exit),
                    _ => (),
                }
            }
            WM_DESTROY => {
                show_icon(h, NIM_DELETE, None);
                PostQuitMessage(0);
            }
            _ if msg != 0
                && LOCAL.with(|l| {
                    l.try_borrow()
                        .is_ok_and(|l| l.as_ref().is_some_and(|l| l.taskbar == msg))
                }) =>
            {
                show_icon(h, NIM_ADD, None); // Explorer restarted
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}

// --------------------------------------------------------------- file picker
struct Com;
impl Com {
    fn enter() -> io::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                .ok()
                .map_err(other)?;
        }
        Ok(Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
unsafe fn item_path(i: &IShellItem) -> W<PathBuf> {
    unsafe {
        let raw = i.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = raw.to_string();
        CoTaskMemFree(Some(raw.0 as _));
        Ok(PathBuf::from(s?))
    }
}
/// Asks for one existing file, or for a folder when `filter` is `None`.
/// Runs on its own thread and reports once; `None` means cancelled.
pub fn pick_file(
    owner: Option<usize>,
    title: &str,
    filter: Option<(&str, &str)>,
    done: impl FnOnce(io::Result<Option<PathBuf>>) + Send + 'static,
) {
    ask_files(owner, title, filter, false, |r| {
        done(r.map(|mut all| all.pop()))
    });
}
/// The same for several files at once; an empty list means cancelled.
pub fn pick_files(
    owner: Option<usize>,
    title: &str,
    filter: (&str, &str),
    done: impl FnOnce(io::Result<Vec<PathBuf>>) + Send + 'static,
) {
    ask_files(owner, title, Some(filter), true, done);
}
fn ask_files(
    owner: Option<usize>,
    title: &str,
    filter: Option<(&str, &str)>,
    several: bool,
    done: impl FnOnce(io::Result<Vec<PathBuf>>) + Send + 'static,
) {
    let title = wide(title);
    let filter = filter.map(|(a, b)| (wide(a), wide(b)));
    std::thread::spawn(move || {
        let ask = || -> io::Result<Vec<PathBuf>> {
            let _com = Com::enter()?;
            unsafe {
                let d: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(other)?;
                let mut flags = d.GetOptions().map_err(other)?
                    | FOS_FORCEFILESYSTEM
                    | FOS_NOCHANGEDIR
                    | FOS_DONTADDTORECENT
                    | FOS_PATHMUSTEXIST;
                match &filter {
                    Some((name, spec)) => {
                        flags |= FOS_FILEMUSTEXIST;
                        d.SetFileTypes(&[COMDLG_FILTERSPEC {
                            pszName: PCWSTR(name.as_ptr()),
                            pszSpec: PCWSTR(spec.as_ptr()),
                        }])
                        .map_err(other)?;
                    }
                    None => flags |= FOS_PICKFOLDERS,
                }
                if several {
                    flags |= FOS_ALLOWMULTISELECT;
                }
                d.SetOptions(flags).map_err(other)?;
                d.SetTitle(PCWSTR(title.as_ptr())).map_err(other)?;
                match d.Show(owner.map(|h| HWND(h as _))) {
                    Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                        return Ok(vec![]);
                    }
                    r => r.map_err(other)?,
                }
                let list = d.GetResults().map_err(other)?;
                let n = list.GetCount().map_err(other)?;
                (0..n)
                    .map(|i| item_path(&list.GetItemAt(i)?))
                    .collect::<W<Vec<_>>>()
                    .map_err(other)
            }
        };
        done(ask());
    });
}

// ------------------------------------------------------------ dragging files out
struct Ole;
impl Ole {
    fn enter() -> io::Result<Self> {
        unsafe { windows::Win32::System::Ole::OleInitialize(None) }.map_err(other)?;
        Ok(Self)
    }
}
impl Drop for Ole {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Ole::OleUninitialize() }
    }
}
/// The files as Explorer itself would hand them over. OLE must be running here.
unsafe fn files_object(paths: &[PathBuf]) -> W<IDataObject> {
    struct Ids(Vec<*const Common::ITEMIDLIST>);
    impl Drop for Ids {
        fn drop(&mut self) {
            for p in &self.0 {
                unsafe { ILFree(Some(*p)) }
            }
        }
    }
    let mut ids = Ids(vec![]);
    for p in paths {
        let name = wide(&p.to_string_lossy().replace('/', "\\"));
        let id = unsafe { ILCreateFromPathW(PCWSTR(name.as_ptr())) };
        if id.is_null() {
            return Err(windows::core::Error::from_hresult(E_ABORT));
        }
        ids.0.push(id);
    }
    unsafe { SHCreateShellItemArrayFromIDLists(&ids.0)?.BindToHandler(None, &BHID_DataObject) }
}
/// Lets the person drop these files into another program. Returns when the mouse
/// button is released; call it from the window's own thread while it is down.
pub fn drag_files(hwnd: usize, paths: &[PathBuf]) -> io::Result<()> {
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, IDropSource};
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetSystemMetrics(n: i32) -> i32;
    }
    // SAFETY: plain queries. With the buttons swapped, the main one is the right one.
    let held = unsafe { GetAsyncKeyState(if GetSystemMetrics(23) != 0 { 2 } else { 1 }) < 0 };
    if !held || paths.is_empty() {
        return Ok(()); // already released; dropping now could land anywhere
    }
    let _ole = Ole::enter()?;
    let window = HWND(hwnd as _);
    unsafe {
        let data = files_object(paths).map_err(other)?;
        // Copy only: no program may move the clip out of the Library.
        let done = SHDoDragDrop(Some(window), &data, None::<&IDropSource>, DROPEFFECT_COPY);
        // The release went to the drag, so the window still thinks the button is down.
        let _ = PostMessageW(Some(window), WM_LBUTTONUP, WPARAM(0), LPARAM(-1));
        done.map(|_| ()).map_err(other)
    }
}

// --------------------------------------------------------------- recycle bin
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FileId(u32, u64, u64, u64);
fn file_id(p: &Path) -> io::Result<FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    // Metadata only; do not follow a link or block the shell from moving it.
    let f: File = std::fs::OpenOptions::new()
        .access_mode(0x80)
        .share_mode(7)
        .custom_flags(0x0020_0000)
        .open(p)?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) }.map_err(other)?;
    if i.dwFileAttributes & (0x400 | 0x10) != 0 {
        return Err(io::Error::other("Not a regular file"));
    }
    let join = |h: u32, l: u32| u64::from(h) << 32 | u64::from(l);
    Ok(FileId(
        i.dwVolumeSerialNumber,
        join(i.nFileIndexHigh, i.nFileIndexLow),
        join(i.nFileSizeHigh, i.nFileSizeLow),
        join(
            i.ftLastWriteTime.dwHighDateTime,
            i.ftLastWriteTime.dwLowDateTime,
        ),
    ))
}
/// Exactly the file the person saw when they pressed Delete.
pub struct RecycleItem {
    path: PathBuf,
    id: FileId,
}
impl RecycleItem {
    pub fn new(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            id: file_id(path)?,
        })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}
fn refuse<T>() -> W<T> {
    Err(windows::core::Error::from_hresult(E_ABORT))
}
#[implement(IFileOperationProgressSink)]
struct Guard {
    path: PathBuf,
    id: FileId,
    done: Arc<AtomicBool>,
}
#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Guard_Impl {
    fn StartOperations(&self) -> W<()> {
        Ok(())
    }
    fn FinishOperations(&self, hr: HRESULT) -> W<()> {
        hr.ok()
    }
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> W<()> {
        // Without this flag the shell is about to delete permanently.
        if flags & (TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32) == 0 {
            return refuse();
        }
        let path = unsafe { item_path(item.ok()?)? };
        let same = std::fs::canonicalize(&path)
            .ok()
            .zip(std::fs::canonicalize(&self.path).ok())
            .is_some_and(|(a, b)| a == b);
        if !same || file_id(&path).ok() != Some(self.id) {
            return refuse();
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> W<()> {
        hr.ok()?;
        if new.is_null() {
            return refuse();
        }
        self.done.store(true, Ordering::Release);
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> W<()> {
        refuse()
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> W<()> {
        refuse()
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> W<()> {
        refuse()
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> W<()> {
        refuse()
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> W<()> {
        refuse()
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> W<()> {
        refuse()
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> W<()> {
        refuse()
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> W<()> {
        refuse()
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> W<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> W<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> W<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> W<()> {
        Ok(())
    }
}
fn local_path(p: &Path) -> W<Vec<u16>> {
    let all: Vec<u16> = p.as_os_str().encode_wide().collect();
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let s = all.strip_prefix(prefix.as_slice()).unwrap_or(&all);
    if s.len() < 3 || s.len() >= 260 || s[1] != 58 || s[2] != 92 || s.contains(&0) {
        return refuse();
    }
    Ok(s.iter().copied().chain([0]).collect())
}
fn recycle_one(item: &RecycleItem) -> W<()> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOperationFlags(
            FOFX_RECYCLEONDELETE
                | FOFX_EARLYFAILURE
                | FOFX_ADDUNDORECORD
                | FOF_WANTNUKEWARNING
                | FOF_NOERRORUI
                | FOF_SILENT,
        )?;
        let path = local_path(&item.path)?;
        let target: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None)?;
        let done = Arc::new(AtomicBool::new(false));
        let sink: IFileOperationProgressSink = Guard {
            path: item.path.clone(),
            id: item.id,
            done: done.clone(),
        }
        .into();
        op.DeleteItem(&target, &sink)?;
        op.PerformOperations()?;
        if op.GetAnyOperationsAborted()?.as_bool() || !done.load(Ordering::Acquire) {
            return refuse();
        }
        Ok(())
    }
}
/// Moves files to the Recycle Bin on a worker thread and never deletes for good.
/// Stops at the first problem. Reports how many moved and what went wrong.
pub fn recycle(items: Vec<RecycleItem>, done: impl FnOnce(usize, Option<String>) + Send + 'static) {
    std::thread::spawn(move || {
        let mut moved = 0;
        let result = Com::enter().and_then(|_com| {
            for i in &items {
                recycle_one(i).map_err(|_| {
                    io::Error::other(format!(
                        "{} was not moved. It may be open in another program",
                        i.path.file_name().unwrap_or_default().to_string_lossy()
                    ))
                })?;
                moved += 1;
            }
            Ok(())
        });
        done(moved, result.err().map(|e| e.to_string()));
    });
}
/// Opens a web page in the person's own browser.
pub fn open_page(address: &'static str) -> io::Result<()> {
    std::process::Command::new("explorer.exe")
        .arg(address)
        .spawn()
        .map(|_| ())
}
/// Opens Explorer with this file selected, or the folder itself.
pub fn reveal(path: &Path) -> io::Result<()> {
    let arg = if path.is_dir() {
        format!("\"{}\"", path.display())
    } else {
        format!("/select,\"{}\"", path.display())
    };
    use std::os::windows::process::CommandExt;
    std::process::Command::new("explorer.exe")
        .raw_arg(arg)
        .spawn()
        .map(|_| ())
}

// -------------------------------------------------------------- folder watch
/// Reports changes in one folder, at most four times a second.
pub struct FolderWatch {
    stop: Arc<AtomicBool>,
    event: isize,
    worker: Option<JoinHandle<()>>,
}
impl FolderWatch {
    pub fn start(dir: &Path, changed: impl Fn() + Send + 'static) -> io::Result<Self> {
        let dir = wide(dir);
        unsafe {
            let find = FindFirstChangeNotificationW(
                PCWSTR(dir.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE,
            )
            .map_err(other)?
            .0 as isize;
            let event = CreateEventW(None, true, false, None).map_err(other)?.0 as isize;
            let stop = Arc::new(AtomicBool::new(false));
            let quit = stop.clone();
            let worker = std::thread::Builder::new()
                .name("studio-library".into())
                .spawn(move || {
                    let handles = [HANDLE(event as _), HANDLE(find as _)];
                    while WaitForMultipleObjects(&handles, false, INFINITE).0 == 1 {
                        // Rearm first so a change during the callback still counts.
                        let armed = FindNextChangeNotification(handles[1]).is_ok();
                        std::thread::sleep(Duration::from_millis(250));
                        if quit.load(Ordering::Acquire) {
                            break;
                        }
                        changed();
                        if !armed {
                            break;
                        }
                    }
                    let _ = FindCloseChangeNotification(handles[1]);
                })?;
            Ok(Self {
                stop,
                event,
                worker: Some(worker),
            })
        }
    }
}
impl Drop for FolderWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(HANDLE(self.event as _));
            if let Some(w) = self.worker.take() {
                let _ = w.join();
            }
            let _ = CloseHandle(HANDLE(self.event as _));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("replay-shell-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    #[test]
    fn dragged_files_are_handed_over_as_a_plain_list() {
        let d = std::env::temp_dir().join(format!("replay-drag-{}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let all = [d.join("one é.mp4"), d.join("two.mkv")];
        for p in &all {
            std::fs::write(p, b"x").unwrap();
        }
        let _ole = Ole::enter().unwrap();
        let want = FORMATETC {
            cfFormat: 15, // CF_HDROP, what chats and folders ask for
            ptd: std::ptr::null_mut(),
            dwAspect: 1,
            lindex: -1,
            tymed: 1,
        };
        unsafe {
            let data = files_object(&all).unwrap();
            let got = data.GetData(&want).unwrap();
            let drop = HDROP(got.u.hGlobal.0);
            assert_eq!(DragQueryFileW(drop, u32::MAX, None), 2);
            for (i, p) in all.iter().enumerate() {
                let mut b = [0u16; 400];
                let n = DragQueryFileW(drop, i as u32, Some(&mut b)) as usize;
                let name = PathBuf::from(String::from_utf16_lossy(&b[..n]));
                assert_eq!(name.file_name(), p.file_name());
                assert!(name.is_file());
            }
            assert!(files_object(&[d.join("missing.mp4")]).is_err());
        }
        // Nobody is holding the mouse button, so nothing may be dropped anywhere.
        drag_files(0, &all).unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn a_changed_file_is_never_recycled() {
        let d = scratch("changed");
        let f = d.join("clip.mp4");
        std::fs::write(&f, b"one").unwrap();
        let item = RecycleItem::new(&f).unwrap();
        std::fs::write(&f, b"different").unwrap();
        let (tx, rx) = mpsc::channel();
        recycle(vec![item], move |n, e| tx.send((n, e)).unwrap());
        let (n, e) = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(n, 0);
        assert!(e.is_some());
        assert_eq!(std::fs::read(&f).unwrap(), b"different");
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    #[ignore = "puts one 7-byte generated file in the real Recycle Bin"]
    fn a_generated_file_goes_to_the_bin() {
        let d = scratch("bin");
        let f = d.join("replay-generated-test.mp4");
        std::fs::write(&f, b"fixture").unwrap();
        let (tx, rx) = mpsc::channel();
        recycle(vec![RecycleItem::new(&f).unwrap()], move |n, e| {
            tx.send((n, e)).unwrap()
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap(), (1, None));
        assert!(!f.exists());
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn folder_watch_reports_new_files_and_stops() {
        let d = scratch("watch");
        let (tx, rx) = mpsc::channel();
        let w = FolderWatch::start(&d, move || {
            let _ = tx.send(());
        })
        .unwrap();
        std::fs::write(d.join("a.mp4"), b"x").unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(w);
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn second_copy_signals_the_first() {
        let name = format!("ReplayShellTest-{}", std::process::id());
        let a = SingleInstance::open(&name).unwrap();
        let b = SingleInstance::open(&name).unwrap();
        assert!(a.is_owner() && !b.is_owner());
        let (tx, rx) = mpsc::channel();
        a.watch(move || {
            let _ = tx.send(());
        })
        .unwrap();
        b.signal_owner().unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

/// Lets a window of another copy of this program come to the front.
pub fn allow_foreground(pid: u32) {
    // SAFETY: takes a process id only; failing just leaves the window behind.
    let _ = unsafe { AllowSetForegroundWindow(pid) };
}

// ------------------------------------------------------------------ local date
/// Year, month, day and weekday (0 = Sunday) in the computer's own time zone.
pub fn local_date(t: std::time::SystemTime) -> Option<(u16, u16, u16, u16)> {
    let t = local(t)?;
    Some((t.wYear, t.wMonth, t.wDay, t.wDayOfWeek))
}
/// Hour, minute and second in the computer's own time zone.
pub fn local_time(t: std::time::SystemTime) -> Option<(u16, u16, u16)> {
    let t = local(t)?;
    Some((t.wHour, t.wMinute, t.wSecond))
}
fn local(t: std::time::SystemTime) -> Option<SYSTEMTIME> {
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let unix = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    let ticks = (unix.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    let f = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&f, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

// --------------------------------------------------------------- clip playback
/// Plays 48 kHz stereo 16-bit PCM on the default output until the reader ends or
/// `stop` is set. `played` follows what has actually been heard, in samples.
pub fn play_pcm(
    mut from: impl io::Read,
    stop: &AtomicBool,
    played: &std::sync::atomic::AtomicU64,
) -> io::Result<()> {
    use windows::Win32::Media::{Audio::*, MMTIME, TIME_SAMPLES};
    const CHUNK: usize = 48_000 / 25 * 4;
    struct Out {
        h: HWAVEOUT,
        event: HANDLE,
        bufs: Vec<(Box<WAVEHDR>, Vec<u8>)>,
    }
    impl Drop for Out {
        fn drop(&mut self) {
            unsafe {
                if !self.h.is_invalid() {
                    waveOutReset(self.h);
                    for (b, _) in &mut self.bufs {
                        waveOutUnprepareHeader(self.h, &mut **b, size_of::<WAVEHDR>() as u32);
                    }
                    waveOutClose(self.h);
                }
                let _ = CloseHandle(self.event);
            }
        }
    }
    let ok = |code: u32| match code {
        0 => Ok(()),
        n => Err(io::Error::other(format!("Sound output failed ({n})"))),
    };
    let format = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 192_000,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    // SAFETY: headers and their data are boxed/owned by `out` and stay put until
    // waveOutReset has returned them in Drop.
    unsafe {
        let mut out = Out {
            h: HWAVEOUT::default(),
            event: CreateEventW(None, false, false, None).map_err(other)?,
            bufs: vec![],
        };
        ok(waveOutOpen(
            Some(&mut out.h),
            WAVE_MAPPER,
            &format,
            Some(out.event.0 as usize),
            None,
            CALLBACK_EVENT,
        ))?;
        let head = size_of::<WAVEHDR>() as u32;
        for _ in 0..4 {
            let mut data = vec![0u8; CHUNK];
            let mut h = Box::new(WAVEHDR {
                lpData: windows::core::PSTR(data.as_mut_ptr()),
                dwBufferLength: CHUNK as u32,
                ..Default::default()
            });
            ok(waveOutPrepareHeader(out.h, &mut *h, head))?;
            h.dwFlags |= WHDR_DONE;
            out.bufs.push((h, data));
        }
        let mut ended = false;
        while !stop.load(Ordering::Acquire) {
            let mut waiting = 0;
            for (h, data) in &mut out.bufs {
                if std::ptr::read_volatile(&raw const h.dwFlags) & WHDR_DONE == 0 {
                    waiting += 1;
                    continue;
                }
                if ended {
                    continue;
                }
                let mut n = 0;
                while n < CHUNK {
                    match from.read(&mut data[n..])? {
                        0 => break,
                        got => n += got,
                    }
                }
                n -= n % 4;
                ended = n < CHUNK;
                if n > 0 {
                    h.dwBufferLength = n as u32;
                    h.dwFlags &= !WHDR_DONE;
                    ok(waveOutWrite(out.h, &mut **h, head))?;
                    waiting += 1;
                }
            }
            let mut t = MMTIME {
                wType: TIME_SAMPLES,
                ..Default::default()
            };
            ok(waveOutGetPosition(
                out.h,
                &mut t,
                size_of::<MMTIME>() as u32,
            ))?;
            if t.wType == TIME_SAMPLES {
                played.store(u64::from(t.u.sample), Ordering::Release);
            }
            if ended && waiting == 0 {
                break;
            }
            WaitForSingleObject(out.event, 20);
        }
    }
    Ok(())
}
