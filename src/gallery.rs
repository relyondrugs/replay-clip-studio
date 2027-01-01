//! Local clip discovery. Browsing does not decode video or start capture.
#[path = "gallery_favorites.rs"]
mod favorites;
pub use favorites::Favorites;
#[path = "gallery_folders.rs"]
mod folders;
pub use folders::Folders;
#[path = "gallery_added.rs"]
mod added;
pub use added::Added;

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

/// The video formats the Library and Editor can open, by file name, and the reader
/// each one needs. Naming the reader keeps playlists and other files out.
pub fn container(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mov" | "m4v" => Some("mov"),
        "mkv" | "webm" => Some("matroska"),
        _ => None,
    }
}
/// What a clip is called in the files that keep stars, folders and games: its file
/// name inside the Library folder, the full path for a video added from elsewhere.
pub fn key_in(folder: &Path, clip: &Path) -> Option<String> {
    if clip.parent() == Some(folder) {
        return clip.file_name()?.to_str().map(str::to_owned);
    }
    (clip.is_absolute() && container(clip).is_some())
        .then(|| clip.to_str().map(str::to_owned))
        .flatten()
}
fn valid_key(s: &str) -> bool {
    let p = Path::new(s);
    let fine = !s.is_empty() && s.len() <= 1020 && !s.chars().any(char::is_control);
    if p.is_absolute() {
        return fine && container(p).is_some();
    }
    fine && s.encode_utf16().count() <= 255
        && !s.contains([':', '/', '\\'])
        && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4"))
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
/// Length of a video from its own header, without starting a decoder. None when the
/// header is missing or unusual.
pub fn clip_length_ms(path: &Path) -> Option<u64> {
    if container(path) == Some("matroska") {
        return matroska_length_ms(path);
    }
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
/// MKV and WebM: Segment, then Info, with the length as a number of time steps.
fn matroska_length_ms(path: &Path) -> Option<u64> {
    use std::io::Read;
    let mut b = Vec::new();
    // Info comes before the pictures; nothing further in is read.
    fs::File::open(path).ok()?.take(1 << 20).read_to_end(&mut b).ok()?;
    // Names keep their length marker, sizes lose it.
    let number = |at: &mut usize, name: bool| -> Option<u64> {
        let first = *b.get(*at)?;
        let n = first.leading_zeros() as usize + 1;
        if n > 8 || (name && n > 4) {
            return None;
        }
        let bytes = b.get(*at..*at + n)?;
        *at += n;
        let all = bytes.iter().fold(0u64, |v, x| v << 8 | u64::from(*x));
        let plain = (1u64 << (7 * n)) - 1;
        Some(match name {
            true => all,
            false if all & plain == plain => u64::MAX, // not known while writing
            false => all & plain,
        })
    };
    let (mut at, mut step, mut long) = (0, 1_000_000u64, None);
    for _ in 0..4096 {
        if long.is_some() && step != 1_000_000 || at >= b.len() {
            break;
        }
        let Some(name) = number(&mut at, true) else { break };
        let Some(size) = number(&mut at, false) else { break };
        match name {
            0x1853_8067 | 0x1549_A966 => continue, // Segment and Info hold the rest
            0x1F43_B675 => break,                  // pictures
            0x2A_D7B1 => {
                step = b.get(at..at + usize::try_from(size).ok()?.min(8))?
                    .iter()
                    .fold(0, |v, x| v << 8 | u64::from(*x));
            }
            0x4489 => {
                long = match size {
                    4 => Some(f64::from(f32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))),
                    8 => Some(f64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?)),
                    _ => return None,
                };
            }
            _ => (),
        }
        at = at.checked_add(usize::try_from(size).ok()?)?;
    }
    let ms = long? * step as f64 / 1e6;
    (ms.is_finite() && ms > 0.0 && ms < 1e11).then_some(ms as u64)
}
#[cfg(test)]
mod tests {
    #[test]
    fn length_of_an_mkv_comes_from_its_header_too() {
        let p = std::env::temp_dir().join(format!("replay-length-{}.mkv", std::process::id()));
        let mut file = vec![0x1A, 0x45, 0xDF, 0xA3, 0x81, 0]; // file header, one byte
        file.extend([0x18, 0x53, 0x80, 0x67, 0x01, 255, 255, 255, 255, 255, 255, 255]);
        file.extend([0xEC, 0x82, 1, 2]); // padding
        file.extend([0x15, 0x49, 0xA9, 0x66, 0x80 + 18]);
        file.extend([0x2A, 0xD7, 0xB1, 0x83, 0x0F, 0x42, 0x40]);
        file.extend([0x44, 0x89, 0x88]);
        file.extend(61_500f64.to_be_bytes());
        file.extend([0x1F, 0x43, 0xB6, 0x75, 0x81, 0]);
        std::fs::write(&p, &file).unwrap();
        assert_eq!(super::clip_length_ms(&p), Some(61_500));
        std::fs::write(&p, &file[..20]).unwrap();
        assert_eq!(super::clip_length_ms(&p), None);
        std::fs::remove_file(p).unwrap();
    }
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
