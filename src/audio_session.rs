//! One explicitly armed capture session, one dedicated WASAPI worker per endpoint.
//! Native start/stop and snapshot copies belong on a background coordinator, not the UI.
//! No device defaults, reconnection, playback, VAD, or cross-device substitution.
#[cfg(feature = "native-app-audio")]
#[path = "audio_process_session.rs"]
pub mod app;
#[cfg(feature = "native-event-audio")]
#[path = "audio_events.rs"]
mod events;
#[path = "audio_levels.rs"]
mod levels;
use crate::{
    audio_devices::AudioDevice,
    audio_mux::AlignedStem,
    audio_replay::{AlignedPcm, AudioReplay, SampleCoverage},
    wasapi_capture::{AudioFormat, AudioPacket, EndpointCapture},
};
pub use levels::{AudioMeters, MeterHealth, RouteLevel};
use levels::{Channel, Collector, MeterClock};
use std::{
    collections::HashSet,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_ROUTES: usize = 8;
const MAX_BUDGET: usize = 256 << 20;
const POLL: Duration = Duration::from_millis(4);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSelection {
    pub device: AudioDevice,
    /// Stable per-session, unique human-facing stem label; never used as a path.
    pub label: String,
}

/// Coverage is descriptive, not a claim that a microphone heard sound.
/// QPC bounds cover valid packets observed, not necessarily uninterrupted signal.
#[derive(Clone, Copy, Debug, Default)]
pub struct Coverage {
    pub first_valid_qpc: Option<u64>,
    pub latest_end_qpc: Option<u64>,
    pub valid_packets: u64,
    pub invalid_timestamps: u64,
    pub discontinuities: u64,
}

pub struct StemSnapshot {
    pub selection: AudioSelection,
    pub pcm: AlignedPcm,
    pub channel_mask: u32,
    pub coverage: Coverage,
    pub sample_coverage: SampleCoverage,
    /// Edges outside the retained observed interval, not transport silence inside it.
    pub unobserved_lead_100ns: u64,
    pub unobserved_tail_100ns: u64,
}

struct SnapshotLease(Arc<AtomicBool>);
impl Drop for SnapshotLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
pub struct AudioSnapshot {
    generation: u64,
    start: u64,
    end: u64,
    stems: Vec<StemSnapshot>,
    _lease: SnapshotLease,
}
impl AudioSnapshot {
    #[cfg(test)]
    pub(crate) fn synthetic(
        generation: u64,
        start: u64,
        end: u64,
        stems: Vec<StemSnapshot>,
    ) -> Self {
        Self {
            generation,
            start,
            end,
            stems,
            _lease: SnapshotLease(Arc::new(AtomicBool::new(true))),
        }
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn interval(&self) -> (u64, u64) {
        (self.start, self.end)
    }
    pub fn tracks(&self) -> &[StemSnapshot] {
        &self.stems
    }
    pub fn aligned_stems(&self) -> Vec<AlignedStem<'_>> {
        self.stems
            .iter()
            .map(|s| AlignedStem {
                label: &s.selection.label,
                sample_rate: s.pcm.sample_rate,
                channels: s.pcm.channels,
                samples: &s.pcm.samples,
            })
            .collect()
    }
}
fn lock<T>(v: &Mutex<T>) -> Result<MutexGuard<'_, T>, String> {
    v.lock()
        .map_err(|_| "audio session worker state was interrupted".to_string())
}
// Same atomic admission token as the binding. Default builds allocate only the
// atomic. Feature builds lazily register a Weak Stop event only on explicit Arm;
// detached meters and old tickets cannot keep a finished session's OS handles.
#[derive(Default)]
struct StopInner {
    stopped: AtomicBool,
    #[cfg(feature = "native-event-audio")]
    event: std::sync::OnceLock<std::sync::Weak<events::Event>>,
}
#[derive(Clone, Default)]
pub(crate) struct CaptureStop(Arc<StopInner>);
impl CaptureStop {
    pub(crate) fn cancelled(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
    }
    pub(crate) fn cancel(&self) {
        self.0.stopped.store(true, Ordering::Release);
        #[cfg(feature = "native-event-audio")]
        if let Some(event) = self.0.event.get().and_then(std::sync::Weak::upgrade) {
            // Request must not block/panic in terminal callbacks. Bounded watchdog
            // also sees the revoked atomic if the OS rejects this signal.
            let _ = event.signal();
        }
    }
}
struct Life {
    stop: CaptureStop,
    may_start: AtomicBool,
    may_read: AtomicBool,
    error: Mutex<Option<String>>,
    reserved: AtomicUsize,
}
impl Life {
    fn fail(&self, why: String) {
        let mut e = self.error.lock().unwrap_or_else(|e| e.into_inner());
        if e.is_none() {
            *e = Some(why);
        }
        self.stop.cancel();
    }
    fn check(&self) -> Result<(), String> {
        if self.stop.cancelled() {
            return Err(lock(&self.error)?
                .clone()
                .unwrap_or_else(|| "audio session stopped".into()));
        }
        Ok(())
    }
}

