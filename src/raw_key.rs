//! Sees one shortcut while any program is in front, also with Shift or Ctrl held for
//! sprinting or crouching, which Windows' own shortcuts ignore. It only looks: the key
//! still reaches the game. Every other key is dropped here and nothing is written down.
use crate::hotkey::{ALT, Binding, CTRL, SHIFT};
use std::{ffi::c_void, ptr::null_mut, sync::Mutex, time::{Duration, Instant}};

pub(crate) const WM_INPUT: u32 = 0x00ff;
type Handle = *mut c_void;
#[repr(C)]
struct Device {
    page: u16,
    usage: u16,
    flags: u32,
    target: Handle,
}
#[repr(C)]
#[derive(Default)]
struct Raw {
    kind: u32,
    size: u32,
    device: usize,
    wparam: usize,
    scan: u16,
    flags: u16,
    reserved: u16,
    vk: u16,
    message: u32,
    extra: u32,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterRawInputDevices(list: *const Device, n: u32, size: u32) -> i32;
    fn GetRawInputData(h: isize, what: u32, out: *mut c_void, size: *mut u32, head: u32) -> u32;
    fn CreateWindowExW(ex: u32, class: *const u16, name: *const u16, style: u32, x: i32, y: i32,
        w: i32, h: i32, parent: Handle, menu: Handle, instance: Handle, extra: Handle) -> Handle;
    fn DestroyWindow(h: Handle) -> i32;
    fn DefWindowProcW(h: Handle, msg: u32, w: usize, l: isize) -> isize;
    fn GetAsyncKeyState(vk: i32) -> i16;
    fn MapVirtualKeyW(code: u32, kind: u32) -> u32;
    fn GetForegroundWindow() -> Handle;
    fn GetWindowThreadProcessId(h: Handle, pid: *mut u32) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn GetCurrentProcess() -> Handle;
}
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(token: Handle, what: u32, out: *mut c_void, n: u32, got: *mut u32) -> i32;
}
/// Windows allows one listener per program; only the newest one may end it.
static OWNER: Mutex<usize> = Mutex::new(0);
fn listen(target: Handle, flags: u32) -> bool {
    let d = Device { page: 1, usage: 6, flags, target }; // keyboards
    // SAFETY: one well-formed entry with its real size.
    unsafe { RegisterRawInputDevices(&d, 1, size_of::<Device>() as u32) != 0 }
}

pub(crate) struct RawKey {
    window: Handle,
    want: Match,
}
impl RawKey {
    /// Belongs to the calling thread, which must read its own messages.
    pub(crate) fn start(binding: Binding, others: &[Binding]) -> Option<Self> {
        let class: Vec<u16> = "Static\0".encode_utf16().collect();
        let none = null_mut();
        // SAFETY: a message-only window (parent -3) of a built-in class.
        let window = unsafe {
            CreateWindowExW(0, class.as_ptr(), class[6..].as_ptr(), 0, 0, 0, 0, 0, -3isize as Handle, none, none, none)
        };
        if window.is_null() {
            return None;
        }
        let scan = unsafe { MapVirtualKeyW(binding.vk, 0) } as u16;
        let me = Self { window, want: Match { binding, scan, others: others.to_vec(), down: None } };
        *OWNER.lock().unwrap() = window as usize;
        me.keep().then_some(me)
    }
    /// Listens again, in case another part of the program took the keyboard over.
    pub(crate) fn keep(&self) -> bool {
        *OWNER.lock().unwrap() == self.window as usize && listen(self.window, 0x100)
    }
    /// True once for each press of the shortcut.
    pub(crate) fn pressed(&mut self, wparam: usize, lparam: isize) -> bool {
        let (mut raw, head) = (Raw::default(), 24);
        let mut size = size_of::<Raw>() as u32;
        // SAFETY: the buffer is as large as stated; a larger record is refused.
        let n = unsafe { GetRawInputData(lparam, 0x1000_0003, (&mut raw as *mut Raw).cast(), &mut size, head) };
        unsafe { DefWindowProcW(self.window, WM_INPUT, wparam, lparam) }; // frees it
        if n == u32::MAX || n < head || raw.kind != 1 {
            return false;
        }
        let held = |vk| unsafe { GetAsyncKeyState(vk) } < 0;
        let mut mods = 0;
        for (vk, m) in [(0x10, SHIFT), (0x11, CTRL), (0x12, ALT)] {
            mods |= if held(vk) { m } else { 0 };
        }
        let win = held(0x5b) || held(0x5c);
        self.want.key(raw.vk, raw.scan, raw.flags, mods, win, own_window(), Instant::now())
    }
}
impl Drop for RawKey {
    fn drop(&mut self) {
        let mut owner = OWNER.lock().unwrap();
        if *owner == self.window as usize {
            *owner = 0;
            listen(null_mut(), 1);
        }
        unsafe { DestroyWindow(self.window) };
    }
}

