//! Local clip discovery. Browsing does not decode video or start capture.
#[path = "gallery_favorites.rs"]
mod favorites;
pub use favorites::Favorites;
#[path = "gallery_folders.rs"]
mod folders;
pub use folders::Folders;

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Clip {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: Option<SystemTime>,
}

pub fn scan(folder: &Path) -> io::Result<Vec<Clip>> {
    let mut clips = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if !path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|x| x.eq_ignore_ascii_case("mp4"))
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let m = match entry.metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if m.len() != 0 {
            clips.push(Clip {
                path,
                bytes: m.len(),
                modified: m.modified().ok(),
            });
        }
    }
    clips.sort_unstable_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(clips)
}
/// Length of an MP4 from its own header, without starting a decoder. None when the
/// header is missing or unusual.
pub fn clip_length_ms(path: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let end = f.metadata().ok()?.len();
    let (mut at, mut stop) = (0u64, end);
    for _ in 0..256 {
        if at + 8 > stop {
            return None;
        }
        let mut h = [0u8; 16];
        f.seek(SeekFrom::Start(at)).ok()?;
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(h[..4].try_into().unwrap()));
        let mut head = 8;
        if size == 1 {
            f.read_exact(&mut h[8..]).ok()?;
            size = u64::from_be_bytes(h[8..].try_into().unwrap());
            head = 16;
        } else if size == 0 {
            size = stop - at;
        }
        if size < head || size > stop - at {
            return None;
        }
        match &h[4..8] {
            b"moov" => (at, stop) = (at + head, at + size),
            b"mvhd" => {
                let mut b = [0u8; 32];
                f.read_exact(&mut b).ok()?;
                let word = |i: usize| u64::from(u32::from_be_bytes(b[i..i + 4].try_into().unwrap()));
                let (scale, long) = match b[0] {
                    0 => (word(12), word(16)),
                    1 => (word(20), word(24) << 32 | word(28)),
                    _ => return None,
                };
                return (scale > 0 && long > 0)
                    .then(|| (u128::from(long) * 1000 / u128::from(scale)) as u64);
            }
            _ => at += size,
        }
    }
    None
}
#[cfg(test)]
mod tests {
    #[test]
    fn length_comes_from_the_header_and_damage_is_refused() {
        let p = std::env::temp_dir().join(format!("replay-length-{}.mp4", std::process::id()));
        let part = |name: &[u8], body: &[u8]| {
            let mut v = (body.len() as u32 + 8).to_be_bytes().to_vec();
            v.extend(name);
            v.extend(body);
            v
        };
        let mut head = vec![0u8; 100];
        head[12..16].copy_from_slice(&600u32.to_be_bytes());
        head[16..20].copy_from_slice(&9000u32.to_be_bytes());
        let mut file = part(b"ftyp", b"isom");
        file.extend(part(b"mdat", &[7; 50]));
        file.extend(part(b"moov", &part(b"mvhd", &head)));
        std::fs::write(&p, &file).unwrap();
        assert_eq!(super::clip_length_ms(&p), Some(15_000));
        std::fs::write(&p, &file[..80]).unwrap();
        assert_eq!(super::clip_length_ms(&p), None);
        std::fs::remove_file(p).unwrap();
    }
    use super::*;
    #[test]
    fn ignores_unpublished_empty_and_unrelated_entries() {
        let root = std::env::temp_dir().join(
            format!(
                "replay-gallery-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            )
            .replace(['(', ')'], "_"),
        );
        fs::create_dir(&root).unwrap();
        for (name, data) in [
            ("replay.MP4", &b"fixture"[..]),
            ("empty.mp4", &b""[..]),
            ("saving.mp4.part", &b"temp"[..]),
            ("notes.txt", &b"note"[..]),
        ] {
            fs::write(root.join(name), data).unwrap();
        }
        fs::create_dir(root.join("folder.mp4")).unwrap();
        let list = scan(&root).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path.file_name().unwrap(), "replay.MP4");
        assert_eq!(list[0].bytes, 7);
        for name in ["replay.MP4", "empty.mp4", "saving.mp4.part", "notes.txt"] {
            fs::remove_file(root.join(name)).unwrap();
        }
        fs::remove_dir(root.join("folder.mp4")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
