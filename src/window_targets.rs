//! Read-only picker for explicitly selected Windows *application* windows.
//! Enumeration reads top-level captions only. It does not open processes, sample
//! pixels, enumerate child controls, or select a display as a fallback.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowTarget {
    pub hwnd: usize,
    pub pid: u32,
    pub title: String,
}

impl WindowTarget {
    /// Recheck before arming and while the capture is active. Captions are
    /// display labels, not identity: e.g. a browser tab can change its title.
    pub fn is_valid(&self) -> bool {
        platform::matches(self.hwnd, self.pid)
    }
    /// The same window still exists; it may be minimised or hidden for now.
    pub fn exists(&self) -> bool {
        platform::exists(self.hwnd, self.pid)
    }
}

/// Current desktop's eligible titled top-level windows, normally in Z order.
/// Excludes this process. An explicitly created local test fixture can still
/// be validated directly with `is_valid`; no target is selected by default.
pub fn list() -> Vec<WindowTarget> {
    platform::list()
}

/// Width and height on screen.
pub fn size(hwnd: usize) -> Option<(i32, i32)> {
    platform::size(hwnd)
}

/// True when other windows hide this one completely, for example a full-screen game.
/// Looks at which window is on top at nine points; no pixels are read.
pub fn covered(hwnd: usize) -> bool {
    platform::covered(hwnd)
}

/// The program file behind a window, if Windows allows reading it. The process is
/// only asked for its name; nothing in it is opened or read.
#[cfg(windows)]
pub fn program_of(pid: u32) -> Option<std::path::PathBuf> {
    use std::{ffi::c_void, os::windows::ffi::OsStringExt};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(h: *mut c_void, flags: u32, buf: *mut u16, n: *mut u32)
        -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    // SAFETY: PROCESS_QUERY_LIMITED_INFORMATION; buffer and length match.
    let ok = unsafe {
        let h = OpenProcess(0x1000, 0, pid);
        if h.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n);
        CloseHandle(h);
        ok
    };
    (ok != 0 && n > 0).then(|| std::ffi::OsString::from_wide(&buf[..n as usize]).into())
}

#[cfg(windows)]
mod platform {
    use super::WindowTarget;
    use std::ffi::c_void;

