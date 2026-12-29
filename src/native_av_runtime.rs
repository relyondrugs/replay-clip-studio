//! Experimental selected-window + selected-endpoint runtime. Not registered in the UI.
//! Bind one NativeBroker through the user's picker first. Arm only on a deliberate
//! click with a frozen NONEMPTY plan. Prepare/read/copy/encode/join off the UI.
//! Explicit video-only keeps using native_runtime. Never substitute a source.
use crate::{
    audio_plan::PreparedAudioPlan,
    audio_session::AudioMeters,
    native_audio_binding::{AudioArmCancellation, FrozenAudioArm, NativeAudioBinding},
    native_broker::{BrokerPhase, NativeBroker},
    native_replay::Snapshot,
    native_save,
    native_session::Termination,
    replay_dispatch::{CaptureSave, ReplayDispatch, SaveJob, SaveReport},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};
type R<T> = Result<T, String>;
type Check = Arc<dyn Fn() -> bool + Send + Sync>;
type Handler = Box<dyn FnOnce(Termination) + Send>;
const TICK: Duration = Duration::from_millis(25);

trait Video: Send + Sync {
    fn id(&self) -> u64;
    fn seconds(&self) -> u32;
    fn phase(&self) -> BrokerPhase;
    fn guard(&self) -> Check;
    fn click_qpc(&self) -> R<u64>;
    fn terminal(&self, handler: Handler) -> R<()>;
    fn arm(&self) -> R<()>;
    fn stop(&self);
    fn snapshot(&self, g: u64, ticks: u64) -> R<Snapshot>;
    fn ready_ms(&self) -> u64;
    fn reaped(&self) -> bool;
}
impl Video for NativeBroker {
    fn id(&self) -> u64 {
        self.generation()
    }
    fn seconds(&self) -> u32 {
        self.retention_seconds()
    }
    fn phase(&self) -> BrokerPhase {
        NativeBroker::phase(self)
    }
    fn guard(&self) -> Check {
        let flag = self.admission_flag();
        Arc::new(move || flag.is_open())
    }
    fn click_qpc(&self) -> R<u64> {
        crate::native_broker::qpc_now().map_err(|e| e.to_string())
    }
    fn terminal(&self, handler: Handler) -> R<()> {
        self.register_terminal_handler(handler)
            .map_err(|e| e.to_string())
    }
    fn arm(&self) -> R<()> {
        NativeBroker::arm(self).map_err(|e| e.to_string())
    }
    fn stop(&self) {
        NativeBroker::stop(self)
    }
    fn snapshot(&self, g: u64, ticks: u64) -> R<Snapshot> {
        NativeBroker::snapshot(self, g, ticks).map_err(|e| e.to_string())
    }
    fn ready_ms(&self) -> u64 {
        NativeBroker::ready_ms(self)
    }
    fn reaped(&self) -> bool {
        self.wait_reaped(Duration::ZERO)
    }
}
trait Audio: Send + Sync {
    fn meters(&self) -> Option<AudioMeters> {
        None
    }
    fn generation(&self) -> u64;
    fn status(&self) -> R<()>;
    fn prepare_save(&self, video: Snapshot, folder: &Path, store: &Path) -> R<SaveJob>;
    fn stop(&self);
}
impl Audio for NativeAudioBinding {
    fn meters(&self) -> Option<AudioMeters> {
        NativeAudioBinding::meters(self)
    }
    fn generation(&self) -> u64 {
        NativeAudioBinding::generation(self)
    }
    fn status(&self) -> R<()> {
        NativeAudioBinding::status(self)
    }
    fn stop(&self) {
        NativeAudioBinding::stop(self)
    }
    fn prepare_save(&self, video: Snapshot, folder: &Path, store: &Path) -> R<SaveJob> {
        let selected = self.snapshot_for(&video)?.commit()?;
        let (folder, store) = (folder.to_owned(), store.to_owned());
        Ok(Box::new(move || {
            let intent = selected.intent_for(&video).map_err(io::Error::other)?;
            let result = native_save::save_new(&video, intent, &folder, &store)?;
            Ok(SaveReport {
                path: result.path,
                warnings: result.warnings,
            })
        }))
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AvEnd {
    Stopped,
    Video(Termination),
    Failed(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AvPhase {
    PreparingAudio,
    StartingVideo,
    Streaming,
    Stopping(AvEnd),
    Ended(AvEnd),
}
struct Inner {
    cancel: AudioArmCancellation,
    video_guard: Check,
    // A generation never transitions back to Starting or Armed.
    streaming: AtomicBool,
    phase: Mutex<AvPhase>,
    ready: AtomicU64,
    cleaned: AtomicBool,
    requested: AtomicBool,
    click_qpc: AtomicU64,
    audio: OnceLock<Weak<dyn Audio>>,
    meters: OnceLock<AudioMeters>,
    save: OnceLock<CaptureSave>,
}
impl Inner {
    fn phase(&self) -> MutexGuard<'_, AvPhase> {
        self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn alive(&self) -> bool {
        (self.video_guard)() && !self.cancel.is_cancelled()
    }
    /// Only monotonic terminal latches and streaming publication; no mutex or COM
    /// inside SaveCoordinator's claim lock. Both latches were open together if
    /// this predicate succeeds; a revoked generation cannot reopen either.
    fn admit(&self) -> bool {
        self.streaming.load(Ordering::Acquire) && self.alive()
    }
    fn advance(&self, next: AvPhase) -> R<()> {
        let mut phase = self.phase();
        if !self.alive() || matches!(*phase, AvPhase::Stopping(_) | AvPhase::Ended(_)) {
            return Err("Capture generation was revoked.".into());
        }
        let streaming = next == AvPhase::Streaming;
        *phase = next;
        if streaming {
            self.streaming.store(true, Ordering::Release)
        }
        Ok(())
    }
    fn end(&self, why: AvEnd) {
        self.cancel.cancel(); // first: revoke audio worker and any save preparation
        self.ready.store(0, Ordering::Release);
        {
            let mut p = self.phase();
            if !matches!(*p, AvPhase::Stopping(_) | AvPhase::Ended(_)) {
                *p = AvPhase::Stopping(why)
            }
        }
        if let Some(save) = self.save.get() {
            save.disarm()
        }
    }
    fn complete(&self) {
        let mut p = self.phase();
        if let AvPhase::Stopping(why) = &*p {
            *p = AvPhase::Ended(why.clone());
        }
        self.cleaned.store(true, Ordering::Release);
    }
}
/// One explicit Arm per bound generation. Hold the stopped handle until
/// cleanup_complete() before allowing another Arm; reserve one slot per host.
pub struct NativeAvRuntime {
    state: Arc<Inner>,
    video: Arc<dyn Video>,
}
/// Keep complete, already validated AUs ending at/before the Save key-down.
fn video_at_click(mut video: Snapshot, cutoff: u64) -> R<Snapshot> {
    let start = video
        .units
        .first()
        .ok_or("No complete frame at Save time.")?
        .presentation_qpc_100ns;
    if start != video.start_qpc_100ns || video.end_qpc_100ns > cutoff.saturating_add(10_000_000) {
        return Err("Snapshot worker missed the click or returned inconsistent bounds.".into());
    }
    let mut keep = 0;
    let mut bytes = 0usize;
    let mut end = start;
    for unit in &video.units {
        if unit.generation != video.generation
            || unit.presentation_qpc_100ns != end
            || unit.duration_100ns == 0
        {
            return Err("Inconsistent video access-unit timeline.".into());
        }
        let next = end
            .checked_add(unit.duration_100ns)
            .ok_or("Video timestamp overflow.")?;
        if next > cutoff {
            break;
        }
        end = next;
        keep += 1;
        bytes = bytes
            .checked_add(unit.annex_b.len())
            .ok_or("Video size overflow.")?;
    }
    if keep == 0 || cutoff.saturating_sub(end) > 10_000_000 || end > video.end_qpc_100ns {
        return Err("No recent complete frame before the Save key.".into());
    }
    video.units.truncate(keep);
    video.end_qpc_100ns = end;
    video.bytes = bytes;
    Ok(video)
}
impl NativeAvRuntime {
    /// Pass to AudioPlan::prepare(..., keep_ms, unchanged_aggregate_budget).
    /// The extra PCM history covers encoder/snapshot lag, not a longer exported clip.
    pub fn audio_history_ms(seconds: u32) -> R<u64> {
        match seconds {
            15 | 30 | 60 => Ok(u64::from(seconds) * 1000 + 2000),
            _ => Err("Select 15, 30, or 60 seconds.".into()),
        }
    }

    pub fn arm_selected(
        broker: Arc<NativeBroker>,
        prepared: PreparedAudioPlan,
        seconds: u32,
        dispatch: &ReplayDispatch,
        folder: PathBuf,
        store: PathBuf,
    ) -> R<Self> {
        if prepared.selections().is_empty() {
            return Err(
                "Select at least one audio route. Video-only is a separate explicit mode.".into(),
            );
        }
        if prepared.clone().into_parts().1 != Self::audio_history_ms(seconds)? {
            return Err("Prepare audio with the selected duration plus 2 seconds of PCM headroom within the existing aggregate budget.".into());
        }
        let frozen = FrozenAudioArm::freeze(broker.generation(), prepared)?;
        Self::arm_frozen(broker, frozen, seconds, dispatch, folder, store)
    }
    /// Experimental host entry point; no startup auto-arm, best-match-by-name,
    /// system render fallback, or UI exposure. Use only on deliberate user Arm.
    #[cfg(feature = "native-app-audio")]
    pub fn arm_selected_application(
        broker: Arc<NativeBroker>,
        plan: crate::audio_session::app::ProcessTreePlan,
        seconds: u32,
        dispatch: &ReplayDispatch,
        folder: PathBuf,
        store: PathBuf,
    ) -> R<Self> {
        if plan.keep_ms() != Self::audio_history_ms(seconds)? {
            return Err(
                "application audio history and selected video duration do not agree".into(),
            );
        }
        let frozen = FrozenAudioArm::freeze_application(broker.generation(), plan)?;
        Self::arm_frozen(broker, frozen, seconds, dispatch, folder, store)
    }
    fn arm_frozen(
        broker: Arc<NativeBroker>,
        frozen: FrozenAudioArm,
        seconds: u32,
        dispatch: &ReplayDispatch,
        folder: PathBuf,
        store: PathBuf,
    ) -> R<Self> {
        let (pending, cancel) = frozen.into_pending();
        Self::start(
            broker,
            cancel,
            seconds,
            dispatch,
            folder,
            store,
            move || Ok(Arc::new(pending.arm()?)),
        )
    }
    fn start(
        video: Arc<dyn Video>,
        cancel: AudioArmCancellation,
        seconds: u32,
        dispatch: &ReplayDispatch,
        folder: PathBuf,
        store: PathBuf,
        open: impl FnOnce() -> R<Arc<dyn Audio>> + Send + 'static,
    ) -> R<Self> {
        let g = video.id();
        if g == 0
            || video.seconds() != seconds
            || cancel.generation() != g
            || video.phase() != BrokerPhase::Bound
            || cancel.is_cancelled()
        {
            return Err("A matching, newly bound source must precede Arm.".into());
        }
        let state = Arc::new(Inner {
            video_guard: video.guard(),
            cancel,
            streaming: AtomicBool::new(false),
            phase: Mutex::new(AvPhase::PreparingAudio),
            ready: AtomicU64::new(0),
            cleaned: AtomicBool::new(false),
            requested: AtomicBool::new(false),
            click_qpc: AtomicU64::new(0),
            audio: OnceLock::new(),
            meters: OnceLock::new(),
            save: OnceLock::new(),
        });
        // One-time ownership claim on this broker BEFORE beginning a new token.
        // Duplicate Arm therefore cannot disarm the previously claimed generation.
        let weak = Arc::downgrade(&state);
        video.terminal(Box::new(move |why| {
            if let Some(s) = weak.upgrade() {
                s.end(AvEnd::Video(why))
            }
        }))?;
        if !state.alive() {
            return Err("Source was lost before audio startup.".into());
        }
        let probe = Arc::downgrade(&state);
        let admission: Check = Arc::new(move || probe.upgrade().is_some_and(|s| s.admit()));
        let weak_s = Arc::downgrade(&state);
        let weak_v = Arc::downgrade(&video);
        let ticks = u64::from(seconds) * 10_000_000;
        let save = dispatch.begin_guarded_factory(Some(admission), move || {
            let s = weak_s.upgrade().ok_or("Capture ended.")?;
            if !s.admit() {
                return Err("Capture is not streaming.".into());
            }
            let v = weak_v.upgrade().ok_or("Video source ended.")?;
            let a = s
                .audio
                .get()
                .and_then(Weak::upgrade)
                .ok_or("Selected audio source ended.")?;
            let cutoff = s.click_qpc.load(Ordering::Acquire);
            let video = video_at_click(v.snapshot(g, ticks)?, cutoff)?;
            if video.generation != g || a.generation() != g {
                return Err("Capture generation mismatch.".into());
            }
            a.prepare_save(video, &folder, &store)
        });
        // One writer. A concurrent early terminal can run before set(), so recheck
        // before dispatching startup and end the just-created token in that case.
        state.save.set(save).ok().expect("fresh session");
        if !state.alive() {
            state.end(AvEnd::Failed("Source ended before startup.".into()));
            video.stop();
            return Err("Source ended before startup.".into());
        }
        let (s, v) = (state.clone(), video.clone());
        let spawn = thread::Builder::new()
            .name("replay-av-owner".into())
            .spawn(move || {
                let mut audio = None;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> R<()> {
                    if !s.alive() {
                        return Err("Arm cancelled before audio startup.".into());
                    }
                    let selected = open()?;
                    audio = Some(selected.clone());
                    if selected.generation() != g {
                        return Err("Opened audio generation mismatch.".into());
                    }
                    selected.status()?;
                    if let Some(m) = selected.meters() {
                        let _ = s.meters.set(m);
                    }
                    s.audio
                        .set(Arc::downgrade(&selected))
                        .ok()
                        .expect("one audio binding");
                    s.advance(AvPhase::StartingVideo)?;
                    v.arm()?; // native broker also rechecks its own terminal gate immediately before Arm
                    loop {
                        if !s.alive() {
                            return Err(s
                                .meters
                                .get()
                                .and_then(AudioMeters::failure_reason)
                                .unwrap_or_else(|| {
                                    "Selected audio or video source stopped.".into()
                                }));
                        }
                        selected.status()?;
                        match v.phase() {
                            BrokerPhase::Streaming => {
                                if !s.streaming.load(Ordering::Acquire) {
                                    s.advance(AvPhase::Streaming)?
                                }
                                s.ready.store(v.ready_ms(), Ordering::Release);
                            }
                            BrokerPhase::StartingVideo | BrokerPhase::ArmPending => (),
                            BrokerPhase::Ended(t) => {
                                s.end(AvEnd::Video(t));
                                return Ok(());
                            }
                            _ => return Err("Unexpected broker phase after Arm.".into()),
                        }
                        thread::park_timeout(TICK);
                    }
                }))
                .unwrap_or_else(|_| Err("Native AV owner interrupted.".into()));
                if let Err(e) = result {
                    s.end(AvEnd::Failed(e))
                }
                v.stop(); // no activation/retry/fallback; handler has no capture locks
                if let Some(a) = audio {
                    a.stop()
                } // OS waits and joins only on owner thread
                s.complete();
            });
        if let Err(e) = spawn {
            state.end(AvEnd::Failed(e.to_string()));
            video.stop();
            return Err(e.to_string());
        }
        Ok(Self { state, video })
    }
    pub fn generation(&self) -> u64 {
        self.state.cancel.generation()
    }
    pub fn phase(&self) -> AvPhase {
        let phase = self.state.phase().clone();
        if matches!(
            phase,
            AvPhase::Streaming | AvPhase::PreparingAudio | AvPhase::StartingVideo
        ) && !self.state.alive()
        {
            return AvPhase::Stopping(AvEnd::Failed("Capture authorization ended.".into()));
        }
        phase
    }
    /// Available only after explicitly selected audio opened; retains zero PCM and no workers.
    pub fn meters(&self) -> Option<AudioMeters> {
        self.state.meters.get().cloned()
    }
    /// Video history only, not a promise of all-route PCM coverage or save success.
    pub fn ready_ms(&self) -> u64 {
        if self.state.admit() {
            self.state.ready.load(Ordering::Acquire)
        } else {
            0
        }
    }
    /// UI/hotkey safe. Ok means the request was queued, not that a file was saved;
    /// dispatch.drain() is the completion/diagnostic channel. No unbounded backlog.
    pub fn request_save(&self) -> R<()> {
        if !self.state.admit() {
            return Err("Native AV capture is not streaming.".into());
        }
        if self
            .state
            .requested
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("A clip request is already preparing.".into());
        }
        let cutoff = match self.video.click_qpc() {
            Ok(n) if n != 0 => n,
            _ => {
                self.state.requested.store(false, Ordering::Release);
                return Err("Could not timestamp the Save key.".into());
            }
        };
        self.state.click_qpc.store(cutoff, Ordering::Release);
        let s = self.state.clone();
        let run = thread::Builder::new()
            .name("replay-av-snapshot".into())
            .spawn(move || {
                struct Clear(Arc<Inner>);
                impl Drop for Clear {
                    fn drop(&mut self) {
                        self.0.requested.store(false, Ordering::Release)
                    }
                }
                let _clear = Clear(s.clone());
                if let Some(save) = s.save.get() {
                    save.hotkey_now()
                }
            });
        if let Err(e) = run {
            self.state.requested.store(false, Ordering::Release);
            return Err(e.to_string());
        }
        Ok(())
    }
    /// Revokes admission now. No WASAPI driver waits, worker joins, mux or file writes.
    pub fn stop(&self) {
        self.state.end(AvEnd::Stopped);
        self.video.stop()
    }
    pub fn cleanup_complete(&self) -> bool {
        self.state.cleaned.load(Ordering::Acquire) && self.video.reaped()
    }
}
impl Drop for NativeAvRuntime {
    fn drop(&mut self) {
        self.stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio_devices::{AudioDevice, AudioFlow},
        audio_plan::AudioPlan,
    };
    use std::{sync::atomic::AtomicUsize, thread, time::Instant};
    fn eventually(check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while !check() {
            assert!(Instant::now() < deadline, "fake worker timed out");
            thread::sleep(Duration::from_millis(2))
        }
    }
    #[derive(Default)]
    struct Pause {
        entered: AtomicBool,
        released: AtomicBool,
    }
    impl Pause {
        fn block(&self) {
            self.entered.store(true, Ordering::Release);
            eventually(|| self.released.load(Ordering::Acquire))
        }
        fn wait(&self) {
            eventually(|| self.entered.load(Ordering::Acquire))
        }
        fn release(&self) {
            self.released.store(true, Ordering::Release)
        }
    }
    struct FakeVideo {
        phase: Mutex<BrokerPhase>,
        allowed: Arc<AtomicBool>,
        handler: Mutex<Option<Handler>>,
        registered: AtomicBool,
        starts: AtomicUsize,
        fail_arm: AtomicBool,
        id: u64,
    }
    impl FakeVideo {
        fn new(id: u64) -> Arc<Self> {
            Arc::new(Self {
                phase: Mutex::new(BrokerPhase::Bound),
                allowed: Arc::new(AtomicBool::new(true)),
                handler: Mutex::new(None),
                registered: AtomicBool::new(false),
                starts: AtomicUsize::new(0),
                fail_arm: AtomicBool::new(false),
                id,
            })
        }
        fn finish(&self, reason: Termination) {
            {
                let mut p = self.phase.lock().unwrap();
                if matches!(*p, BrokerPhase::Ended(_)) {
                    return;
                }
                self.allowed.store(false, Ordering::SeqCst);
                *p = BrokerPhase::Ended(reason);
            }
            let h = self.handler.lock().unwrap().take();
            if let Some(f) = h {
                f(reason)
            }
        }
    }
    impl Video for FakeVideo {
        fn id(&self) -> u64 {
            self.id
        }
        fn seconds(&self) -> u32 {
            15
        }
        fn phase(&self) -> BrokerPhase {
            *self.phase.lock().unwrap()
        }
        fn guard(&self) -> Check {
            let f = self.allowed.clone();
            Arc::new(move || f.load(Ordering::SeqCst))
        }
        fn click_qpc(&self) -> R<u64> {
            Ok(9303)
        }
        fn terminal(&self, h: Handler) -> R<()> {
            if self.registered.swap(true, Ordering::SeqCst) {
                return Err("already assigned".into());
            }
            *self.handler.lock().unwrap() = Some(h);
            Ok(())
        }
        fn arm(&self) -> R<()> {
            let mut p = self.phase.lock().unwrap();
            if *p != BrokerPhase::Bound || self.fail_arm.load(Ordering::Acquire) {
                return Err("fake video failed".into());
            }
            self.starts.fetch_add(1, Ordering::SeqCst);
            *p = BrokerPhase::Streaming;
            Ok(())
        }
        fn stop(&self) {
            self.finish(Termination::Stopped)
        }
        fn snapshot(&self, g: u64, ticks: u64) -> R<Snapshot> {
            assert_eq!(g, self.id);
            assert_eq!(ticks, 150_000_000);
            assert_eq!(self.phase(), BrokerPhase::Streaming);
            Ok(Snapshot {
                generation: g,
                start_qpc_100ns: 8_101,
                end_qpc_100ns: 9_904,
                units: [8101, 8702, 9303]
                    .into_iter()
                    .map(|t| crate::native_replay::AccessUnit {
                        generation: g,
                        capture_qpc_100ns: t,
                        presentation_qpc_100ns: t,
                        duration_100ns: 601,
                        annex_b: Arc::from([1u8]),
                    })
                    .collect(),
                bytes: 3,
            })
        }
        fn ready_ms(&self) -> u64 {
            12
        }
        fn reaped(&self) -> bool {
            !self.allowed.load(Ordering::SeqCst)
        }
    }
    struct FakeAudio {
        id: u64,
        stops: AtomicUsize,
        jobs: Arc<AtomicUsize>,
        prepare: Option<Arc<Pause>>,
        export: Option<Arc<Pause>>,
    }
    impl FakeAudio {
        fn new(id: u64, prepare: Option<Arc<Pause>>, export: Option<Arc<Pause>>) -> Arc<Self> {
            Arc::new(Self {
                id,
                stops: AtomicUsize::new(0),
                jobs: Arc::new(AtomicUsize::new(0)),
                prepare,
                export,
            })
        }
    }
    impl Audio for FakeAudio {
        fn generation(&self) -> u64 {
            self.id
        }
        fn status(&self) -> R<()> {
            Ok(())
        }
        fn prepare_save(&self, v: Snapshot, _: &Path, _: &Path) -> R<SaveJob> {
            assert_eq!(
                (v.generation, v.start_qpc_100ns, v.end_qpc_100ns),
                (self.id, 8_101, 9_303)
            );
            if let Some(p) = &self.prepare {
                p.block()
            }
            let e = self.export.clone();
            let jobs = self.jobs.clone();
            Ok(Box::new(move || {
                if let Some(p) = e {
                    p.block()
                }
                jobs.fetch_add(1, Ordering::SeqCst);
                Ok(SaveReport {
                    path: PathBuf::from("synthetic-no-file"),
                    warnings: vec![],
                })
            }))
        }
        fn stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn ticket(g: u64) -> AudioArmCancellation {
        let device = AudioDevice {
            id: "fixture-explicit".into(),
            name: "Game".into(),
            flow: AudioFlow::Render,
        };
        let mut cfg = AudioPlan::default();
        cfg.add(&device, "Game").unwrap();
        let prepared = cfg.prepare(&[device], 15_000, 16 << 20).unwrap();
        FrozenAudioArm::freeze(g, prepared)
            .unwrap()
            .into_pending()
            .1
    }
    fn start(
        v: Arc<FakeVideo>,
        c: AudioArmCancellation,
        d: &ReplayDispatch,
        open: impl FnOnce() -> R<Arc<dyn Audio>> + Send + 'static,
    ) -> R<NativeAvRuntime> {
        NativeAvRuntime::start(
            v,
            c,
            15,
            d,
            "not-written".into(),
            "not-written".into(),
            open,
        )
    }
    #[test]
    fn stop_while_audio_opens_never_arms_video_and_returns_before_driver_mock() {
        let v = FakeVideo::new(33);
        let c = ticket(33);
        let d = ReplayDispatch::new(|| {});
        let gate = Arc::new(Pause::default());
        let held = gate.clone();
        let a = FakeAudio::new(33, None, None);
        let opened = a.clone();
        let runtime = start(v.clone(), c.clone(), &d, move || {
            held.block();
            Ok(opened)
        })
        .unwrap();
        gate.wait();
        assert_eq!(runtime.phase(), AvPhase::PreparingAudio);
        assert!(runtime.request_save().is_err());
        runtime.stop();
        assert!(c.is_cancelled());
        assert!(!runtime.cleanup_complete());
        gate.release();
        eventually(|| runtime.cleanup_complete());
        assert_eq!(v.starts.load(Ordering::SeqCst), 0);
        assert_eq!(a.stops.load(Ordering::SeqCst), 1);
        assert_eq!(runtime.phase(), AvPhase::Ended(AvEnd::Stopped));
    }
    #[test]
    fn audio_refusal_wrong_generation_or_video_denial_never_falls_back() {
        for issue in 0..3 {
            let v = FakeVideo::new(21);
            let c = ticket(21);
            let d = ReplayDispatch::new(|| {});
            let a = FakeAudio::new(if issue == 1 { 22 } else { 21 }, None, None);
            let aa = a.clone();
            v.fail_arm.store(issue == 2, Ordering::Release);
            let rt = start(v.clone(), c, &d, move || {
                if issue == 0 {
                    Err("endpoint missing".into())
                } else {
                    Ok(aa)
                }
            })
            .unwrap();
            eventually(|| rt.cleanup_complete());
            assert!(matches!(rt.phase(), AvPhase::Ended(AvEnd::Failed(_))));
            assert_eq!(v.starts.load(Ordering::SeqCst), 0);
            assert!(rt.request_save().is_err());
            assert_eq!(a.stops.load(Ordering::SeqCst), usize::from(issue != 0));
        }
    }
    #[test]
    fn held_prepare_rejected_on_audio_or_video_loss_and_next_epoch_is_unaffected() {
        for audio_lost in [true, false] {
            let v = FakeVideo::new(31);
            let c = ticket(31);
            let d = ReplayDispatch::new(|| {});
            let p = Arc::new(Pause::default());
            let a = FakeAudio::new(31, Some(p.clone()), None);
            let aa = a.clone();
            let rt = start(v.clone(), c.clone(), &d, move || Ok(aa)).unwrap();
            eventually(|| rt.phase() == AvPhase::Streaming);
            rt.request_save().unwrap();
            p.wait();
            assert!(rt.request_save().is_err());
            if audio_lost {
                c.cancel()
            } else {
                v.finish(Termination::SourceLost)
            }
            assert!(rt.request_save().is_err());
            assert_eq!(rt.ready_ms(), 0);
            p.release();
            eventually(|| !d.drain().is_empty());
            eventually(|| rt.cleanup_complete());
            assert_eq!(a.jobs.load(Ordering::SeqCst), 0);
            assert_eq!(a.stops.load(Ordering::SeqCst), 1);
            // A stale callback or Stop cannot disarm a subsequent session's save token.
            let nv = FakeVideo::new(32);
            let na = FakeAudio::new(32, None, None);
            let observed = na.clone();
            let next = start(nv, ticket(32), &d, move || Ok(na)).unwrap();
            eventually(|| next.phase() == AvPhase::Streaming);
            rt.stop();
            next.request_save().unwrap();
            eventually(|| observed.jobs.load(Ordering::SeqCst) == 1);
            next.stop();
            eventually(|| next.cleanup_complete());
        }
    }
    #[test]
    fn accepted_snapshot_finishes_once_after_stop_no_device_or_file() {
        let v = FakeVideo::new(17);
        let c = ticket(17);
        let d = ReplayDispatch::new(|| {});
        let gate = Arc::new(Pause::default());
        let a = FakeAudio::new(17, None, Some(gate.clone()));
        let aa = a.clone();
        let rt = start(v, c, &d, move || Ok(aa)).unwrap();
        eventually(|| rt.ready_ms() > 0);
        rt.request_save().unwrap();
        gate.wait();
        rt.stop();
        eventually(|| rt.cleanup_complete());
        assert!(rt.request_save().is_err());
        gate.release();
        eventually(|| a.jobs.load(Ordering::SeqCst) == 1);
        eventually(|| d.drain().into_iter().any(|n| n.is_ok()));
    }
    #[test]
    fn duplicate_or_foreign_arm_does_not_steal_the_active_token() {
        let v = FakeVideo::new(71);
        let d = ReplayDispatch::new(|| {});
        let gate = Arc::new(Pause::default());
        let p = gate.clone();
        let a = FakeAudio::new(71, None, None);
        let aa = a.clone();
        let rt = start(v.clone(), ticket(71), &d, move || {
            p.block();
            Ok(aa)
        })
        .unwrap();
        gate.wait();
        assert!(start(v.clone(), ticket(70), &d, || panic!("foreign opener")).is_err());
        assert!(start(v, ticket(71), &d, || panic!("duplicate opener")).is_err());
        gate.release();
        eventually(|| rt.ready_ms() > 0);
        rt.request_save().unwrap();
        eventually(|| a.jobs.load(Ordering::SeqCst) == 1);
        rt.stop();
        eventually(|| rt.cleanup_complete());
    }

