//! On explicit Save only: attach already-aligned isolated PCM stems to a new MP4.
//! No device I/O, recording, network input, or modification of the source clip.
//! Run on an export worker; samples for all stems begin at the clip's frame zero.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct AlignedStem<'a> {
    pub label: &'a str,
    pub sample_rate: u32,
    pub channels: u16,
    /// PCM16 native integers, interleaved by frame. Each source stays independent.
    pub samples: &'a [i16],
}

const MAX_STEMS: usize = 8;
const MAX_PCM_BYTES: usize = 256 << 20;
const MAX_DURATION: f64 = 180.;
const EPS: f64 = 0.002; // allowance for millisecond media timescale rounding
static SERIAL: AtomicU64 = AtomicU64::new(0);
fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn check(stems: &[AlignedStem<'_>]) -> io::Result<f64> {
    if stems.is_empty() || stems.len() > MAX_STEMS {
        return Err(invalid("Select one to eight audio stems."));
    }
    let mut duration: Option<f64> = None;
    let mut bytes = 0usize;
    for (i, s) in stems.iter().enumerate() {
        if s.label.is_empty()
            || s.label.trim() != s.label
            || s.label.chars().count() > 96
            || s.label.chars().any(char::is_control)
            || stems[..i]
                .iter()
                .any(|old| old.label.to_lowercase() == s.label.to_lowercase())
        {
            return Err(invalid(
                "Give each track a unique, printable label (up to 96 characters).",
            ));
        }
        // The capture API supplies only count, not a speaker map: don't guess
        // a surround channel layout. Mono and stereo layouts are unambiguous.
        if !(8_000..=192_000).contains(&s.sample_rate)
            || !matches!(s.channels, 1 | 2)
            || s.samples.is_empty()
            || !s.samples.len().is_multiple_of(usize::from(s.channels))
        {
            return Err(invalid(
                "Expected complete mono or stereo PCM16 frames at 8-192 kHz.",
            ));
        }
        let frames = s.samples.len() / usize::from(s.channels);
        let seconds = frames as f64 / f64::from(s.sample_rate);
        if seconds > MAX_DURATION || duration.is_some_and(|d| (seconds - d).abs() > EPS) {
            return Err(invalid(
                "Audio stems must describe the same aligned clip interval (up to 180 seconds).",
            ));
        }
        if duration.is_none() {
            duration = Some(seconds);
        }
        bytes = bytes.saturating_add(std::mem::size_of_val(s.samples));
        if bytes > MAX_PCM_BYTES {
            return Err(invalid("Audio snapshot exceeds the 256 MiB export budget."));
        }
    }
    duration.ok_or_else(|| invalid("Missing audio."))
}

// Fixed numeric scratch names. Labels are metadata only, never paths or shell text.
struct Stage(PathBuf);
impl Stage {
    fn new(folder: &Path) -> io::Result<Self> {
        for _ in 0..64 {
            let n = SERIAL.fetch_add(1, Ordering::Relaxed);
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let dir = folder.join(format!(".replay-mux-{}-{t}-{n}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other(
            "Could not reserve export staging directory.",
        ))
    }
    fn part(&self, i: usize) -> PathBuf {
        self.0.join(format!("stem-{i}.pcm"))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        for i in 0..MAX_STEMS {
            let _ = fs::remove_file(self.part(i));
        }
        for f in ["stdout", "stderr", "ready.mp4"] {
            let _ = fs::remove_file(self.0.join(f));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

// Raw selected-source PCM stays in an app-owned user temp subdirectory, not
// in the Library. The final MP4 still stages on the destination volume.
struct PcmScratch {
    dir: PathBuf,
    marker: Option<File>,
}
// On Windows the running owner holds an exclusive marker handle. An old job
// suspended longer than the stale age still cannot be cleaned beneath it.
fn marker_options(create: bool) -> OpenOptions {
    let mut o = OpenOptions::new();
    o.read(true).write(true);
    if create {
        o.create_new(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    o
}
const PCM_MARKER: &[u8] = b"ReplayClipStudio PCM scratch v1";
impl PcmScratch {
    fn new() -> io::Result<Self> {
        let temp = std::env::temp_dir().canonicalize()?;
        let root = temp.join("ReplayClipStudio-PcmScratch");
        match fs::create_dir(&root) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        // Reject substitutions or junctions escaping the current user's temp.
        let real = root.canonicalize()?;
        if real.parent() != Some(temp.as_path()) || !fs::symlink_metadata(&root)?.is_dir() {
            return Err(invalid("Invalid audio scratch folder."));
        }
        // Best-effort bounded cleanup of only marked, old app-owned files.
        // One mux times out in 150s; never touch recent or unmarked folders.
        if let Ok(entries) = fs::read_dir(&real) {
            for entry in entries.take(256).flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if !kind.is_dir() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !name.starts_with("pcm-")
                    || !name[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
                {
                    continue;
                }
                let Ok(path) = entry.path().canonicalize() else {
                    continue;
                };
                if path.parent() != Some(real.as_path()) {
                    continue;
                }
                let marker = path.join("owned");
                let old = fs::metadata(&marker)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|a| a > Duration::from_secs(24 * 60 * 60));
                if old
                    && fs::symlink_metadata(&marker)
                        .is_ok_and(|m| m.is_file() && m.len() == PCM_MARKER.len() as u64)
                {
                    // A live owner or another cleanup holds the exclusive lease.
                    if let Ok(mut lease) = marker_options(false).open(&marker) {
                        let mut marker_bytes = Vec::new();
                        if (&mut lease).take(64).read_to_end(&mut marker_bytes).is_ok()
                            && marker_bytes == PCM_MARKER
                            && Self::clean_stems(&path)
                        {
                            drop(lease);
                            Self::finish_clean(&path);
                        }
                    }
                }
            }
        }
        for _ in 0..32 {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let dir = real.join(format!(
                "pcm-{}-{t}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let mut scratch = Self { dir, marker: None };
                    let mut lease = marker_options(true).open(scratch.dir.join("owned"))?;
                    lease.write_all(PCM_MARKER)?;
                    scratch.marker = Some(lease);
                    return Ok(scratch);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("Could not reserve private audio scratch."))
    }
    fn part(&self, i: usize) -> PathBuf {
        self.dir.join(format!("stem-{i}.pcm"))
    }
    fn clean_stems(dir: &Path) -> bool {
        let mut removed = true;
        for i in 0..MAX_STEMS {
            if let Err(e) = fs::remove_file(dir.join(format!("stem-{i}.pcm"))) {
                if e.kind() != io::ErrorKind::NotFound {
                    removed = false;
                }
            }
        }
        // A locked/undeletable raw stem must retain its ownership marker so a
        // later bounded cleanup can try again; never orphan an unmarked stem.
        removed
    }
    fn finish_clean(dir: &Path) {
        let _ = fs::remove_file(dir.join("owned"));
        let _ = fs::remove_dir(dir);
    }
}
impl Drop for PcmScratch {
    fn drop(&mut self) {
        let removed = Self::clean_stems(&self.dir);
        self.marker.take(); // close lease only once stem cleanup has finished
        if removed {
            Self::finish_clean(&self.dir);
        }
    }
}

fn exec(stage: &Stage, mut cmd: Command, timeout: Duration) -> io::Result<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let stdout = stage.0.join("stdout");
    let stderr = stage.0.join("stderr");
    let mut child = cmd
        .env_remove("FFREPORT")
        .stdin(Stdio::null())
        .stdout(File::create(&stdout)?)
        .stderr(File::create(&stderr)?)
        .spawn()?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(other.err().unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "Media tool timed out.")
                }));
            }
        }
    };
    let result = if status.success() { stdout } else { stderr };
    let mut data = Vec::new();
    File::open(result)?.take(65_537).read_to_end(&mut data)?;
    if data.len() > 65_536 {
        return Err(invalid("Media report is unexpectedly large."));
    }
    let message = String::from_utf8_lossy(&data).trim().to_owned();
    if status.success() {
        Ok(message)
    } else {
        Err(io::Error::other(format!(
            "Media tool failed ({status}): {message}"
        )))
    }
}

#[derive(Debug, Default)]
struct Stream {
    kind: String,
    codec: String,
    label: String,
    start: Option<f64>,
    duration: Option<f64>,
}
fn probe(stage: &Stage, path: &Path) -> io::Result<Vec<Stream>> {
    let mut cmd = crate::tools::command("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-f",
        "mov",
        "-enable_drefs",
        "0",
        "-show_entries",
        "stream=codec_type,codec_name,start_time,duration:stream_tags=handler_name",
        "-of",
        "default=noprint_wrappers=0",
        "-i",
    ])
    .arg(path);
    let data = exec(stage, cmd, Duration::from_secs(15))?;
    let mut out = Vec::new();
    let mut current = None;
    for l in data.lines() {
        match l {
            "[STREAM]" => current = Some(Stream::default()),
            "[/STREAM]" => {
                if let Some(s) = current.take() {
                    out.push(s);
                }
            }
            _ => {
                if let (Some(s), Some((k, v))) = (&mut current, l.split_once('=')) {
                    match k {
                        "codec_type" => s.kind = v.into(),
                        "codec_name" => s.codec = v.into(),
                        "TAG:handler_name" => s.label = v.into(),
                        "start_time" => s.start = v.parse().ok(),
                        "duration" => s.duration = v.parse().ok(),
                        _ => {}
                    }
                }
            }
        }
    }
    Ok(out)
}
fn aligned(s: &Stream, d: f64) -> bool {
    s.start.is_some_and(|n| n.abs() <= EPS) && s.duration.is_some_and(|n| (n - d).abs() <= EPS)
}