    type Hwnd = *mut c_void;
    type Bool = i32;
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    const GA_ROOT: u32 = 2;
    const DWMWA_CLOAKED: u32 = 14;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(
            callback: unsafe extern "system" fn(Hwnd, isize) -> Bool,
            data: isize,
        ) -> Bool;
        fn IsWindow(hwnd: Hwnd) -> Bool;
        fn IsWindowVisible(hwnd: Hwnd) -> Bool;
        fn IsIconic(hwnd: Hwnd) -> Bool;
        fn WindowFromPoint(at: Point) -> Hwnd;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut [i32; 4]) -> Bool;
        fn GetAncestor(hwnd: Hwnd, flags: u32) -> Hwnd;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
        fn GetDesktopWindow() -> Hwnd;
        fn GetShellWindow() -> Hwnd;
        fn GetClassNameW(hwnd: Hwnd, buffer: *mut u16, len: i32) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, buffer: *mut u16, len: i32) -> i32;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmGetWindowAttribute(hwnd: Hwnd, attr: u32, out: *mut c_void, bytes: u32) -> i32;
    }

    fn owner(hwnd: Hwnd) -> Option<u32> {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (thread != 0 && pid != 0).then_some(pid)
    }

    pub(super) fn size(raw: usize) -> Option<(i32, i32)> {
        let mut r = [0; 4];
        // SAFETY: RECT is four i32 values: left, top, right, bottom.
        let ok = unsafe { GetWindowRect(raw as Hwnd, &mut r) } != 0;
        ok.then(|| (r[2] - r[0], r[3] - r[1]))
    }

    pub(super) fn covered(raw: usize) -> bool {
        let mut r = [0; 4];
        let hwnd = raw as Hwnd;
        // SAFETY: plain queries by value; RECT is four i32 values.
        unsafe {
            if GetWindowRect(hwnd, &mut r) == 0 || r[2] - r[0] < 40 || r[3] - r[1] < 40 {
                return false;
            }
            let at = |a: i32, b: i32, i: i32| a + 12 + (b - a - 24) * i / 2;
            !(0..9).any(|i| {
                let top = WindowFromPoint(Point {
                    x: at(r[0], r[2], i % 3),
                    y: at(r[1], r[3], i / 3),
                });
                !top.is_null() && GetAncestor(top, GA_ROOT) == hwnd
            })
        }
    }

    pub(super) fn exists(raw: usize, pid: u32) -> bool {
        let hwnd = raw as Hwnd;
        // SAFETY: plain queries; a stale handle only makes them fail.
        raw != 0
            && pid != 0
            && unsafe { IsWindow(hwnd) != 0 && GetAncestor(hwnd, GA_ROOT) == hwnd }
            && owner(hwnd) == Some(pid)
            && ordinary(hwnd)
    }

    pub(super) fn matches(raw: usize, pid: u32) -> bool {
        if raw == 0 || pid == 0 {
            return false;
        }
        let hwnd = raw as Hwnd;
        let mut cloaked: u32 = 0;
        unsafe {
            if IsWindow(hwnd) == 0
                || IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
                || GetAncestor(hwnd, GA_ROOT) != hwnd
                || owner(hwnd) != Some(pid)
                || DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4)
                    < 0
                || cloaked != 0
            {
                return false;
            }
        }
        ordinary(hwnd)
    }

    /// Not the desktop, the taskbar or another part of Windows itself.
    fn ordinary(hwnd: Hwnd) -> bool {
        let mut class = [0u16; 256];
        // SAFETY: buffer and length match.
        let n = unsafe {
            if hwnd == GetDesktopWindow() || hwnd == GetShellWindow() {
                return false;
            }
            GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32)
        };
        if n <= 0 || n as usize >= class.len() {
            return false;
        }
        let class = &class[..n as usize];
        // A desktop-worker window is not a valid substitute for an app window.
        ![
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "SHELLDLL_DefView",
            "#32769",
            "DV2ControlHost",
            "ApplicationManager_ImmersiveShellWindow",
        ]
        .iter()
        .any(|name| class.iter().copied().eq(name.encode_utf16()))
    }

    unsafe extern "system" fn visit(hwnd: Hwnd, state: isize) -> Bool {
        let Some(pid) = owner(hwnd) else { return 1 };
        if pid == std::process::id() || !matches(hwnd as usize, pid) {
            return 1;
        }
        let mut buf = [0u16; 1024];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n > 0 && (n as usize) < buf.len() && owner(hwnd) == Some(pid) {
            let title = String::from_utf16_lossy(&buf[..n as usize]);
            if !title.trim().is_empty() {
                // SAFETY: EnumWindows invokes this callback synchronously;
                // state points to the caller-owned Vec for this enumeration.
                let found = unsafe { &mut *(state as *mut Vec<WindowTarget>) };
                found.push(WindowTarget {
                    hwnd: hwnd as usize,
                    pid,
                    title,
                });
            }
        }
        1
    }

    pub(super) fn list() -> Vec<WindowTarget> {
        let mut found: Vec<WindowTarget> = Vec::new();
        if unsafe { EnumWindows(visit, (&mut found as *mut Vec<WindowTarget>) as isize) } == 0 {
            found.clear();
        }
        found
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn desktop_is_not_an_application_even_with_matching_pid() {
            let hwnd = unsafe { GetDesktopWindow() };
            assert!(!matches(hwnd as usize, owner(hwnd).unwrap_or(0)));
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub(super) fn matches(_: usize, _: u32) -> bool {
        false
    }
    pub(super) fn exists(_: usize, _: u32) -> bool {
        false
    }
    pub(super) fn covered(_: usize) -> bool {
        false
    }
    pub(super) fn size(_: usize) -> Option<(i32, i32)> {
        None
    }
    pub(super) fn list() -> Vec<super::WindowTarget> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_or_unowned_handle_is_not_a_source() {
        for (hwnd, pid) in [(0, 1), (1, 0), (0, 0)] {
            assert!(
                !WindowTarget {
                    hwnd,
                    pid,
                    title: "fixture".into()
                }
                .is_valid()
            );
        }
    }
}
