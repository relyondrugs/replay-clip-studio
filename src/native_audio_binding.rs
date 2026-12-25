//! Device-free frozen source intent and an explicit, same-generation audio Arm.
//! The native video host owns the binding. On failed video startup, source loss,
//! user Stop or broker cancellation, call stop. No automatic fallback/restart.
//! Snapshot and shutdown can do work; call them on the host coordinator, not the UI.
use crate::{
    audio_plan::PreparedAudioPlan,
    audio_session::{AudioMeters, AudioSelection, AudioSession, AudioSnapshot, CaptureStop},
    native_replay::Snapshot as VideoSnapshot,
    native_save::AudioIntent,
};
use std::sync::{Arc, Mutex, MutexGuard};
type R<T> = Result<T, String>;

/// Revokes only its own one-shot ticket. Retain this in the host's Stop/terminal
/// hook before launching the opener. Cancellation never waits for a COM call or join.
#[derive(Clone)]
pub struct AudioArmCancellation {
    generation: u64,
    flag: CaptureStop,
}
impl AudioArmCancellation {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn cancel(&self) {
        self.flag.cancel();
    }
    pub fn is_cancelled(&self) -> bool {
        self.flag.cancelled()
    }
}
pub struct PendingAudioArm {
    frozen: FrozenAudioArm,
    cancel: AudioArmCancellation,
}
impl PendingAudioArm {
    #[cfg(test)]
    pub(crate) fn arm_generated<F>(self, open: F) -> R<NativeAudioBinding>
    where
        F: Fn(&AudioSelection) -> R<crate::audio_session::TestPackets> + Send + Sync + 'static,
    {
        let flag = self.cancel.flag;
        self.frozen
            .arm_controlled(flag.clone(), move |g, s, ms, cap| {
                Ok(Box::new(AudioSession::arm_test_packets(
                    g, s, ms, cap, flag, open,
                )?))
            })
    }
    /// Run on a background Arm coordinator only. Callers must still compare the
    /// host epoch and broker phase before publishing the binding / queueing video Arm.
    pub fn arm(self) -> R<NativeAudioBinding> {
        let cancel = self.cancel.flag;
        #[cfg(feature = "native-app-audio")]
        if let Some(target) = self.frozen.process.clone() {
            let f = cancel.clone();
            return self.frozen.arm_controlled(cancel, move |g, s, ms, cap| {
                Ok(Box::new(AudioSession::arm_application(
                    g, target, s, ms, cap, f,
                )?))
            });
        }

        let f = cancel.clone();
        self.frozen.arm_controlled(cancel, move |g, s, ms, cap| {
            Ok(Box::new(AudioSession::arm_cancellable(g, s, ms, cap, f)?))
        })
    }
}
pub struct FrozenAudioArm {
    #[cfg(feature = "native-app-audio")]
    process: Option<Arc<crate::audio_session::app::PinnedApp>>,
    generation: u64,
    expected: Vec<AudioSelection>,
    keep_ms: u64,
    budget: usize,
}
impl FrozenAudioArm {
    /// Freeze a plan, not a device. The generation must come from the same host
    /// that authorizes the explicitly selected native video session.
    pub fn freeze(generation: u64, prepared: PreparedAudioPlan) -> R<Self> {
        if generation == 0 {
            return Err("cannot freeze audio for an unissued generation".into());
        }
        let (expected, keep_ms, budget) = prepared.into_parts();
        Ok(Self {
            #[cfg(feature = "native-app-audio")]
            process: None,
            generation,
            expected,
            keep_ms,
            budget,
        })
    }
    /// Explicitly pinned one-app PLUS optional selected capture endpoints. Never
    /// reconstruct an app from the descriptive route metadata used by the mux.
    #[cfg(feature = "native-app-audio")]
    pub fn freeze_application(
        generation: u64,
        plan: crate::audio_session::app::ProcessTreePlan,
    ) -> R<Self> {
        if generation == 0 {
            return Err("unissued application audio generation".into());
        }
        let (target, expected, keep_ms, budget) = plan.into_parts();
        Ok(Self {
            process: Some(target),
            generation,
            expected,
            keep_ms,
            budget,
        })
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn expected(&self) -> &[AudioSelection] {
        &self.expected
    }
    /// Deliberate user Arm only. The empty plan has no backend; a failed nonempty
    /// Arm returns an error and never turns into a video-only plan.
    pub fn arm(self) -> R<NativeAudioBinding> {
        self.into_pending().0.arm()
    }
    /// Creates inert handles; neither argument opens a device. The pending half
    /// is not Clone, so the same authorization cannot start a second arm.
    pub fn into_pending(self) -> (PendingAudioArm, AudioArmCancellation) {
        let c = AudioArmCancellation {
            generation: self.generation,
            flag: CaptureStop::default(),
        };
        (
            PendingAudioArm {
                frozen: self,
                cancel: c.clone(),
            },
            c,
        )
    }
    #[cfg(test)]
    fn arm_with(
        self,
        open: impl FnOnce(u64, Vec<AudioSelection>, u64, usize) -> R<Box<dyn Backend>>,
    ) -> R<NativeAudioBinding> {
        self.arm_controlled(CaptureStop::default(), open)
    }
    fn arm_controlled(
        self,
        cancel: CaptureStop,
        open: impl FnOnce(u64, Vec<AudioSelection>, u64, usize) -> R<Box<dyn Backend>>,
    ) -> R<NativeAudioBinding> {
        if cancel.cancelled() {
            return Err("audio Arm cancelled".into());
        }
        let mode = if self.expected.is_empty() {
            Mode::VideoOnly
        } else {
            let mut backend = open(
                self.generation,
                self.expected.clone(),
                self.keep_ms,
                self.budget,
            )?;
            if cancel.cancelled() {
                backend.stop();
                return Err("audio Arm cancelled".into());
            }
            if let Err(err) = backend.status() {
                backend.stop();
                return Err(err);
            }
            Mode::Selected(backend)
        };
        let meters = match &mode {
            Mode::Selected(b) => b.meters(),
            _ => None,
        };
        Ok(NativeAudioBinding {
            core: Arc::new(Core {
                generation: self.generation,
                expected: self.expected.into(),
                max_ticks: self.keep_ms * 10_000,
                revoked: cancel,
                meters,
                mode: Mutex::new(mode),
            }),
        })
    }
}

trait Backend: Send + Sync {
    fn meters(&self) -> Option<AudioMeters> {
        None
    }
    fn status(&self) -> R<()>;
    fn snapshot(&self, start: u64, end: u64) -> R<AudioSnapshot>;
    fn stop(&mut self);
}
impl Backend for AudioSession {
    fn meters(&self) -> Option<AudioMeters> {
        Some(AudioSession::meters(self))
    }
    fn status(&self) -> R<()> {
        AudioSession::status(self)
    }
    fn snapshot(&self, start: u64, end: u64) -> R<AudioSnapshot> {
        AudioSession::snapshot(self, start, end)
    }
    fn stop(&mut self) {
        AudioSession::stop(self)
    }
}
enum Mode {
    VideoOnly,
    Selected(Box<dyn Backend>),
    Closed,
}
struct Core {
    generation: u64,
    expected: Arc<[AudioSelection]>,
    max_ticks: u64,
    revoked: CaptureStop,
    mode: Mutex<Mode>,
    meters: Option<AudioMeters>,
}
impl Core {
    fn close_locked(&self, mode: &mut Mode) {
        self.revoked.cancel();
        if let Mode::Selected(mut worker) = std::mem::replace(mode, Mode::Closed) {
            worker.stop()
        }
    }
    fn checked(&self) -> R<MutexGuard<'_, Mode>> {
        if self.revoked.cancelled() {
            return Err("native audio binding was revoked".into());
        }
        let mut m = match self.mode.lock() {
            Ok(m) => m,
            Err(e) => {
                self.close_locked(&mut e.into_inner());
                return Err("audio coordinator state was interrupted".into());
            }
        };
        if self.revoked.cancelled() || matches!(*m, Mode::Closed) {
            return Err("native audio binding was revoked".into());
        }
        if let Mode::Selected(worker) = &*m {
            if let Err(e) = worker.status() {
                self.close_locked(&mut m);
                return Err(e);
            }
        }
        Ok(m)
    }
    fn close(&self) {
        // Visibility first: queued export/snapshot callers fail while Stop waits
        // for an already-running bounded copy. Stop never silently re-arms.
        self.revoked.cancel();
        let mut m = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        self.close_locked(&mut m);
    }
}