fn write_pcm(path: &Path, samples: &[i16]) -> io::Result<()> {
    let file = OpenOptions::new().create_new(true).write(true).open(path)?;
    let mut w = BufWriter::new(file);
    let mut block = [0_u8; 16_384];
    for chunk in samples.chunks(block.len() / 2) {
        for (dst, value) in block.chunks_exact_mut(2).zip(chunk) {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        w.write_all(&block[..2 * chunk.len()])?;
    }
    w.flush()
}

#[cfg(windows)]
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(src: *const u16, dst: *const u16) -> i32;
    }
    let a: Vec<_> = src.as_os_str().encode_wide().chain([0]).collect();
    let b: Vec<_> = dst.as_os_str().encode_wide().chain([0]).collect();
    // Unlike ordinary rename, MoveFileW never replaces an existing target.
    if unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
#[cfg(not(windows))]
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    fs::hard_link(src, dst)
}

/// Input is an app-owned zero-origin video-only MP4; prealigned PCM must match
/// its duration. A new local MP4 is published only after its tracks are checked.
/// There is no combined mix: players commonly select the first track by default.
pub fn mux_video_stems(video: &Path, stems: &[AlignedStem<'_>], output: &Path) -> io::Result<()> {
    let duration = check(stems)?;
    let name = output
        .file_name()
        .ok_or_else(|| invalid("Expected a new .mp4 output path."))?;
    if !output
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
    {
        return Err(invalid("Output must be a new .mp4 file."));
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let dst = parent.join(name);
    if dst.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Refusing to overwrite a clip.",
        ));
    }
    let video = video.canonicalize()?;
    if !video.is_file() {
        return Err(invalid("Expected a local video file."));
    }
    let stage = Stage::new(&parent)?;
    let old = probe(&stage, &video)?;
    if old.len() != 1 || old[0].kind != "video" || !aligned(&old[0], duration) {
        return Err(invalid(
            "Expected one zero-origin video stream matching the aligned audio duration; the source was not changed.",
        ));
    }
    let mut cmd = crate::tools::command("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-nostdin",
        "-nostats",
        "-hide_banner",
        "-xerror",
        "-n",
        "-protocol_whitelist",
        "file",
        "-f",
        "mov",
        "-enable_drefs",
        "0",
        "-i",
    ])
    .arg(&video);
    let scratch = PcmScratch::new()?;
    for (i, s) in stems.iter().enumerate() {
        let path = scratch.part(i);
        write_pcm(&path, s.samples)?;
        cmd.args([
            "-protocol_whitelist",
            "file",
            "-f",
            "s16le",
            "-ar",
            &s.sample_rate.to_string(),
            "-ac",
            &s.channels.to_string(),
            "-i",
        ])
        .arg(&path);
    }
    cmd.args([
        "-map",
        "0:v:0",
        "-c:v",
        "copy",
        "-c:a",
        "aac",
        "-aac_coder",
        "fast",
        "-ar:a",
        "48000",
        "-b:a",
        "160k",
        "-map_chapters",
        "-1",
    ]);
    for (i, s) in stems.iter().enumerate() {
        cmd.args([
            "-map",
            &format!("{}:a:0", i + 1),
            &format!("-metadata:s:a:{i}"),
            &format!("handler_name={}", s.label),
            &format!("-metadata:s:a:{i}"),
            &format!("title={}", s.label),
            &format!("-disposition:a:{i}"),
            if i == 0 { "default" } else { "0" },
        ]);
    }
    let ready = stage.0.join("ready.mp4");
    cmd.args(["-movflags", "+faststart", "-f", "mp4"])
        .arg(&ready);
    exec(&stage, cmd, Duration::from_secs(150))?;
    let new = probe(&stage, &ready)?;
    if new.len() != 1 + stems.len()
        || new[0].kind != "video"
        || new[0].codec != old[0].codec
        || !aligned(&new[0], duration)
        || !new[1..].iter().zip(stems).all(|(o, s)| {
            o.kind == "audio" && o.codec == "aac" && o.label == s.label && aligned(o, duration)
        })
    {
        return Err(io::Error::other(
            "Output track verification failed; no clip was published.",
        ));
    }
    publish(&ready, &dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_gaps_labels_and_ambiguous_layouts_before_io() {
        let pcm = vec![0; 48_000];
        let s = AlignedStem {
            label: "Game",
            sample_rate: 48_000,
            channels: 1,
            samples: &pcm,
        };
        assert!(
            check(&[
                s,
                AlignedStem {
                    label: "Chat",
                    samples: &pcm[..24000],
                    ..s
                }
            ])
            .is_err()
        );
        assert!(check(&[s, AlignedStem { label: "game", ..s }]).is_err());
        assert!(check(&[AlignedStem { channels: 8, ..s }]).is_err());
        assert!(check(&[AlignedStem { label: "", ..s }]).is_err());
    }
    #[test]
    fn no_clobber_even_if_another_writer_published_first() -> io::Result<()> {
        let work = Stage::new(&std::env::temp_dir())?;
        let a = work.0.join("ready.mp4");
        let b = work.0.join("stdout");
        fs::write(&a, b"new")?;
        fs::write(&b, b"existing")?;
        assert!(publish(&a, &b).is_err());
        assert_eq!(fs::read(&b)?, b"existing");
        Ok(())
    }
}

