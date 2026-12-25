//! Explicit, one-shot preview of a published local MP4. Call from a worker,
//! never from a UI paint callback. No scanning, cache or persistent process.
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const WIDTH: usize = 320;
const HEIGHT: usize = 180;
#[cfg(test)]
const BYTES: usize = WIDTH * HEIGHT * 4;
const SMALL: (usize, usize) = (WIDTH, HEIGHT);
const TIME_LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct Thumbnail {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "thumbnail timed out")
}

#[cfg(windows)]
pub(crate) fn check_local(path: &Path) -> io::Result<()> {
    use std::path::{Component, Prefix};
    let drive = match path.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
            _ => return Err(invalid("select a local file, not a network or device path")),
        },
        _ => return Err(invalid("expected a local drive path")),
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // Root is a NUL-terminated UTF-16 drive root, live for this call.
    match unsafe { GetDriveTypeW(root.as_ptr()) } {
        2 | 3 | 5 | 6 => Ok(()), // removable, fixed, optical, RAM disk
        _ => Err(invalid("network or unavailable drive")),
    }
}

fn ffmpeg() -> Command {
    let mut cmd = crate::tools::command("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    cmd
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait(); // reap our direct child, also on decode failure
        }
    }
}

/// An explicitly requested seek still. Latest wins; there is at most one active
/// FFmpeg child, one pending request and one ready frame. No idle poll/thread.
/// Keep one controller for the selected clip, and cancel it when that view closes.
#[derive(Default)]
pub struct SeekPreview {
    queue: Arc<Mutex<Queue>>,
    current: Option<Arc<AtomicBool>>,
    serial: u64,
}

type SeekResult = (u64, io::Result<Thumbnail>);
struct SeekRequest {
    id: u64,
    path: PathBuf,
    at_ms: Option<u64>,
    size: (usize, usize),
    cancel: Arc<AtomicBool>,
    notify: Box<dyn FnOnce() + Send>,
}
#[derive(Default)]
struct Queue {
    busy: bool,
    pending: Option<SeekRequest>,
    ready: Option<SeekResult>,
}

impl SeekPreview {
    /// Input time is relative to the selected clip; the exact end clamps to the
    /// final millisecond. notify only requests a repaint; obtain pixels from
    /// try_take, never from a callback holding an old selection.
    pub fn request(
        &mut self,
        path: &Path,
        at_ms: u64,
        duration_ms: u64,
        notify: impl FnOnce() + Send + 'static,
    ) -> io::Result<u64> {
        self.request_sized(path, at_ms, duration_ms, SMALL, notify)
    }
    /// The same at another size, for the Editor's large picture.
    pub fn request_sized(
        &mut self,
        path: &Path,
        at_ms: u64,
        duration_ms: u64,
        size: (usize, usize),
        notify: impl FnOnce() + Send + 'static,
    ) -> io::Result<u64> {
        if !(16..=1920).contains(&size.0) || !(16..=1080).contains(&size.1) {
            return Err(invalid("unsupported picture size"));
        }
        if duration_ms == 0
            || duration_ms
                .checked_mul(10_000)
                .is_none_or(|t| t >= i64::MAX as u64)
        {
            self.cancel();
            return Err(invalid("select a clip with a known duration"));
        }
        self.enqueue(path, Some(at_ms.min(duration_ms - 1)), size, notify)
    }

    /// First-picture Library poster, on the same cancellable queue and FFmpeg
    /// slot as editor seeks. Does not require a duration or start a second worker.
    pub fn request_thumbnail(
        &mut self,
        path: &Path,
        notify: impl FnOnce() + Send + 'static,
    ) -> io::Result<u64> {
        self.enqueue(path, None, SMALL, notify)
    }
    fn enqueue(
        &mut self,
        path: &Path,
        at_ms: Option<u64>,
        size: (usize, usize),
        notify: impl FnOnce() + Send + 'static,
    ) -> io::Result<u64> {
        self.cancel();
        self.serial = self
            .serial
            .checked_add(1)
            .ok_or_else(|| io::Error::other("too many seek requests"))?;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        q.pending = Some(SeekRequest {
            id: self.serial,
            path: path.to_owned(),
            at_ms,
            size,
            cancel: cancel.clone(),
            notify: Box::new(notify),
        });
        if !q.busy {
            q.busy = true;
            let queue = self.queue.clone();
            if let Err(e) = thread::Builder::new()
                .name("clip-seek".into())
                .spawn(move || seek_loop(queue))
            {
                q.busy = false;
                q.pending.take();
                return Err(e);
            }
        }
        self.current = Some(cancel);
        Ok(self.serial)
    }
    /// UI operation: invalidates pending/ready results without waiting for FFmpeg.
    pub fn cancel(&mut self) {
        if let Some(old) = self.current.take() {
            old.store(true, Ordering::Release);
        }
        let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        q.pending.take();
        q.ready.take();
    }
    pub fn try_take(&mut self) -> Option<(u64, io::Result<Thumbnail>)> {
        self.queue
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .ready
            .take()
    }
}
impl Drop for SeekPreview {
    fn drop(&mut self) {
        self.cancel();
    }
}
fn seek_loop(queue: Arc<Mutex<Queue>>) {
    loop {
        let job = {
            let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
            match q.pending.take() {
                Some(job) => job,
                None => {
                    q.busy = false;
                    return;
                }
            }
        };
        let image = decode_at(&job.path, job.at_ms, job.size, TIME_LIMIT, &job.cancel);
        {
            let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
            if job.cancel.load(Ordering::Acquire) {
                continue;
            }
            q.ready = Some((job.id, image));
        }
        // A hostile/panicking repaint callback must not strand the next request.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job.notify));
    }
}

