//! Where ffmpeg and ffprobe are. The one-file build carries both and unpacks them once
//! per version; every other build uses the ones Windows finds on its own.
use std::process::Command;

/// Starts one of the two tools. In the one-file build this waits until it is unpacked.
pub fn command(name: &str) -> Command {
    #[cfg(feature = "package")]
    if let Ok(dir) = packed::ready() {
        return Command::new(dir.join(name).with_extension("exe"));
    }
    Command::new(name)
}
/// Unpacks in the background on the first start, so the window is not held up.
pub fn prepare() {
    #[cfg(feature = "package")]
    std::thread::spawn(|| _ = packed::ready());
}
/// The license texts of everything that comes with the app.
pub fn licenses() -> std::io::Result<std::path::PathBuf> {
    #[cfg(feature = "package")]
    return packed::licenses();
    #[cfg(not(feature = "package"))]
    Ok(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/licenses"))
}
/// Whether Windows itself is shown in Chinese.
#[cfg(windows)]
pub fn chinese_windows() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn GetUserDefaultUILanguage() -> u16;
    }
    GetUserDefaultUILanguage() & 0x3ff == 4
}
/// A font of Windows, mapped for as long as the app runs. None if it is missing
/// or not a font.
#[cfg(windows)]
pub fn map_font(path: &std::path::Path) -> Option<&'static [u8]> {
    use std::{ffi::c_void, os::windows::io::AsRawHandle, ptr};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            security: *const c_void,
            protect: u32,
            high: u32,
            low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(map: *mut c_void, access: u32, h: u32, l: u32, n: usize) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if len < 12 {
        return None;
    }
    // SAFETY: the file is open; a read-only view keeps itself alive without the
    // handles, is never unmapped, and a mapped file cannot be cut short.
    let bytes = unsafe {
        let map = CreateFileMappingW(file.as_raw_handle(), ptr::null(), 2, 0, 0, ptr::null());
        if map.is_null() {
            return None;
        }
        let at = MapViewOfFile(map, 4, 0, 0, len);
        CloseHandle(map);
        if at.is_null() {
            return None;
        }
        std::slice::from_raw_parts(at.cast::<u8>(), len)
    };
    matches!(&bytes[..4], [0, 1, 0, 0] | b"OTTO" | b"ttcf").then_some(bytes)
}
/// Why the tools could not be unpacked, if so. Never waits.
pub fn problem() -> Option<String> {
    #[cfg(feature = "package")]
    return packed::STATE.get()?.as_ref().err().cloned();
    #[cfg(not(feature = "package"))]
    None
}

