//! Moments marked while recording, kept in one small file inside the clip folder.
use serde_json::{Map, Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

const FILE: &str = ".replay-bookmarks-v1.json";
const MAX: u64 = 4 << 20;

pub(crate) fn read(folder: &Path, file: &str) -> io::Result<Map<String, Value>> {
    let p = folder.join(file);
    match fs::metadata(&p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e),
        Ok(m) if m.len() > MAX => return Err(io::Error::other("the file is too large")),
        Ok(_) => (),
    }
    serde_json::from_slice(&fs::read(p)?).map_err(io::Error::other)
}
/// The Library folder. Notes about videos added from elsewhere are kept there too,
/// under their full path, so nothing is ever written beside them.
static HOME: Mutex<Option<PathBuf>> = Mutex::new(None);
pub(crate) fn home(folder: &Path) {
    *HOME.lock().unwrap() = Some(folder.to_owned());
}
pub(crate) fn parts(clip: &Path) -> io::Result<(PathBuf, String)> {
    if let Some(home) = HOME.lock().unwrap().clone()
        && clip.parent() != Some(home.as_path())
        && let Some(name) = replay_clip_core::gallery::key_in(&home, clip)
    {
        return Ok((home, name));
    }
    let name = clip.file_name().and_then(|n| n.to_str());
    clip.parent()
        .map(Path::to_owned)
        .zip(name.map(str::to_owned))
        .ok_or_else(|| io::Error::other("unsupported clip name"))
}
pub(crate) fn write(folder: &Path, file: &str, mut all: Map<String, Value>) -> io::Result<()> {
    // Deleted clips drop out; those on a drive that is not connected stay.
    all.retain(|name, _| {
        let p = folder.join(name);
        p.is_file() || p.ancestors().last().is_some_and(|root| !root.exists())
    });
    let tmp = folder.join(format!("{file}.{}", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(&all).map_err(io::Error::other)?)?;
    fs::rename(&tmp, folder.join(file)).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}
/// An empty list changes nothing on disk unless the clip had bookmarks.
pub(crate) fn set(clip: &Path, ms: &[u64]) -> io::Result<()> {
    let (folder, name) = parts(clip)?;
    let mut all = read(&folder, FILE)?;
    if ms.is_empty() && all.remove(&name).is_none() {
        return Ok(());
    }
    if !ms.is_empty() {
        all.insert(name, json!(ms));
    }
    write(&folder, FILE, all)
}
pub(crate) fn of(clip: &Path) -> Vec<u64> {
    let list = parts(clip).and_then(|(folder, name)| Ok(read(&folder, FILE)?.remove(&name)));
    let list = list.ok().flatten();
    let list = list
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    list.filter_map(Value::as_u64).take(200).collect()
}
#[cfg(test)]
mod tests {
    #[test]
    fn bookmarks_stay_with_their_clip_and_damage_is_kept() {
        let d = std::env::temp_dir().join(format!("replay-marks-{}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let (a, b) = (d.join("a.mp4"), d.join("b.mp4"));
        for p in [&a, &b] {
            std::fs::write(p, b"x").unwrap();
        }
        super::set(&a, &[]).unwrap();
        assert!(!d.join(super::FILE).exists());
        super::set(&a, &[5, 1000]).unwrap();
        super::set(&b, &[7]).unwrap();
        assert_eq!(super::of(&a), [5, 1000]);
        std::fs::remove_file(&a).unwrap();
        super::set(&b, &[8]).unwrap();
        assert!(super::of(&a).is_empty());
        std::fs::write(d.join(super::FILE), b"{oops").unwrap();
        assert!(super::set(&b, &[1]).is_err());
        assert_eq!(std::fs::read(d.join(super::FILE)).unwrap(), b"{oops");
        std::fs::remove_dir_all(d).unwrap();
    }
}