pub struct NativeAudioBinding {
    core: Arc<Core>,
}
impl NativeAudioBinding {
    /// Detached nonblocking scalar telemetry; does not take the snapshot/mode lock.
    pub fn meters(&self) -> Option<AudioMeters> {
        self.core.meters.clone()
    }
    pub fn generation(&self) -> u64 {
        self.core.generation
    }
    pub fn expected(&self) -> &[AudioSelection] {
        &self.core.expected
    }
    pub fn status(&self) -> R<()> {
        drop(self.core.checked()?);
        Ok(())
    }
    /// No caller-supplied timestamps: use the actual retained video snapshot.
    pub fn snapshot_for(&self, video: &VideoSnapshot) -> R<BoundAudioSnapshot> {
        let g = video.generation;
        let start = video.start_qpc_100ns;
        let end = video.end_qpc_100ns;
        if g != self.core.generation {
            return Err("video snapshot belongs to a different Arm".into());
        }
        if start >= end || end - start > self.core.max_ticks {
            return Err("invalid native video capture interval".into());
        }
        let mut mode = self.core.checked()?;
        let capture = match &*mode {
            Mode::Closed => return Err("native audio binding was revoked".into()),
            Mode::VideoOnly => None,
            Mode::Selected(worker) => {
                // Warm-up/no overlap is a save failure, not permission to omit the stem.
                let snap = worker.snapshot(start, end)?;
                if snap.generation() != g
                    || snap.interval() != (start, end)
                    || !snap
                        .tracks()
                        .iter()
                        .map(|t| &t.selection)
                        .eq(self.core.expected.iter())
                {
                    self.core.close_locked(&mut mode);
                    return Err("captured routes, interval or generation diverged from the frozen audio plan".into());
                }
                Some(snap)
            }
        };
        drop(mode);
        self.status()?;
        Ok(BoundAudioSnapshot {
            core: self.core.clone(),
            range: (start, end),
            capture,
        })
    }
    pub fn stop(&self) {
        self.core.close()
    }
}
impl Drop for NativeAudioBinding {
    fn drop(&mut self) {
        self.stop()
    }
}

