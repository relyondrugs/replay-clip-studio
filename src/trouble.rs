//! A short list of what went wrong, kept on this PC only. The person can read it and
//! put it in a report; nothing is sent from here.
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::OnceLock,
};

const LIMIT: u64 = 128 * 1024;
struct Log {
    path: PathBuf,
    who: &'static str,
    home: String,
}
static LOG: OnceLock<Log> = OnceLock::new();

/// Notes crashes of this copy from now on. `who` says which copy it is.
pub fn start(path: PathBuf, who: &'static str) {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    if LOG.set(Log { path, who, home }).is_err() {
        return;
    }
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let text = info.payload();
        let text = text
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| text.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line()));
        note(&format!("crash at {}: {text}", at.unwrap_or_default()));
        before(info);
    }));
    // SAFETY: the filter has the documented signature and lives as long as the program.
    unsafe { SetUnhandledExceptionFilter(Some(fault)) };
}
/// Adds one line. Never fails out loud: a full disk must not cause a second problem.
pub fn note(text: &str) {
    let Some(log) = LOG.get() else { return };
    // Two copies of the program share this file; each line is one write at its end.
    let old = log.path.with_extension("old.txt");
    if fs::metadata(&log.path).is_ok_and(|m| m.len() > LIMIT) {
        let _ = fs::rename(&log.path, old);
    }
    let text = without_home(&text.replace(['\r', '\n'], " "), &log.home);
    let line = format!("{} {} {}: {text}\r\n", now(), env!("CARGO_PKG_VERSION"), log.who);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log.path) {
        let _ = f.write_all(line.as_bytes());
    }
}
/// The newest lines, oldest first.
pub fn latest(count: usize) -> Vec<String> {
    let Some(log) = LOG.get() else { return vec![] };
    let mut all = fs::read(log.path.with_extension("old.txt")).unwrap_or_default();
    all.extend(fs::read(&log.path).unwrap_or_default());
    let all = String::from_utf8_lossy(&all);
    let lines: Vec<_> = all.lines().filter(|l| !l.is_empty()).collect();
    let from = lines.len().saturating_sub(count);
    lines[from..].iter().map(|l| l.to_string()).collect()
}
/// "Windows 10.0.26100", from the system itself.
pub fn windows() -> String {
    #[repr(C)]
    struct Version {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(v: *mut Version) -> i32;
    }
    let mut v = Version {
        size: size_of::<Version>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        pack: [0; 128],
    };
    // SAFETY: the structure is ours and says its own size.
    unsafe { RtlGetVersion(&mut v) };
    format!("Windows {}.{}.{}", v.major, v.minor, v.build)
}
/// The person's folder often holds their name, so it never gets into the list.
fn without_home(text: &str, home: &str) -> String {
    if home.is_empty() {
        return text.into();
    }
    // Windows ignores case in paths. Lowercasing ASCII only keeps every position.
    let low = text.to_ascii_lowercase();
    let mut out = String::new();
    let mut at = 0;
    let forms = [home.to_ascii_lowercase(), home.to_ascii_lowercase().replace('\\', "/"),
        home.to_ascii_lowercase().replace('\\', "\\\\")];
    while let Some((n, len)) = forms
        .iter()
        .filter_map(|h| low[at..].find(h.as_str()).map(|n| (n, h.len())))
        .min()
    {
        out.push_str(&text[at..at + n]);
        out.push_str("%USERPROFILE%");
        at += n + len;
    }
    out + &text[at..]
}
fn now() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(t: *mut [u16; 8]);
    }
    let mut t = [0; 8];
    // SAFETY: SYSTEMTIME is eight 16-bit numbers.
    unsafe { GetLocalTime(&mut t) };
    let [y, mo, _, d, h, mi, s, _] = t;
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

#[repr(C)]
struct Pointers {
    record: *const Record,
    context: *mut c_void,
}
#[repr(C)]
struct Record {
    code: u32,
    flags: u32,
    next: *const Record,
    address: *const c_void,
}
type Filter = unsafe extern "system" fn(*const Pointers) -> i32;
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetUnhandledExceptionFilter(f: Option<Filter>) -> *mut c_void;
    fn GetModuleHandleExW(flags: u32, at: *const c_void, module: *mut *mut c_void) -> i32;
    fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
}
/// Faults outside Rust, such as in a graphics driver. Windows then ends the program as
/// it would have anyway.
unsafe extern "system" fn fault(p: *const Pointers) -> i32 {
    // SAFETY: Windows passes a valid record, and the module calls only read.
    unsafe {
        if let Some(r) = p.as_ref().and_then(|p| p.record.as_ref()) {
            let mut module = std::ptr::null_mut();
            let mut name = [0u16; 512];
            // From an address, without keeping the module loaded.
            let found = GetModuleHandleExW(6, r.address, &mut module) != 0;
            let n = match found {
                true => GetModuleFileNameW(module, name.as_mut_ptr(), 512) as usize,
                false => 0,
            };
            let path = String::from_utf16_lossy(&name[..n.min(512)]);
            let file = path.rsplit('\\').next().unwrap_or_default();
            let offset = (r.address as usize).wrapping_sub(module as usize);
            note(&format!("crash {:#x} in {file}+{offset:#x}", r.code));
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_home_folder_is_never_written_down() {
        let h = r"C:\Users\Some One";
        assert_eq!(without_home(r"no c:\users\some one\Videos\a.mp4 x", h), r"no %USERPROFILE%\Videos\a.mp4 x");
        assert_eq!(without_home("é C:/Users/Some One/a", h), "é %USERPROFILE%/a");
        assert_eq!(without_home(r#""C:\\Users\\Some One\\a""#, h), r#""%USERPROFILE%\\a""#);
        assert_eq!(without_home("plain", h), "plain");
        assert_eq!(without_home("plain", ""), "plain");
    }
    #[test]
    fn lines_are_kept_in_order_and_the_file_stays_small() {
        let dir = std::env::temp_dir().join(format!("replay-trouble-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("problems.txt");
        start(path.clone(), "test");
        for i in 0..4000 {
            note(&format!("line {i}\nsame line, with enough words to fill the file up quickly"));
        }
        let got = latest(3);
        assert_eq!(got.len(), 3);
        assert!(got[2].contains("line 3999 same line") && got[0].contains("line 3997"));
        assert!(fs::metadata(&path).unwrap().len() <= LIMIT + 200);
        assert!(windows().starts_with("Windows 10.0."));
        fs::remove_dir_all(dir).unwrap();
    }
}
