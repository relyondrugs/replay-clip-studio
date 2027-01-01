//! Adds the virtual camera to this Windows account, and takes it away again. No
//! administrator rights, and only for a person who asked for it.
use super::*;

static DLL: &[u8] = include_bytes!("../../../native/abi-v2/replay_camera.dll");
pub const NAME: &str = "Replay Clip Studio Camera";
const CLASS: &str = "Software\\Classes\\CLSID\\{5B1C6E0A-7D0F-4B57-9C0E-6A1D2F83B7C4}";
/// Where Windows keeps the list of cameras that are programs.
const LISTED: &str = "Software\\Classes\\CLSID\\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\\Instance\\{5B1C6E0A-7D0F-4B57-9C0E-6A1D2F83B7C4}";
/// One output pin with NV12 video, in the form that list uses.
const ABOUT: [u8; 88] = {
    let mut b = [0u8; 88];
    let parts: [(usize, &[u8]); 9] = [
        (0, &[2]),
        (6, &[0x20]),
        (8, &[1]),
        (16, b"0pi3"),
        (20, &[8]),
        (28, &[1]),
        (40, b"0ty3"),
        (48, &[56]),
        (52, &[72]),
    ];
    let mut i = 0;
    while i < parts.len() {
        let mut k = 0;
        while k < parts[i].1.len() {
            b[parts[i].0 + k] = parts[i].1[k];
            k += 1;
        }
        i += 1;
    }
    let tail = [0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
    let (kinds, mut i) = ([b"vids", b"NV12"], 0);
    while i < 2 {
        let mut k = 0;
        while k < 16 {
            b[56 + i * 16 + k] = if k < 4 { kinds[i][k] } else { tail[k - 4] };
            k += 1;
        }
        i += 1;
    }
    b
};

fn set(key: &str, name: &str, kind: REG_VALUE_TYPE, bytes: &[u8]) -> io::Result<()> {
    let (key, name) = (wide(key), wide(name));
    unsafe {
        let mut h = HKEY::default();
        RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), &mut h)
            .ok()
            .map_err(other)?;
        let r = RegSetValueExW(h, PCWSTR(name.as_ptr()), None, kind, Some(bytes)).ok();
        let _ = RegCloseKey(h);
        r.map_err(other)
    }
}
fn text(key: &str, name: &str, v: &str) -> io::Result<()> {
    let b: Vec<u8> = wide(v).iter().flat_map(|c| c.to_le_bytes()).collect();
    set(key, name, REG_SZ, &b)
}
/// The file that Windows loads, when the camera was added.
pub fn installed() -> Option<PathBuf> {
    reg_text(false, LISTED, "CLSID")?;
    reg_text(false, &format!("{CLASS}\\InprocServer32"), "").map(PathBuf::from)
}
/// Puts the file into `folder` and tells Windows. Doing it again brings it up to date.
pub fn add(folder: &Path) -> io::Result<()> {
    std::fs::create_dir_all(folder)?;
    // A new version gets a new name, because a program may still hold the old file.
    let sum = DLL.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
    });
    let path = folder.join(format!("camera-{sum:016x}.dll"));
    if std::fs::read(&path).ok().as_deref() != Some(DLL) {
        let part = folder.join(format!("camera-{}.part", std::process::id()));
        std::fs::write(&part, DLL)?;
        std::fs::rename(&part, &path)?;
    }
    let file = path.to_str().ok_or_else(|| other("unusual folder name"))?;
    text(CLASS, "", NAME)?;
    text(&format!("{CLASS}\\InprocServer32"), "", file)?;
    text(&format!("{CLASS}\\InprocServer32"), "ThreadingModel", "Both")?;
    text(LISTED, "FriendlyName", NAME)?;
    set(LISTED, "FilterData", REG_BINARY, &ABOUT)?;
    text(LISTED, "CLSID", "{5B1C6E0A-7D0F-4B57-9C0E-6A1D2F83B7C4}")?;
    clean(folder, Some(&path));
    Ok(())
}
pub fn remove(folder: &Path) -> io::Result<()> {
    for key in [LISTED, CLASS] {
        let key = wide(key);
        match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) } {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => (),
            e => e.ok().map_err(other)?,
        }
    }
    clean(folder, None);
    Ok(())
}
/// A file that a program still uses stays until next time.
fn clean(folder: &Path, keep: Option<&Path>) {
    for e in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("camera-") && n.ends_with(".dll") && keep != Some(e.path().as_path()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_list_entry_is_what_other_cameras_have() {
        let hex: String = super::ABOUT.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "02000000000020000100000000000000307069330800000000000000010000000000000000000000307479330000000038000000480000007669647300001000800000aa00389b714e56313200001000800000aa00389b71"
        );
    }
}