pub fn thumbnail(path: &Path) -> io::Result<Thumbnail> {
    decode(path, TIME_LIMIT)
}

fn decode(path: &Path, limit: Duration) -> io::Result<Thumbnail> {
    decode_at(path, None, SMALL, limit, &AtomicBool::new(false))
}
fn check_job(cancel: &AtomicBool, deadline: Instant) -> io::Result<Duration> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "preview cancelled",
        ));
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timeout());
    }
    Ok(remaining)
}
fn decode_at(
    path: &Path,
    at_ms: Option<u64>,
    size: (usize, usize),
    limit: Duration,
    cancel: &AtomicBool,
) -> io::Result<Thumbnail> {
    let deadline = Instant::now() + limit;
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        return Err(invalid("select an MP4 clip"));
    }
    check_job(cancel, deadline)?;
    let path = std::path::absolute(path)?;
    #[cfg(windows)]
    check_local(&path)?;
    let path = fs::canonicalize(path)?;
    #[cfg(windows)]
    check_local(&path)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // Pin this exact saved local clip during the probe/seek retry; the decoder
    // cannot accidentally reopen a replaced file after a keyframe miss.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let pin = options.open(&path)?;
    let info = pin.metadata()?;
    if !info.is_file() || info.len() == 0 {
        return Err(invalid("select a nonempty regular file"));
    }
    let anchor = at_ms.unwrap_or(0).saturating_sub(1000);
    if let Some(image) = frame_attempt(&path, at_ms, size, anchor, deadline, cancel)? {
        return Ok(image);
    }
    // Rare MP4 DTS-based seek with reordered pictures: a located keyframe can
    // present AFTER the requested time. Never substitute that future picture.
    if anchor > 0 {
        if let Some(image) = frame_attempt(&path, at_ms, size, 0, deadline, cancel)? {
            return Ok(image);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "no video frame displayed at this time",
    ))
}
fn frame_attempt(
    path: &Path,
    at_ms: Option<u64>,
    size: (usize, usize),
    anchor: u64,
    deadline: Instant,
    cancel: &AtomicBool,
) -> io::Result<Option<Thumbnail>> {
    check_job(cancel, deadline)?;
    let mut cmd = ffmpeg();
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-threads",
        "1",
        "-filter_threads",
        "1",
        "-max_alloc",
        "134217728",
        "-protocol_whitelist",
        "file",
        "-f",
        "mov",
        "-enable_drefs",
        "0",
    ]);
    let mut filter = String::new();
    if let Some(ms) = at_ms {
        cmd.args(["-copyts", "-start_at_zero", "-noaccurate_seek"]);
        if anchor > 0 {
            cmd.args(["-ss", &format!("{}.{:03}", anchor / 1000, anchor % 1000)]);
        }
        // Keep only pictures at or BEFORE the cursor. Collapse their PTS, then
        // clock one final held frame. fps keeps two pictures, not the whole GOP.
        // A cloned tail lets the filter flush the last picture even at EOF.
        let end = ms
            .checked_mul(10_000)
            .and_then(|v| v.checked_add(1))
            .ok_or_else(|| invalid("invalid seek"))?;
        filter = format!(
            "settb=1/10000000,trim=end_pts={end},setpts=0,tpad=stop=1:stop_mode=clone,fps=1:start_time=0:round=up:eof_action=pass,"
        );
    }
    let (w, h) = size;
    filter.push_str(&format!("scale={w}:{h}:force_original_aspect_ratio=decrease:force_divisible_by=2:reset_sar=1,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black"));
    let child = cmd
        .arg("-i")
        .arg(path)
        .args([
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-vf",
            &filter,
            "-threads",
            "1",
            "-c:v",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    read_one_frame(child, size, deadline, cancel)
}
fn read_one_frame(
    child: Child,
    size: (usize, usize),
    deadline: Instant,
    cancel: &AtomicBool,
) -> io::Result<Option<Thumbnail>> {
    let bytes_wanted = size.0 * size.1 * 4;
    let mut child = Running(child);
    let stdout = child
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("no thumbnail pipe"))?;
    let (send, recv) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("clip-frame-pipe".into())
        .spawn(move || {
            let mut bytes = Vec::with_capacity(bytes_wanted + 1);
            let result = stdout
                .take((bytes_wanted + 1) as u64)
                .read_to_end(&mut bytes)
                .map(|_| bytes);
            let _ = send.send(result);
        })?;
    let rgba = loop {
        let remain = check_job(cancel, deadline)?;
        match recv.recv_timeout(remain.min(Duration::from_millis(20))) {
            Ok(result) => break result?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("thumbnail reader stopped"));
            }
        }
    };
    loop {
        check_job(cancel, deadline)?;
        if let Some(exit) = child.0.try_wait()? {
            if !exit.success() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FFmpeg could not decode clip",
                ));
            }
            if rgba.is_empty() {
                return Ok(None);
            }
            if rgba.len() != bytes_wanted {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "no complete video frame",
                ));
            }
            return Ok(Some(Thumbnail {
                width: size.0,
                height: size.1,
                rgba,
            }));
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    #[test]
    #[ignore = "cancels a live FFmpeg child that only reads a generated color pattern"]
    fn active_stalled_preview_cancels_and_reaps_its_child() -> io::Result<()> {
        // No filesystem input, recording device, network or player. The first
        // output frame cannot be produced until six wall-clock seconds pass.
        let mut child = ffmpeg()
            .args([
                "-nostdin",
                "-v",
                "error",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "color=blue:s=320x180:r=4:d=8",
                "-an",
                "-vf",
                "select=gte(t\\,6)",
                "-frames:v",
                "1",
                "-threads",
                "1",
                "-c:v",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .spawn()?;
        assert!(child.try_wait()?.is_none());
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let (entered, started) = mpsc::channel();
        let worker = thread::spawn(move || {
            let _ = entered.send(());
            read_one_frame(child, SMALL, Instant::now() + Duration::from_secs(4), &signal)
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        thread::sleep(Duration::from_millis(100));
        let when = Instant::now();
        cancel.store(true, Ordering::Release);
        let failure = worker.join().unwrap().unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::Interrupted);
        assert!(
            when.elapsed() < Duration::from_secs(2),
            "cancel blocked until EOF/normal deadline"
        );
        Ok(())
    }

    #[test]
    #[ignore = "owned five-picture VFR file; no capture, audio or visible player"]
    fn seeks_displayed_frame_and_coalesces_requests() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "replay-vfr-seek-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir)?;
        let file = dir.join("markers.mp4");
        struct Clean(PathBuf, PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
                let _ = fs::remove_dir(&self.1);
            }
        }
        let _cleanup = Clean(file.clone(), dir);
        assert!(
            ffmpeg()
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-n",
                    "-f",
                    "lavfi",
                    "-i",
                    "nullsrc=size=160x90:rate=10:d=2,geq=lum='32+8*N':cb=128:cr=128",
                    "-an",
                    "-vf",
                    "select='eq(n,0)+eq(n,3)+eq(n,10)+eq(n,14)+eq(n,19)'",
                    "-fps_mode:v",
                    "vfr",
                    "-c:v",
                    "libx264",
                    "-threads",
                    "1",
                    "-g",
                    "3",
                    "-bf",
                    "2",
                    "-x264-params",
                    "b-adapt=0:scenecut=0",
                    "-video_track_timescale",
                    "10000000"
                ])
                .arg(&file)
                .status()?
                .success()
        );
        let original = fs::read(&file)?;
        let mut worker = SeekPreview::default();
        let assert_marker = |thumb: Thumbnail, luma: u8| {
            let at = (thumb.height / 2 * thumb.width + thumb.width / 2) * 4;
            let expected = ((luma as f64 - 16.) * 255. / 219.).round() as u8;
            assert_eq!(
                (thumb.width, thumb.height, thumb.rgba.len()),
                (320, 180, BYTES)
            );
            for actual in &thumb.rgba[at..at + 3] {
                assert!(
                    actual.abs_diff(expected) <= 5,
                    "wrong displayed RGB {actual} for source Y={luma} (expected RGB~{expected})"
                );
            }
        };
        // Before/at/after sparse presentation boundaries, inside a long hold,
        // final Out and beyond End. No FPS-based guessed frame number.
        for (ms, y) in [
            (0, 32),
            (299, 32),
            (300, 56),
            (750, 56),
            (999, 56),
            (1000, 112),
            (1399, 112),
            (1400, 144),
            (1899, 144),
            (1900, 184),
            (2000, 184),
            (u64::MAX, 184),
        ] {
            let (done, wait) = mpsc::channel();
            let ticket = worker.request(&file, ms, 2000, move || {
                let _ = done.send(());
            })?;
            wait.recv_timeout(Duration::from_secs(6)).unwrap();
            let (result, thumbnail) = worker.try_take().expect("seek published");
            assert_eq!(result, ticket);
            assert_marker(thumbnail?, y);
            assert!(worker.try_take().is_none());
        }
        let (sent, got) = mpsc::channel();
        let gallery_id = worker.request_thumbnail(&file, move || {
            let _ = sent.send(());
        })?;
        got.recv_timeout(Duration::from_secs(6)).unwrap();
        let (returned, poster) = worker.try_take().unwrap();
        assert_eq!(returned, gallery_id);
        assert_marker(poster?, 32);

        // Hold only a synthetic repaint callback: newer requests replace the
        // single pending slot. We can deterministically prove stale requests
        // neither decode nor publish, without timing assumptions about FFmpeg.
        let (began, waiting) = mpsc::channel();
        let (release, release_wait) = mpsc::channel();
        worker.request(&file, 0, 2000, move || {
            let _ = began.send(());
            let _ = release_wait.recv_timeout(Duration::from_secs(3));
        })?;
        waiting.recv_timeout(Duration::from_secs(6)).unwrap();
        let (stale, stale_wait) = mpsc::channel();
        let old_poster = stale.clone();
        worker.request_thumbnail(&file, move || {
            let _ = old_poster.send(());
        })?;
        for ms in [300, 750, 1000, 1400, 1500] {
            let stale = stale.clone();
            worker.request(&file, ms, 2000, move || {
                let _ = stale.send(());
            })?;
        }
        worker.cancel();
        assert!(worker.try_take().is_none());
        let (done, wait) = mpsc::channel();
        let last = worker.request(&file, 1999, 2000, move || {
            let _ = done.send(());
        })?;
        release.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(6)).unwrap();
        let (returned, image) = worker.try_take().unwrap();
        assert_eq!(last, returned);
        assert_marker(image?, 184);
        assert!(stale_wait.try_recv().is_err());
        assert!(worker.request(&file, 0, 0, || {}).is_err());
        assert_eq!(
            decode_at(&file, Some(0), SMALL, TIME_LIMIT, &AtomicBool::new(true))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(fs::read(&file)?, original);
        Ok(())
    }

    #[test]
    fn rejects_non_clip_without_opening_it() {
        assert_eq!(
            thumbnail(Path::new("example.txt")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    #[test]
    #[ignore = "requires installed FFmpeg; run explicitly on synthetic media"]
    fn synthetic_letterbox_and_failure_cases() -> io::Result<()> {
        let name = format!(
            "replay-thumb-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir)?;
        let file = dir.join("test [clip].mp4");
        let run = (|| -> io::Result<()> {
            let result = ffmpeg()
                .args([
                    "-hide_banner",
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=red:size=100x100:rate=1",
                    "-frames:v",
                    "1",
                    "-c:v",
                    "mpeg4",
                    "-threads",
                    "1",
                    "-y",
                ])
                .arg(&file)
                .status()?;
            assert!(result.success());
            let thumb = thumbnail(&file)?;
            assert_eq!(
                (thumb.width, thumb.height, thumb.rgba.len()),
                (320, 180, BYTES)
            );
            assert_eq!(&thumb.rgba[0..4], &[0, 0, 0, 255]);
            let center = (90 * 320 + 160) * 4;
            assert!(thumb.rgba[center] > 200 && thumb.rgba[center + 1] < 24);
            assert_eq!(
                decode(&file, Duration::ZERO).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
            fs::write(&file, b"not mp4")?;
            assert_eq!(
                thumbnail(&file).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            Ok(())
        })();
        let _ = fs::remove_file(file);
        let _ = fs::remove_dir(dir);
        run
    }
}
