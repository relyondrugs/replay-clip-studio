//! Read-only monitor picker. No pixel access, capture startup or default target.
//! Selection is bound to the current desktop topology; an HMONITOR and GDI name
//! are not permanent hardware identifiers. Invalidate the pick on display change.

use std::io;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayTarget {
    pub hmonitor: usize,
    pub device_name: String,
    pub rect: MonitorRect,
    /// Windows' own name for the monitor itself; stays the same when a game
    /// changes the screen size. Empty if Windows did not give one.
    pub monitor: String,
}

impl DisplayTarget {
    fn well_formed(&self) -> bool {
        self.hmonitor != 0
            && !self.device_name.trim().is_empty()
            && !self.device_name.contains('\0')
            && self.rect.left < self.rect.right
            && self.rect.top < self.rect.bottom
    }

    /// Called when arming or after a topology change; never replaces the target.
    /// The owner must also invalidate the pick on WM_DISPLAYCHANGE, including a
    /// disconnect/reconnect where Windows happens to reuse all metadata.
    pub fn is_valid(&self) -> bool {
        self.current().is_some()
    }
    /// The same monitor as it is now. Full-screen games change its size; that is
    /// still the screen that was picked. Another monitor never takes its place.
    pub fn current(&self) -> Option<Self> {
        if !self.well_formed() {
            return None;
        }
        list().ok()?.into_iter().find(|d| self.same_monitor(d))
    }
    fn same_monitor(&self, d: &Self) -> bool {
        self.device_name == d.device_name
            && self.monitor == d.monitor
            && (!d.monitor.is_empty() || self.hmonitor == d.hmonitor)
    }
}

fn unique_index(candidates: Vec<DisplayTarget>) -> Vec<DisplayTarget> {
    let mut result: Vec<_> = candidates.iter().filter(|item| {
        item.well_formed() && candidates.iter().filter(|other|
            item.hmonitor == other.hmonitor || item.device_name.eq_ignore_ascii_case(&other.device_name)
        ).count() == 1
    }).cloned().collect();
    result.sort_by_key(|d| (d.rect.left, d.rect.top, d.device_name.clone()));
    result
}

/// Eligible monitors only, relative to this session and DPI-awareness context.
pub fn list() -> io::Result<Vec<DisplayTarget>> {
    platform::list()
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{ffi::c_void, mem::size_of, ptr::{null, null_mut}};

    #[repr(C)]
    struct MonitorInfo {
        size: u32, bounds: MonitorRect, work: MonitorRect, flags: u32, device: [u16; 32],
    }
    #[repr(C)]
    struct DisplayDevice {
        size: u32, name: [u16; 32], description: [u16; 128],
        flags: u32, id: [u16; 128], key: [u16; 128],
    }
    type Handle = *mut c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplayMonitors(dc: Handle, clip: *const MonitorRect,
            visit: unsafe extern "system" fn(Handle, Handle, *mut MonitorRect, isize) -> i32,
            data: isize) -> i32;
        fn GetMonitorInfoW(monitor: Handle, info: *mut MonitorInfo) -> i32;
        fn EnumDisplayDevicesW(device: *const u16, index: u32,
            result: *mut DisplayDevice, flags: u32) -> i32;
    }

    fn device_name(field: &[u16; 32]) -> Option<String> {
        let end = field.iter().position(|c| *c == 0)?;
        if end == 0 { return None; }
        String::from_utf16(&field[..end]).ok()
    }

    unsafe extern "system" fn visit(monitor: Handle, _: Handle, _: *mut MonitorRect, arg: isize) -> i32 {
        if monitor.is_null() { return 1; }
        // Zero is valid for all the integer/array fields in this C structure.
        let mut info: MonitorInfo = unsafe { std::mem::zeroed() };
        info.size = size_of::<MonitorInfo>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 { return 1; }
        if let Some(name) = device_name(&info.device) {
            // EnumDisplayMonitors is synchronous; this Vec is owned by list().
            unsafe { &mut *(arg as *mut Vec<DisplayTarget>) }.push(DisplayTarget {
                hmonitor: monitor as usize, device_name: name, rect: info.bounds,
                monitor: String::new(),
            });
        }
        1
    }

    pub(super) fn list() -> io::Result<Vec<DisplayTarget>> {
        // EnumDisplayMonitors can include invisible mirror-driver pseudo-monitors.
        // Require an attached, non-mirror adapter; never ask for a nearest output.
        let mut allowed = Vec::new();
        for index in 0.. {
            let mut d: DisplayDevice = unsafe { std::mem::zeroed() };
            d.size = size_of::<DisplayDevice>() as u32;
            if unsafe { EnumDisplayDevicesW(null(), index, &mut d, 0) } == 0 { break; }
            if d.flags & 0x1 != 0 && d.flags & 0x8 == 0 {
                if let Some(name) = device_name(&d.name) { allowed.push(name); }
            }
        }
        let mut monitors: Vec<DisplayTarget> = Vec::new();
        let arg = &mut monitors as *mut Vec<DisplayTarget> as isize;
        if unsafe { EnumDisplayMonitors(null_mut(), null(), visit, arg) } == 0 {
            return Err(io::Error::other("Windows display enumeration failed."));
        }
        monitors.retain(|d| allowed.iter().any(|s| d.device_name.eq_ignore_ascii_case(s)));
        for m in &mut monitors {
            let name: Vec<u16> = m.device_name.encode_utf16().chain([0]).collect();
            let mut d: DisplayDevice = unsafe { std::mem::zeroed() };
            d.size = size_of::<DisplayDevice>() as u32;
            // 1: the interface name, which tells two equal monitors apart.
            if unsafe { EnumDisplayDevicesW(name.as_ptr(), 0, &mut d, 1) } != 0 {
                let end = d.id.iter().position(|c| *c == 0).unwrap_or(0);
                m.monitor = String::from_utf16_lossy(&d.id[..end]);
            }
        }
        Ok(unique_index(monitors))
    }
}