/// Detached PCM can be held during export; this handle does not keep capture
/// alive once the owning binding stops. Check intent immediately before export.
/// A caller's already-authorized mux operation still needs the host's own
/// publication gate if Stop should cancel publication while encoding is underway.
pub struct BoundAudioSnapshot {
    core: Arc<Core>,
    range: (u64, u64),
    capture: Option<AudioSnapshot>,
}
impl BoundAudioSnapshot {
    /// Transfer the detached snapshot at an explicit live-generation commit point.
    /// Commit is not authorization to publish: the host must still accept its matching
    /// SaveCoordinator token before giving this object to an export worker.
    pub fn commit(self) -> R<CommittedAudioSnapshot> {
        let mode = self.core.checked()?;
        let kind_matches = matches!(
            (&*mode, &self.capture),
            (Mode::VideoOnly, None) | (Mode::Selected(_), Some(_))
        );
        if !kind_matches || self.core.revoked.cancelled() {
            return Err("audio generation revoked before save commit".into());
        }
        // Linearization point: the active flag above was read while holding the
        // binding lock. A later Stop may tear down streams but not this detached PCM.
        Ok(CommittedAudioSnapshot {
            generation: self.core.generation,
            range: self.range,
            expected: self.core.expected.clone(),
            capture: self.capture,
        })
    }
    pub fn generation(&self) -> u64 {
        self.core.generation
    }
    pub fn interval(&self) -> (u64, u64) {
        self.range
    }
    pub fn intent(&self) -> R<AudioIntent<'_>> {
        let mode = self.core.checked()?;
        match (&*mode, &self.capture) {
            (Mode::VideoOnly, None) => Ok(AudioIntent::VideoOnly {
                generation: self.core.generation,
            }),
            (Mode::Selected(_), Some(captured)) => Ok(AudioIntent::Selected {
                generation: self.core.generation,
                expected: &self.core.expected,
                captured,
            }),
            _ => Err("cannot build export intent for an absent selected capture".into()),
        }
    }
    pub fn intent_for(&self, video: &VideoSnapshot) -> R<AudioIntent<'_>> {
        if video.generation != self.generation()
            || (video.start_qpc_100ns, video.end_qpc_100ns) != self.range
        {
            return Err("wrong video snapshot supplied for export".into());
        }
        self.intent()
    }
}