struct Match {
    binding: Binding,
    scan: u16,
    /// This app's other shortcuts, which are not this one with a key more.
    others: Vec<Binding>,
    down: Option<Instant>,
}
impl Match {
    #[allow(clippy::too_many_arguments)]
    fn key(&mut self, vk: u16, scan: u16, flags: u16, mods: u32, win: bool, own: bool, now: Instant) -> bool {
        let b = self.binding;
        // With Shift or without Num Lock, a number pad key has another name but the same place.
        let pad = (0x60..=0x69).contains(&b.vk) && scan == self.scan && flags & 6 == 0;
        if u32::from(vk) != b.vk && !pad {
            return false;
        }
        if flags & 1 != 0 {
            self.down = None;
            return false;
        }
        // A held key repeats at least once a second. A longer gap means the release was missed.
        let repeat = self.down.is_some_and(|t| now.duration_since(t) < Duration::from_millis(1100));
        self.down = Some(now);
        let extra = mods & !b.modifiers;
        !repeat
            && !win
            && mods & b.modifiers == b.modifiers
            && extra & ALT == 0
            && (extra == 0 || !own) // Ctrl+S in this app is not S
            && !self.others.iter().any(|o| o.vk == b.vk && o.modifiers == mods)
    }
}
fn front() -> Option<u32> {
    let mut pid = 0;
    let h = unsafe { GetForegroundWindow() };
    (!h.is_null() && unsafe { GetWindowThreadProcessId(h, &mut pid) } != 0).then_some(pid)
}
fn own_window() -> bool {
    front() == Some(std::process::id())
}
/// Windows hides the keyboard from us while a program run as administrator is in front.
/// Its own shortcuts still work there.
pub(crate) fn front_is_out_of_reach() -> bool {
    fn admin(process: Handle) -> Option<bool> {
        let (mut token, mut on, mut got) = (null_mut(), 0u32, 0u32);
        // SAFETY: TOKEN_QUERY and TokenElevation, which is one u32.
        unsafe {
            if OpenProcessToken(process, 8, &mut token) == 0 {
                return None;
            }
            let ok = GetTokenInformation(token, 20, (&mut on as *mut u32).cast(), 4, &mut got) != 0;
            CloseHandle(token);
            ok.then_some(on != 0)
        }
    }
    let Some(pid) = front().filter(|p| *p != std::process::id()) else { return false };
    unsafe {
        if admin(GetCurrentProcess()) == Some(true) {
            return false;
        }
        let p = OpenProcess(0x1000, 0, pid); // may only ask what it is
        if p.is_null() {
            return true;
        }
        let out = admin(p) != Some(false);
        CloseHandle(p);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn watch(text: &str, scan: u16) -> Match {
        let others = vec![Binding::parse("Ctrl+Shift+F7").unwrap()];
        Match { binding: Binding::parse(text).unwrap(), scan, others, down: None }
    }
    #[test]
    fn a_press_counts_while_sprinting_or_crouching() {
        let t = Instant::now();
        for mods in [0, SHIFT, CTRL, CTRL | SHIFT] {
            assert!(watch("Minus", 12).key(0xbd, 12, 0, mods, false, false, t));
        }
        let no = |m, win, own| !watch("Minus", 12).key(0xbd, 12, 0, m, win, own, t);
        assert!(no(ALT, false, false) && no(0, true, false) && no(CTRL, false, true));
        assert!(!watch("Minus", 12).key(0x41, 30, 0, 0, false, false, t));
        // Modifiers that belong to the shortcut are needed; another shortcut is not this one.
        assert!(!watch("Ctrl+F7", 65).key(0x76, 65, 0, 0, false, false, t));
        assert!(watch("Ctrl+F7", 65).key(0x76, 65, 0, CTRL, false, false, t));
        assert!(!watch("Ctrl+F7", 65).key(0x76, 65, 0, CTRL | SHIFT, false, false, t));
        // Shift turns number pad 7 into Home in the same place; the real Home key is elsewhere.
        assert!(watch("Num7", 71).key(0x24, 71, 0, SHIFT, false, false, t));
        assert!(!watch("Num7", 71).key(0x24, 71, 2, 0, false, false, t));
    }
    #[test]
    fn holding_is_one_press_and_a_missed_release_does_not_block() {
        let (mut m, t) = (watch("Minus", 12), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        assert!(m.key(0xbd, 12, 0, 0, false, false, t));
        assert!(!m.key(0xbd, 12, 0, 0, false, false, at(500)));
        assert!(!m.key(0xbd, 12, 0, 0, false, false, at(530)));
        assert!(!m.key(0xbd, 12, 1, 0, false, false, at(560)));
        assert!(m.key(0xbd, 12, 0, 0, false, false, at(600)));
        assert!(m.key(0xbd, 12, 0, 0, false, false, at(5000)));
    }
}
