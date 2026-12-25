//! Observation only. A meter handle owns fixed-size readings, never PCM, OS
//! handles, or worker joins. The producer is independent of UI lock contention.
use super::{AudioPacket, Coverage, Life};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

const INTERVAL_MS: u64 = 100;
const ACTIVE_MS: u64 = 550;
const STALE_MS: u64 = 650;
const FULL_SCALE_HOLD_MS: u64 = 1000;
const FLOOR_DB: f32 = -96.;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeterHealth {
    WaitingForPacket,
    Measuring,
    Signal,
    Silence,
    NoRecentPackets,
    UnreliableTimestamp,
    Updating,
    Ended,
}
#[derive(Clone, Debug)]
pub struct RouteLevel {
    pub endpoint_id: Arc<str>,
    pub label: Arc<str>,
    pub health: MeterHealth,
    /// -96 dBFS is the display floor. None means no valid fresh measurement.
    pub peak_dbfs: Option<f32>,
    pub rms_dbfs: Option<f32>,
    /// A sampled i16 value reached a digital rail in the last second; not a
    /// claim of analog clipping or proof that source heard sound.
    pub full_scale: bool,
    pub last_packet_age_ms: Option<u64>,
    pub invalid_timestamps: u64,
    pub discontinuities: u64,
}
pub(super) struct MeterClock {
    origin: Instant,
    until: AtomicU64,
}
impl MeterClock {
    pub(super) fn new() -> Self {
        Self {
            origin: Instant::now(),
            until: AtomicU64::new(0),
        }
    }
    fn now(&self) -> u64 {
        self.origin.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }
    fn request(&self, at: u64) {
        self.until
            .fetch_max(at.saturating_add(ACTIVE_MS), Ordering::Relaxed);
    }
    fn watching(&self, at: u64) -> bool {
        at < self.until.load(Ordering::Relaxed)
    }
}
#[derive(Default, Clone, Copy)]
struct Published {
    at: Option<u64>,
    bad_stamp: bool,
    valid_levels: bool,
    peak: u16,
    rms: f32,
    rail: Option<u64>,
    bad_count: u64,
    discontinuities: u64,
}
#[derive(Default)]
pub(super) struct Channel(Mutex<Published>);
pub(super) struct Collector {
    clock: Arc<MeterClock>,
    out: Arc<Channel>,
    last_publish: Option<u64>,
    last_seen: Option<u64>,
    peak: u16,
    square_sum: u64,
    samples: u64,
    rail: Option<u64>,
    last_watched: Option<u64>,
    pending: Option<(bool, u64, u64)>,
}
impl Collector {
    pub(super) fn new(clock: Arc<MeterClock>, out: Arc<Channel>) -> Self {
        Self {
            clock,
            out,
            last_publish: None,
            last_seen: None,
            peak: 0,
            square_sum: 0,
            samples: 0,
            rail: None,
            last_watched: None,
            pending: None,
        }
    }
    pub(super) fn observe(&mut self, p: &AudioPacket, stats: Coverage) {
        let now = self.clock.now();
        self.at(now, p, stats)
    }
    fn reset(&mut self) {
        self.peak = 0;
        self.square_sum = 0;
        self.samples = 0
    }
    fn at(&mut self, now: u64, p: &AudioPacket, stats: Coverage) {
        if p.frames == 0 {
            return;
        }
        let gap = self
            .last_seen
            .is_some_and(|t| now.saturating_sub(t) > STALE_MS);
        self.last_seen = Some(now);
        let active = self.clock.watching(now);
        if gap
            || !active
            || self
                .last_watched
                .is_some_and(|t| now.saturating_sub(t) > ACTIVE_MS)
        {
            self.reset();
            self.rail = None
        }
        if active {
            self.last_watched = Some(now)
        } else {
            self.last_watched = None
        }
        if active && p.qpc_100ns.is_some() {
            if !p.silent {
                // All channels in this one route, exact integer peak and energy. Avoid
                // abs(i16::MIN) and avoid floating point/log per sample. No allocations.
                let (mut high, mut energy, mut rail) = (0u16, 0u64, false);
                for &v in &p.samples {
                    let a = v.unsigned_abs();
                    high = high.max(a);
                    energy += u64::from(a) * u64::from(a);
                    rail |= v == i16::MIN || v == i16::MAX;
                }
                self.peak = self.peak.max(high);
                self.square_sum = self.square_sum.saturating_add(energy);
                if rail {
                    self.rail = Some(now)
                }
            }
            // WASAPI explicit silence requires no PCM scan.
            self.samples = self.samples.saturating_add(p.samples.len() as u64);
        }
        self.pending = Some((
            p.qpc_100ns.is_none(),
            stats.invalid_timestamps,
            stats.discontinuities,
        ));
        self.publish(now);
    }
    // Only the event-driven experiment sleeps until an actual pending flush.
    #[cfg(feature = "native-event-audio")]
    pub(super) fn flush_and_next(&mut self) -> Option<u32> {
        self.idle();
        self.pending?;
        let now = self.clock.now();
        let due = self
            .last_publish
            .map_or(0, |t| t.saturating_add(INTERVAL_MS).saturating_sub(now));
        // Never busy-spin if a viewer currently holds the tiny metadata lock.
        Some(due.clamp(16, INTERVAL_MS) as u32)
    }
    pub(super) fn idle(&mut self) {
        if self.pending.is_some() {
            let now = self.clock.now();
            self.publish(now)
        }
    }
    fn publish(&mut self, now: u64) {
        let Some((bad_stamp, bad_count, discontinuities)) = self.pending else {
            return;
        };
        if self
            .last_publish
            .is_some_and(|t| now.saturating_sub(t) < INTERVAL_MS)
        {
            return;
        }
        // UI cannot slow down capture. Failed publication retries when another packet arrives.
        let Ok(mut dest) = self.out.0.try_lock() else {
            return;
        };
        let valid = self.clock.watching(now) && self.samples > 0 && !bad_stamp;
        *dest = Published {
            at: self.last_seen,
            bad_stamp,
            valid_levels: valid,
            peak: self.peak,
            rms: if valid {
                (self.square_sum as f64 / self.samples as f64).sqrt() as f32
            } else {
                0.
            },
            rail: self.rail,
            bad_count,
            discontinuities,
        };
        drop(dest);
        self.last_publish = Some(now);
        self.pending = None;
        self.reset();
    }
}
struct Entry {
    id: Arc<str>,
    label: Arc<str>,
    channel: Arc<Channel>,
}
struct Viewer {
    generation: u64,
    clock: Arc<MeterClock>,
    life: Arc<Life>,
    entries: Vec<Entry>,
}
/// Cheap to clone and safe to retain after Stop. Read at ~10 Hz while visible;
/// after 550ms without reads, producers stop scanning samples automatically.
#[derive(Clone)]
pub struct AudioMeters(Arc<Viewer>);
impl AudioMeters {
    pub(super) fn new(
        generation: u64,
        clock: Arc<MeterClock>,
        life: Arc<Life>,
        entries: impl Iterator<Item = (Arc<str>, Arc<str>, Arc<Channel>)>,
    ) -> Self {
        Self(Arc::new(Viewer {
            generation,
            clock,
            life,
            entries: entries
                .map(|(id, label, channel)| Entry { id, label, channel })
                .collect(),
        }))
    }
    pub fn generation(&self) -> u64 {
        self.0.generation
    }
    /// An optional diagnostic from an actual failed worker; never waits or joins.
    pub fn failure_reason(&self) -> Option<String> {
        if !self.0.life.stop.cancelled() {
            return None;
        }
        self.0.life.error.try_lock().ok().and_then(|g| g.clone())
    }
    /// Returns only bounded scalar readings for the explicitly armed source list.
    pub fn read(&self) -> Vec<RouteLevel> {
        self.read_at(self.0.clock.now())
    }
    fn read_at(&self, now: u64) -> Vec<RouteLevel> {
        let stopped = self.0.life.stop.cancelled();
        if !stopped {
            self.0.clock.request(now)
        }
        self.0
            .entries
            .iter()
            .map(|e| {
                let v = e.channel.0.try_lock().ok().map(|g| *g);
                let mut r = RouteLevel {
                    endpoint_id: e.id.clone(),
                    label: e.label.clone(),
                    health: MeterHealth::Updating,
                    peak_dbfs: None,
                    rms_dbfs: None,
                    full_scale: false,
                    last_packet_age_ms: None,
                    invalid_timestamps: 0,
                    discontinuities: 0,
                };
                if let Some(v) = v {
                    r.last_packet_age_ms = v.at.map(|at| now.saturating_sub(at));
                    r.invalid_timestamps = v.bad_count;
                    r.discontinuities = v.discontinuities;
                    r.health = match r.last_packet_age_ms {
                        None => MeterHealth::WaitingForPacket,
                        Some(n) if n >= STALE_MS => MeterHealth::NoRecentPackets,
                        _ if v.bad_stamp => MeterHealth::UnreliableTimestamp,
                        _ if !v.valid_levels => MeterHealth::Measuring,
                        _ if v.peak == 0 => MeterHealth::Silence,
                        _ => MeterHealth::Signal,
                    };
                    if matches!(r.health, MeterHealth::Signal | MeterHealth::Silence) {
                        let db = |amp: f32| {
                            if amp > 0. {
                                (20. * (amp / 32768.).log10()).max(FLOOR_DB)
                            } else {
                                FLOOR_DB
                            }
                        };
                        r.peak_dbfs = Some(db(f32::from(v.peak)));
                        r.rms_dbfs = Some(db(v.rms));
                        r.full_scale = v
                            .rail
                            .is_some_and(|t| now.saturating_sub(t) < FULL_SCALE_HOLD_MS);
                    }
                }
                // Recheck per row after copying: never show fresh levels for a lost session.
                if stopped || self.0.life.stop.cancelled() {
                    r.health = MeterHealth::Ended;
                    r.peak_dbfs = None;
                    r.rms_dbfs = None;
                    r.full_scale = false
                }
                r
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    fn fixture() -> (AudioMeters, Collector, Arc<Life>) {
        let life = Arc::new(Life {
            stop: Default::default(),
            may_start: AtomicBool::new(true),
            may_read: AtomicBool::new(true),
            error: Mutex::new(None),
            reserved: AtomicUsize::new(0),
        });
        let c = Arc::new(MeterClock::new());
        let ch = Arc::new(Channel::default());
        (
            AudioMeters::new(
                7,
                c.clone(),
                life.clone(),
                std::iter::once(("fixture".into(), "Game".into(), ch.clone())),
            ),
            Collector::new(c, ch),
            life,
        )
    }
    fn packet(v: &[i16], silent: bool, valid: bool) -> AudioPacket {
        AudioPacket {
            samples: v.into(),
            frames: v.len() as u32,
            qpc_100ns: valid.then_some(1),
            device_frame: 0,
            discontinuity: false,
            silent,
        }
    }
    #[test]
    fn fixed_window_measures_peak_energy_rails_and_explicit_silence() {
        let (view, mut c, _) = fixture();
        assert_eq!(view.read_at(0)[0].health, MeterHealth::WaitingForPacket);
        c.at(1, &packet(&[0, 16384], false, true), Coverage::default());
        let v = &view.read_at(1)[0];
        assert_eq!(v.health, MeterHealth::Signal);
        assert!((v.peak_dbfs.unwrap() + 6.0206).abs() < 0.01);
        assert!((v.rms_dbfs.unwrap() + 9.0309).abs() < 0.01);
        c.at(10, &packet(&[i16::MIN], false, true), Coverage::default());
        assert!(!view.read_at(10)[0].full_scale);
        c.at(101, &packet(&[0], true, true), Coverage::default());
        let v = &view.read_at(101)[0];
        assert_eq!(v.peak_dbfs, Some(0.));
        assert!(v.full_scale);
        c.at(201, &packet(&[32767], true, true), Coverage::default());
        let v = &view.read_at(201)[0];
        assert_eq!(v.health, MeterHealth::Silence);
        assert_eq!(v.peak_dbfs, Some(-96.));
        assert!(v.full_scale);
    }
    #[test]
    fn invalid_timing_stale_and_terminal_are_not_silence_or_activity() {
        let (view, mut c, life) = fixture();
        view.read_at(0);
        c.at(
            1,
            &packet(&[32767], false, false),
            Coverage {
                invalid_timestamps: 1,
                discontinuities: 1,
                ..Default::default()
            },
        );
        let v = &view.read_at(2)[0];
        assert_eq!(v.health, MeterHealth::UnreliableTimestamp);
        assert_eq!(v.invalid_timestamps, 1);
        assert_eq!(v.peak_dbfs, None);
        assert_eq!(view.read_at(800)[0].health, MeterHealth::NoRecentPackets);
        life.fail("fixture disconnected".into());
        let ended = &view.read_at(801)[0];
        assert_eq!(ended.health, MeterHealth::Ended);
        assert_eq!(ended.rms_dbfs, None);
        assert_eq!(
            view.failure_reason().as_deref(),
            Some("fixture disconnected")
        );
    }
    #[test]
    fn hidden_meter_stops_analysis_and_reader_cannot_block_capture() {
        let (view, mut c, _) = fixture();
        for i in 0..2800 {
            c.at(i, &packet(&[32767], false, true), Coverage::default());
        }
        assert_eq!(c.samples, 0);
        assert_eq!(c.peak, 0);
        assert_eq!(c.rail, None);
        assert_eq!(view.read_at(2800)[0].health, MeterHealth::Measuring);
        let ch = c.out.clone();
        let held = ch.0.lock().unwrap();
        c.at(2900, &packet(&[50], false, true), Coverage::default());
        assert_eq!(view.read_at(2900)[0].health, MeterHealth::Updating);
        drop(held);
        c.at(2901, &packet(&[50], false, true), Coverage::default());
        assert_eq!(view.read_at(2902)[0].health, MeterHealth::Signal);
        c.at(3901, &packet(&[32767], false, true), Coverage::default());
        assert_eq!(view.read_at(3901)[0].health, MeterHealth::Measuring);
        assert_eq!(view.read_at(3901).len(), 1);
        assert_eq!(view.generation(), 7);
    }

    #[test]
    fn brief_peak_is_published_on_idle_without_faking_last_packet_time() {
        let (view, mut c, _) = fixture();
        view.read_at(0);
        c.at(0, &packet(&[0], true, true), Coverage::default());
        c.at(10, &packet(&[i16::MAX], false, true), Coverage::default());
        c.publish(100);
        let r = &view.read_at(100)[0];
        assert!(r.full_scale);
        assert_eq!(r.health, MeterHealth::Signal);
        assert_eq!(r.last_packet_age_ms, Some(90));
        c.publish(800);
        assert_eq!(view.read_at(800)[0].health, MeterHealth::NoRecentPackets);
    }
}