    #[test]
    fn clock_headroom_within_pcm_budget_prevents_evicting_first_100ms_of_full_clip() {
        use crate::audio_replay::AudioReplay;
        let extra = NativeAvRuntime::audio_history_ms(15).unwrap();
        for (keep, expected_missing) in [(15000, 800), (extra, 0)] {
            let cap = AudioReplay::required_bytes(8000, 1, keep).unwrap();
            let mut ring = AudioReplay::new(8000, 1, keep, cap).unwrap();
            // Head of audio is 100ms ahead of the selected 15s of video.
            for i in 0..151u64 {
                ring.push_silence(10_000_000 + i * 1_000_000, 800).unwrap()
            }
            assert_eq!(
                ring.coverage(10_000_000, 160_000_000)
                    .unwrap()
                    .missing_frames,
                expected_missing
            );
            assert!(AudioReplay::new(8000, 1, keep, cap - 1).is_err()); // cannot grow beyond reserved budget
        }
    }
    #[test]
    fn partial_frame_after_click_is_omitted_not_stretched_or_copied() {
        let v = FakeVideo::new(9);
        v.arm().unwrap();
        let snap = || v.snapshot(9, 150_000_000).unwrap();
        let taken = video_at_click(snap(), 9304).unwrap();
        assert_eq!(
            (
                taken.start_qpc_100ns,
                taken.end_qpc_100ns,
                taken.units.len(),
                taken.bytes
            ),
            (8101, 9303, 2, 2)
        );
        assert!(video_at_click(snap(), 8500).is_err());
        assert!(video_at_click(snap(), 50_000_000).is_err());
    }

    #[test]
    fn wrong_video_retention_rejects_before_any_route_or_token_is_opened() {
        let v = FakeVideo::new(81);
        let d = ReplayDispatch::new(|| {});
        let result = NativeAvRuntime::start(
            v.clone(),
            ticket(81),
            60,
            &d,
            "unused".into(),
            "unused".into(),
            || panic!("must not open audio"),
        );
        assert!(result.is_err());
        assert!(!v.registered.load(Ordering::SeqCst));
        assert_eq!(v.phase(), BrokerPhase::Bound);
    }
}

#[cfg(test)]
#[path = "native_av_owned_smoke.rs"]
mod owned_smoke;