#[cfg(feature = "package")]
pub mod packed {
    use std::{
        ffi::c_void,
        fs::{self, File, OpenOptions},
        io::Write,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::{Path, PathBuf},
        sync::OnceLock,
        time::Duration,
    };
    /// Made by packaging/bundle.py.
    static PACKED: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/target/bundle/tools.bin"
    ));
    pub(super) static STATE: OnceLock<Result<PathBuf, String>> = OnceLock::new();

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            security: *const c_void,
            protect: u32,
            high: u32,
            low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(map: *mut c_void, access: u32, h: u32, l: u32, n: usize) -> *mut c_void;
        fn UnmapViewOfFile(at: *const c_void) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptHash(
            alg: *mut c_void,
            secret: *const u8,
            secret_len: u32,
            input: *const u8,
            input_len: u32,
            out: *mut u8,
            out_len: u32,
        ) -> i32;
    }
    /// A new file seen as memory. Windows writes it out by itself, so unpacking does
    /// not need the size of the tools in memory.
    struct View(*mut c_void, usize);
    impl View {
        fn new(f: &File, len: usize) -> std::io::Result<Self> {
            f.set_len(len as u64)?;
            // SAFETY: a live file handle opened for reading and writing; the result is
            // checked, and the view keeps the mapping alive after its handle closes.
            unsafe {
                let map = CreateFileMappingW(
                    f.as_raw_handle(),
                    std::ptr::null(),
                    4, // PAGE_READWRITE
                    0,
                    0,
                    std::ptr::null(),
                );
                if map.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let at = MapViewOfFile(map, 6, 0, 0, len); // read and write
                let e = std::io::Error::last_os_error();
                CloseHandle(map);
                if at.is_null() { Err(e) } else { Ok(Self(at, len)) }
            }
        }
        fn bytes(&mut self) -> &mut [u8] {
            // SAFETY: the view covers exactly this many bytes until it is dropped, and
            // the file is opened without sharing, so nobody else changes it.
            unsafe { std::slice::from_raw_parts_mut(self.0.cast(), self.1) }
        }
    }
    impl Drop for View {
        fn drop(&mut self) {
            // SAFETY: made by MapViewOfFile and unmapped once.
            unsafe { UnmapViewOfFile(self.0) };
        }
    }
    fn sha256(data: &[u8]) -> Option<[u8; 32]> {
        let mut out = [0; 32];
        // SAFETY: 0x41 is Windows' built-in SHA-256 handle; both ranges are live.
        let ok = unsafe {
            BCryptHash(
                65usize as *mut c_void,
                std::ptr::null(),
                0,
                data.as_ptr(),
                u32::try_from(data.len()).ok()?,
                out.as_mut_ptr(),
                32,
            )
        };
        (ok >= 0).then_some(out)
    }
    /// Writes the license texts of everything inside to a folder that can be opened.
    pub fn licenses() -> std::io::Result<PathBuf> {
        let dir = home().join("licenses");
        fs::create_dir_all(&dir)?;
        for (name, text) in [
            ("ffmpeg.txt", include_str!("../packaging/licenses/ffmpeg/README.txt")),
            ("ffmpeg license.txt", include_str!("../packaging/licenses/ffmpeg/LICENSE")),
            ("fonts.txt", include_str!("../packaging/licenses/fonts/OFL.txt")),
            ("controllers.txt", include_str!("../packaging/licenses/controllers/CREDITS.txt")),
            ("game-logos.txt", include_str!("../packaging/licenses/game-logos/CREDITS.txt")),
            ("webview2 loader.txt", include_str!("../packaging/licenses/webview2-loader.txt")),
            ("rust packages.txt", include_str!("../packaging/licenses/rust-packages.txt")),
        ] {
            fs::write(dir.join(name), text)?;
        }
        Ok(dir)
    }
    pub fn home() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
        base.join("Replay Clip Studio Native").join("app")
    }
    /// The folder with both tools, unpacking them first if needed.
    pub fn ready() -> &'static Result<PathBuf, String> {
        STATE.get_or_init(|| {
            unpack(&home()).map_err(|e| format!("The video tools could not be unpacked: {e}"))
        })
    }
    fn unpack(home: &Path) -> Result<PathBuf, String> {
        let text = |e: std::io::Error| e.to_string();
        let size = |i: usize| u64::from_le_bytes(PACKED[i..i + 8].try_into().unwrap());
        let (a, b, sum) = (size(0), size(8), &PACKED[16..48]);
        let id: String = sum[..6].iter().map(|b| format!("{b:02x}")).collect();
        let dir = home.join(format!("tools-{id}"));
        let (mpeg, probe) = (dir.join("ffmpeg.exe"), dir.join("ffprobe.exe"));
        let is = |p: &Path, n: u64| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == n);
        let done = || is(&mpeg, a) && is(&probe, b);
        if done() {
            return Ok(dir);
        }
        fs::create_dir_all(&dir).map_err(text)?;
        // The tray and the window are two programs; one unpacks and the other waits.
        let mut tries = 0;
        let _lock = loop {
            let mut o = OpenOptions::new();
            match o.write(true).create(true).truncate(false).share_mode(0).open(dir.join("lock")) {
                Ok(f) => break f,
                Err(e) if tries > 600 => return Err(text(e)),
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
            tries += 1;
        };
        if done() {
            return Ok(dir);
        }
        let part = dir.join("unpacking");
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(&part)
            .map_err(text)?;
        let mut view = View::new(&f, (a + b) as usize).map_err(text)?;
        let out = view.bytes();
        crate::unlzma::unpack(&PACKED[48..], out).ok_or("the app file is damaged")?;
        if sha256(out).as_ref().map(|s| &s[..]) != Some(sum) {
            return Err("the app file is damaged".into());
        }
        let part2 = dir.join("unpacking2");
        let mut g = File::create(&part2).map_err(text)?;
        g.write_all(&out[a as usize..]).map_err(text)?;
        drop((g, view));
        f.set_len(a).map_err(text)?;
        drop(f);
        for (from, to) in [(part2, &probe), (part, &mpeg)] {
            let mut last = Ok(());
            // A virus scanner can hold a new program for a moment.
            for _ in 0..40 {
                last = fs::rename(&from, to);
                if last.is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            last.map_err(text)?;
        }
        // Tools of earlier versions. One still in use stays until next time.
        for e in fs::read_dir(home).into_iter().flatten().flatten() {
            let name = e.file_name();
            if name.to_string_lossy().starts_with("tools-") && e.path() != dir {
                let _ = fs::remove_dir_all(e.path());
            }
        }
        Ok(dir)
    }
}
