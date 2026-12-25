//! Explicit-save MPEG-TS -> MP4 stream copy. Run on an export worker.
//! Input is an already pinned snapshot from ONE source generation: every chunk
//! starts at an IDR, uses the same streams/codec setup and is completely encoded.
//! The ring/host owns source selection and discards stale callbacks.
use crate::Segment;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static SERIAL: AtomicU64 = AtomicU64::new(0);
fn id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!(
        "{ms}-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}

// create_dir is exclusive; only delete explicitly named files within OUR staging dir.
struct Stage {
    dir: PathBuf,
    chunks: usize,
}
impl Stage {
    fn create(folder: &Path) -> io::Result<Self> {
        for _ in 0..32 {
            let dir = folder.join(format!(".replay-save-{}", id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir, chunks: 0 }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot allocate export staging directory",
        ))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        for i in 0..self.chunks {
            let _ = fs::remove_file(self.dir.join(format!("s{i}.ts")));
        }
        for name in ["segments.ffconcat", "ffmpeg.log", "ready.mp4"] {
            let _ = fs::remove_file(self.dir.join(name));
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(windows)]
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(existing: *const u16, new: *const u16) -> i32;
    }
    let src: Vec<_> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst: Vec<_> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    // Same filesystem. Unlike Rust's fs::rename on Windows, MoveFileW never
    // replaces an existing destination. Both paths stay alive and NUL-terminated.
    if unsafe { MoveFileW(src.as_ptr(), dst.as_ptr()) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
#[cfg(not(windows))]
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    fs::hard_link(src, dst)
}

/// Atomic/no-replace publication on the existing destination volume.
/// Used for explicitly generated local stage files; never overwrite a clip.
pub fn publish_new_file(src: &Path, dst: &Path) -> io::Result<()> {
    publish(src, dst)
}

fn check(segments: &[Segment]) -> io::Result<()> {
    if segments.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no completed replay segment",
        ));
    }
    let mut end = None;
    for s in segments {
        let bytes = s.encoded.as_ref();
        if s.end_ms <= s.start_ms
            || end.is_some_and(|prior| prior != s.start_ms)
            || bytes.len() < 188
            || bytes.len() % 188 != 0
            || !bytes.chunks_exact(188).take(3).all(|p| p[0] == 0x47)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected contiguous timed segments of packet-aligned MPEG-TS",
            ));
        }
        end = Some(s.end_ms);
    }
    Ok(())
}

fn remux(dir: &Path) -> io::Result<()> {
    let logpath = dir.join("ffmpeg.log");
    let mut cmd = crate::tools::command("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .current_dir(dir)
        .args([
            "-hide_banner",
            "-nostdin",
            "-nostats",
            "-loglevel",
            "error",
            "-xerror",
            "-n",
            "-protocol_whitelist",
            "file",
            "-f",
            "concat",
            "-safe",
            "1",
            "-i",
            "segments.ffconcat",
            "-map",
            "0:v:0",
            "-map",
            "0:a?",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            "ready.mp4",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(File::create(&logpath)?)
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() < Duration::from_secs(180) => {
                std::thread::sleep(Duration::from_millis(25))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result.err().unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "FFmpeg export timed out")
                }));
            }
        }
    };
    if !status.success() {
        let mut log = File::open(logpath)?;
        let tail = log.metadata()?.len().saturating_sub(2048);
        log.seek(SeekFrom::Start(tail))?;
        let mut bytes = Vec::new();
        log.take(2048).read_to_end(&mut bytes)?;
        return Err(io::Error::other(format!(
            "FFmpeg export {status}: {}",
            String::from_utf8_lossy(&bytes).trim()
        )));
    }
    if fs::metadata(dir.join("ready.mp4"))?.len() < 100 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FFmpeg produced no usable MP4",
        ));
    }
    Ok(())
}

/// Create the selected Library folder on the first explicit save.
pub fn save_new(segments: &[Segment], folder: &Path) -> io::Result<PathBuf> {
    check(segments)?;
    fs::create_dir_all(folder)?;
    save_mp4(segments, folder)
}

/// Save to a new uniquely named MP4 inside an existing folder. Does not transcode,
/// overwrite media, capture from any device or expose a partial clip to the gallery.
pub fn save_mp4(segments: &[Segment], folder: &Path) -> io::Result<PathBuf> {
    check(segments)?;
    // Canonicalize before creating staging: later commands change their own cwd.
    let folder = folder.canonicalize()?;
    let mut stage = Stage::create(&folder)?;
    {
        let mut manifest = io::BufWriter::new(File::create(stage.dir.join("segments.ffconcat"))?);
        writeln!(manifest, "ffconcat version 1.0")?;
        for (i, s) in segments.iter().enumerate() {
            let name = format!("s{i}.ts");
            stage.chunks = i + 1;
            fs::write(stage.dir.join(&name), &*s.encoded)?;
            let delta = s.end_ms - s.start_ms;
            writeln!(
                manifest,
                "file '{name}'\nduration {}.{:03}",
                delta / 1000,
                delta % 1000
            )?;
        }
        manifest.flush()?;
    }
    remux(&stage.dir)?;
    for _ in 0..32 {
        let final_path = folder.join(format!("Replay-{}.mp4", id()));
        match publish(&stage.dir.join("ready.mp4"), &final_path) {
            Ok(()) => return Ok(final_path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not reserve a unique clip name",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_discontinuities_before_touching_disk() {
        let seg = |n| Segment {
            start_ms: n,
            end_ms: n + 1000,
            encoded: vec![0x47; 188].into(),
        };
        assert_eq!(
            save_mp4(&[seg(0), seg(3000)], Path::new("unused"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
    #[test]
    fn publish_cannot_clobber_an_existing_clip() -> io::Result<()> {
        let stage = Stage::create(&std::env::temp_dir())?;
        let a = stage.dir.join("ready.mp4");
        let b = stage.dir.join("ffmpeg.log");
        fs::write(&a, b"new")?;
        fs::write(&b, b"original")?;
        assert!(publish(&a, &b).is_err());
        assert_eq!(fs::read(b)?, b"original");
        Ok(())
    }
}
