//! Lightweight folder labels for a single Library. No media files are moved, read, or changed.
//! Folder assignment is display metadata stored beside `.replay-stars-v1.txt`.
use super::Clip;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::UNIX_EPOCH,
};

const STORE: &str = ".replay-folders-v1.txt";
const LOCK: &str = ".replay-folders-v1.lock";
const MAGIC: &str = "Replay Clip Studio folders 1\n";
const MAX_FOLDERS: usize = 64;
const MAX_ASSIGNMENTS: usize = 1024;
const MAX_BYTES: u64 = 640 * 1024;

type Stamp = (u64, u128);

#[derive(Default)]
struct Data {
    folders: Vec<String>,
    /// filename -> (folder_name, size, modified_ns)
    assigns: BTreeMap<String, (String, Stamp)>,
}

fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

fn ordinary(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !m.file_type().is_symlink()
}

fn valid_folder_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t == s
        && t.chars().count() <= 40
        && !t.chars().any(|c| c.is_control() || c == '\t')
}

fn valid_clip_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 1020
        && s.encode_utf16().count() <= 255
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '/' | '\\'))
        && Path::new(s)
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("mp4"))
}

fn stamp(c: &Clip) -> Option<Stamp> {
    Some((
        c.bytes,
        c.modified?.duration_since(UNIX_EPOCH).ok()?.as_nanos(),
    ))
}

fn regular(file: &File) -> io::Result<()> {
    let m = file.metadata()?;
    if m.is_file() && ordinary(&m) {
        Ok(())
    } else {
        Err(bad("Expected an ordinary folders metadata file."))
    }
}

fn local_open() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.custom_flags(0x00200000);
    }
    o
}

fn load_data(root: &Path) -> io::Result<Data> {
    let file = match local_open().open(root.join(STORE)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Data::default()),
        Err(e) => return Err(e),
    };
    regular(&file)?;
    if file.metadata()?.len() > MAX_BYTES {
        return Err(bad("Folders metadata is too large."));
    }
    let mut text = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(bad("Folders metadata is too large."));
    }
    let body = text
        .strip_prefix(MAGIC)
        .ok_or_else(|| bad("Invalid folders file; not overwriting it."))?;
    let mut data = Data::default();
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("F\t") {
            if !valid_folder_name(name)
                || data.folders.len() >= MAX_FOLDERS
                || data.folders.iter().any(|x| x.eq_ignore_ascii_case(name))
            {
                return Err(bad("Invalid or duplicate folder entry."));
            }
            data.folders.push(name.to_owned());
        } else if let Some(rest) = line.strip_prefix("C\t") {
            let mut parts = rest.splitn(4, '\t');
            let bytes = parts
                .next()
                .and_then(|x| x.parse::<u64>().ok())
                .filter(|x| *x > 0);
            let ns = parts.next().and_then(|x| x.parse::<u128>().ok());
            let folder = parts.next().filter(|s| valid_folder_name(s));
            let name = parts.next().filter(|s| valid_clip_name(s));
            let (Some(bytes), Some(ns), Some(folder), Some(name)) = (bytes, ns, folder, name)
            else {
                return Err(bad("Invalid folder assignment entry."));
            };
            if data.assigns.len() >= MAX_ASSIGNMENTS
                || !data.folders.iter().any(|f| f == folder)
                || data
                    .assigns
                    .insert(name.to_owned(), (folder.to_owned(), (bytes, ns)))
                    .is_some()
            {
                return Err(bad("Duplicate or excessive folder assignment."));
            }
        } else {
            return Err(bad("Unknown line in folders metadata."));
        }
    }
    Ok(data)
}

