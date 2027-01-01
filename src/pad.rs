//! Looks at game controllers, for saving a clip with a button combination. Xbox style
//! controllers through Windows' own library, PlayStation ones from their plain reports.
//! It only looks: every press still reaches the game, and nothing is kept or sent.
use std::{
    ffi::c_void,
    io,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub const UP: u32 = 0x1;
pub const DOWN: u32 = 0x2;
pub const LEFT: u32 = 0x4;
pub const RIGHT: u32 = 0x8;
pub const MENU: u32 = 0x10;
pub const VIEW: u32 = 0x20;
pub const L3: u32 = 0x40;
pub const R3: u32 = 0x80;
pub const LB: u32 = 0x100;
pub const RB: u32 = 0x200;
pub const HOME: u32 = 0x400;
pub const A: u32 = 0x1000;
pub const B: u32 = 0x2000;
pub const X: u32 = 0x4000;
pub const Y: u32 = 0x8000;

/// Saved name and what people see: Xbox first, PlayStation in brackets.
pub const COMBOS: [(&str, &str); 4] = [
    ("sticks", "Press both sticks"),
    ("view_rb", "View + RB (Create + R1)"),
    ("view_down", "View + down (Create + down)"),
    ("view_hold", "Hold View (Create) for a second"),
];
const LOOK: Duration = Duration::from_millis(30);
const SCAN: Duration = Duration::from_secs(5);
const HOLD: Duration = Duration::from_secs(1);

/// What one controller is doing. Sticks are up and right positive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pad {
    pub sony: bool,
    pub buttons: u32,
    pub triggers: [u8; 2],
    pub sticks: [i16; 4],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Model {
    DualShock,
    DualSense,
}
fn model(vendor: u32, product: u32) -> Option<Model> {
    match (vendor, product) {
        (0x054c, 0x05c4 | 0x09cc | 0x0ba0) => Some(Model::DualShock),
        (0x054c, 0x0ce6 | 0x0df2) => Some(Model::DualSense),
        _ => None,
    }
}
/// `wired` tells the full report from the short one a wireless DualSense starts with.
fn sony(model: Model, wired: bool, r: &[u8]) -> Option<Pad> {
    let full = model == Model::DualSense && (wired || r.first() == Some(&0x31));
    let at = match (model, r.first()?) {
        (Model::DualShock, 0x11) => 2,
        (Model::DualSense, 0x31) => 1,
        (_, 0x01) => 0,
        _ => return None,
    };
    let b = r.get(at + 1..at + if full { 11 } else { 10 })?;
    let (keys, triggers) = if full { (&b[7..], [b[4], b[5]]) } else { (&b[4..], [b[7], b[8]]) };
    let mut buttons = match keys[0] & 15 {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    };
    for (byte, bit, to) in [
        (0, 0x10, X),
        (0, 0x20, A),
        (0, 0x40, B),
        (0, 0x80, Y),
        (1, 0x01, LB),
        (1, 0x02, RB),
        (1, 0x10, VIEW),
        (1, 0x20, MENU),
        (1, 0x40, L3),
        (1, 0x80, R3),
        (2, 0x01, HOME),
    ] {
        if keys[byte] & bit != 0 {
            buttons |= to;
        }
    }
    let side = |v: u8| (i32::from(v) * 257 - 32768) as i16;
    let up = |v: u8| (32767 - i32::from(v) * 257) as i16;
    Some(Pad { sony: true, buttons, triggers, sticks: [side(b[0]), up(b[1]), side(b[2]), up(b[3])] })
}

/// Notices a combination once, until it is let go again.
#[derive(Default)]
struct Watch {
    since: Option<Instant>,
    done: bool,
}
impl Watch {
    fn hit(&mut self, combo: &str, buttons: u32, now: Instant) -> bool {
        let (want, hold) = match combo {
            "sticks" => (L3 | R3, Duration::ZERO),
            "view_rb" => (VIEW | RB, Duration::ZERO),
            "view_down" => (VIEW | DOWN, Duration::ZERO),
            "view_hold" => (VIEW, HOLD),
            _ => return false,
        };
        // Holding a single button must not fire while it is part of something else.
        let held = buttons & want == want && (hold.is_zero() || buttons == want);
        if !held {
            *self = Self::default();
            return false;
        }
        let since = *self.since.get_or_insert(now);
        !self.done && now.duration_since(since) >= hold && !std::mem::replace(&mut self.done, true)
    }
}

type Handle = *mut c_void;
const NO_FILE: Handle = -1isize as Handle;
#[repr(C)]
#[derive(Default)]
struct XState {
    packet: u32,
    buttons: u16,
    triggers: [u8; 2],
    sticks: [i16; 4],
}
#[repr(C)]
struct Listed {
    device: Handle,
    kind: u32,
}
#[repr(C)]
#[derive(Default)]
struct About {
    size: u32,
    kind: u32,
    vendor: u32,
    product: u32,
    version: u32,
    page: u16,
    usage: u16,
    rest: [u32; 2],
}
#[repr(C)]
struct Overlapped {
    internal: [usize; 2],
    offset: u64,
    event: Handle,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn GetRawInputDeviceList(list: *mut Listed, n: *mut u32, size: u32) -> u32;
    fn GetRawInputDeviceInfoW(d: Handle, what: u32, out: *mut c_void, n: *mut u32) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: Handle, flags: u32) -> Handle;
    fn GetProcAddress(lib: Handle, name: *const u8) -> *const c_void;
    fn CreateFileW(name: *const u16, access: u32, share: u32, sec: Handle, how: u32, flags: u32, t: Handle) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn CreateEventW(sec: Handle, manual: i32, on: i32, name: *const u16) -> Handle;
    fn ReadFile(h: Handle, to: *mut c_void, n: u32, got: *mut u32, o: *mut Overlapped) -> i32;
    fn GetOverlappedResult(h: Handle, o: *mut Overlapped, got: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(h: Handle, o: *mut Overlapped) -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn GetLastError() -> u32;
}
#[link(name = "hid")]
unsafe extern "system" {
    fn HidD_SetNumInputBuffers(h: Handle, n: u32) -> u8;
    fn HidD_GetPreparsedData(h: Handle, to: *mut Handle) -> u8;
    fn HidD_FreePreparsedData(d: Handle) -> u8;
    fn HidP_GetCaps(d: Handle, caps: *mut u16) -> i32;
}
type GetState = unsafe extern "system" fn(u32, *mut XState) -> u32;

/// A PlayStation controller. Opened to read only and shared with everything else.
struct Sony {
    name: Vec<u16>,
    file: Handle,
    event: Handle,
    model: Model,
    size: usize,
    last: Pad,
}
impl Sony {
    fn open(name: Vec<u16>, model: Model) -> Option<Self> {
        // SAFETY: the name ends with a zero; every handle is closed in `drop` or here.
        unsafe {
            let file = CreateFileW(name.as_ptr(), 0x8000_0000, 3, null_mut(), 3, 0x4000_0000, null_mut());
            if file == NO_FILE {
                return None;
            }
            let (mut data, mut caps) = (null_mut(), [0u16; 32]);
            if HidD_GetPreparsedData(file, &mut data) != 0 {
                HidP_GetCaps(data, caps.as_mut_ptr());
                HidD_FreePreparsedData(data);
            }
            HidD_SetNumInputBuffers(file, 2); // only what is newest
            let event = CreateEventW(null_mut(), 1, 0, null_mut());
            let me = Self { name, file, event, model, size: caps[2] as usize, last: Pad { sony: true, ..Default::default() } };
            (!me.event.is_null() && (10..=1024).contains(&me.size)).then_some(me)
        }
    }
    /// False once it was unplugged.
    fn read(&mut self) -> bool {
        let mut buf = [0u8; 1024];
        let mut o = Overlapped { internal: [0; 2], offset: 0, event: self.event };
        let mut got = 0;
        // SAFETY: the buffer and `o` outlive the read, which is finished or cancelled here.
        let ok = unsafe {
            if ReadFile(self.file, buf.as_mut_ptr().cast(), self.size as u32, null_mut(), &mut o) == 0 {
                if GetLastError() != 997 {
                    return false;
                }
                if WaitForSingleObject(self.event, 20) != 0 {
                    CancelIoEx(self.file, &mut o);
                    GetOverlappedResult(self.file, &mut o, &mut got, 1);
                    return true; // asleep, not gone
                }
            }
            GetOverlappedResult(self.file, &mut o, &mut got, 1) != 0
        };
        if ok && let Some(p) = sony(self.model, self.size == 64, &buf[..got as usize]) {
            self.last = p;
        }
        ok
    }
}
impl Drop for Sony {
    fn drop(&mut self) {
        // SAFETY: both belong to this value only.
        unsafe {
            CloseHandle(self.file);
            if !self.event.is_null() {
                CloseHandle(self.event);
            }
        }
    }
}

/// Every connected controller, looked at from one thread.
pub struct Pads {
    get: Option<GetState>,
    there: [bool; 4],
    sony: Vec<Sony>,
    scanned: Option<Instant>,
}
impl Default for Pads {
    fn default() -> Self {
        let name: Vec<u16> = "xinput1_4.dll\0".encode_utf16().collect();
        // SAFETY: from the system folder only; the function has this signature.
        let get = unsafe {
            let lib = LoadLibraryExW(name.as_ptr(), null_mut(), 0x800);
            let f = if lib.is_null() { std::ptr::null() } else { GetProcAddress(lib, c"XInputGetState".as_ptr().cast()) };
            (!f.is_null()).then(|| std::mem::transmute::<*const c_void, GetState>(f))
        };
        Self { get, there: [false; 4], sony: vec![], scanned: None }
    }
}
impl Pads {
    /// What every controller does now. Looking for new ones costs more, so that is rare.
    pub fn look(&mut self) -> Vec<Pad> {
        let scan = self.scanned.is_none_or(|t| t.elapsed() > SCAN);
        if scan {
            self.scanned = Some(Instant::now());
            self.find_sony();
        }
        let mut all = vec![];
        for i in 0..4 {
            if !self.there[i] && !scan {
                continue;
            }
            let mut s = XState::default();
            // SAFETY: a valid slot number and a real structure.
            self.there[i] = self.get.is_some_and(|f| unsafe { f(i as u32, &mut s) } == 0);
            if self.there[i] {
                all.push(Pad { sony: false, buttons: s.buttons.into(), triggers: s.triggers, sticks: s.sticks });
            }
        }
        self.sony.retain_mut(Sony::read);
        all.extend(self.sony.iter().map(|s| s.last));
        all
    }
    fn find_sony(&mut self) {
        let size = size_of::<Listed>() as u32;
        let mut n = 0;
        // SAFETY: Windows first says how many there are, then fills at most that many.
        let list = unsafe {
            GetRawInputDeviceList(null_mut(), &mut n, size);
            let mut list: Vec<Listed> = Vec::with_capacity(n as usize);
            let got = GetRawInputDeviceList(list.as_mut_ptr(), &mut n, size);
            if got == u32::MAX {
                return;
            }
            list.set_len((got as usize).min(list.capacity()));
            list
        };
        for d in list.iter().filter(|d| d.kind == 2) {
            let mut a = About { size: size_of::<About>() as u32, ..Default::default() };
            let mut len = a.size;
            let mut name = [0u16; 400];
            let mut chars = 399;
            // SAFETY: both buffers are as large as their length says.
            let got = unsafe { GetRawInputDeviceInfoW(d.device, 0x2000_000b, (&raw mut a).cast(), &mut len) };
            let Some(model) = model(a.vendor, a.product).filter(|_| got != u32::MAX && a.page == 1 && matches!(a.usage, 4 | 5)) else {
                continue;
            };
            let got = unsafe { GetRawInputDeviceInfoW(d.device, 0x2000_0007, name.as_mut_ptr().cast(), &mut chars) };
            if got == u32::MAX || got == 0 {
                continue;
            }
            let end = name.iter().position(|c| *c == 0).unwrap_or(399) + 1;
            let name = name[..end].to_vec();
            if !self.sony.iter().any(|s| s.name == name) && self.sony.len() < 4 {
                self.sony.extend(Sony::open(name, model));
            }
        }
    }
}

/// Calls back once each time the combination is pressed, until dropped.
pub struct PadKey {
    combo: String,
    run: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl PadKey {
    pub fn start(combo: &str, pressed: impl Fn() + Send + 'static) -> io::Result<Self> {
        let run = Arc::new(AtomicBool::new(true));
        let (on, c) = (run.clone(), combo.to_owned());
        let worker = thread::Builder::new().name("controller".into()).stack_size(128 << 10).spawn(move || {
            let mut pads = Pads::default();
            let mut watch: [Watch; 8] = Default::default();
            while on.load(Ordering::Acquire) {
                let list = pads.look();
                let now = Instant::now();
                // One press seen through two drivers is still one press.
                let mut hit = false;
                for (w, p) in watch.iter_mut().zip(&list) {
                    hit |= w.hit(&c, p.buttons, now);
                }
                if hit {
                    pressed();
                }
                thread::sleep(if list.is_empty() { Duration::from_millis(250) } else { LOOK });
            }
        })?;
        Ok(Self { combo: combo.into(), run, worker: Some(worker) })
    }
    pub fn combo(&self) -> &str {
        &self.combo
    }
}
impl Drop for PadKey {
    fn drop(&mut self) {
        self.run.store(false, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playstation_reports_read_the_same_on_cable_and_wireless() {
        let want = VIEW | RB | A | LEFT;
        // DualSense on a cable: sticks, triggers, counter, then the buttons.
        let mut usb = vec![0u8; 64];
        usb[..11].copy_from_slice(&[1, 255, 0, 128, 128, 7, 9, 0, 0x26, 0x12, 0]);
        let p = sony(Model::DualSense, true, &usb).unwrap();
        assert_eq!((p.buttons, p.triggers), (want, [7, 9]));
        assert_eq!((p.sticks[0], p.sticks[1]), (32767, 32767));
        assert!(p.sticks[2].abs() < 300 && p.sticks[3].abs() < 300);
        let mut air = vec![0x31, 0x10];
        air.extend(&usb[1..]);
        assert_eq!(sony(Model::DualSense, false, &air), Some(p));
        // The short report has the buttons earlier.
        let short = [1, 255, 0, 128, 128, 0x26, 0x12, 0, 7, 9];
        assert_eq!(sony(Model::DualSense, false, &short), Some(p));
        assert_eq!(sony(Model::DualShock, true, &short), Some(p));
        let mut ds4 = vec![0x11, 0xc0, 0];
        ds4.extend(&short[1..]);
        assert_eq!(sony(Model::DualShock, false, &ds4), Some(p));
        assert_eq!(sony(Model::DualShock, false, &ds4[..6]), None);
        assert_eq!(sony(Model::DualSense, true, &[9; 64]), None);
        let rest = [1, 128, 128, 128, 128, 8, 0, 0, 0, 0];
        assert_eq!(sony(Model::DualShock, true, &rest).unwrap().buttons, 0);
    }
    #[test]
    fn a_combination_counts_once_until_it_is_let_go() {
        let t = Instant::now();
        let mut w = Watch::default();
        assert!(!w.hit("sticks", L3, t));
        assert!(w.hit("sticks", L3 | R3 | A, t));
        assert!(!w.hit("sticks", L3 | R3, t));
        assert!(!w.hit("sticks", R3, t));
        assert!(w.hit("sticks", L3 | R3, t));
        let mut w = Watch::default();
        assert!(!w.hit("view_hold", VIEW, t));
        assert!(!w.hit("view_hold", VIEW | RB, t + HOLD)); // started over
        assert!(!w.hit("view_hold", VIEW, t + HOLD));
        assert!(w.hit("view_hold", VIEW, t + HOLD * 2));
        for (c, _) in COMBOS {
            let any = [L3 | R3, VIEW | RB, VIEW | DOWN].iter().any(|b| Watch::default().hit(c, *b, t));
            assert!(any || c == "view_hold", "{c}");
        }
    }
    #[test]
    fn looking_without_a_controller_is_harmless() {
        let mut p = Pads::default();
        for _ in 0..3 {
            p.look();
        }
        drop(PadKey::start("sticks", || ()).unwrap());
    }
}
