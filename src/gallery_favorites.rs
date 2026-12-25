//! Lightweight labels for a single Library. No media bytes are read or changed.
//! A star is display metadata, never proof of source/track identity.
use super::Clip;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::UNIX_EPOCH,
};

const STORE: &str = ".replay-stars-v1.txt";
const LOCK: &str = ".replay-stars-v1.lock";
const MAGIC: &str = "Replay Clip Studio favorites 1\n";
const MAX_STARS: usize = 512;
const MAX_BYTES: u64 = 640 * 1024;
type Stamp = (u64, u128); // length, modified ns; disambiguates ordinary replacements
type Rows = BTreeMap<String, Stamp>;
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
fn valid_name(s: &str) -> bool {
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
        Err(bad("Expected an ordinary favorites metadata file."))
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
fn load_rows(root: &Path) -> io::Result<Rows> {
    let file = match local_open().open(root.join(STORE)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Rows::new()),
        Err(e) => return Err(e),
    };
    regular(&file)?;
    if file.metadata()?.len() > MAX_BYTES {
        return Err(bad("Favorites metadata is too large."));
    }
    let mut text = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(bad("Favorites metadata is too large."));
    }
    let body = text
        .strip_prefix(MAGIC)
        .ok_or_else(|| bad("Invalid favorites file; not overwriting it."))?;
    let mut rows = Rows::new();
    for line in body.lines() {
        let mut parts = line.splitn(3, '\t');
        let bytes = parts
            .next()
            .and_then(|x| x.parse::<u64>().ok())
            .filter(|x| *x > 0);
        let ns = parts.next().and_then(|x| x.parse::<u128>().ok());
        let name = parts.next().filter(|s| valid_name(s));
        let (Some(bytes), Some(ns), Some(name)) = (bytes, ns, name) else {
            return Err(bad("Invalid favorite entry."));
        };
        if rows.len() >= MAX_STARS || rows.insert(name.to_owned(), (bytes, ns)).is_some() {
            return Err(bad("Duplicate or excessive favorites."));
        }
    }
    Ok(rows)
}
fn save_rows(root: &Path, rows: &Rows) -> io::Result<()> {
    static ID: AtomicU64 = AtomicU64::new(0);
    // Private temp in the same directory: never open/truncate an existing path.
    for _ in 0..32 {
        let temp = root.join(format!(
            ".replay-stars-{}-{}.tmp",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        let f = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let result = (|| -> io::Result<()> {
            let mut writer = io::BufWriter::new(f);
            writer.write_all(MAGIC.as_bytes())?;
            for (name, (len, time)) in rows {
                writeln!(writer, "{len}\t{time}\t{name}")?;
            }
            writer.flush()?;
            writer.get_ref().sync_all()?;
            drop(writer);
            fs::rename(&temp, root.join(STORE))
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        return result;
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not reserve favorites metadata.",
    ))
}

/// Read once per selected Library; contains() does no file work.
/// On a changed Library, discard this object rather than sharing it across folders.
pub struct Favorites {
    folder: PathBuf,
    root: PathBuf,
    rows: Rows,
}
impl Favorites {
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
            rows: load_rows(&root)?,
            root,
        })
    }
    pub fn contains(&self, clip: &Clip) -> bool {
        if clip.path.parent() != Some(self.folder.as_path()) {
            return false;
        }
        let Some(name) = clip.path.file_name().and_then(|x| x.to_str()) else {
            return false;
        };
        self.rows
            .get(name)
            .copied()
            .zip(stamp(clip))
            .is_some_and(|(a, b)| a == b)
    }
    /// Explicit click only. Re-read the bounded metadata under an OS lock so
    /// two app windows do not discard each other's updates. Lock releases on
    /// process exit; keeping its empty file avoids lock-file deletion races.
    pub fn set(&mut self, clip: &Clip, starred: bool) -> io::Result<()> {
        let name = clip
            .path
            .file_name()
            .and_then(|x| x.to_str())
            .filter(|s| valid_name(s))
            .ok_or_else(|| bad("This filename cannot be starred."))?;
        let key = stamp(clip)
            .filter(|k| k.0 > 0)
            .ok_or_else(|| bad("Missing clip identity."))?;
        if clip.path.parent() != Some(self.folder.as_path())
            || self.folder.canonicalize()? != self.root
        {
            return Err(bad("Clip is not in this Library."));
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
        let meta = fs::symlink_metadata(self.root.join(name))?;
        if !meta.is_file()
            || !ordinary(&meta)
            || meta.len() != clip.bytes
            || meta.modified().ok() != clip.modified
        {
            return Err(bad("Clip changed; refresh the Library."));
        }
        let mut rows = load_rows(&self.root)?;
        let changed = if starred {
            if !rows.contains_key(name) && rows.len() >= MAX_STARS {
                // Only on a full store, discard genuinely absent/replaced entries
                // after a successful full Library listing. Never evict live stars.
                let mut kept = Rows::new();
                for e in fs::read_dir(&self.root)? {
                    let e = e?;
                    let filename = e.file_name();
                    let Some(n) = filename.to_str() else {
                        continue;
                    };
                    let Some(&(len, ns)) = rows.get(n) else {
                        continue;
                    };
                    let m = e.metadata()?;
                    if m.is_file()
                        && ordinary(&m)
                        && m.len() == len
                        && m.modified()?
                            .duration_since(UNIX_EPOCH)
                            .ok()
                            .is_some_and(|t| t.as_nanos() == ns)
                    {
                        kept.insert(n.to_owned(), (len, ns));
                    }
                }
                rows = kept;
                if rows.len() >= MAX_STARS {
                    return Err(bad("Unstar a clip before adding more favorites."));
                }
            }
            rows.insert(name.to_owned(), key) != Some(key)
        } else {
            rows.remove(name).is_some()
        };
        if changed {
            save_rows(&self.root, &rows)?;
        }
        self.rows = rows;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "replay-favorites-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn clip(&self, name: &str, data: &[u8]) -> Clip {
            let path = self.0.join(name);
            fs::write(&path, data).unwrap();
            let m = path.metadata().unwrap();
            Clip {
                path,
                bytes: m.len(),
                modified: m.modified().ok(),
            }
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            if let Ok(files) = self.0.read_dir() {
                for f in files.flatten() {
                    if f.file_type().is_ok_and(|t| t.is_file()) {
                        let _ = fs::remove_file(f.path());
                    }
                }
            }
            let _ = fs::remove_dir(&self.0);
        }
    }
    #[test]
    fn merge_across_windows_preserve_clips_and_reject_stale_selection() -> io::Result<()> {
        let dir = Tmp::new();
        let a = dir.clip("One shot ★.MP4", b"opaque synthetic bytes");
        let b = dir.clip("two.mp4", b"second fixture");
        let proof = dir.0.join("proof.rcsp");
        fs::write(&proof, b"placeholder sidecar")?;
        let mut first = Favorites::load(&dir.0)?;
        let mut second = Favorites::load(&dir.0)?;
        assert!(!dir.0.join(STORE).exists() && !dir.0.join(LOCK).exists());
        first.set(&a, true)?;
        second.set(&b, true)?;
        let both = Favorites::load(&dir.0)?;
        assert!(both.contains(&a) && both.contains(&b));
        first.set(&a, false)?;
        assert!(!first.contains(&a) && first.contains(&b));
        assert_eq!(fs::read(&a.path)?, b"opaque synthetic bytes");
        assert_eq!(fs::read(&proof)?, b"placeholder sidecar");
        let lock = local_open().write(true).open(dir.0.join(LOCK))?;
        lock.try_lock().unwrap();
        assert!(first.set(&b, false).is_err());
        drop(lock);
        assert!(Favorites::load(&dir.0)?.contains(&b));
        let new_b = dir.clip("two.mp4", b"replaced fixture: new length");
        assert!(!first.contains(&new_b));
        assert!(first.set(&b, true).is_err());
        first.set(&new_b, true)?;
        assert!(Favorites::load(&dir.0)?.contains(&new_b));
        assert_eq!(super::super::scan(&dir.0)?.len(), 2);
        Ok(())
    }
    #[test]
    fn reject_corruption_and_cross_library_without_overwriting() -> io::Result<()> {
        let dir = Tmp::new();
        let other = Tmp::new();
        let ours = dir.clip("one.mp4", b"ours");
        let theirs = other.clip("one.mp4", b"not ours");
        let mut stars = Favorites::load(&dir.0)?;
        assert!(!stars.contains(&theirs));
        assert!(stars.set(&theirs, true).is_err());
        let store = dir.0.join(STORE);
        for text in [
            String::from("other app metadata"),
            format!("{MAGIC}1\t0\t../wrong.mp4\n"),
            format!("{MAGIC}1\t0\tx.mp4\n1\t1\tx.mp4\n"),
            "x".repeat(MAX_BYTES as usize + 1),
        ] {
            fs::write(&store, &text)?;
            assert!(Favorites::load(&dir.0).is_err() && stars.set(&ours, true).is_err());
            assert_eq!(fs::read(&store)?, text.as_bytes());
        }
        Ok(())
    }
    #[test]
    fn at_capacity_only_absent_stars_can_be_reclaimed() -> io::Result<()> {
        let dir = Tmp::new();
        let extra = dir.clip("next.mp4", b"next");
        let mut rows = Rows::new();
        for n in 0..MAX_STARS {
            let name = format!("clip{n}.mp4");
            let c = dir.clip(&name, b"f");
            rows.insert(name, stamp(&c).unwrap());
        }
        save_rows(&dir.0, &rows)?;
        let mut f = Favorites::load(&dir.0)?;
        assert!(f.set(&extra, true).is_err());
        assert_eq!(load_rows(&dir.0)?.len(), MAX_STARS);
        fs::remove_file(dir.0.join("clip0.mp4"))?;
        f.set(&extra, true)?;
        assert!(f.contains(&extra));
        assert_eq!(f.rows.len(), MAX_STARS);
        assert!(!f.rows.contains_key("clip0.mp4"));
        Ok(())
    }
}
