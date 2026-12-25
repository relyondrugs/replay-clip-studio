//! Windows-only replay worker. Only the explicitly selected capture target may supply frames.
use crate::display_targets::DisplayTarget;
use crate::{
    Replay, Segment, ts_segments::TsSegments, window_identity::PinnedWindowIdentity,
    window_targets::WindowTarget,
};
use std::{
    io::{self, BufReader},
    os::windows::process::CommandExt,
    process::{Child, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInput {
    pub label: String,
    device: String,
}
pub fn camera_inputs() -> io::Result<Vec<CameraInput>> {
    // Match DirectShow alternative names, never a possibly duplicated friendly name.
    let output = crate::tools::command("ffmpeg")
        .creation_flags(CREATE_NO_WINDOW)
        .env_remove("FFREPORT")
        .args([
            "-nostdin",
            "-hide_banner",
            "-list_devices",
            "true",
            "-f",
            "dshow",
            "-i",
            "dummy",
        ])
        .output()?;
    let mut rows = Vec::new();
    let mut label = None;
    for line in String::from_utf8_lossy(&output.stderr).lines() {
        if line.ends_with("(video)") {
            label = line.split('"').nth(1).map(str::to_owned);
        } else if line.contains("Alternative name") {
            if let (Some(label), Some(device)) = (label.take(), line.split('"').nth(1)) {
                if device.starts_with("@device_") && !device.contains(':') {
                    rows.push(CameraInput {
                        label,
                        device: device.to_owned(),
                    });
                }
            }
        } else {
            label = None;
        }
    }
    Ok(rows)
}
enum CapturePin {
    Window(PinnedWindowIdentity),
    Display(DisplayTarget),
    Camera,
}
impl CapturePin {
    fn is_valid(&self) -> bool {
        match self {
            Self::Window(w) => w.is_valid(),
            Self::Display(d) => d.is_valid(),
            // DirectShow owns the exact opened device. EOF or frame timeout revokes it.
            Self::Camera => true,
        }
    }
    fn revalidate(&self) -> io::Result<()> {
        match self {
            Self::Window(w) => w.revalidate(),
            _ if self.is_valid() => Ok(()),
            _ => Err(io::Error::other("Capture target disconnected")),
        }
    }
}
const CREATE_NO_WINDOW: u32 = 0x08000000;
const DEFAULT_REPLAY_MS: u64 = 30_000;
// Default capture publishes complete one-second segments. Refuse new saves
// after three seconds without a segment, independently of the startup timeout.
const SAVE_FRESHNESS: Duration = Duration::from_secs(3);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OutputResolution {
    #[default]
    Native,
    P720,
    P1080,
    P1440,
    P2160,
}
impl OutputResolution {
    pub const ALL: [Self; 5] = [
        Self::Native,
        Self::P720,
        Self::P1080,
        Self::P1440,
        Self::P2160,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "2K (1440p)",
            Self::P2160 => "4K (2160p)",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "1440p",
            Self::P2160 => "2160p",
        }
    }
    pub fn parse_key(s: &str) -> Option<Self> {
        match s {
            "native" => Some(Self::Native),
            "720p" => Some(Self::P720),
            "1080p" => Some(Self::P1080),
            "1440p" => Some(Self::P1440),
            "2160p" => Some(Self::P2160),
            _ => None,
        }
    }
    fn capture_size(self) -> (i32, i32) {
        match self {
            Self::Native => (-2, -2),
            Self::P720 => (1280, 720),
            Self::P1080 => (1920, 1080),
            Self::P1440 => (2560, 1440),
            Self::P2160 => (3840, 2160),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeTarget {
    pub resolution: OutputResolution,
    pub bitrate_mbps: u32,
}
impl Default for EncodeTarget {
    fn default() -> Self {
        Self {
            resolution: OutputResolution::Native,
            bitrate_mbps: 8,
        }
    }
}
impl EncodeTarget {
    pub fn validate(self) -> io::Result<()> {
        if !(2..=80).contains(&self.bitrate_mbps) {
            return Err(error("Bitrate must be between 2 and 80 Mbps."));
        }
        Ok(())
    }
}
pub fn build_filter_graph(hwnd: usize, fps: u32, resolution: OutputResolution) -> String {
    // Keep D3D11 surfaces on the GPU through resize and NVENC.
    let (width, height) = resolution.capture_size();
    format!(
        "gfxcapture=hwnd={hwnd}:capture_cursor=0:display_border=1:width={width}:height={height}:resize_mode=scale_aspect:max_framerate={fps},fps={fps}[v]"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoOptions {
    pub fps: u32,
    pub replay_ms: u64,
}
impl Default for VideoOptions {
    fn default() -> Self {
        Self {
            fps: 60,
            replay_ms: DEFAULT_REPLAY_MS,
        }
    }
}
impl VideoOptions {
    pub fn validate(self) -> io::Result<()> {
        if !matches!(self.fps, 30 | 60) || !matches!(self.replay_ms, 15_000 | 30_000 | 60_000) {
            return Err(error("Unsupported frame rate or replay length."));
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub enum LiveStatus {
    Starting,
    Armed(u64),
    Failed(String),
}
struct Shared {
    replay: Replay,
    status: LiveStatus,
    last: Instant,
}
/// A single explicit save request. Retains the current safe snapshot while
/// giving the encoder a short opportunity to finish its current GOP.
pub struct SnapshotRequest {
    data: Arc<Mutex<Shared>>,
    running: Arc<AtomicBool>,
    fallback: Vec<Segment>,
    last_end: u64,
    replay_ms: u64,
}
impl SnapshotRequest {
    pub fn resolve(self) -> Vec<Segment> {
        self.resolve_with_timeout(Duration::from_millis(1600))
    }
    fn resolve_with_timeout(self, timeout: Duration) -> Vec<Segment> {
        let start = Instant::now();
        while self.running.load(Ordering::Acquire) && start.elapsed() < timeout {
            {
                let view = self.data.lock().unwrap();
                if self.running.load(Ordering::Acquire) {
                    if view
                        .replay
                        .last_end_ms()
                        .is_some_and(|end| end > self.last_end)
                    {
                        return view.replay.snapshot(self.replay_ms);
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.fallback
    }
}
/// A cloneable, generation-bound snapshot source for an explicitly armed replay.
#[derive(Clone)]
pub struct SnapshotSource {
    data: Arc<Mutex<Shared>>,
    running: Arc<AtomicBool>,
    pin: Option<Arc<CapturePin>>,
    replay_ms: u64,
}
impl SnapshotSource {
    /// Read during commit, not a blocking capture query. A terminal observation
    /// clears this gate before the old ring is touched or the child is killed.
    pub(crate) fn admitted(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    #[cfg(test)]
    pub(crate) fn synthetic_source(segments: Vec<Segment>) -> Self {
        let mut replay = Replay::new(30_000, 64 << 20);
        for item in segments {
            replay.push(item).unwrap();
        }
        let last = replay.last_end_ms().unwrap_or(0);
        Self {
            data: Arc::new(Mutex::new(Shared {
                replay,
                status: LiveStatus::Armed(last),
                last: Instant::now(),
            })),
            running: Arc::new(AtomicBool::new(true)),
            pin: None,
            replay_ms: 30_000,
        }
    }
    #[cfg(test)]
    pub(crate) fn halt_synthetic(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    pub fn request(&self) -> Option<SnapshotRequest> {
        if !self.admitted() || self.pin.as_ref().is_some_and(|pin| !pin.is_valid()) {
            return None;
        }
        let view = self.data.lock().unwrap();
        if !self.running.load(Ordering::Acquire) || view.last.elapsed() > SAVE_FRESHNESS {
            return None;
        }
        let fallback = view.replay.snapshot(self.replay_ms);
        let last_end = fallback.last()?.end_ms;
        Some(SnapshotRequest {
            data: self.data.clone(),
            running: self.running.clone(),
            fallback,
            last_end,
            replay_ms: self.replay_ms,
        })
    }
}
pub struct LiveReplay {
    options: VideoOptions,
    running: Arc<AtomicBool>,
    pin: Arc<CapturePin>,
    child: Arc<Mutex<Child>>,
    data: Arc<Mutex<Shared>>,
    reader: Option<JoinHandle<()>>,
    monitor: Option<JoinHandle<()>>,
}
fn error(msg: &str) -> io::Error {
    io::Error::other(msg)
}
impl LiveReplay {
    pub fn start(target: WindowTarget) -> io::Result<Self> {
        Self::start_with_options(target, VideoOptions::default())
    }
    pub fn start_with_options(target: WindowTarget, options: VideoOptions) -> io::Result<Self> {
        Self::start_with_encode(target, options, EncodeTarget::default())
    }
    pub fn start_with_encode(
        target: WindowTarget,
        options: VideoOptions,
        encode: EncodeTarget,
    ) -> io::Result<Self> {
        options.validate()?;
        encode.validate()?;
        // Retain the exact selected process object for the lifetime of this worker.
        // A recycled PID cannot be silently treated as the same owner. FFmpeg binds
        // its own WGC item; this does not prove same-process HWND identity.
        let pin = CapturePin::Window(PinnedWindowIdentity::pin(&target)?);
        let graph = build_filter_graph(target.hwnd, options.fps, encode.resolution);
        Self::start_input(pin, options, encode, vec![], graph)
    }
    pub fn start_display(
        target: DisplayTarget,
        options: VideoOptions,
        encode: EncodeTarget,
    ) -> io::Result<Self> {
        if !target.is_valid() {
            return Err(io::Error::other("Display changed. Select it again."));
        }
        let graph = build_filter_graph(0, options.fps, encode.resolution).replacen(
            "hwnd=0:",
            &format!("hmonitor={}:", target.hmonitor),
            1,
        );
        Self::start_input(CapturePin::Display(target), options, encode, vec![], graph)
    }
    pub fn start_camera(
        target: CameraInput,
        options: VideoOptions,
        encode: EncodeTarget,
    ) -> io::Result<Self> {
        if !camera_inputs()?.contains(&target) {
            return Err(io::Error::other("Camera disconnected. Select it again."));
        }
        let (w, h) = encode.resolution.capture_size();
        let scale = if w > 0 {
            format!(
                ",scale={w}:{h}:force_original_aspect_ratio=decrease:force_divisible_by=2,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2"
            )
        } else {
            String::new()
        };
        let graph = format!("[0:v]fps={}{},format=nv12[v]", options.fps, scale);
        Self::start_input(
            CapturePin::Camera,
            options,
            encode,
            vec![
                "-f".into(),
                "dshow".into(),
                "-i".into(),
                format!("video={}", target.device),
            ],
            graph,
        )
    }
    fn start_input(
        pin: CapturePin,
        options: VideoOptions,
        encode: EncodeTarget,
        input: Vec<String>,
        graph: String,
    ) -> io::Result<Self> {
        options.validate()?;
        encode.validate()?;
        let pin = Arc::new(pin);
        let fps = options.fps.to_string();
        let bv = format!("{}M", encode.bitrate_mbps);
        let maxrate = format!("{}M", encode.bitrate_mbps.saturating_mul(2).min(160));
        let mut process=crate::tools::command("ffmpeg").creation_flags(CREATE_NO_WINDOW).env_remove("FFREPORT")
          .args(["-hide_banner","-nostdin","-v","error"]).args(input).args(["-filter_complex",&graph,"-map","[v]","-an","-sn","-dn",
             "-c:v","h264_nvenc","-preset","p4","-rc","vbr","-cq","20","-b:v",&bv,"-maxrate",&maxrate,"-bufsize",&maxrate,
             "-forced-idr","1","-bf","0","-g",&fps,"-force_key_frames","expr:gte(t,n_forced*1)",
             "-f","segment","-segment_time","1","-segment_format","mpegts","-segment_format_options",
             "mpegts_flags=+initial_discontinuity+resend_headers:mpegts_start_pid=256:mpegts_pmt_start_pid=4096",
             "-reset_timestamps","0","-strftime","1","pipe:1"])
          .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        if let Err(e) = pin.revalidate() {
            let _ = process.kill();
            let _ = process.wait();
            return Err(e);
        }
        let pipe = process.stdout.take().expect("stdout requested");
        let running = Arc::new(AtomicBool::new(true));
        let child = Arc::new(Mutex::new(process));
        let data = Arc::new(Mutex::new(Shared {
            replay: Replay::new(options.replay_ms, 64 << 20),
            status: LiveStatus::Starting,
            last: Instant::now(),
        }));
        let (r, d, c) = (running.clone(), data.clone(), child.clone());
        let reader_pin = pin.clone();
        let reader = thread::spawn(move || {
            let result = (|| -> io::Result<()> {
                let mut stream =
                    TsSegments::new(BufReader::new(pipe), options.fps as usize, 8 << 20)?;
                let mut ms = 0;
                while r.load(Ordering::Acquire) {
                    let Some(part) = stream.next_segment()? else {
                        return Err(error("The encoder stopped sending frames."));
                    };
                    if !r.load(Ordering::Acquire) {
                        break;
                    }
                    // Recheck the selection before admitting a newly completed segment.
                    reader_pin.revalidate()?;
                    let mut view = d.lock().unwrap();
                    if !r.load(Ordering::Acquire) {
                        break;
                    }
                    view.replay
                        .push(Segment {
                            start_ms: ms,
                            end_ms: ms + 1000,
                            encoded: part.into(),
                        })
                        .map_err(|e| io::Error::other(format!("Replay segment rejected: {e:?}")))?;
                    ms += 1000;
                    let recent = view.replay.snapshot(options.replay_ms);
                    let held = recent.first().map_or(0, |first| ms - first.start_ms);
                    view.status = LiveStatus::Armed(held);
                    view.last = Instant::now();
                }
                Ok(())
            })();
            if let Err(e) = result {
                fail(&r, &d, &c, e.to_string());
            }
        });
        let (r, d, c) = (running.clone(), data.clone(), child.clone());
        let monitor_pin = pin.clone();
        let monitor = thread::spawn(move || {
            while r.load(Ordering::Acquire) {
                let reason = if !monitor_pin.is_valid() {
                    Some("Capture target was lost.")
                } else if d.lock().unwrap().last.elapsed() > Duration::from_secs(8) {
                    Some("No frames from selected source.")
                } else {
                    None
                };
                if let Some(m) = reason {
                    fail(&r, &d, &c, m.to_owned());
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        Ok(Self {
            options,
            running,
            pin,
            child,
            data,
            reader: Some(reader),
            monitor: Some(monitor),
        })
    }
    pub fn status(&self) -> LiveStatus {
        self.data.lock().unwrap().status.clone()
    }
    pub fn snapshot_source(&self) -> SnapshotSource {
        SnapshotSource {
            data: self.data.clone(),
            running: self.running.clone(),
            pin: Some(self.pin.clone()),
            replay_ms: self.options.replay_ms,
        }
    }
    pub fn request_snapshot(&self) -> Option<SnapshotRequest> {
        self.snapshot_source().request()
    }
    pub fn snapshot(&self) -> Vec<Segment> {
        let view = self.data.lock().unwrap();
        if !self.running.load(Ordering::Acquire) {
            return vec![];
        }
        view.replay.snapshot(self.options.replay_ms)
    }
}
fn fail(r: &AtomicBool, data: &Mutex<Shared>, child: &Mutex<Child>, message: String) {
    if r.swap(false, Ordering::SeqCst) {
        {
            let mut v = data.lock().unwrap();
            v.replay.clear();
            v.status = LiveStatus::Failed(message);
        }
        let _ = child.lock().unwrap().kill();
    }
}
impl Drop for LiveReplay {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.child.lock().unwrap().kill();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
        if let Some(t) = self.monitor.take() {
            let _ = t.join();
        }
        let _ = self.child.lock().unwrap().wait();
    }
}

#[cfg(test)]
mod save_timing_tests {
    use super::*;
    fn part(t: u64) -> Segment {
        Segment {
            start_ms: t,
            end_ms: t + 1000,
            encoded: vec![1u8].into(),
        }
    }
    fn request() -> SnapshotRequest {
        let mut replay = Replay::new(30000, 64);
        replay.push(part(0)).unwrap();
        let fallback = replay.snapshot(30000);
        SnapshotRequest {
            data: Arc::new(Mutex::new(Shared {
                replay,
                status: LiveStatus::Armed(1000),
                last: Instant::now(),
            })),
            running: Arc::new(AtomicBool::new(true)),
            fallback,
            last_end: 1000,
            replay_ms: 30000,
        }
    }
    #[test]
    fn waits_for_recent_completed_segment_and_falls_back_when_stopped() {
        let r = request();
        let d = r.data.clone();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            d.lock().unwrap().replay.push(part(1000)).unwrap();
        });
        assert_eq!(
            r.resolve_with_timeout(Duration::from_millis(600))
                .last()
                .unwrap()
                .end_ms,
            2000
        );
        t.join().unwrap();
        let r = request();
        r.running.store(false, Ordering::Release);
        assert_eq!(
            r.resolve_with_timeout(Duration::from_secs(1))
                .last()
                .unwrap()
                .end_ms,
            1000
        );
    }
    #[test]
    fn new_save_refuses_stale_completed_segments() {
        let source = SnapshotSource::synthetic_source(vec![part(0)]);
        assert!(source.request().is_some());
        source.data.lock().unwrap().last =
            Instant::now() - SAVE_FRESHNESS - Duration::from_millis(1);
        assert!(source.request().is_none());
    }
    #[test]
    fn terminal_source_closes_save_admission() {
        let source = SnapshotSource::synthetic_source(vec![part(0)]);
        assert!(source.admitted());
        let clone = source.clone();
        source.halt_synthetic();
        assert!(!clone.admitted());
        assert!(clone.request().is_none());
    }
    #[test]
    fn stalled_encoder_still_returns_original_complete_clip() {
        let r = request();
        assert_eq!(
            r.resolve_with_timeout(Duration::from_millis(30))
                .last()
                .unwrap()
                .end_ms,
            1000
        );
    }
}