fn save_data(root: &Path, data: &Data) -> io::Result<()> {
    static ID: AtomicU64 = AtomicU64::new(0);
    for _ in 0..32 {
        let temp = root.join(format!(
            ".replay-folders-{}-{}.tmp",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        let f = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let result = (|| -> io::Result<()> {
            let mut w = io::BufWriter::new(f);
            w.write_all(MAGIC.as_bytes())?;
            for name in &data.folders {
                writeln!(w, "F\t{name}")?;
            }
            for (clip_name, (folder, (len, ns))) in &data.assigns {
                writeln!(w, "C\t{len}\t{ns}\t{folder}\t{clip_name}")?;
            }
            w.flush()?;
            w.get_ref().sync_all()?;
            drop(w);
            fs::rename(&temp, root.join(STORE))
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        return result;
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not reserve folders metadata.",
    ))
}

/// Read once per selected Library; lookup does no filesystem work.
pub struct Folders {
    folder: PathBuf,
    root: PathBuf,
    data: Data,
}

impl Folders {
    pub fn load(folder: &Path) -> io::Result<Self> {
        let abs = std::path::absolute(folder)?;
        #[cfg(windows)]
        crate::clip_thumbnail::check_local(&abs)?;
        let m = fs::symlink_metadata(&abs)?;
        if !m.is_dir() || !ordinary(&m) {
            return Err(bad("Choose an ordinary local Library folder."));
        }
        let root = abs.canonicalize()?;
        #[cfg(windows)]
        crate::clip_thumbnail::check_local(&root)?;
        Ok(Self {
            folder: folder.to_owned(),
            data: load_data(&root)?,
            root,
        })
    }

    pub fn names(&self) -> &[String] {
        &self.data.folders
    }

    pub fn folder_of(&self, clip: &Clip) -> Option<&str> {
        if clip.path.parent() != Some(self.folder.as_path()) {
            return None;
        }
        let name = clip.path.file_name().and_then(|x| x.to_str())?;
        let (folder, saved_stamp) = self.data.assigns.get(name)?;
        if Some(*saved_stamp) == stamp(clip) {
            Some(folder.as_str())
        } else {
            None
        }
    }

    pub fn count_in(&self, folder_name: &str, clips: &[Clip]) -> usize {
        clips
            .iter()
            .filter(|c| self.folder_of(c) == Some(folder_name))
            .count()
    }

    fn locked_update<F>(&mut self, f: F) -> io::Result<()>
    where
        F: FnOnce(&mut Data) -> io::Result<bool>,
    {
        if self.folder.canonicalize()? != self.root {
            return Err(bad("Library changed; refresh it."));
        }
        let rootmeta = fs::symlink_metadata(&self.root)?;
        if !rootmeta.is_dir() || !ordinary(&rootmeta) {
            return Err(bad("Library changed; refresh it."));
        }
        let lock = local_open()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join(LOCK))?;
        regular(&lock)?;
        lock.try_lock().map_err(io::Error::from)?;
        let mut data = load_data(&self.root)?;
        if f(&mut data)? {
            save_data(&self.root, &data)?;
        }
        self.data = data;
        Ok(())
    }

    pub fn create(&mut self, name: &str) -> io::Result<()> {
        let trimmed = name.trim();
        if !valid_folder_name(trimmed) {
            return Err(bad("Folder name must be 1–40 visible characters."));
        }
        let owned = trimmed.to_owned();
        self.locked_update(|data| {
            if data.folders.iter().any(|x| x.eq_ignore_ascii_case(&owned)) {
                return Err(bad("A folder with that name already exists."));
            }
            if data.folders.len() >= MAX_FOLDERS {
                return Err(bad("Maximum number of folders reached."));
            }
            data.folders.push(owned);
            Ok(true)
        })
    }

    pub fn rename(&mut self, old: &str, new_name: &str) -> io::Result<()> {
        let trimmed = new_name.trim();
        if !valid_folder_name(trimmed) {
            return Err(bad("Folder name must be 1–40 visible characters."));
        }
        let old_s = old.to_owned();
        let new_s = trimmed.to_owned();
        self.locked_update(|data| {
            let Some(pos) = data.folders.iter().position(|x| x == &old_s) else {
                return Err(bad("Folder no longer exists."));
            };
            if old_s != new_s
                && data
                    .folders
                    .iter()
                    .enumerate()
                    .any(|(i, x)| i != pos && x.eq_ignore_ascii_case(&new_s))
            {
                return Err(bad("A folder with that name already exists."));
            }
            if old_s == new_s {
                return Ok(false);
            }
            data.folders[pos] = new_s.clone();
            for (folder, _) in data.assigns.values_mut() {
                if folder == &old_s {
                    *folder = new_s.clone();
                }
            }
            Ok(true)
        })
    }

    /// Removes the folder label only; clip files and Favorites stay intact.
    pub fn delete(&mut self, name: &str) -> io::Result<()> {
        let target = name.to_owned();
        self.locked_update(|data| {
            let before = data.folders.len();
            data.folders.retain(|x| x != &target);
            if data.folders.len() == before {
                return Ok(false);
            }
            data.assigns.retain(|_, (f, _)| f != &target);
            Ok(true)
        })
    }

    /// Assigns or removes (`None`) a clip's folder label without touching the MP4.
    pub fn assign(&mut self, clip: &Clip, folder: Option<&str>) -> io::Result<()> {
        let clip_name = clip
            .path
            .file_name()
            .and_then(|x| x.to_str())
            .filter(|s| valid_clip_name(s))
            .ok_or_else(|| bad("This filename cannot be filed."))?
            .to_owned();
        let key = stamp(clip)
            .filter(|k| k.0 > 0)
            .ok_or_else(|| bad("Missing clip identity."))?;
        if clip.path.parent() != Some(self.folder.as_path()) {
            return Err(bad("Clip is not in this Library."));
        }
        let target = folder.map(str::to_owned);
        self.locked_update(|data| {
            let changed = match target {
                Some(ref fname) => {
                    if !data.folders.iter().any(|x| x == fname) {
                        return Err(bad("Target folder does not exist."));
                    }
                    if !data.assigns.contains_key(&clip_name)
                        && data.assigns.len() >= MAX_ASSIGNMENTS
                    {
                        return Err(bad("Folder assignment limit reached."));
                    }
                    data.assigns
                        .insert(clip_name.clone(), (fname.clone(), key))
                        != Some((fname.clone(), key))
                }
                None => data.assigns.remove(&clip_name).is_some(),
            };
            Ok(changed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "replay-folders-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn create_assign_rename_delete_preserves_clips() {
        let dir = temp_dir("lifecycle");
        let mp4 = dir.join("clip_1.mp4");
        fs::write(&mp4, b"video-bytes").unwrap();
        let meta = fs::metadata(&mp4).unwrap();
        let clip = Clip {
            path: mp4.clone(),
            bytes: meta.len(),
            modified: meta.modified().ok(),
        };

        let mut store = Folders::load(&dir).unwrap();
        store.create("Best Plays").unwrap();
        store.assign(&clip, Some("Best Plays")).unwrap();
        assert_eq!(store.folder_of(&clip), Some("Best Plays"));

        // Reload persists.
        let mut reloaded = Folders::load(&dir).unwrap();
        assert_eq!(reloaded.names(), &["Best Plays"]);
        assert_eq!(reloaded.folder_of(&clip), Some("Best Plays"));

        reloaded.rename("Best Plays", "Top Moments").unwrap();
        assert_eq!(reloaded.folder_of(&clip), Some("Top Moments"));

        reloaded.delete("Top Moments").unwrap();
        assert!(reloaded.names().is_empty());
        assert_eq!(reloaded.folder_of(&clip), None);
        assert!(mp4.exists(), "deleting folder label must never delete MP4");
        assert_eq!(fs::read(&mp4).unwrap(), b"video-bytes");

        // Cleanup
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_store_is_rejected_without_overwriting() {
        let dir = temp_dir("corrupt");
        let store_path = dir.join(STORE);
        fs::write(&store_path, b"not-valid-magic").unwrap();
        assert!(Folders::load(&dir).is_err());
        assert_eq!(fs::read(&store_path).unwrap(), b"not-valid-magic");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replaced_clip_drops_stale_folder_label() {
        let dir = temp_dir("stale");
        let mp4 = dir.join("same.mp4");
        fs::write(&mp4, b"abc").unwrap();
        let m1 = fs::metadata(&mp4).unwrap();
        let c1 = Clip {
            path: mp4.clone(),
            bytes: m1.len(),
            modified: m1.modified().ok(),
        };
        let mut store = Folders::load(&dir).unwrap();
        store.create("VODs").unwrap();
        store.assign(&c1, Some("VODs")).unwrap();
        assert_eq!(store.folder_of(&c1), Some("VODs"));

        let c2 = Clip {
            path: mp4,
            bytes: m1.len() + 10,
            modified: m1.modified().ok().map(|t| t + Duration::from_secs(1)),
        };
        assert_eq!(store.folder_of(&c2), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