/// Owned export data only: no capture backend, stop observer or device handle.
pub struct CommittedAudioSnapshot {
    generation: u64,
    range: (u64, u64),
    expected: Arc<[AudioSelection]>,
    capture: Option<AudioSnapshot>,
}
impl CommittedAudioSnapshot {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn interval(&self) -> (u64, u64) {
        self.range
    }
    pub fn intent_for(&self, video: &VideoSnapshot) -> R<AudioIntent<'_>> {
        if video.generation != self.generation
            || (video.start_qpc_100ns, video.end_qpc_100ns) != self.range
        {
            return Err("committed audio does not belong to that video snapshot".into());
        }
        match (&self.capture, self.expected.is_empty()) {
            (None, true) => Ok(AudioIntent::VideoOnly {
                generation: self.generation,
            }),
            (Some(captured), false) => Ok(AudioIntent::Selected {
                generation: self.generation,
                expected: &self.expected,
                captured,
            }),
            _ => Err("invalid committed selection; no video-only fallback".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio_devices::{AudioDevice, AudioFlow},
        audio_plan::AudioPlan,
        audio_replay::AlignedPcm,
        audio_session::{Coverage, StemSnapshot},
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as O};
    fn device(id: &str) -> AudioDevice {
        AudioDevice {
            id: id.into(),
            name: "driver name".into(),
            flow: AudioFlow::Render,
        }
    }
    fn prepared(selected: bool) -> PreparedAudioPlan {
        let devices = [device("fixture-a"), device("fixture-b")];
        let mut p = AudioPlan::default();
        if selected {
            p.add(&devices[0], "Game").unwrap();
            p.add(&devices[1], "Chat").unwrap()
        }
        p.prepare(&devices, 1_000, 262_144).unwrap()
    }
    fn video(generation: u64, start_qpc_100ns: u64, end_qpc_100ns: u64) -> VideoSnapshot {
        VideoSnapshot {
            generation,
            start_qpc_100ns,
            end_qpc_100ns,
            units: vec![],
            bytes: 0,
        }
    }
    #[derive(Default)]
    struct Stats {
        calls: AtomicUsize,
        stops: AtomicUsize,
        lost: AtomicBool,
    }
    struct Fake {
        g: u64,
        selections: Vec<AudioSelection>,
        stats: Arc<Stats>,
        fault: u8,
    }
    impl Backend for Fake {
        fn status(&self) -> R<()> {
            if self.stats.lost.load(O::Acquire) {
                Err("fixture source lost".into())
            } else {
                Ok(())
            }
        }
        fn stop(&mut self) {
            self.stats.stops.fetch_add(1, O::AcqRel);
        }
        fn snapshot(&self, start: u64, end: u64) -> R<AudioSnapshot> {
            self.stats.calls.fetch_add(1, O::AcqRel);
            if self.fault == 4 {
                return Err("fixture still warming up".into());
            }
            let mut stems: Vec<_> = self
                .selections
                .iter()
                .map(|sel| StemSnapshot {
                    selection: sel.clone(),
                    pcm: AlignedPcm {
                        sample_rate: 8_000,
                        channels: 1,
                        samples: vec![0; 8],
                    },
                    channel_mask: 0,
                    coverage: Coverage::default(),
                    sample_coverage: Default::default(),
                    unobserved_lead_100ns: 0,
                    unobserved_tail_100ns: 0,
                })
                .collect();
            if self.fault == 3 {
                stems.reverse()
            }
            Ok(AudioSnapshot::synthetic(
                self.g + u64::from(self.fault == 1),
                start,
                end + u64::from(self.fault == 2),
                stems,
            ))
        }
    }
    fn bind(stats: Arc<Stats>, fault: u8) -> NativeAudioBinding {
        FrozenAudioArm::freeze(19, prepared(true))
            .unwrap()
            .arm_with(move |g, s, ms, b| {
                assert_eq!((g, ms, b), (19, 1000, 262144));
                Ok(Box::new(Fake {
                    g,
                    selections: s,
                    stats,
                    fault,
                }))
            })
            .unwrap()
    }
    #[test]
    fn no_permission_from_zero_generation_or_empty_routes() {
        assert!(FrozenAudioArm::freeze(0, prepared(true)).is_err());
        let b = FrozenAudioArm::freeze(7, prepared(false))
            .unwrap()
            .arm_with(|_, _, _, _| panic!("video only must not open devices"))
            .unwrap();
        let snap = b.snapshot_for(&video(7, 30, 90)).unwrap();
        assert!(matches!(
            snap.intent().unwrap(),
            AudioIntent::VideoOnly { generation: 7 }
        ));
        assert!(snap.intent_for(&video(7, 32, 90)).is_err());
        b.stop();
        assert!(snap.intent().is_err());
    }
    #[test]
    fn freezes_expected_routes_uses_video_interval_and_rejects_old_saves() {
        let stats = Arc::new(Stats::default());
        let b = bind(stats.clone(), 0);
        assert!(b.snapshot_for(&video(18, 30, 90)).is_err());
        assert!(b.snapshot_for(&video(19, 90, 90)).is_err());
        assert_eq!(stats.calls.load(O::Acquire), 0);
        let v = video(19, 30, 90);
        let audio = b.snapshot_for(&v).unwrap();
        match audio.intent_for(&v).unwrap() {
            AudioIntent::Selected {
                generation,
                expected,
                captured,
            } => {
                assert_eq!(generation, 19);
                assert_eq!(expected[0].device.id, "fixture-a");
                assert_eq!(expected[1].label, "Chat");
                assert_eq!(captured.interval(), (30, 90));
            }
            _ => panic!("selected routes were dropped"),
        }
        b.stop();
        b.stop();
        assert!(audio.intent().is_err());
        assert!(b.snapshot_for(&v).is_err());
        assert_eq!(stats.stops.load(O::Acquire), 1);
    }
    #[test]
    fn corrupted_generation_range_or_order_revokes_instead_of_falling_back() {
        for fault in 1..=3 {
            let stats = Arc::new(Stats::default());
            let b = bind(stats.clone(), fault);
            assert!(b.snapshot_for(&video(19, 30, 90)).is_err());
            assert!(b.status().is_err());
            assert_eq!(stats.stops.load(O::Acquire), 1);
        }
    }
    #[test]
    fn failed_arm_warmup_and_unplug_never_produce_video_only() {
        let denied = FrozenAudioArm::freeze(2, prepared(true))
            .unwrap()
            .arm_with(|_, _, _, _| Err("device unavailable".into()));
        assert!(denied.is_err());
        let s = Arc::new(Stats::default());
        let b = bind(s.clone(), 4);
        assert!(b.snapshot_for(&video(19, 30, 90)).is_err());
        assert!(b.status().is_ok());
        drop(b);
        assert_eq!(s.stops.load(O::Acquire), 1);
        let s = Arc::new(Stats::default());
        let b = bind(s.clone(), 0);
        let a = b.snapshot_for(&video(19, 30, 90)).unwrap();
        s.lost.store(true, O::Release);
        assert!(a.intent().is_err());
        assert!(b.status().is_err());
        assert_eq!(s.stops.load(O::Acquire), 1);
    }
    #[test]
    fn stop_before_commit_rejects_but_stop_after_commit_preserves_accepted_material() {
        let v = video(19, 30, 90);
        let before = bind(Arc::new(Stats::default()), 0);
        let pending = before.snapshot_for(&v).unwrap();
        before.stop();
        assert!(pending.commit().is_err());

        let stats = Arc::new(Stats::default());
        let after = bind(stats.clone(), 0);
        let committed = after.snapshot_for(&v).unwrap().commit().unwrap();
        after.stop();
        drop(after);
        assert_eq!(stats.stops.load(O::Acquire), 1);
        assert!(committed.intent_for(&video(20, 30, 90)).is_err());
        assert!(committed.intent_for(&video(19, 30, 89)).is_err());
        match committed.intent_for(&v).unwrap() {
            AudioIntent::Selected {
                generation,
                expected,
                captured,
            } => {
                assert_eq!(generation, 19);
                assert_eq!(expected.len(), 2);
                assert_eq!(expected[1].label, "Chat");
                assert_eq!(captured.generation(), 19);
                assert_eq!(captured.interval(), (30, 90));
            }
            _ => panic!("accepted selected audio became video-only"),
        }
        let b = FrozenAudioArm::freeze(19, prepared(false))
            .unwrap()
            .arm_with(|_, _, _, _| panic!("empty plan must not open"))
            .unwrap();
        let c = b.snapshot_for(&v).unwrap().commit().unwrap();
        b.stop();
        assert!(matches!(
            c.intent_for(&v).unwrap(),
            AudioIntent::VideoOnly { generation: 19 }
        ));
    }

    #[test]
    fn terminal_cancel_before_start_never_calls_opener_or_weakens_the_plan() {
        for selected in [true, false] {
            let (pending, c) = FrozenAudioArm::freeze(12, prepared(selected))
                .unwrap()
                .into_pending();
            assert_eq!(c.generation(), 12);
            c.cancel();
            c.cancel();
            assert!(
                pending
                    .frozen
                    .arm_controlled(pending.cancel.flag, |_, _, _, _| panic!("unexpected open"))
                    .is_err()
            );
        }
    }
    #[test]
    fn cancel_of_inflight_arm_reaps_late_success_and_stale_ticket_cannot_cancel_new_binding() {
        let stats = Arc::new(Stats::default());
        let (old, stop_old) = FrozenAudioArm::freeze(4, prepared(true))
            .unwrap()
            .into_pending();
        let c = stop_old.clone();
        let counts = stats.clone();
        let r = old
            .frozen
            .arm_controlled(old.cancel.flag, move |g, s, _, _| {
                c.cancel();
                Ok(Box::new(Fake {
                    g,
                    selections: s,
                    stats: counts,
                    fault: 0,
                }))
            });
        assert!(r.is_err());
        assert_eq!(stats.stops.load(O::Acquire), 1);
        let (new, stop_new) = FrozenAudioArm::freeze(5, prepared(false))
            .unwrap()
            .into_pending();
        let b = new
            .frozen
            .arm_controlled(new.cancel.flag, |_, _, _, _| panic!("must stay video only"))
            .unwrap();
        stop_old.cancel();
        assert!(b.status().is_ok());
        let v = video(5, 10, 30);
        let snap = b.snapshot_for(&v).unwrap();
        stop_new.cancel();
        assert!(snap.commit().is_err());
        assert!(b.status().is_err());
    }
}
