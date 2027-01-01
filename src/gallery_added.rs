//! Videos the person added to the Library from other folders. They stay where they
//! are; only their places are remembered.
use super::{Clip, container};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const MAGIC: &str = "Replay Clip Studio added videos 1\n";
const MAX: usize = 2000;

pub struct Added {
    file: PathBuf,
    list: Vec<PathBuf>,
}
impl Added {
    pub fn load(file: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => MAGIC.into(),
            Err(e) => return Err(e),
        };
        let body = text.strip_prefix(MAGIC).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "the list could not be read")
        })?;
        let list = body.lines().map(PathBuf::from);
        Ok(Self {
            file: file.to_owned(),
            list: list
                .filter(|p| p.is_absolute() && container(p).is_some())
                .take(MAX)
                .collect(),
        })
    }
    pub fn has(&self, path: &Path) -> bool {
        self.list.iter().any(|p| p == path)
    }
    /// Those that are there right now; one on an unplugged drive comes back by itself.
    pub fn clips(&self) -> Vec<Clip> {
        let one = |p: &PathBuf| {
            let m = fs::metadata(p).ok()?;
            (m.is_file() && m.len() > 0).then(|| Clip {
                path: p.clone(),
                bytes: m.len(),
                modified: m.modified().ok(),
            })
        };
        self.list.iter().filter_map(one).collect()
    }
    /// How many of these were new. `folder` is already in the Library.
    pub fn add(&mut self, paths: &[PathBuf], folder: &Path) -> io::Result<usize> {
        let mut list = self.list.clone();
        for p in paths {
            let p = std::path::absolute(p)?;
            let known = p.parent() == Some(folder)
                && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
            let plain = p.to_str().is_some_and(|s| !s.contains(['\n', '\r']));
            if !known && plain && container(&p).is_some() && p.is_file() && !list.contains(&p) {
                list.push(p);
            }
        }
        if list.len() > MAX {
            return Err(io::Error::other("the Library can hold 2000 added videos"));
        }
        let n = list.len() - self.list.len();
        self.keep(list)?;
        Ok(n)
    }
    pub fn remove(&mut self, path: &Path) -> io::Result<()> {
        let list = self.list.iter().filter(|p| *p != path).cloned().collect();
        self.keep(list)
    }
    pub fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let mut list = self.list.clone();
        for p in list.iter_mut().filter(|p| *p == from) {
            *p = to.to_owned();
        }
        self.keep(list)
    }
    fn keep(&mut self, list: Vec<PathBuf>) -> io::Result<()> {
        if list == self.list {
            return Ok(());
        }
        let mut text = MAGIC.to_owned();
        for p in &list {
            text += p.to_str().unwrap_or_default();
            text.push('\n');
        }
        let tmp = self.file.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &self.file).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        self.list = list;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn added_videos_stay_in_place_and_come_back() {
        let d = std::env::temp_dir().join(format!("replay-added-{}", std::process::id()));
        let lib = d.join("lib");
        fs::create_dir_all(&lib).unwrap();
        let (a, b, c) = (d.join("old é.MKV"), d.join("notes.txt"), lib.join("x.mp4"));
        for p in [&a, &b, &c] {
            fs::write(p, b"x").unwrap();
        }
        let file = d.join("added.txt");
        let mut l = Added::load(&file).unwrap();
        let all = [a.clone(), b, c, d.join("missing.mov"), a.clone()];
        assert_eq!(l.add(&all, &lib).unwrap(), 1);
        assert_eq!(l.add(&all, &lib).unwrap(), 0);
        let again = Added::load(&file).unwrap();
        assert!(again.has(&a) && again.clips().len() == 1);
        // Stars and folders work for it, in the Library folder, not beside the video.
        let clip = &again.clips()[0];
        let mut fav = super::super::Favorites::load(&lib).unwrap();
        fav.set(clip, true).unwrap();
        assert!(super::super::Favorites::load(&lib).unwrap().contains(clip));
        let mut fs2 = super::super::Folders::load(&lib).unwrap();
        fs2.create("Old").unwrap();
        fs2.assign(clip, Some("Old")).unwrap();
        let fs2 = super::super::Folders::load(&lib).unwrap();
        assert_eq!(fs2.folder_of(clip), Some("Old"));
        assert_eq!(fs::read_dir(&d).unwrap().count(), 4);
        l.remove(&a).unwrap();
        assert!(!Added::load(&file).unwrap().has(&a) && a.is_file());
        fs::write(&file, "something else").unwrap();
        assert!(Added::load(&file).is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
