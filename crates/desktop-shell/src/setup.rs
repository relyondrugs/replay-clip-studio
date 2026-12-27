//! What the installer asks the new program to do before it takes its place: find copies of
//! the app that are open or lie around, close them, and move them out of the way.
//! Two copies cannot run together, so an old one in Downloads would keep showing up
//! instead of the installed one, and it might be too old to update itself.
use super::*;
use std::{fs, io::Read, os::windows::ffi::OsStringExt};
use windows::Win32::System::Diagnostics::ToolHelp::*;

/// In every version of this app and in nothing else, the installer included.
const MARK: &[u8] = b"ReplayClipStudioNative";
const RUN_NAME: &str = "ReplayClipStudioNative";

/// Where to look. Tests keep to one folder, so they never touch a real copy.
pub struct Scope {
    pub only: Option<PathBuf>,
    pub places: Vec<PathBuf>,
    pub run_name: String,
}
impl Scope {
    /// Desktop and Downloads are where a single exe ends up.
    pub fn person() -> Self {
        let places = [&FOLDERID_Desktop, &FOLDERID_Downloads]
            .into_iter()
            .filter_map(|id| unsafe {
                let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
                let out = std::ffi::OsString::from_wide(p.as_wide()).into();
                CoTaskMemFree(Some(p.0 as *const _));
                Some(out)
            })
            .collect();
        Self { only: None, places, run_name: RUN_NAME.into() }
    }
    pub fn test(folder: PathBuf) -> Self {
        Self { places: vec![folder.clone()], only: Some(folder), run_name: "RcsSetupTest".into() }
    }
}
/// The event that asks one running copy to end as if Exit had been chosen.
pub fn quit_name(pid: u32) -> String {
    format!("ReplayClipStudioQuit-{pid}")
}
fn may_be_ours(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    // Downloaded from GitHub, the spaces are dots.
    let name = name.replace(['.', '_', '-'], " ");
    name.starts_with("replay clip studio") && name.ends_with(" exe") && !name.contains("setup")
}
fn is_ours(path: &Path) -> bool {
    let look = || -> io::Result<bool> {
        let mut f = File::open(path)?;
        let (mut buf, mut kept) = (vec![0u8; 1 << 20], 0);
        loop {
            let n = f.read(&mut buf[kept..])?;
            if n == 0 {
                return Ok(false);
            }
            let have = kept + n;
            if buf[..have].windows(MARK.len()).any(|w| w == MARK) {
                return Ok(true);
            }
            kept = have.min(MARK.len() - 1);
            buf.copy_within(have - kept..have, 0);
        }
    };
    may_be_ours(path) && look().unwrap_or(false)
}
struct Open(HANDLE);
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn path_of(process: HANDLE) -> Option<PathBuf> {
    let (mut buf, mut n) = ([0u16; 2048], 2048);
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut n,
        )
    }
    .ok()?;
    Some(std::ffi::OsString::from_wide(&buf[..n as usize]).into())
}
/// Open copies of the app. The handles keep a number from being given to another program.
fn running(scope: &Scope) -> io::Result<Vec<(u32, PathBuf, Open)>> {
    let mut out = vec![];
    unsafe {
        let list = Open(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(other)?);
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list.0, &mut e).is_ok();
        while more {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            let name = PathBuf::from(std::ffi::OsString::from_wide(&e.szExeFile[..len]));
            let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
            if e.th32ProcessID != std::process::id()
                && may_be_ours(&name)
                && let Ok(h) = OpenProcess(rights, false, e.th32ProcessID).map(Open)
                && let Some(path) = path_of(h.0)
                && scope.only.as_ref().is_none_or(|only| path.starts_with(only))
                && is_ours(&path)
            {
                out.push((e.th32ProcessID, path, h));
            }
            more = Process32NextW(list.0, &mut e).is_ok();
        }
    }
    Ok(out)
}
/// How many copies are open.
pub fn open_copies(scope: &Scope) -> io::Result<usize> {
    Ok(running(scope)?.len())
}
/// Closes every open copy and puts the ones outside `home` into the Recycle Bin. Only
/// called after the person has agreed. Settings, scenes and clips are never touched.
pub fn take_over(home: &Path, scope: &Scope) -> io::Result<usize> {
    let open = running(scope)?;
    for (pid, ..) in &open {
        // Versions from before 0.4.4 do not listen; they are ended below.
        SingleInstance::open(&quit_name(*pid))?.signal_owner()?;
    }
    let polite = std::time::Instant::now() + Duration::from_secs(if open.is_empty() { 0 } else { 6 });
    for (_, _, h) in &open {
        let left = polite.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
        unsafe {
            if WaitForSingleObject(h.0, left) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(h.0, 1);
                if WaitForSingleObject(h.0, 5000) != WAIT_OBJECT_0 {
                    return Err(other("A copy of the app could not be closed"));
                }
            }
        }
    }
    let mut old: Vec<PathBuf> = open.into_iter().map(|(_, p, _)| p).collect();
    let started = reg_text(false, "Software\\Microsoft\\Windows\\CurrentVersion\\Run", &scope.run_name);
    let started = started.map(|s| {
        let s = s.trim_start_matches('"').to_owned();
        let (path, rest) = s.split_once('"').unwrap_or((&s, ""));
        (PathBuf::from(path), rest.trim().to_owned())
    });
    old.extend(started.iter().map(|s| s.0.clone()));
    for place in &scope.places {
        let files = fs::read_dir(place).into_iter().flatten().flatten();
        old.extend(files.map(|f| f.path()).filter(|p| may_be_ours(p)));
    }
    let real = |p: &Path| fs::canonicalize(p).ok();
    let (home_real, me) = (real(home), std::env::current_exe().ok().and_then(|p| real(&p)));
    let mut moved = vec![];
    for p in old {
        let Some(at) = real(&p) else { continue };
        let inside = at.parent().map(Path::to_owned) == home_real;
        if inside || Some(&at) == me.as_ref() || moved.contains(&at) || !is_ours(&p) {
            continue;
        }
        let bin = RecycleItem::new(&p)
            .and_then(|item| Com::enter().and_then(|_com| recycle_one(&item).map_err(other)));
        if bin.is_ok() {
            moved.push(at);
        }
    }
    // "Start with Windows" follows to the installed copy.
    if let Some((path, rest)) = started
        && path.parent() != Some(home)
        && (!moved.is_empty() || !path.exists())
    {
        let new = format!("\"{}\" {rest}", home.join("Replay Clip Studio.exe").display());
        set_start_with_windows(&scope.run_name, Some(new.trim()))?;
    }
    Ok(moved.len())
}