struct RouteState {
    ring: AudioReplay,
    fmt: AudioFormat,
    stats: Coverage,
    // Tuple order: (device frame, QPC in 100 ns). Device positions only have
    // meaning inside this one explicitly selected stream.
    previous: Option<(u64, u64)>, // EXCLUSIVE device-frame end, prior packet start QPC
    clock_anchor: Option<(u64, u64)>, // start of a bounded rolling comparison window
}
impl RouteState {
    fn append(&mut self, p: &AudioPacket) -> Result<(), String> {
        if p.frames == 0 {
            return Ok(());
        }
        let width = self.fmt.channels as usize;
        if p.samples.len() != p.frames as usize * width {
            return Err("inconsistent packet layout".into());
        }
        if p.discontinuity {
            self.stats.discontinuities = self.stats.discontinuities.saturating_add(1);
        }
        let Some(qpc) = p.qpc_100ns else {
            self.stats.invalid_timestamps = self.stats.invalid_timestamps.saturating_add(1);
            return Ok(());
        };
        const HNS: u64 = 10_000_000;
        let rate = u64::from(self.fmt.sample_rate);
        let frames = u64::from(p.frames);
        let end_frame = p
            .device_frame
            .checked_add(frames)
            .ok_or("audio device position overflow")?;
        let ticks = (frames * HNS).div_ceil(rate);
        let end = qpc.checked_add(ticks).ok_or("audio timestamp overflow")?;
        if self
            .previous
            .is_some_and(|(prev_end, prev_q)| p.device_frame < prev_end || qpc <= prev_q)
        {
            return Err(
                "endpoint clock went backwards or repeated audio frames; re-arm required".into(),
            );
        }
        // QPC remains the placement clock; device position is an independent sanity
        // check, never a replacement timestamp. Missing samples may advance BOTH clocks
        // by the same amount. A flagged discontinuity alone does not prove a clock jump
        // is trustworthy. If QPC alone leaps across an explicitly flagged, >50ms
        // unobserved interval, a quiet loopback can have paused its sample counter:
        // start a new clock comparison segment; the ring still marks the hole missing.
        let visible_pause = p.discontinuity
            && self.previous.is_some_and(|(prev_end, _)| {
                let edge = self.stats.latest_end_qpc.unwrap_or(qpc);
                let qgap = qpc.saturating_sub(edge);
                u128::from(qgap) * u128::from(rate)
                    > u128::from(p.device_frame - prev_end) * u128::from(HNS)
                        + u128::from(500_000u64 * rate)
            });
        let mut next_anchor = self.clock_anchor;
        if let Some((dev0, q0)) = self.clock_anchor.filter(|_| !visible_pause) {
            let q_elapsed = qpc - q0;
            let claimed = u128::from(q_elapsed) * u128::from(rate);
            let native = u128::from(p.device_frame - dev0) * u128::from(HNS);
            // Product comparison avoids floating-point drift. Policy (not a driver
            // specification): tolerate 8ms packet jitter plus 2,000 ppm over each
            // at-most-5s comparison segment. Reset *after* validating its last edge,
            // so hours of prior healthy operation do not mask a sudden shift.
            let allowance = u128::from(80_000u64 * rate) + native / 500;
            if claimed.abs_diff(native) > allowance {
                return Err(
                    "endpoint sample position and QPC timing disagree; re-arm required".into(),
                );
            }
            if q_elapsed >= 5 * HNS {
                next_anchor = Some((p.device_frame, qpc));
            }
        } else {
            next_anchor = Some((p.device_frame, qpc));
        }
        if p.silent {
            self.ring.push_silence(qpc, p.frames)
        } else {
            self.ring.push(qpc, &p.samples)
        }
        .map_err(|e| e.to_string())?;
        self.previous = Some((end_frame, qpc));
        self.clock_anchor = next_anchor;
        self.stats.first_valid_qpc.get_or_insert(qpc);
        self.stats.latest_end_qpc = Some(end.max(self.stats.latest_end_qpc.unwrap_or(0)));
        self.stats.valid_packets = self.stats.valid_packets.saturating_add(1);
        Ok(())
    }
}
trait Source {
    fn begin(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn idle(&self, levels: &mut Collector) -> Result<(), String> {
        levels.idle();
        thread::park_timeout(POLL);
        Ok(())
    }
    fn fmt(&self) -> AudioFormat;
    fn packet(&mut self, scratch: &mut Vec<i16>) -> Result<Option<AudioPacket>, String>;
}
impl Source for EndpointCapture {
    fn begin(&mut self) -> Result<(), String> {
        EndpointCapture::begin(self)
    }
    fn fmt(&self) -> AudioFormat {
        self.format()
    }
    fn packet(&mut self, scratch: &mut Vec<i16>) -> Result<Option<AudioPacket>, String> {
        self.read_for_worker(scratch)
    }
}

struct Route {
    meter: Arc<Channel>,
    selection: AudioSelection,
    state: Arc<Mutex<RouteState>>,
}
pub struct AudioSession {
    meter_clock: Arc<MeterClock>,
    generation: u64,
    routes: Vec<Route>,
    workers: Vec<JoinHandle<()>>,
    life: Arc<Life>,
    snap_live: Arc<AtomicBool>,
    keep_ms: u64,
}

fn validate(s: &[AudioSelection], keep_ms: u64, budget: usize) -> Result<(), String> {
    if s.is_empty() || s.len() > MAX_ROUTES {
        return Err("select 1 to 8 explicit audio endpoints".into());
    }
    if !(1..=180_000).contains(&keep_ms) || budget == 0 || budget > MAX_BUDGET {
        return Err("invalid replay length or aggregate PCM ring budget".into());
    }
    let mut ids = HashSet::new();
    let mut labels = HashSet::new();
    for t in s {
        if t.device.id.trim().is_empty()
            || t.device.id.len() > 16384
            || t.device.id.contains('\0')
            || !ids.insert(&t.device.id)
        {
            return Err("each route must have a distinct explicit Windows endpoint ID".into());
        }
        if t.label.is_empty()
            || t.label.trim() != t.label
            || t.label.chars().count() > 96
            || t.label.chars().any(char::is_control)
            || !labels.insert(t.label.to_lowercase())
        {
            return Err(
                "give each audio stem a distinct printable label up to 96 characters".into(),
            );
        }
    }
    Ok(())
}

fn allocated_route(
    fmt: AudioFormat,
    keep: u64,
    budget: usize,
    life: &Life,
) -> Result<Arc<Mutex<RouteState>>, String> {
    if !(8_000..=192_000).contains(&fmt.sample_rate) || !matches!(fmt.channels, 1 | 2) {
        return Err(
            "export requires a mono/stereo source at 8â€“192 kHz; no automatic downmix".into(),
        );
    }
    // With an explicit mask, reject stereo configurations that aren't ordinary left/right.
    if fmt.channels == 2 && fmt.channel_mask != 0 && fmt.channel_mask != 3 {
        return Err("unsupported stereo speaker mask".into());
    }
    let bytes = AudioReplay::required_bytes(fmt.sample_rate, fmt.channels, keep)
        .map_err(|e| e.to_string())?;
    let mut prev = life.reserved.load(Ordering::Acquire);
    loop {
        let next = prev
            .checked_add(bytes)
            .filter(|n| *n <= budget)
            .ok_or("all audio stems together exceed the PCM ring budget")?;
        match life
            .reserved
            .compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => break,
            Err(actual) => prev = actual,
        }
    }
    let ring =
        AudioReplay::new(fmt.sample_rate, fmt.channels, keep, bytes).map_err(|e| e.to_string())?;
    Ok(Arc::new(Mutex::new(RouteState {
        ring,
        fmt,
        stats: Coverage::default(),
        previous: None,
        clock_anchor: None,
    })))
}

