//! Explicit, experimental selected application-tree audio. One application tree
//! per Arm avoids overlapping parent/child routes. Optional companion inputs are
//! only explicitly chosen recording endpoints; never a combined output mix.
use super::*;
use crate::{audio_devices::AudioFlow, audio_plan::PreparedAudioPlan};
pub use replay_process_audio::{AppIdentity, PinnedApp};
use replay_process_audio::{Packet, ProcessCapture};
type R<T> = Result<T, String>;
const PREFIX: &str = "app-tree:";
pub(super) fn reserved_id(s: &str) -> bool {
    s.get(..PREFIX.len())
        .is_some_and(|x| x.eq_ignore_ascii_case(PREFIX))
}
fn meta(id: AppIdentity, label: String) -> R<AudioSelection> {
    if id.pid <= 4 || id.pid == std::process::id() || id.created_filetime == 0 {
        return Err("choose one live application instance".into());
    }
    Ok(AudioSelection {
        label,
        device: AudioDevice {
            id: format!("{PREFIX}{}:{:016x}", id.pid, id.created_filetime),
            name: "Selected application and its child processes".into(),
            flow: AudioFlow::Render,
        },
    })
}
fn routes(
    id: AppIdentity,
    label: String,
    inputs: PreparedAudioPlan,
) -> R<(Vec<AudioSelection>, u64, usize)> {
    let (companions, ms, cap) = inputs.into_parts();
    if companions
        .iter()
        .any(|r| r.device.flow != AudioFlow::Capture || reserved_id(&r.device.id))
    {
        return Err("application mode accepts one application tree and explicit input endpoints only; do not mix a whole output into the application stem".into());
    }
    let mut all = Vec::with_capacity(1 + companions.len());
    all.push(meta(id, label)?);
    all.extend(companions);
    validate(&all, ms, cap)?;
    let min = AudioReplay::required_bytes(
        replay_process_audio::SAMPLE_RATE,
        replay_process_audio::CHANNELS,
        ms,
    )
    .map_err(|e| e.to_string())?;
    if cap < min {
        return Err("ring budget too small for the selected application alone".into());
    }
    Ok((all, ms, cap))
}
/// A held exact process identity, not a path/name/PID preference. Call at the
/// user's actual selection gesture; never restore from a numeric PID on startup.
pub struct ProcessTreePlan {
    target: Arc<PinnedApp>,
    selections: Vec<AudioSelection>,
    keep_ms: u64,
    budget: usize,
}
impl ProcessTreePlan {
    pub fn new(target: PinnedApp, label: String, inputs: PreparedAudioPlan) -> R<Self> {
        target.alive()?;
        let (selections, keep_ms, budget) = routes(target.identity(), label, inputs)?;
        Ok(Self {
            target: Arc::new(target),
            selections,
            keep_ms,
            budget,
        })
    }
    pub fn selections(&self) -> &[AudioSelection] {
        &self.selections
    }
    pub fn keep_ms(&self) -> u64 {
        self.keep_ms
    }
    pub(crate) fn into_parts(self) -> (Arc<PinnedApp>, Vec<AudioSelection>, u64, usize) {
        (self.target, self.selections, self.keep_ms, self.budget)
    }
}
enum Worker {
    App(ProcessCapture, Arc<events::Event>),
    Input(events::EventSource),
}
fn map_packet(p: Packet) -> AudioPacket {
    AudioPacket {
        samples: p.samples,
        frames: p.frames,
        qpc_100ns: p.qpc_100ns,
        device_frame: p.device_frame,
        discontinuity: p.discontinuity,
        silent: p.silent,
    }
}
impl Source for Worker {
    fn begin(&mut self) -> R<()> {
        match self {
            Self::App(p, _) => p.begin(),
            Self::Input(e) => e.begin(),
        }
    }
    fn fmt(&self) -> AudioFormat {
        match self {
            Self::App(..) => AudioFormat {
                sample_rate: replay_process_audio::SAMPLE_RATE,
                channels: replay_process_audio::CHANNELS,
                channel_mask: 3,
            },
            Self::Input(e) => e.fmt(),
        }
    }
    fn packet(&mut self, scratch: &mut Vec<i16>) -> R<Option<AudioPacket>> {
        match self {
            Self::App(p, _) => p.read_for_worker(scratch).map(|v| v.map(map_packet)),
            Self::Input(e) => e.packet(scratch),
        }
    }
    fn idle(&self, levels: &mut Collector) -> R<()> {
        match self {
            Self::App(p, stop) => {
                let (root, ready) = p.wait_handles()?;
                events::wait_process(stop, root, ready, levels)
            }
            Self::Input(e) => e.idle(levels),
        }
    }
}
#[derive(Debug, PartialEq)]
enum RouteKind {
    App,
    Input,
}
fn kind(root: &AudioSelection, s: &AudioSelection) -> R<RouteKind> {
    if s == root {
        return Ok(RouteKind::App);
    }
    if s.device.flow == AudioFlow::Capture && !reserved_id(&s.device.id) {
        Ok(RouteKind::Input)
    } else {
        Err("unrecognized or overlapping application audio route; no fallback".into())
    }
}
impl AudioSession {
    pub(crate) fn arm_application(
        generation: u64,
        target: Arc<PinnedApp>,
        all: Vec<AudioSelection>,
        ms: u64,
        budget: usize,
        cancel: CaptureStop,
    ) -> R<Self> {
        if generation == 0 || cancel.cancelled() {
            return Err("invalid or cancelled application Arm".into());
        }
        validate(&all, ms, budget)?;
        let root = meta(target.identity(), all[0].label.clone())?;
        if root != all[0] {
            return Err("application instance differs from the authorized selection".into());
        }
        for s in &all {
            kind(&root, s)?;
        }
        target.alive()?;
        events::require_process_os()?;
        let stop = cancel.register_event()?;
        let mut r = Self::arm_inner(all, ms, budget, cancel, move |s, l| {
            l.check()?;
            match kind(&root, s)? {
                RouteKind::App => {
                    let flag = l.stop.clone();
                    ProcessCapture::prepare(target.clone(), Arc::new(move || flag.cancelled()))
                        .map(|p| Worker::App(p, stop.clone()))
                }
                RouteKind::Input => {
                    events::EventSource::prepare(&s.device.id, s.device.flow, stop.clone(), || {
                        l.check()
                    })
                    .map(Worker::Input)
                }
            }
        })?;
        r.generation = generation;
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_plan::AudioPlan;
    fn id() -> AppIdentity {
        AppIdentity {
            pid: if std::process::id() == 123456 {
                123457
            } else {
                123456
            },
            created_filetime: 123456780,
        }
    }
    fn input(n: &str, flow: AudioFlow) -> AudioDevice {
        AudioDevice {
            id: n.into(),
            name: "Same display name".into(),
            flow,
        }
    }
    fn plan(s: &[(AudioDevice, &str)]) -> PreparedAudioPlan {
        let mut p = AudioPlan::default();
        let mut list = vec![];
        for (d, label) in s {
            p.add(d, *label).unwrap();
            list.push(d.clone());
        }
        p.prepare(&list, 1000, 2 << 20).unwrap()
    }
    #[test]
    fn default_pid_and_overlapping_or_spoofed_routes_refuse_before_activation() {
        for bad in [
            AppIdentity { pid: 0, ..id() },
            AppIdentity { pid: 4, ..id() },
            AppIdentity {
                pid: std::process::id(),
                ..id()
            },
            AppIdentity {
                created_filetime: 0,
                ..id()
            },
        ] {
            assert!(routes(bad, "Game".into(), plan(&[])).is_err());
        }
        assert!(
            routes(
                id(),
                "Game".into(),
                plan(&[(input("speaker1", AudioFlow::Render), "Desktop")])
            )
            .is_err()
        );
        assert!(
            routes(
                id(),
                "Game".into(),
                plan(&[(input("mic1", AudioFlow::Capture), "game")])
            )
            .is_err()
        );
        assert!(
            routes(
                id(),
                "Game".into(),
                plan(&[(input("App-Tree:1:fake", AudioFlow::Capture), "Other")])
            )
            .is_err()
        );
    }
    #[test]
    fn birthstamp_and_route_kind_never_follow_label_or_reset_to_render() {
        let (v, _, _) = routes(
            id(),
            "Game".into(),
            plan(&[(input("mic1", AudioFlow::Capture), "Mic")]),
        )
        .unwrap();
        assert_eq!(kind(&v[0], &v[0]).unwrap(), RouteKind::App);
        assert_eq!(kind(&v[0], &v[1]).unwrap(), RouteKind::Input);
        let stale = meta(
            AppIdentity {
                created_filetime: id().created_filetime + 1,
                ..id()
            },
            "Game".into(),
        )
        .unwrap();
        assert!(kind(&v[0], &stale).is_err());
        let mut changed = v[0].clone();
        changed.device.flow = AudioFlow::Capture;
        assert!(kind(&v[0], &changed).is_err());
        let foreign = AudioSelection {
            device: input("other", AudioFlow::Render),
            label: "Game".into(),
        };
        assert!(kind(&v[0], &foreign).is_err());
    }
    #[test]
    fn generated_packets_keep_clock_and_flags_and_move_the_vec_without_copy() {
        let samples = vec![3, -2, 1, 0];
        let ptr = samples.as_ptr();
        let p = map_packet(Packet {
            samples,
            frames: 2,
            qpc_100ns: Some(100_234),
            device_frame: 312,
            discontinuity: true,
            silent: false,
        });
        assert_eq!(p.samples.as_ptr(), ptr);
        assert_eq!(p.frames, 2);
        assert_eq!(
            (p.device_frame, p.qpc_100ns, p.discontinuity),
            (312, Some(100_234), true)
        );
        let p = map_packet(Packet {
            samples: vec![0, 0],
            frames: 1,
            qpc_100ns: None,
            device_frame: 314,
            discontinuity: false,
            silent: true,
        });
        assert!(p.qpc_100ns.is_none() && p.silent);
    }
    #[test]
    fn generated_app_and_input_use_shared_clock_and_revoke_together() {
        let (v, ms, cap) = routes(
            id(),
            "Game".into(),
            plan(&[(input("fake-mic", AudioFlow::Capture), "Input")]),
        )
        .unwrap();
        let chosen = v[0].clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let fail = stopped.clone();
        let flag = CaptureStop::default();
        let mut session =
            AudioSession::arm_test_packets(91, v.clone(), ms, cap, flag.clone(), move |s| {
                let app = kind(&chosen, s)? == RouteKind::App;
                let loss = fail.clone();
                let mut done = false;
                let (rate, ch, sample) = if app {
                    (44100, 2, 123i16)
                } else {
                    (48000, 1, -456i16)
                };
                Ok((
                    AudioFormat {
                        sample_rate: rate,
                        channels: ch,
                        channel_mask: 0,
                    },
                    Box::new(move || {
                        if app && loss.load(Ordering::Acquire) {
                            return Err("owned fake root exited".into());
                        }
                        if done {
                            return Ok(None);
                        }
                        done = true;
                        let frames = rate / 100;
                        Ok(Some(map_packet(Packet {
                            samples: vec![sample; frames as usize * usize::from(ch)],
                            frames,
                            qpc_100ns: Some(10_000_000),
                            device_frame: 0,
                            discontinuity: false,
                            silent: false,
                        })))
                    }),
                ))
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let snap = loop {
            if let Ok(s) = session.snapshot(10_000_000, 10_100_000) {
                break s;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        };
        assert_eq!(snap.generation(), 91);
        assert_eq!(snap.interval(), (10_000_000, 10_100_000));
        assert_eq!(snap.tracks().len(), 2);
        for (stem, expected) in snap.tracks().iter().zip(&v) {
            assert_eq!(&stem.selection, expected);
            assert_eq!(stem.sample_coverage.missing_frames, 0);
        }
        assert_eq!(snap.tracks()[0].pcm.samples, vec![123; 882]);
        assert_eq!(snap.tracks()[1].pcm.samples, vec![-456; 480]);
        drop(snap);
        stopped.store(true, Ordering::Release);
        while !flag.cancelled() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(
            session
                .status()
                .unwrap_err()
                .contains("Game: owned fake root exited")
        );
        assert!(session.snapshot(10_000_000, 10_100_000).is_err());
        session.stop();
    }

    #[test]
    #[ignore = "private inert child for process metadata only"]
    fn metadata_helper() {
        use std::io::Read;
        let _ = std::io::stdin().read(&mut [0; 1]);
    }
    #[test]
    fn metadata_only_pin_freeze_and_cancel_never_opens_a_source() {
        use std::process::{Child, Command, Stdio};
        struct Owned(Child);
        impl Drop for Owned {
            fn drop(&mut self) {
                drop(self.0.stdin.take());
                let _ = self.0.wait();
            }
        }
        let mut child = Owned(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "audio_session::app::tests::metadata_helper",
                    "--ignored",
                    "--quiet",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let held = PinnedApp::at_selection(child.0.id()).unwrap();
        let instance = held.identity();
        assert!(
            PinnedApp::pin_expected(AppIdentity {
                created_filetime: instance.created_filetime + 1,
                ..instance
            })
            .is_err()
        );
        let prepared = ProcessTreePlan::new(held, "Game".into(), plan(&[])).unwrap();
        let (frozen, ticket) =
            crate::native_audio_binding::FrozenAudioArm::freeze_application(17, prepared)
                .unwrap()
                .into_pending();
        ticket.cancel();
        assert!(matches!(frozen.arm(),Err(s) if s.contains("cancelled")));
        // Still-held handle to an exited exact process becomes unarmable even if the name persists.
        let h = PinnedApp::pin_expected(instance).unwrap();
        drop(child.0.stdin.take());
        let _ = child.0.wait().unwrap();
        assert!(ProcessTreePlan::new(h, "Game".into(), plan(&[])).is_err());
    }
}
