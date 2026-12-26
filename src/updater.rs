//! Keeps the one-file app up to date. A small signed text on the downloads page says
//! which version is newest. The new program is fetched quietly, checked, and put in
//! place of this one only at a start or while the app sits idle in the tray.
//!
//! Folder: `latest` (signed text) and `ready.exe` once an update waits, `failed` with a
//! version that did not start, `started` written by a new version that did.
use std::{
    ffi::{OsString, c_void},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

const PAGE: &str =
    "https://raw.githubusercontent.com/relyondrugs/replay-clip-studio/downloads/latest.txt";
/// The other half stays with the maintainer; packaging/publish.py uses it.
const KEY: &str = include_str!("../packaging/update-key.pub");
const HEAD: &str = "Replay Clip Studio update 1";
const MOST: u64 = 400_000_000;
const HIDDEN: u32 = 0x0800_0000;
const AFTER: &str = "REPLAY_STUDIO_AFTER";
const UPDATED: &str = "REPLAY_STUDIO_UPDATED";

/// Test builds may pretend to be another version and use another page and key.
fn setting(name: &str, normal: &str) -> String {
    #[cfg(feature = "update-test")]
    if let Ok(v) = std::env::var(name) {
        return v;
    }
    let _ = name;
    normal.trim().into()
}
pub fn version() -> String {
    setting("REPLAY_TEST_VERSION", env!("CARGO_PKG_VERSION"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Quiet,
    Checking,
    Newest,
    Failed(String),
}
static STATE: Mutex<State> = Mutex::new(State::Quiet);
static HOME: OnceLock<PathBuf> = OnceLock::new();
/// Nothing is downloaded while this is set, so a game keeps its connection.
pub static BUSY: AtomicBool = AtomicBool::new(false);

pub fn state() -> State {
    STATE.lock().unwrap().clone()
}
fn home() -> io::Result<&'static Path> {
    HOME.get().map(PathBuf::as_path).ok_or_else(|| io::Error::other("updates are off"))
}
/// Only the packaged app has a folder, and only that one updates itself.
pub fn enabled() -> bool {
    HOME.get().is_some()
}
pub fn set_home(dir: PathBuf) {
    let _ = HOME.set(dir);
}

// ------------------------------------------------------------- the signed text
#[derive(Clone, Debug, PartialEq, Eq)]
struct Latest {
    version: String,
    size: u64,
    sha256: String,
    url: String,
}
fn numbers(v: &str) -> Option<[u32; 3]> {
    let mut n = v.split('.').map(|p| p.parse().ok());
    let out = [n.next()??, n.next()??, n.next()??];
    n.next().is_none().then_some(out)
}
fn newer(a: &str, b: &str) -> bool {
    matches!((numbers(a), numbers(b)), (Some(a), Some(b)) if a > b)
}
fn hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.is_ascii() || s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}
/// First line: the signature. Everything after it is what was signed.
fn read_latest(file: &[u8], key: &str) -> io::Result<Latest> {
    let bad = |why: &str| io::Error::other(format!("the update information {why}"));
    let cut = file.iter().position(|b| *b == b'\n').ok_or_else(|| bad("is incomplete"))?;
    let (sign, body) = (&file[..cut], &file[cut + 1..]);
    let sign = std::str::from_utf8(sign).ok().and_then(hex).ok_or_else(|| bad("is damaged"))?;
    let key = hex(key).ok_or_else(|| bad("has no key"))?;
    if !signed(&key, body, &sign) {
        return Err(bad("is not signed by Replay Clip Studio"));
    }
    let body = std::str::from_utf8(body).map_err(|_| bad("is damaged"))?;
    let mut lines = body.lines();
    if lines.next() != Some(HEAD) {
        return Err(bad("is of an unknown kind"));
    }
    let find = |name: &str| {
        body.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
            .map(str::to_owned)
            .ok_or_else(|| bad("is incomplete"))
    };
    let out = Latest {
        version: find("version")?,
        size: find("size")?.parse().map_err(|_| bad("is damaged"))?,
        sha256: find("sha256")?.to_ascii_lowercase(),
        url: find("url")?,
    };
    let good = numbers(&out.version).is_some()
        && (1..=MOST).contains(&out.size)
        && out.sha256.len() == 64
        && (out.url.starts_with("https://") || cfg!(any(test, feature = "update-test")));
    if good { Ok(out) } else { Err(bad("is damaged")) }
}

// -------------------------------------------------------------------- checking
/// Checks a minute after the start and every four hours. `wanted` reads the setting.
pub fn watch(wanted: impl Fn() -> bool + Send + 'static) {
    if !enabled() {
        return;
    }
    let _ = std::thread::Builder::new().name("studio-updates".into()).spawn(move || {
        let first = setting("REPLAY_TEST_WAIT", "60").parse().unwrap_or(60);
        std::thread::sleep(Duration::from_secs(first));
        loop {
            let wait = if BUSY.load(Relaxed) {
                300 // look again after the game
            } else {
                if wanted() && let Err(e) = check() {
                    crate::trouble::note(&format!("Update check: {e}"));
                }
                4 * 3600
            };
            std::thread::sleep(Duration::from_secs(wait));
        }
    });
}
/// Checks now, in the background.
pub fn check_now(done: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        if let Err(e) = check() {
            crate::trouble::note(&format!("Update check: {e}"));
        }
        done();
    });
}
fn check() -> io::Result<()> {
    {
        let mut s = STATE.lock().unwrap();
        if *s == State::Checking {
            return Ok(());
        }
        *s = State::Checking;
    }
    let r = fetch();
    *STATE.lock().unwrap() = match &r {
        Ok(()) => State::Newest,
        Err(e) => State::Failed(e.to_string()),
    };
    r
}
/// One copy of the app at a time may touch the folder.
fn lock(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(dir.join("lock"))
        .map_err(|_| io::Error::other("another check is running"))
}
fn fetch() -> io::Result<()> {
    let dir = home()?;
    let _lock = lock(dir)?;
    let part = dir.join("latest.part");
    download(&setting("REPLAY_TEST_PAGE", PAGE), &part, 10_000, 30)?;
    let text = fs::read(&part)?;
    let new = read_latest(&text, &setting("REPLAY_TEST_KEY", KEY))?;
    let failed = fs::read_to_string(dir.join("failed")).unwrap_or_default();
    if !newer(&new.version, &version()) || failed.trim() == new.version {
        let _ = fs::remove_file(part);
        return Ok(());
    }
    let (exe, latest) = (dir.join("ready.exe"), dir.join("latest"));
    if waiting(dir).is_some_and(|w| w == new) {
        return Ok(());
    }
    // An older update that never got its turn.
    let _ = fs::remove_file(&latest);
    let fresh = dir.join("ready.part");
    download(&new.url, &fresh, new.size, 1800)?;
    if let Err(e) = check_file(&fresh, &new) {
        let _ = fs::remove_file(&fresh);
        return Err(e);
    }
    settle(|| fs::rename(&fresh, &exe))?;
    settle(|| fs::rename(&part, &latest)) // last, so a half update never counts
}
/// Windows' own curl: nothing to carry along and no memory kept in this process.
fn download(url: &str, to: &Path, most: u64, seconds: u32) -> io::Result<()> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let curl = Path::new(&root).join("System32").join("curl.exe");
    let kinds = if cfg!(feature = "update-test") { "=http,https" } else { "=https" };
    let run = |lenient: bool| {
        let mut c = Command::new(&curl);
        c.args(["-q", "-fsSL", "--proto", kinds, "--proto-redir", kinds]);
        if lenient {
            // Some networks block the certificate lists. The signature is what counts.
            c.arg("--ssl-revoke-best-effort");
        }
        c.args(["--connect-timeout", "20", "--retry", "2", "--limit-rate", "6M"]);
        c.args(["--max-time", &seconds.to_string(), "--max-filesize", &most.to_string()]);
        c.arg("-o").arg(to).arg(url);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        c.creation_flags(HIDDEN | 0x4000); // no console, below normal priority
        c.output()
    };
    let _ = fs::remove_file(to);
    let mut out = run(true)?;
    if out.status.code() == Some(2) {
        out = run(false)?; // an older curl does not know that option
    }
    if out.status.success() {
        return Ok(());
    }
    let _ = fs::remove_file(to);
    Err(io::Error::other(match out.status.code() {
        Some(5..=7 | 28 | 35 | 52 | 56) => "no connection to the download page".into(),
        Some(22) => "the download page has no update information".into(),
        _ => String::from_utf8_lossy(&out.stderr).trim().replace("curl: ", ""),
    }))
}
/// A virus scanner can hold a new file for a moment.
fn settle(f: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let mut last = Ok(());
    for _ in 0..40 {
        last = f();
        if last.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    last
}
fn check_file(path: &Path, l: &Latest) -> io::Result<()> {
    let f = File::open(path)?;
    if f.metadata()?.len() != l.size || hash(f)?.as_slice() != hex(&l.sha256).unwrap_or_default() {
        return Err(io::Error::other("the downloaded update is damaged"));
    }
    Ok(())
}

// ------------------------------------------------------------------ installing
fn waiting(dir: &Path) -> Option<Latest> {
    let text = fs::read(dir.join("latest")).ok()?;
    let l = read_latest(&text, &setting("REPLAY_TEST_KEY", KEY)).ok()?;
    let size = fs::metadata(dir.join("ready.exe")).ok()?.len();
    let failed = fs::read_to_string(dir.join("failed")).unwrap_or_default();
    (size == l.size && newer(&l.version, &version()) && failed.trim() != l.version).then_some(l)
}
/// The version that waits to be installed.
pub fn ready() -> Option<String> {
    waiting(HOME.get()?).map(|l| l.version)
}
fn beside(exe: &Path, what: &str) -> PathBuf {
    exe.with_extension(format!("{what}.exe"))
}
/// Removes what an earlier update left behind.
pub fn tidy() {
    let (Some(dir), Ok(exe)) = (HOME.get(), std::env::current_exe()) else { return };
    let dir = dir.clone();
    std::thread::spawn(move || {
        // The old copy waits for this one to start, then ends.
        for _ in 0..30 {
            let left = [beside(&exe, "old"), beside(&exe, "new")];
            if left.iter().filter(|p| p.exists() && fs::remove_file(p).is_err()).count() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Ok(_lock) = lock(&dir)
            && dir.join("latest").exists()
            && waiting(&dir).is_none()
        {
            let _ = fs::remove_file(dir.join("latest"));
            let _ = fs::remove_file(dir.join("ready.exe"));
        }
    });
}
/// Called first thing: waits until the copy that started this one has ended.
/// True when this is the first start of a new version.
pub fn arrive() -> bool {
    let pid = std::env::var(AFTER).ok().and_then(|v| v.parse().ok());
    let updated = std::env::var_os(UPDATED).is_some();
    // SAFETY: at the start of the program, before any other thread.
    unsafe {
        std::env::remove_var(AFTER);
        std::env::remove_var(UPDATED);
    }
    if let Some(pid) = pid {
        // SAFETY: a handle to one process, only waited for and closed.
        unsafe {
            let h = OpenProcess(0x0010_0000, 0, pid);
            if !h.is_null() {
                WaitForSingleObject(h, 20_000);
                CloseHandle(h);
            }
        }
    }
    updated
}
/// The new version is up: the old copy that waits for this may go.
pub fn arrived() {
    if let Some(dir) = HOME.get() {
        let _ = fs::write(dir.join("started"), version());
    }
}
/// Starts this program again once it has ended, which then installs the update.
pub fn relaunch(tray: bool) -> io::Result<()> {
    let mut c = Command::new(std::env::current_exe()?);
    if tray {
        c.arg("--tray");
    }
    c.env(AFTER, std::process::id().to_string()).spawn().map(|_| ())
}
/// Installs a waiting update and starts it. True means this copy is done.
/// `release` gives up the claim to be the only running copy.
pub fn install(release: impl FnOnce()) -> bool {
    let Some(dir) = HOME.get() else { return false };
    let Some(new) = waiting(dir) else { return false };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let r = std::env::current_exe().and_then(|exe| {
        let _lock = lock(dir)?;
        put_in_place(dir, &exe, &new)?;
        Ok(exe)
    });
    let exe = match r {
        Ok(exe) => exe,
        Err(e) => {
            crate::trouble::note(&format!("Update {} not installed: {e}", new.version));
            return false;
        }
    };
    release();
    if starts(dir, &exe, &args, &new.version, Duration::from_secs(90)) {
        return true;
    }
    // Back to the version that worked, and never again to this one.
    crate::trouble::note(&format!("Update {} did not start; went back", new.version));
    let _ = fs::write(dir.join("failed"), &new.version);
    let _ = fs::remove_file(dir.join("latest"));
    let back = settle(|| fs::rename(&exe, beside(&exe, "new")))
        .and_then(|()| settle(|| fs::rename(beside(&exe, "old"), &exe)));
    if let Err(e) = back {
        crate::trouble::note(&format!("The earlier version could not be put back: {e}"));
    }
    let _ = Command::new(&exe).args(args).env(AFTER, std::process::id().to_string()).spawn();
    true
}
/// A running program can be renamed but not overwritten.
fn put_in_place(dir: &Path, exe: &Path, new: &Latest) -> io::Result<()> {
    let (old, fresh) = (beside(exe, "old"), beside(exe, "new"));
    let _ = fs::remove_file(&old);
    fs::copy(dir.join("ready.exe"), &fresh)?;
    // The copy itself is checked, so nothing can change between check and use.
    if let Err(e) = check_file(&fresh, new) {
        let _ = fs::remove_file(&fresh);
        let _ = fs::remove_file(dir.join("latest"));
        return Err(e);
    }
    settle(|| fs::rename(exe, &old))?;
    if let Err(e) = settle(|| fs::rename(&fresh, exe)) {
        let _ = settle(|| fs::rename(&old, exe));
        return Err(e);
    }
    Ok(())
}
fn starts(dir: &Path, exe: &Path, args: &[OsString], version: &str, limit: Duration) -> bool {
    let mark = dir.join("started");
    let _ = fs::remove_file(&mark);
    let mut child: Child = match Command::new(exe).args(args).env(UPDATED, "1").spawn() {
        Ok(c) => c,
        Err(_) => return false,
    };
    let begun = Instant::now();
    loop {
        if fs::read_to_string(&mark).is_ok_and(|v| v == version) {
            return true;
        }
        if matches!(child.try_wait(), Ok(Some(_))) {
            return false;
        }
        if begun.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// --------------------------------------------------------------------- Windows
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
    fn CloseHandle(h: *mut c_void) -> i32;
}
type H = *mut c_void;
#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptOpenAlgorithmProvider(h: *mut H, id: *const u16, from: *const u16, f: u32) -> i32;
    fn BCryptCloseAlgorithmProvider(h: H, f: u32) -> i32;
    fn BCryptCreateHash(
        alg: H, out: *mut H, object: *mut u8, len: u32, secret: *const u8, n: u32, f: u32,
    ) -> i32;
    fn BCryptHashData(h: H, data: *const u8, len: u32, f: u32) -> i32;
    fn BCryptFinishHash(h: H, out: *mut u8, len: u32, f: u32) -> i32;
    fn BCryptDestroyHash(h: H) -> i32;
    fn BCryptImportKeyPair(
        alg: H, with: H, kind: *const u16, out: *mut H, blob: *const u8, len: u32, f: u32,
    ) -> i32;
    fn BCryptVerifySignature(
        key: H, pad: *const c_void, hash: *const u8, n: u32, sign: *const u8, m: u32, f: u32,
    ) -> i32;
    fn BCryptDestroyKey(h: H) -> i32;
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
struct Provider(H);
impl Provider {
    fn open(id: &str) -> io::Result<Self> {
        let mut h = std::ptr::null_mut();
        // SAFETY: a zero-ended name and a place for the handle, checked below.
        let r = unsafe {
            BCryptOpenAlgorithmProvider(&mut h, wide(id).as_ptr(), std::ptr::null(), 0)
        };
        if r < 0 { Err(io::Error::other("Windows cryptography is unavailable")) } else { Ok(Self(h)) }
    }
}
impl Drop for Provider {
    fn drop(&mut self) {
        // SAFETY: opened once by `open`.
        unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
    }
}
/// SHA-256 in small pieces, so an 80 MB file never sits in memory.
fn hash(mut from: impl Read) -> io::Result<[u8; 32]> {
    let p = Provider::open("SHA256")?;
    let mut h = std::ptr::null_mut();
    let null = std::ptr::null_mut;
    // SAFETY: every range is a live buffer with its own length; the hash is destroyed
    // once on every path before its provider closes.
    unsafe {
        if BCryptCreateHash(p.0, &mut h, null(), 0, null(), 0, 0) < 0 {
            return Err(io::Error::other("Windows cryptography is unavailable"));
        }
        let mut buf = vec![0; 1 << 16];
        let mut run = || -> io::Result<[u8; 32]> {
            loop {
                let n = from.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                if BCryptHashData(h, buf.as_ptr(), n as u32, 0) < 0 {
                    return Err(io::Error::other("the file could not be checked"));
                }
            }
            let mut out = [0; 32];
            match BCryptFinishHash(h, out.as_mut_ptr(), 32, 0) {
                0.. => Ok(out),
                _ => Err(io::Error::other("the file could not be checked")),
            }
        };
        let r = run();
        BCryptDestroyHash(h);
        r
    }
}
/// ECDSA over P-256 with SHA-256. `key` is X then Y, `sign` is r then s.
fn signed(key: &[u8], text: &[u8], sign: &[u8]) -> bool {
    let (Ok(p), Ok(sum)) = (Provider::open("ECDSA_P256"), hash(text)) else { return false };
    if key.len() != 64 || sign.len() != 64 {
        return false;
    }
    let mut blob = Vec::with_capacity(72);
    blob.extend(0x3153_4345u32.to_le_bytes()); // "ECS1", a public key
    blob.extend(32u32.to_le_bytes());
    blob.extend(key);
    let mut h = std::ptr::null_mut();
    // SAFETY: the lengths belong to their buffers; the key is destroyed once.
    unsafe {
        let kind = wide("ECCPUBLICBLOB");
        let none = std::ptr::null_mut();
        if BCryptImportKeyPair(p.0, none, kind.as_ptr(), &mut h, blob.as_ptr(), 72, 0) < 0 {
            return false;
        }
        let r = BCryptVerifySignature(h, none, sum.as_ptr(), 32, sign.as_ptr(), 64, 0);
        BCryptDestroyKey(h);
        r == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A throwaway key and texts signed with it, made by packaging/publish.py --samples.
    const SAMPLE: &str = include_str!("../packaging/update-sample.txt");
    fn sample() -> (&'static str, Vec<u8>) {
        let (key, text) = SAMPLE.split_once('\n').unwrap();
        (key, text.replace("\r\n", "\n").into_bytes())
    }
    #[test]
    fn only_the_right_signature_is_accepted() {
        let (key, good) = sample();
        let l = read_latest(&good, key).unwrap();
        assert_eq!((l.version.as_str(), l.size), ("9.8.7", 5));
        assert!(read_latest(&good, KEY).is_err(), "someone else's key");
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 1;
            assert!(read_latest(&bad, key).is_err(), "changed byte {i}");
        }
        for n in 0..good.len() {
            assert!(read_latest(&good[..n], key).is_err(), "cut at {n}");
        }
        assert_eq!(hex(KEY).unwrap().len(), 64);
    }
    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.99"));
        assert!(!newer("0.4.0", "0.4.0") && !newer("0.3.9", "0.4.0"));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "-1.0.0"] {
            assert!(!newer(bad, "0.0.0"), "{bad}");
        }
    }
    #[test]
    fn the_file_hash_matches_a_known_one() {
        let known = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(hash(&b"abc"[..]).unwrap().as_slice(), hex(known).unwrap());
    }
}