fn wait_startup<T>(rx: &mpsc::Receiver<T>, life: &Life, deadline: Instant) -> Result<T, String> {
    loop {
        life.check()?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("audio startup timed out".into());
        }
        match rx.recv_timeout(POLL.min(left)) {
            Ok(v) => {
                life.check()?;
                return Ok(v);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                life.check()?;
                return Err("audio worker exited during startup".into());
            }
        }
    }
}

/// Test injection only; never available to a shipping build.
#[cfg(test)]
pub(crate) type TestPackets = (
    AudioFormat,
    Box<dyn FnMut() -> Result<Option<AudioPacket>, String>>,
);
impl AudioSession {
    /// Starts real capture; call only on the user's explicit Arm action with the chosen routes.
    /// Empty selection is NOT an implicit system/mic request. For video-only, do not arm audio.
    pub fn arm(
        selection: Vec<AudioSelection>,
        keep_ms: u64,
        ring_budget_bytes: usize,
    ) -> Result<Self, String> {
        Self::arm_native(
            selection,
            keep_ms,
            ring_budget_bytes,
            CaptureStop::default(),
        )
    }
    /// Bind an actual selected capture generation. A zero generation is rejected
    /// before any endpoint is opened. Unbound experimental sessions cannot be
    /// used for a native video+audio save.
    pub fn arm_for_generation(
        generation: u64,
        selection: Vec<AudioSelection>,
        keep_ms: u64,
        ring_budget_bytes: usize,
    ) -> Result<Self, String> {
        Self::arm_cancellable(
            generation,
            selection,
            keep_ms,
            ring_budget_bytes,
            CaptureStop::default(),
        )
    }
    pub(crate) fn arm_cancellable(
        generation: u64,
        selection: Vec<AudioSelection>,
        keep_ms: u64,
        ring_budget_bytes: usize,
        cancel: CaptureStop,
    ) -> Result<Self, String> {
        if generation == 0 {
            return Err("invalid audio capture generation".into());
        }
        let mut s = Self::arm_native(selection, keep_ms, ring_budget_bytes, cancel)?;
        s.generation = generation;
        Ok(s)
    }
    #[cfg(test)]
    pub(crate) fn arm_test_packets<F>(
        generation: u64,
        selection: Vec<AudioSelection>,
        keep_ms: u64,
        budget: usize,
        cancel: CaptureStop,
        open: F,
    ) -> Result<Self, String>
    where
        F: Fn(&AudioSelection) -> Result<TestPackets, String> + Send + Sync + 'static,
    {
        if generation == 0 {
            return Err("invalid synthetic generation".into());
        }
        struct Packets(TestPackets);
        impl Source for Packets {
            fn fmt(&self) -> AudioFormat {
                self.0.0
            }
            fn packet(&mut self, _scratch: &mut Vec<i16>) -> Result<Option<AudioPacket>, String> {
                (self.0.1)()
            }
        }
        let mut s = Self::arm_inner(selection, keep_ms, budget, cancel, move |r, _| {
            Ok(Packets(open(r)?))
        })?;
        s.generation = generation;
        Ok(s)
    }
    fn arm_native(
        selection: Vec<AudioSelection>,
        keep_ms: u64,
        budget: usize,
        cancel: CaptureStop,
    ) -> Result<Self, String> {
        #[cfg(feature = "native-app-audio")]
        if selection.iter().any(|r| app::reserved_id(&r.device.id)) {
            return Err("application source requires its held identity, never an endpoint".into());
        }
        #[cfg(not(feature = "native-event-audio"))]
        {
            Self::arm_inner(selection, keep_ms, budget, cancel, |s, life| {
                EndpointCapture::prepare(&s.device.id, s.device.flow, || life.check())
            })
        }
        #[cfg(feature = "native-event-audio")]
        {
            validate(&selection, keep_ms, budget)?;
            events::require_supported_os()?;
            let event = cancel.register_event()?;
            Self::arm_inner(selection, keep_ms, budget, cancel, move |s, life| {
                events::EventSource::prepare(&s.device.id, s.device.flow, event.clone(), || {
                    life.check()
                })
            })
        }
    }
    #[cfg(test)]
    fn arm_with<
        S: 'static + Source,
        F: 'static + Send + Sync + Fn(&AudioSelection) -> Result<S, String>,
    >(
        selection: Vec<AudioSelection>,
        keep_ms: u64,
        budget: usize,
        open: F,
    ) -> Result<Self, String> {
        Self::arm_inner(
            selection,
            keep_ms,
            budget,
            CaptureStop::default(),
            move |r, _| open(r),
        )
    }
    fn arm_inner<
        S: 'static + Source,
        F: 'static + Send + Sync + Fn(&AudioSelection, &Life) -> Result<S, String>,
    >(
        selection: Vec<AudioSelection>,
        keep_ms: u64,
        budget: usize,
        cancel: CaptureStop,
        open: F,
    ) -> Result<Self, String> {
        validate(&selection, keep_ms, budget)?;
        let open = Arc::new(open);
        let mut session = Self {
            meter_clock: Arc::new(MeterClock::new()),
            generation: 0,
            routes: Vec::new(),
            workers: Vec::new(),
            life: Arc::new(Life {
                stop: cancel,
                may_start: AtomicBool::new(false),
                may_read: AtomicBool::new(false),
                error: Mutex::new(None),
                reserved: AtomicUsize::new(0),
            }),
            snap_live: Arc::new(AtomicBool::new(false)),
            keep_ms,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut started = Vec::with_capacity(selection.len());
        for chosen in selection {
            session.life.check()?;
            let life = session.life.clone();
            let make = open.clone();
            let config = chosen.clone();
            let meter = Arc::new(Channel::default());
            let mut levels = Collector::new(session.meter_clock.clone(), meter.clone());
            let (ready, rx) = mpsc::sync_channel(1);
            let (began, ack) = mpsc::sync_channel(1);
            let worker = thread::Builder::new()
                .name(format!("Replay audio {}", session.workers.len() + 1))
                .spawn(move || {
                    let run = catch_unwind(AssertUnwindSafe(|| -> Result<(), String> {
                        life.check()?;
                        let mut device = make(&config, &life)?;
                        // The device is owned OUTSIDE this error/panic boundary. Publish
                        // revocation before any driver Stop/Drop can block, including clock,
                        // ring, startup and sink failures (not just GetBuffer errors).
                        catch_unwind(AssertUnwindSafe(|| -> Result<(), String> {
                            life.check()?;
                            let state = allocated_route(device.fmt(), keep_ms, budget, &life)?;
                            ready
                                .send(state.clone())
                                .map_err(|_| "audio startup cancelled")?;
                            // Phase 1: not one device is started until every selected route is prepared and fits.
                            while !life.may_start.load(Ordering::Acquire) {
                                life.check()?;
                                thread::park_timeout(POLL);
                            }
                            life.check()?;
                            device.begin()?;
                            life.check()?;
                            began.send(()).map_err(|_| "audio startup cancelled")?;
                            // Phase 2: no PCM is read until every device has acknowledged Start.
                            while !life.may_read.load(Ordering::Acquire) {
                                life.check()?;
                                thread::park_timeout(POLL);
                            }
                            let mut scratch = Vec::new();
                            while !life.stop.cancelled() {
                                match device.packet(&mut scratch)? {
                                    Some(p) => {
                                        life.check()?;
                                        let stats = {
                                            let mut state = lock(&state)?;
                                            state.append(&p)?;
                                            state.stats
                                        };
                                        // No UI lock or second sample pass inside the replay ring lock.
                                        levels.observe(&p, stats);
                                        p.recycle(&mut scratch);
                                    }
                                    None => {
                                        device.idle(&mut levels)?;
                                    }
                                }
                            }
                            Ok(())
                        }))
                        .unwrap_or_else(|_| Err("audio worker panicked".into()))
                        .inspect_err(|e| life.fail(format!("{}: {}", config.label, e)))
                    }));
                    let err = match run {
                        Ok(Err(e)) => Some(e),
                        Err(_) => Some("audio worker panicked".to_owned()),
                        _ => None,
                    };
                    if let Some(e) = err {
                        life.fail(format!("{}: {}", config.label, e));
                    }
                    drop(ready); // publish any failure before the startup receiver sees disconnect
                })
                .map_err(|e| e.to_string())?;
            session.workers.push(worker);
            let state = wait_startup(&rx, &session.life, deadline)?;
            started.push(ack);
            session.routes.push(Route {
                meter,
                selection: chosen,
                state,
            });
        }
        session.life.check()?;
        session.life.may_start.store(true, Ordering::Release);
        for worker in &session.workers {
            worker.thread().unpark()
        }
        for ack in started {
            wait_startup(&ack, &session.life, deadline)?;
        }
        session.life.check()?;
        session.life.may_read.store(true, Ordering::Release);
        for worker in &session.workers {
            worker.thread().unpark()
        }
        Ok(session)
    }
    /// If a selected route fails, all capture stops; never substitutes another device.
    pub fn status(&self) -> Result<(), String> {
        self.life.check()
    }
    /// Observation permission only: this cannot start a device, read PCM or keep the workers alive.
    pub fn meters(&self) -> AudioMeters {
        AudioMeters::new(
            self.generation,
            self.meter_clock.clone(),
            self.life.clone(),
            self.routes.iter().map(|r| {
                (
                    Arc::from(r.selection.device.id.as_str()),
                    Arc::from(r.selection.label.as_str()),
                    r.meter.clone(),
                )
            }),
        )
    }
    /// Allocated ring PCM only. One exported snapshot can temporarily require this much again.
    pub fn ring_bytes(&self) -> usize {
        self.life.reserved.load(Ordering::Acquire)
    }
    /// Detached PCM for exactly [start,end), both from a *verified video QPC clock*.
    /// Never supplies placeholder all-zero audio for a never-observed or completely
    /// non-overlapping route. Gaps within a partial overlap are zero-filled; compare
    /// coverage to the requested interval when deciding whether a save is complete.
    pub fn snapshot(&self, start_qpc: u64, end_qpc: u64) -> Result<AudioSnapshot, String> {
        self.life.check()?;
        if end_qpc <= start_qpc || end_qpc - start_qpc > self.keep_ms * 10_000 {
            return Err("invalid or oversized video clock interval".into());
        }
        self.snap_live
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "finish the current audio snapshot before saving another")?;
        let lease = SnapshotLease(self.snap_live.clone());
        let mut stems = Vec::with_capacity(self.routes.len());
        for route in &self.routes {
            let state = lock(&route.state)?;
            let stats = state.stats;
            let first = stats.first_valid_qpc.ok_or_else(|| {
                format!(
                    "{}: waiting for first timestamped packet",
                    route.selection.label
                )
            })?;
            let latest = stats.latest_end_qpc.unwrap_or(first);
            let retained_start = first.max(latest.saturating_sub(self.keep_ms * 10_000));
            if retained_start >= end_qpc || latest <= start_qpc {
                return Err(format!(
                    "{}: requested time has no retained audio overlap",
                    route.selection.label
                ));
            }
            let sample_coverage = state
                .ring
                .coverage(start_qpc, end_qpc)
                .map_err(|e| e.to_string())?;
            let pcm = state
                .ring
                .snapshot(start_qpc, end_qpc)
                .map_err(|e| e.to_string())?;
            stems.push(StemSnapshot {
                selection: route.selection.clone(),
                pcm,
                channel_mask: state.fmt.channel_mask,
                coverage: stats,
                sample_coverage,
                unobserved_lead_100ns: retained_start.saturating_sub(start_qpc),
                unobserved_tail_100ns: end_qpc.saturating_sub(latest),
            });
        }
        self.life.check()?;
        Ok(AudioSnapshot {
            generation: self.generation,
            start: start_qpc,
            end: end_qpc,
            stems,
            _lease: lease,
        })
    }
    /// Stops and joins workers before returning; existing detached snapshots remain usable.
    pub fn stop(&mut self) {
        self.life.stop.cancel();
        for handle in &self.workers {
            handle.thread().unpark()
        }
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
        self.routes.clear();
        self.life.reserved.store(0, Ordering::Release);
    }
}
impl Drop for AudioSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_devices::AudioFlow;
    fn route(n: &str) -> AudioSelection {
        AudioSelection {
            device: AudioDevice {
                id: format!("fixture/{n}"),
                name: n.into(),
                flow: AudioFlow::Render,
            },
            label: n.into(),
        }
    }
    struct Fixture {
        sign: i16,
        strategy: u8,
        n: u32,
        fail: Arc<AtomicBool>,
        closed: Arc<AtomicUsize>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.closed.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Source for Fixture {
        fn fmt(&self) -> AudioFormat {
            AudioFormat {
                sample_rate: 8_000,
                channels: 1,
                channel_mask: 0,
            }
        }
        fn packet(&mut self, _scratch: &mut Vec<i16>) -> Result<Option<AudioPacket>, String> {
            if self.fail.load(Ordering::SeqCst) {
                return Err("device unavailable".into());
            }
            let n = self.n;
            if n > 1 {
                return Ok(None);
            }
            self.n += 1;
            let tick = 500_000 + 10_000 * u64::from(n);
            Ok(Some(AudioPacket {
                samples: vec![self.sign; 8],
                frames: 8,
                qpc_100ns: (self.strategy != 1).then_some(tick),
                device_frame: if self.strategy == 2 {
                    1 - u64::from(n)
                } else {
                    u64::from(n) * 8
                },
                discontinuity: false,
                silent: false,
            }))
        }
    }
    fn wait(mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(2);
        while !f() {
            assert!(Instant::now() < end, "fake workers did not report");
            thread::sleep(POLL)
        }
    }
    #[test]
    fn invalid_plans_do_not_open_any_device() {
        let a = route("Game");
        let mut b = route("Chat");
        b.device.id = a.device.id.clone();
        for (v, ms, budget) in [
            (vec![], 1, 100),
            (vec![a.clone(), b], 1, 100),
            (vec![a.clone(), route("game")], 1, 100),
            (vec![a], 0, 100),
        ] {
            let r = AudioSession::arm_with(v, ms, budget, |_| -> Result<Fixture, String> {
                panic!("must not open")
            });
            assert!(r.is_err());
        }
    }
    #[test]
    fn multiple_native_rate_routes_share_one_range_and_budget() {
        let closed = Arc::new(AtomicUsize::new(0));
        let c = closed.clone();
        let combined = AudioReplay::required_bytes(8000, 1, 10).unwrap() * 2;
        let mut s =
            AudioSession::arm_with(vec![route("Game"), route("Chat")], 10, combined, move |r| {
                Ok(Fixture {
                    sign: if r.label == "Game" { 11 } else { -22 },
                    strategy: 0,
                    n: 0,
                    fail: Arc::new(AtomicBool::new(false)),
                    closed: c.clone(),
                })
            })
            .unwrap();
        wait(|| {
            s.routes
                .iter()
                .all(|r| r.state.lock().unwrap().stats.valid_packets == 2)
        });
        assert_eq!(s.ring_bytes(), combined);
        assert!(s.snapshot(1, 51).is_err());
        let clip = s.snapshot(505_000, 515_000).unwrap();
        assert_eq!(clip.interval(), (505_000, 515_000));
        let stems = clip.aligned_stems();
        assert_eq!(stems[0].samples, [11; 8]);
        assert_eq!(stems[1].samples, [-22; 8]);
        assert!(s.snapshot(505_000, 515_000).is_err());
        drop(clip);
        assert!(s.snapshot(505_000, 515_000).is_ok());
        s.stop();
        assert_eq!(s.ring_bytes(), 0);
        assert_eq!(closed.load(Ordering::SeqCst), 2);
        assert!(s.status().is_err());
    }
    #[test]
    fn overbudget_second_route_unwinds_all_hardware_workers() {
        let closed = Arc::new(AtomicUsize::new(0));
        let c = closed.clone();
        let combined = AudioReplay::required_bytes(8000, 1, 10).unwrap() * 2;
        let s = AudioSession::arm_with(vec![route("A"), route("B")], 10, combined - 1, move |_| {
            Ok(Fixture {
                sign: 1,
                strategy: 0,
                n: 0,
                fail: Arc::new(AtomicBool::new(false)),
                closed: c.clone(),
            })
        });
        assert!(s.err().unwrap().contains("budget"));
        assert_eq!(closed.load(Ordering::SeqCst), 2);
    }
    #[test]
    fn invalid_qpc_never_becomes_a_timestamp_and_device_loss_stops_all() {
        let closed = Arc::new(AtomicUsize::new(0));
        let c = closed.clone();
        let bad = Arc::new(AtomicBool::new(false));
        let err = bad.clone();
        let combined = AudioReplay::required_bytes(8000, 1, 10).unwrap() * 2;
        let mut s = AudioSession::arm_with(vec![route("A"), route("B")], 10, combined, move |r| {
            Ok(Fixture {
                sign: 1,
                strategy: 1,
                n: 0,
                fail: if r.label == "B" {
                    err.clone()
                } else {
                    Arc::new(AtomicBool::new(false))
                },
                closed: c.clone(),
            })
        })
        .unwrap();
        wait(|| {
            s.routes
                .iter()
                .all(|r| r.state.lock().unwrap().stats.invalid_timestamps == 2)
        });
        assert!(s.snapshot(505_000, 515_000).is_err());
        bad.store(true, Ordering::SeqCst);
        wait(|| s.status().is_err());
        s.stop();
        assert_eq!(closed.load(Ordering::SeqCst), 2);
        assert!(s.snapshot(505_000, 515_000).is_err());
    }

    #[derive(Default)]
    struct Phases {
        started: AtomicUsize,
        read: AtomicUsize,
        dropped: AtomicUsize,
    }
    struct Controlled {
        counts: Arc<Phases>,
        hold_start: Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>,
        reject_start: bool,
    }
    impl Drop for Controlled {
        fn drop(&mut self) {
            self.counts.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Source for Controlled {
        fn begin(&mut self) -> Result<(), String> {
            self.counts.started.fetch_add(1, Ordering::SeqCst);
            if let Some((signal, resume)) = self.hold_start.take() {
                signal.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            if self.reject_start {
                Err("synthetic Start failed".into())
            } else {
                Ok(())
            }
        }
        fn fmt(&self) -> AudioFormat {
            AudioFormat {
                sample_rate: 8000,
                channels: 1,
                channel_mask: 0,
            }
        }
        fn packet(&mut self, _scratch: &mut Vec<i16>) -> Result<Option<AudioPacket>, String> {
            self.counts.read.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }
    #[test]
    fn cancellation_while_second_fake_route_prepares_opens_no_third_and_starts_none() {
        let (at_b, rx) = mpsc::sync_channel(1);
        let (release, wait) = mpsc::sync_channel(1);
        let wait = Mutex::new(wait);
        let stop = CaptureStop::default();
        let flag = stop.clone();
        let counts = Arc::new(Phases::default());
        let c = counts.clone();
        let opener = thread::spawn(move || {
            AudioSession::arm_inner(
                vec![route("A"), route("B"), route("C")],
                10,
                4096,
                flag,
                move |r, _| {
                    assert_ne!(r.label, "C");
                    if r.label == "B" {
                        at_b.send(()).unwrap();
                        wait.lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(2))
                            .unwrap()
                    }
                    Ok(Controlled {
                        counts: c.clone(),
                        hold_start: None,
                        reject_start: false,
                    })
                },
            )
        });
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // Simulate a driver stuck in preparation while Stop returns immediately.
        stop.cancel();
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        release.send(()).unwrap();
        assert!(opener.join().unwrap().is_err());
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 2);
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        assert_eq!(counts.read.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn stopped_or_failed_second_fake_start_never_admits_partial_pcm() {
        for cancel in [true, false] {
            let (signal, rx) = mpsc::sync_channel(1);
            let (release, wait) = mpsc::sync_channel(1);
            let gate = Mutex::new(Some((signal, wait)));
            let stop = CaptureStop::default();
            let flag = stop.clone();
            let counts = Arc::new(Phases::default());
            let c = counts.clone();
            let opener = thread::spawn(move || {
                AudioSession::arm_inner(
                    vec![route("A"), route("B")],
                    10,
                    4096,
                    flag,
                    move |r, _| {
                        let hold_start = if r.label == "B" {
                            gate.lock().unwrap().take()
                        } else {
                            None
                        };
                        Ok(Controlled {
                            counts: c.clone(),
                            hold_start,
                            reject_start: r.label == "B" && !cancel,
                        })
                    },
                )
            });
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(counts.read.load(Ordering::SeqCst), 0);
            if cancel {
                stop.cancel()
            }
            release.send(()).unwrap();
            assert!(opener.join().unwrap().is_err());
            assert_eq!(counts.dropped.load(Ordering::SeqCst), 2);
            assert_eq!(counts.read.load(Ordering::SeqCst), 0);
        }
    }
}

#[cfg(test)]
#[path = "audio_clock_tests.rs"]
mod clock_tests;
