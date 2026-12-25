//! Isolated readiness plumbing for feature native-event-audio. No default devices.
//! Workers own real handles; a revoked ticket or retained meter only holds a Weak.
use super::{CaptureStop, Collector, Source};
use crate::{
    audio_devices::AudioFlow,
    wasapi_capture::{AudioFormat, AudioPacket, EndpointCapture},
};
use std::{
    ffi::c_void,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Arc,
    time::{Duration, Instant},
};
type R<T> = Result<T, String>;
type Raw = *mut c_void;
const HEALTH: Duration = Duration::from_secs(1);
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(attr: *const c_void, manual: i32, initial: i32, name: *const u16) -> Raw;
    fn SetEvent(h: Raw) -> i32;
    fn WaitForMultipleObjects(n: u32, handles: *const Raw, all: i32, timeout_ms: u32) -> u32;
}
#[repr(C)]
struct Version {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service: [u16; 128],
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(v: *mut Version) -> i32;
}
/// Windows 10 1703 first supported event-driven loopback without opening a second
/// (render) stream. Never create that workaround or silently change drivers.
pub(super) fn require_supported_os() -> R<()> {
    require_build(15063)
}
#[cfg(feature = "native-app-audio")]
pub(super) fn require_process_os() -> R<()> {
    require_build(20348)
}
fn require_build(min: u32) -> R<()> {
    let mut v = Version {
        size: size_of::<Version>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service: [0; 128],
    };
    if unsafe { RtlGetVersion(&mut v) } != 0 || !(v.major > 10 || v.major == 10 && v.build >= min) {
        return Err(format!(
            "Selected audio mode requires Windows build {min} or newer; no device opened"
        ));
    }
    Ok(())
}
pub(super) struct Event(OwnedHandle);
impl Event {
    pub(super) fn new(manual: bool) -> R<Self> {
        let h = unsafe { CreateEventW(std::ptr::null(), manual as i32, 0, std::ptr::null()) };
        if h.is_null() {
            return Err(format!(
                "CreateEventW(audio): {}",
                io::Error::last_os_error()
            ));
        }
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(h) }))
    }
    fn raw(&self) -> Raw {
        self.0.as_raw_handle()
    }
    pub(super) fn signal(&self) -> R<()> {
        if unsafe { SetEvent(self.raw()) } == 0 {
            return Err(format!("SetEvent(audio): {}", io::Error::last_os_error()));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Stop,
    Data,
    Timeout,
}
fn wait_pair(stop: &Event, ready: &Event, timeout_ms: u32) -> R<Wake> {
    // Both RAII handles are borrowed until return, Stop is manual-reset + first to win ties.
    match unsafe { WaitForMultipleObjects(2, [stop.raw(), ready.raw()].as_ptr(), 0, timeout_ms) } {
        0 => Ok(Wake::Stop),
        1 => Ok(Wake::Data),
        258 => Ok(Wake::Timeout),
        0xffff_ffff => Err(format!(
            "WaitForMultipleObjects(audio): {}",
            io::Error::last_os_error()
        )),
        v => Err(format!("unexpected audio wait status {v}")),
    }
}
// Called only after the exact source was drained. A timeout never contributes a frame.
// Meter publication may need an earlier one-off callback; it must not poll WASAPI.
// Once per silent second, return for an actual get-next-packet health probe so an
// unplugged device that stops signaling also fails closed.
fn after_drain(
    mut elapsed: impl FnMut() -> Duration,
    mut wait: impl FnMut(u32) -> R<Wake>,
    mut flush_and_next: impl FnMut() -> Option<u32>,
) -> R<()> {
    loop {
        let next = flush_and_next();
        let left = HEALTH.saturating_sub(elapsed());
        if left.is_zero() {
            return Ok(());
        }
        let health_ms = left.as_micros().div_ceil(1000).clamp(1, 1000) as u32;
        match wait(next.map_or(health_ms, |v| v.clamp(1, 100).min(health_ms)))? {
            Wake::Data | Wake::Stop => return Ok(()),
            Wake::Timeout => (),
        }
    }
}
/// No timer thread, no endpoint fallback. Explicit cancellation first; held root
/// process exit second (even when silent); process-audio readiness last.
#[cfg(feature = "native-app-audio")]
pub(super) fn wait_process(
    stop: &Event,
    process: std::os::windows::io::BorrowedHandle<'_>,
    ready: std::os::windows::io::BorrowedHandle<'_>,
    levels: &mut Collector,
) -> R<()> {
    let start = Instant::now();
    after_drain(
        || start.elapsed(),
        |ms| wait_app_handles(stop, process, ready, ms),
        || levels.flush_and_next(),
    )
}
#[cfg(feature = "native-app-audio")]
fn wait_app_handles(
    stop: &Event,
    process: std::os::windows::io::BorrowedHandle<'_>,
    ready: std::os::windows::io::BorrowedHandle<'_>,
    ms: u32,
) -> R<Wake> {
    let handles = [stop.raw(), process.as_raw_handle(), ready.as_raw_handle()];
    match unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, ms) } {
        0 => Ok(Wake::Stop),
        1 => Err("selected application exited; reselect it, no fallback".into()),
        2 => Ok(Wake::Data),
        258 => Ok(Wake::Timeout),
        _ => Err(format!(
            "process audio wait failed: {}",
            io::Error::last_os_error()
        )),
    }
}
/// Handles are declared after the stream: unhook/stop/release COM before closing
/// the data-ready handle even when prepare/Start/packet processing fails.
pub(super) struct EventSource {
    device: EndpointCapture,
    ready: Event,
    stop: Arc<Event>,
}
impl EventSource {
    pub(super) fn prepare(
        id: &str,
        flow: AudioFlow,
        stop: Arc<Event>,
        check: impl Fn() -> R<()>,
    ) -> R<Self> {
        check()?;
        let ready = Event::new(false)?;
        let device = EndpointCapture::prepare_event(id, flow, &ready.0, check)?;
        Ok(Self {
            device,
            ready,
            stop,
        })
    }
}
impl Source for EventSource {
    fn begin(&mut self) -> R<()> {
        self.device.begin()
    }
    fn fmt(&self) -> AudioFormat {
        self.device.format()
    }
    fn packet(&mut self, scratch: &mut Vec<i16>) -> R<Option<AudioPacket>> {
        self.device.read_for_worker(scratch)
    }
    fn idle(&self, levels: &mut Collector) -> R<()> {
        let start = Instant::now();
        after_drain(
            || start.elapsed(),
            |ms| wait_pair(&self.stop, &self.ready, ms),
            || levels.flush_and_next(),
        )
    }
}
impl CaptureStop {
    pub(super) fn register_event(&self) -> R<Arc<Event>> {
        if self.cancelled() {
            return Err("audio Arm cancelled".into());
        }
        let owned = Arc::new(Event::new(true)?);
        self.0
            .event
            .set(Arc::downgrade(&owned))
            .map_err(|_| "audio stop ticket already registered")?;
        // A cancellation racing initialization sees the published handle OR this check
        // sees the revoked flag; no worker may arm against an unobserved cancellation.
        if self.cancelled() {
            return Err("audio Arm cancelled".into());
        }
        Ok(owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        sync::{Barrier, mpsc},
        thread,
    };
    #[cfg(feature = "native-app-audio")]
    #[test]
    fn simulated_root_exit_wins_ready_and_explicit_stop_wins_both() {
        use std::os::windows::io::AsHandle;
        // Only anonymous kernel events, no process/device enumeration or audio IO.
        let stop = Event::new(true).unwrap();
        let root = Event::new(true).unwrap();
        let ready = Event::new(true).unwrap();
        let observed = || wait_app_handles(&stop, root.0.as_handle(), ready.0.as_handle(), 0);
        assert_eq!(observed().unwrap(), Wake::Timeout);
        ready.signal().unwrap();
        assert_eq!(observed().unwrap(), Wake::Data);
        root.signal().unwrap();
        assert!(
            observed()
                .unwrap_err()
                .contains("selected application exited")
        );
        stop.signal().unwrap();
        assert_eq!(observed().unwrap(), Wake::Stop);
    }
    #[test]
    fn token_wakes_three_quiet_workers_and_wins_simultaneous_readiness() {
        let ticket = CaptureStop::default();
        let stop = ticket.register_event().unwrap();
        let b = Arc::new(Barrier::new(4));
        let (tx, rx) = mpsc::channel();
        let mut j = Vec::new();
        for _ in 0..3 {
            let h = stop.clone();
            let b = b.clone();
            let tx = tx.clone();
            j.push(thread::spawn(move || {
                let data = Event::new(false).unwrap();
                b.wait();
                tx.send(wait_pair(&h, &data, 5000).unwrap()).unwrap();
            }));
        }
        b.wait();
        ticket.cancel();
        for _ in 0..3 {
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Wake::Stop);
        }
        for h in j {
            h.join().unwrap();
        }
        let data = Event::new(false).unwrap();
        data.signal().unwrap();
        assert_eq!(wait_pair(&stop, &data, 0).unwrap(), Wake::Stop);
        let weak = Arc::downgrade(&stop);
        drop(stop);
        assert!(weak.upgrade().is_none());
        let early = CaptureStop::default();
        early.cancel();
        assert!(early.register_event().is_err());
    }
    #[test]
    fn quiet_watchdog_and_meter_flush_have_no_fabricated_packets() {
        let clock = Cell::new(0);
        let mut n = 0;
        let mut flush = 0;
        after_drain(
            || Duration::from_millis(clock.get()),
            |ms| {
                assert_eq!(ms, if n == 0 { 70 } else { 930 });
                n += 1;
                clock.set(clock.get() + u64::from(ms));
                Ok(Wake::Timeout)
            },
            || {
                flush += 1;
                if flush == 1 { Some(70) } else { None }
            },
        )
        .unwrap();
        assert_eq!((n, clock.get()), (2, 1000)); // exactly one subsequent device health check
        let mut n = 0;
        after_drain(
            || Duration::ZERO,
            |ms| {
                n += 1;
                assert_eq!(ms, 1000);
                Ok(Wake::Data)
            },
            || None,
        )
        .unwrap();
        assert_eq!(n, 1);
        assert!(
            after_drain(
                || Duration::ZERO,
                |_| Err("synthetic broken wait".into()),
                || None
            )
            .is_err()
        );
    }
    #[test]
    fn actual_session_drains_two_owned_queues_and_revokes_both_on_failure() {
        use super::super::{AudioSelection, AudioSession};
        use crate::audio_devices::{AudioDevice, AudioFlow};
        use std::{
            collections::VecDeque,
            sync::{
                Mutex,
                atomic::{AtomicBool, Ordering},
            },
        };
        struct Feed {
            ready: Event,
            queue: Mutex<VecDeque<AudioPacket>>,
            failed: AtomicBool,
        }
        struct Fake {
            feed: Arc<Feed>,
            stop: Arc<Event>,
            asleep: mpsc::Sender<()>,
        }
        impl Source for Fake {
            fn fmt(&self) -> AudioFormat {
                AudioFormat {
                    sample_rate: 8000,
                    channels: 1,
                    channel_mask: 0,
                }
            }
            fn packet(&mut self, _: &mut Vec<i16>) -> R<Option<AudioPacket>> {
                if self.feed.failed.load(Ordering::Acquire) {
                    return Err("owned fake removed".into());
                }
                Ok(self.feed.queue.lock().unwrap().pop_front())
            }
            fn idle(&self, l: &mut Collector) -> R<()> {
                let start = Instant::now();
                let _ = self.asleep.send(());
                after_drain(
                    || start.elapsed(),
                    |ms| wait_pair(&self.stop, &self.feed.ready, ms),
                    || l.flush_and_next(),
                )
            }
        }
        let feed = || {
            Arc::new(Feed {
                ready: Event::new(false).unwrap(),
                queue: Mutex::new(VecDeque::new()),
                failed: AtomicBool::new(false),
            })
        };
        let a = feed();
        let b = feed();
        let a1 = a.clone();
        let b1 = b.clone();
        let stop = CaptureStop::default();
        let event = stop.register_event().unwrap();
        let (tx, rx) = mpsc::channel();
        let route = |name: &str| AudioSelection {
            label: name.into(),
            device: AudioDevice {
                id: name.into(),
                name: name.into(),
                flow: AudioFlow::Render,
            },
        };
        let mut s = AudioSession::arm_inner(
            vec![route("Game"), route("Chat")],
            20,
            16384,
            stop.clone(),
            move |r, _| {
                Ok(Fake {
                    feed: if r.label == "Game" {
                        a1.clone()
                    } else {
                        b1.clone()
                    },
                    stop: event.clone(),
                    asleep: tx.clone(),
                })
            },
        )
        .unwrap();
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        let start = 10_000_000;
        let end = start + 10_000;
        assert!(s.snapshot(start, end).is_err());
        for (f, value, silent) in [(&a, 432, false), (&b, 0, true)] {
            f.queue.lock().unwrap().push_back(AudioPacket {
                frames: 8,
                samples: vec![value; 8],
                qpc_100ns: Some(start),
                device_frame: 0,
                discontinuity: false,
                silent,
            });
            f.ready.signal().unwrap();
        }
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        let snap = s.snapshot(start, end).unwrap();
        assert_eq!(snap.tracks()[0].pcm.samples, [432; 8]);
        assert_eq!(snap.tracks()[1].pcm.samples, [0; 8]);
        assert!(
            snap.tracks()
                .iter()
                .all(|t| t.sample_coverage.missing_frames == 0)
        );
        drop(snap);
        a.failed.store(true, Ordering::Release);
        a.ready.signal().unwrap();
        let limit = Instant::now() + Duration::from_secs(2);
        while !stop.cancelled() {
            assert!(Instant::now() < limit);
            thread::yield_now();
        }
        assert!(s.status().unwrap_err().contains("owned fake removed"));
        assert!(s.snapshot(start, end).is_err());
        s.stop();
    }
    #[test]
    fn clock_error_or_panic_revokes_before_stalled_driver_drop() {
        use super::super::{AudioSelection, AudioSession};
        use crate::audio_devices::{AudioDevice, AudioFlow};
        use std::sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        };
        type Stalled = (mpsc::Sender<()>, mpsc::Receiver<()>);
        struct F {
            first: bool,
            bad: Option<bool>,
            data: Arc<Event>,
            stop: Arc<Event>,
            trigger: Arc<AtomicBool>,
            armed: mpsc::Sender<()>,
            stalled: Option<Stalled>,
            ended: mpsc::Sender<()>,
        }
        impl Drop for F {
            fn drop(&mut self) {
                if let Some((tx, rx)) = self.stalled.take() {
                    let _ = tx.send(());
                    let _ = rx.recv_timeout(Duration::from_secs(4));
                } else {
                    let _ = self.ended.send(());
                }
            }
        }
        impl Source for F {
            fn fmt(&self) -> AudioFormat {
                AudioFormat {
                    sample_rate: 8000,
                    channels: 1,
                    channel_mask: 0,
                }
            }
            fn packet(&mut self, _: &mut Vec<i16>) -> R<Option<AudioPacket>> {
                let start = if self.first {
                    self.first = false;
                    10_000_000
                } else if self.bad.is_some() && self.trigger.load(Ordering::Acquire) {
                    if self.bad == Some(true) {
                        panic!("owned fake invalidated during packet")
                    };
                    9_000_000
                } else {
                    return Ok(None);
                };
                Ok(Some(AudioPacket {
                    frames: 8,
                    samples: vec![19; 8],
                    qpc_100ns: Some(start),
                    device_frame: start,
                    discontinuity: false,
                    silent: false,
                }))
            }
            fn idle(&self, l: &mut Collector) -> R<()> {
                let t = Instant::now();
                let _ = self.armed.send(());
                after_drain(
                    || t.elapsed(),
                    |ms| wait_pair(&self.stop, &self.data, ms),
                    || l.flush_and_next(),
                )
            }
        }
        for panic_packet in [false, true] {
            let ticket = CaptureStop::default();
            let stop = ticket.register_event().unwrap();
            let trigger = Arc::new(AtomicBool::new(false));
            let arm_trigger = trigger.clone();
            let data = Arc::new(Event::new(false).unwrap());
            let arm_data = data.clone();
            let (stalled, in_drop) = mpsc::channel();
            let (release, hold) = mpsc::channel();
            let hold = Mutex::new(Some(hold));
            let (ended, retired) = mpsc::channel();
            let (armed, ready) = mpsc::channel();
            let route = |n: &str| AudioSelection {
                label: n.into(),
                device: AudioDevice {
                    id: n.into(),
                    name: n.into(),
                    flow: AudioFlow::Render,
                },
            };
            let mut s = AudioSession::arm_inner(
                vec![route("Game"), route("Chat")],
                20,
                16384,
                ticket.clone(),
                move |r, _| {
                    let fail = r.label == "Game";
                    Ok(F {
                        first: true,
                        bad: fail.then_some(panic_packet),
                        stop: stop.clone(),
                        data: if fail {
                            arm_data.clone()
                        } else {
                            Arc::new(Event::new(false)?)
                        },
                        trigger: arm_trigger.clone(),
                        armed: armed.clone(),
                        stalled: if fail {
                            Some((stalled.clone(), hold.lock().unwrap().take().unwrap()))
                        } else {
                            None
                        },
                        ended: ended.clone(),
                    })
                },
            )
            .unwrap();
            for _ in 0..2 {
                ready.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            drop(s.snapshot(10_000_000, 10_010_000).unwrap());
            trigger.store(true, Ordering::Release);
            data.signal().unwrap();
            in_drop.recv_timeout(Duration::from_secs(2)).unwrap();
            let revoked = ticket.cancelled();
            let reason = s.status().err().unwrap_or_default();
            let rejected = s.snapshot(10_000_000, 10_010_000).is_err();
            let sibling_reaped = retired.recv_timeout(Duration::from_secs(2)).is_ok();
            let _ = release.send(());
            s.stop();
            assert!(
                revoked && rejected && sibling_reaped,
                "must reject retained data and stop other route before stuck destructor finishes"
            );
            assert!(reason.contains(if panic_packet {
                "panicked"
            } else {
                "backwards"
            }));
        }
    }
}
