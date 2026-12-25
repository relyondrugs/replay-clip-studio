//! Windows hotkey validation and registration; call on the window's message-pump thread.
use std::{ffi::c_void, io, marker::PhantomData, rc::Rc};
pub const WM_HOTKEY: u32 = 0x0312;
pub const ALT: u32 = 1;
pub const CTRL: u32 = 2;
pub const SHIFT: u32 = 4;
const NO_REPEAT: u32 = 0x4000;
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterHotKey(hwnd: *mut c_void, id: i32, mods: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> i32;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub modifiers: u32,
    pub vk: u32,
}
/// Names used in saved shortcuts; the first name for a key is the one shown.
const NAMED: &[(&str, u32)] = &[
    ("Space", 0x20), ("Tab", 9), ("Enter", 13), ("Backspace", 8), ("Delete", 0x2e),
    ("Insert", 0x2d), ("Home", 0x24), ("End", 0x23), ("PageUp", 0x21), ("PageDown", 0x22),
    ("Left", 0x25), ("Up", 0x26), ("Right", 0x27), ("Down", 0x28),
    ("Minus", 0xbd), ("Equals", 0xbb), ("OpenBracket", 0xdb), ("CloseBracket", 0xdd),
    ("Semicolon", 0xba), ("Quote", 0xde), ("Comma", 0xbc), ("Period", 0xbe),
    ("Slash", 0xbf), ("Backslash", 0xdc), ("Backtick", 0xc0),
    ("Multiply", 0x6a), ("Add", 0x6b), ("Subtract", 0x6d), ("Decimal", 0x6e), ("Divide", 0x6f),
    ("ArrowLeft", 0x25), ("ArrowUp", 0x26), ("ArrowRight", 0x27), ("ArrowDown", 0x28),
    ("Plus", 0xbb),
];
impl Binding {
    /// Parses text such as `Ctrl+Shift+F9`, `Num0` or a plain key such as `K`.
    pub fn parse(text: &str) -> io::Result<Self> {
        let bad = || io::Error::new(io::ErrorKind::InvalidInput, "Unsupported shortcut");
        let (mut modifiers, mut vk) = (0, None);
        for part in text.split('+') {
            let t = part.trim();
            let m = match t.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => CTRL,
                "alt" => ALT,
                "shift" => SHIFT,
                _ => 0,
            };
            if m != 0 {
                if modifiers & m != 0 || vk.is_some() {
                    return Err(bad());
                }
                modifiers |= m;
                continue;
            }
            if vk.is_some() {
                return Err(bad());
            }
            let upper = t.to_ascii_uppercase();
            let digit = |s: &str| match s.as_bytes() {
                [d @ b'0'..=b'9'] => Some(u32::from(*d - b'0')),
                _ => None,
            };
            vk = Some(match upper.as_bytes() {
                [c] if c.is_ascii_alphanumeric() => u32::from(*c),
                _ => {
                    if let Some(d) = upper.strip_prefix("NUM").and_then(digit) {
                        // egui reports the main row digits as Num0-Num9 too.
                        0x60 + d
                    } else if let Some(n) = upper
                        .strip_prefix('F')
                        .and_then(|n| n.parse::<u32>().ok())
                        .filter(|n| (1..=24).contains(n))
                    {
                        0x70 + n - 1
                    } else {
                        NAMED
                            .iter()
                            .find(|(n, _)| n.eq_ignore_ascii_case(t))
                            .ok_or_else(bad)?
                            .1
                    }
                }
            });
        }
        let b = Self {
            modifiers,
            vk: vk.ok_or_else(bad)?,
        };
        b.validate()?;
        Ok(b)
    }
    pub fn text(self) -> String {
        let mut out = String::new();
        for (m, name) in [(CTRL, "Ctrl+"), (ALT, "Alt+"), (SHIFT, "Shift+")] {
            if self.modifiers & m != 0 {
                out.push_str(name);
            }
        }
        match self.vk {
            v @ (0x30..=0x39 | 0x41..=0x5a) => out.push(v as u8 as char),
            v @ 0x60..=0x69 => out.push_str(&format!("Num{}", v - 0x60)),
            v @ 0x70..=0x87 => out.push_str(&format!("F{}", v - 0x70 + 1)),
            v => out.push_str(NAMED.iter().find(|(_, k)| *k == v).map_or("?", |(n, _)| n)),
        }
        out
    }
    /// A plain key is watched without taking it away from the program in front,
    /// so it still types and still works in games.
    pub fn passthrough(self) -> bool {
        self.modifiers == 0 && !(0x70..=0x87).contains(&self.vk)
    }
    pub fn validate(self) -> io::Result<()> {
        let known = matches!(self.vk, 0x30..=0x39 | 0x41..=0x5a | 0x60..=0x69 | 0x70..=0x87)
            || NAMED.iter().any(|(_, k)| *k == self.vk);
        // Windows reserves F12 for debuggers.
        if self.modifiers & !(ALT | CTRL | SHIFT) != 0 || !known || self.vk == 0x7b {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "That key cannot be used as a shortcut. F12 is reserved by Windows",
            ));
        }
        Ok(())
    }
}
pub struct Hotkey {
    hwnd: *mut c_void,
    id: i32,
    binding: Binding,
    _owner: PhantomData<Rc<()>>,
}
impl Hotkey {
    /// # Safety
    /// The caller owns this window on the current thread (or passes null for its thread queue).
    /// The window must outlive the guard. The ID must be unique on this window/thread.
    pub unsafe fn register(hwnd: *mut c_void, id: i32, binding: Binding) -> io::Result<Self> {
        binding.validate()?;
        if unsafe { RegisterHotKey(hwnd, id, binding.modifiers | NO_REPEAT, binding.vk) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            hwnd,
            id,
            binding,
            _owner: PhantomData,
        })
    }
    pub fn matches(&self, msg: u32, wparam: usize, lparam: isize) -> bool {
        let p = lparam as u32;
        msg == WM_HOTKEY
            && wparam == self.id as usize
            && p & 0x000f == self.binding.modifiers
            && p >> 16 == self.binding.vk
    }
}
impl Drop for Hotkey {
    fn drop(&mut self) {
        let _ = unsafe { UnregisterHotKey(self.hwnd, self.id) };
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_keys_pass_through_and_reserved_combos_are_blocked() {
        assert!(Binding::parse("A").unwrap().passthrough());
        assert!(!Binding::parse("F9").unwrap().passthrough());
        assert!(!Binding::parse("Ctrl+A").unwrap().passthrough());
        for t in ["Ctrl+Shift+F9", "K", "Num7", "7", "Alt+Left", "Ctrl+Backtick"] {
            assert_eq!(Binding::parse(t).unwrap().text(), t);
        }
        for t in ["", "Ctrl", "Ctrl+Ctrl+A", "A+B", "F12", "F25", "Num10", "Escape"] {
            assert!(Binding::parse(t).is_err(), "{t}");
        }
        assert!(
            Binding {
                modifiers: CTRL,
                vk: 0x7b
            }
            .validate()
            .is_err()
        );
        assert!(
            Binding {
                modifiers: 8,
                vk: 0x70
            }
            .validate()
            .is_err()
        );
        assert!(
            Binding {
                modifiers: 0,
                vk: 0x78
            }
            .validate()
            .is_ok()
        );
        assert!(
            Binding {
                modifiers: CTRL | SHIFT,
                vk: 0x78
            }
            .validate()
            .is_ok()
        );
    }
}