// Explicit test: rustc --test ... ; run with --ignored when FFmpeg is installed.
#[cfg(test)]
mod fixture {
    use super::*;
    use std::process::Output;

    fn run(args: &mut Command) -> Output {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            args.creation_flags(0x08000000);
        }
        let out = args
            .env_remove("FFREPORT")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn ff() -> Command {
        let mut c = crate::tools::command("ffmpeg");
        c.args(["-v", "error", "-nostdin", "-n"]);
        c
    }
    fn video_bytes(path: &Path) -> Vec<u8> {
        run(ff()
            .arg("-i")
            .arg(path)
            .args(["-map", "0:v:0", "-c:v", "copy", "-f", "h264", "pipe:1"]))
        .stdout
    }
    #[test]
    #[ignore = "requires local FFmpeg and ffprobe; synthetic inputs only"]
    fn distinct_tones_and_an_unchanged_video_roundtrip() -> io::Result<()> {
        let a = Stage::new(&std::env::temp_dir())?;
        let b = Stage::new(&std::env::temp_dir())?;
        let input = a.0.join("ready.mp4");
        let output = b.0.join("ready.mp4");
        run(ff()
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x90:rate=30:duration=2",
                "-an",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&input));
        let original = fs::read(&input)?;
        let rates = [48_000u32, 44_100, 48_000];
        let channels = [2u16, 1, 1];
        let hz = [300., 600., 900.];
        let labels = ["Game", "Chat", "Mic"];
        let pcm: Vec<Vec<i16>> = (0..3)
            .map(|i| {
                (0..2 * rates[i])
                    .flat_map(|frame| {
                        let v = (9000.
                            * (f64::from(frame) * std::f64::consts::TAU * hz[i]
                                / f64::from(rates[i]))
                            .sin()) as i16;
                        std::iter::repeat_n(v, channels[i] as usize)
                    })
                    .collect()
            })
            .collect();
        let stems: Vec<_> = (0..3)
            .map(|i| AlignedStem {
                label: labels[i],
                sample_rate: rates[i],
                channels: channels[i],
                samples: &pcm[i],
            })
            .collect();
        mux_video_stems(&input, &stems, &output)?;
        assert_eq!(
            video_bytes(&input),
            video_bytes(&output),
            "video bitstream changed"
        );
        assert_eq!(original, fs::read(&input)?, "source container modified");
        let report = probe(&b, &output)?;
        assert_eq!(
            report
                .iter()
                .skip(1)
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            labels
        );
        for (i, &freq) in hz.iter().enumerate() {
            let data = run(ff().arg("-i").arg(&output).args([
                "-map",
                &format!("0:a:{i}"),
                "-ac",
                "1",
                "-ar",
                "48000",
                "-f",
                "s16le",
                "pipe:1",
            ]))
            .stdout;
            let samples: Vec<i16> = data
                .chunks_exact(2)
                .map(|p| i16::from_le_bytes([p[0], p[1]]))
                .collect();
            // Skip AAC framing at edges. Frequency proves the named stems were not mixed/swapped.
            let slice = &samples[2400..45600];
            let crossings = slice.windows(2).filter(|p| p[0] < 0 && p[1] >= 0).count();
            assert!((crossings as f64 * 48000. / slice.len() as f64 - freq).abs() < 3.);
        }
        let before = fs::read(&output)?;
        assert_eq!(
            mux_video_stems(&input, &stems, &output).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(before, fs::read(&output)?);
        Ok(())
    }
}
