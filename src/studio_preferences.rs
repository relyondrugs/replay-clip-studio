//! Persist only explicit Replay Studio preferences, never selected sources or audio devices.
use crate::{
    hotkey::{Binding, CTRL, SHIFT},
    live_window::VideoOptions,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub binding: Binding,
    pub video: VideoOptions,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            binding: Binding {
                modifiers: CTRL | SHIFT,
                vk: 0x78,
            },
            video: VideoOptions::default(),
        }
    }
}
impl Preferences {
    fn validate(self) -> io::Result<Self> {
        self.binding.validate()?;
        self.video.validate()?;
        Ok(self)
    }
    fn decode(text: &str) -> io::Result<Self> {
        let bad = || io::Error::other("Invalid Replay Clip Studio settings.");
        let mut vals = [None; 4];
        for line in text.lines() {
            let (name, val) = line.split_once('=').ok_or_else(bad)?;
            let i = match name {
                "modifiers" => 0,
                "key" => 1,
                "fps" => 2,
                "replay_ms" => 3,
                _ => continue, // from a newer version; the rest still counts
            };
            if vals[i].is_some() {
                return Err(bad());
            }
            vals[i] = Some(val.parse::<u32>().map_err(|_| bad())?);
        }
        Self {
            binding: Binding {
                modifiers: vals[0].ok_or_else(bad)?,
                vk: vals[1].ok_or_else(bad)?,
            },
            video: VideoOptions {
                fps: vals[2].ok_or_else(bad)?,
                replay_ms: u64::from(vals[3].ok_or_else(bad)?),
            },
        }
        .validate()
    }
    pub fn read(path: &Path) -> io::Result<Self> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        if !metadata.is_file() || metadata.len() > 512 {
            return Err(io::Error::other("Invalid preferences file."));
        }
        let mut text = String::new();
        fs::File::open(path)?.take(513).read_to_string(&mut text)?;
        if text.len() > 512 {
            return Err(io::Error::other("Preferences too large."));
        }
        Self::decode(&text)
    }
    pub fn save(self, path: &Path) -> io::Result<()> {
        self.validate()?;
        if let Ok(m) = fs::symlink_metadata(path) {
            if !m.is_file() {
                return Err(io::Error::other(
                    "Preferences destination is not a regular file.",
                ));
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = path.with_extension(format!("tmp-{}-{stamp}", std::process::id()));
        let f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let result = (|| -> io::Result<()> {
            let mut f = f;
            write!(
                f,
                "modifiers={}\nkey={}\nfps={}\nreplay_ms={}\n",
                self.binding.modifiers, self.binding.vk, self.video.fps, self.video.replay_ms
            )?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_and_reject_ambiguous() {
        assert_eq!(
            Preferences::decode("modifiers=6\nkey=120\nfps=60\nreplay_ms=15000")
                .unwrap()
                .video
                .fps,
            60
        );
        assert!(Preferences::decode("modifiers=6\nkey=123\nfps=60\nreplay_ms=15000").is_err());
        assert!(
            Preferences::decode("modifiers=6\nkey=120\nfps=60\nreplay_ms=15000\nkey=121").is_err()
        );
        let newer = "modifiers=6\nkey=120\nlater=blue\nfps=30\nreplay_ms=15000";
        assert_eq!(Preferences::decode(newer).unwrap().video.fps, 30);
    }

    #[test]
    fn save_read_replace_only_isolated_settings() {
        let base = std::env::temp_dir().join(format!(
            "ReplayPreferences-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&base).unwrap();
        let file = base.join("prefs.txt");
        let first = Preferences::default();
        let next = Preferences {
            video: VideoOptions {
                fps: 60,
                replay_ms: 15_000,
            },
            ..first
        };
        assert_eq!(Preferences::read(&file).unwrap(), first);
        first.save(&file).unwrap();
        assert_eq!(Preferences::read(&file).unwrap(), first);
        next.save(&file).unwrap();
        assert_eq!(Preferences::read(&file).unwrap(), next);
        fs::remove_file(&file).unwrap();
        fs::remove_dir(&base).unwrap();
    }
}