#[cfg(not(windows))]
mod platform {
    pub(super) fn list() -> super::io::Result<Vec<super::DisplayTarget>> {
        Err(super::io::Error::new(super::io::ErrorKind::Unsupported, "Windows monitors only"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn display(h: usize, name: &str) -> DisplayTarget {
        DisplayTarget { hmonitor: h, device_name: name.into(),
            rect: MonitorRect { left: -1920, top: 0, right: 0, bottom: 1080 }, monitor: "MON-1".into() }
    }

    #[test]
    fn a_new_screen_size_is_the_same_monitor_and_another_monitor_is_not() {
        let a = display(1, "DISPLAY1");
        let mut b = display(7, "DISPLAY1");
        b.rect.right = 1280;
        assert!(a.same_monitor(&b));
        b.monitor = "MON-2".into();
        assert!(!a.same_monitor(&b));
        assert!(!a.same_monitor(&display(1, "DISPLAY2")));
        let mut none = a.clone();
        none.monitor.clear();
        assert!(!none.same_monitor(&display(1, "DISPLAY1")));
    }

    #[test]
    fn no_invalid_ambiguous_or_substituted_target() {
        let original = display(1, "DISPLAY1");
        let mut moved = original.clone();
        moved.rect.top = 30;
        assert!(!unique_index(vec![moved]).contains(&original));
        assert!(!unique_index(vec![display(2, "DISPLAY1")]).contains(&original));
        assert!(!unique_index(vec![display(1, "DISPLAY2")]).contains(&original));
        assert!(unique_index(vec![original.clone(), display(2,"display1")]).is_empty());
        assert!(unique_index(vec![original.clone(), display(1,"DISPLAY2")]).is_empty());
        let mut empty = original.clone(); empty.rect.right = empty.rect.left;
        assert!(unique_index(vec![display(0,"Z"), display(3,""), empty]).is_empty());
        assert_eq!(unique_index(vec![original.clone()]), vec![original]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_metadata_roundtrip_without_capture() {
        let displays = list().expect("read current display inventory");
        eprintln!("Eligible display metadata rows: {}", displays.len());
        for selected in &displays {
            assert!(selected.well_formed() && selected.is_valid());
            let mut stale = selected.clone();
            stale.device_name.push_str("-no-such-display");
            assert!(!stale.is_valid());
        }
    }
}
