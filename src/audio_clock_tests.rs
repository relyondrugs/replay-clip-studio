//! Device-free regression fixtures. These are synthetic counter/timestamp experiments,
//! not measurements or time limits for any physical audio driver.
use super::*;
const HNS: u64 = 10_000_000;
const EPOCH: u64 = 7 * 24 * 3600 * HNS;
fn state(rate: u32) -> RouteState {
    let life = Life {
        stop: CaptureStop::default(),
        may_start: AtomicBool::new(false),
        may_read: AtomicBool::new(false),
        error: Mutex::new(None),
        reserved: AtomicUsize::new(0),
    };
    let fmt = AudioFormat {
        sample_rate: rate,
        channels: 1,
        channel_mask: 0,
    };
    let r = allocated_route(fmt, 1000, 4 << 20, &life).unwrap();
    Arc::try_unwrap(r).ok().unwrap().into_inner().unwrap()
}
fn packet(rate: u32) -> AudioPacket {
    AudioPacket {
        samples: vec![11; (rate / 100) as usize],
        frames: rate / 100,
        qpc_100ns: Some(EPOCH),
        device_frame: 1_000_000,
        discontinuity: false,
        silent: false,
    }
}
#[test]
fn repeated_device_span_cannot_masquerade_as_new_well_covered_audio() {
    let mut s = state(48_000);
    let mut p = packet(48_000);
    s.append(&p).unwrap();
    for delta in [0u64, 479] {
        p.device_frame = 1_000_000 + delta;
        p.qpc_100ns = Some(EPOCH + 100_000);
        assert!(
            s.append(&p).is_err(),
            "must reject replayed or overlapping frames"
        );
    }
    assert_eq!(s.stats.valid_packets, 1);
    assert_eq!(
        s.ring
            .coverage(EPOCH + 100_000, EPOCH + 200_000)
            .unwrap()
            .missing_frames,
        480
    );
}
#[test]
fn smooth_false_packet_clock_rejected_in_both_directions_within_one_second() {
    for step in [98_000u64, 102_000] {
        // native device advances 10ms, claimed QPC 9.8/10.2ms
        let mut s = state(48_000);
        let mut p = packet(48_000);
        let mut failed_at = None;
        for n in 0..=100u64 {
            p.qpc_100ns = Some(EPOCH + n * step);
            p.device_frame = 1_000_000 + n * 480;
            if s.append(&p).is_err() {
                failed_at = Some(n);
                break;
            }
        }
        assert!(
            failed_at.is_some(),
            "smooth clock slip did not trip: {step}"
        );
        assert_eq!(s.stats.valid_packets, failed_at.unwrap());
    }
}
#[test]
fn shared_time_gap_and_bad_timestamp_stay_unobserved_instead_of_poisoning_next_clip() {
    let mut s = state(48_000);
    let mut p = packet(48_000);
    s.append(&p).unwrap();
    p.qpc_100ns = None;
    p.device_frame += 480;
    s.append(&p).unwrap();
    // Lost 100ms from the middle of this stream. Both counters agree where it resumes.
    p.qpc_100ns = Some(EPOCH + 1_100_000);
    p.device_frame += 4800;
    p.discontinuity = true;
    p.silent = true;
    s.append(&p).unwrap();
    let c = s.ring.coverage(EPOCH, EPOCH + 1_200_000).unwrap();
    assert_eq!(c.missing_frames, 4800);
    assert_eq!(c.longest_missing_frames, 4800);
    assert_eq!(s.stats.discontinuities, 1);
    assert_eq!(s.stats.invalid_timestamps, 1);
    assert_eq!(
        s.ring
            .coverage(EPOCH + 1_100_000, EPOCH + 1_200_000)
            .unwrap()
            .missing_frames,
        0
    );
    // A later trusted packet's device position advanced by a second, but its QPC did not.
    // A flag alone cannot turn the contradictory interval into trustworthy content.
    p.device_frame += 48_000;
    p.qpc_100ns = Some(EPOCH + 1_200_000);
    assert!(s.append(&p).is_err());
}
#[test]
fn thirty_virtual_minutes_keep_three_generated_track_cues_aligned_under_drift_and_jitter() {
    let cue = EPOCH + 1800 * HNS;
    let half = 1_000_000;
    let mut cue_offsets = Vec::new();
    for (ix, (rate, ppm)) in [(48_000u32, 160i64), (44_100, -120), (32_000, 80)]
        .into_iter()
        .enumerate()
    {
        let mut s = state(rate);
        let mut p = packet(rate);
        let initial_frame = 17_000 * (ix as u64 + 1);
        let mut n = 0u64;
        let width = u64::from(rate / 100);
        let marker = 1900 + ix as i16 * 2301;
        loop {
            let base = EPOCH + n * 100_000 * ((1_000_000i64 + ppm) as u64) / 1_000_000;
            // Different routes carry independent native grids. Round only the final QPC,
            // with +-one native frame of deterministic endpoint-stamp jitter.
            let dt = HNS / u64::from(rate);
            let q = match n % 7 {
                0 => base.saturating_sub(dt),
                4 => base + dt,
                _ => base,
            };
            p.device_frame = initial_frame + n * width;
            p.qpc_100ns = Some(q);
            if q + 200_000 >= cue && q <= cue + 200_000 {
                for (i, v) in p.samples.iter_mut().enumerate() {
                    let ts = q + (i as u64) * HNS / u64::from(rate);
                    *v = if (cue..cue + 35_000).contains(&ts) {
                        marker
                    } else {
                        11
                    };
                }
            } else if q > cue + 200_000 {
                p.samples.fill(11);
            }
            s.append(&p).unwrap();
            if q >= cue + half {
                break;
            }
            n += 1;
        }
        let lo = cue - half;
        let hi = cue + half;
        let pcm = s.ring.snapshot(lo, hi).unwrap();
        assert_eq!(pcm.samples.len(), rate as usize / 5);
        assert!(
            pcm.samples
                .iter()
                .all(|&v| v == 0 || v == 11 || v == marker)
        );
        let first = pcm
            .samples
            .iter()
            .position(|&v| v == marker)
            .expect("route's own cue missing");
        let offset = (first as i64) * HNS as i64 / i64::from(rate) - half as i64;
        assert!(
            offset.unsigned_abs() <= 2 * HNS / u64::from(rate),
            "route cue {offset} ticks"
        );
        let covered = s.ring.coverage(lo, hi).unwrap();
        assert!(covered.longest_missing_frames <= 3);
        cue_offsets.push(offset);
    }
    eprintln!(
        "generated 30-minute common-QPC cue offsets (100ns, rates 48k/44.1k/32k): {cue_offsets:?}"
    );
}

#[test]
fn visible_flagged_loopback_pause_reanchors_without_filling_idle_time() {
    let mut s = state(48_000);
    let mut p = packet(48_000);
    s.append(&p).unwrap();
    p.device_frame += 480;
    p.qpc_100ns = Some(EPOCH + 2 * HNS);
    p.discontinuity = true;
    s.append(&p).unwrap();
    let c = s
        .ring
        .coverage(EPOCH + HNS + 100_000, EPOCH + 2 * HNS + 100_000)
        .unwrap();
    assert_eq!((c.total_frames, c.longest_missing_frames), (48_000, 47_520));
    let c = s
        .ring
        .coverage(EPOCH + 2 * HNS, EPOCH + 2 * HNS + 100_000)
        .unwrap();
    assert_eq!(c.missing_frames, 0);
    p.device_frame += 480;
    p.qpc_100ns = Some(EPOCH + 2 * HNS + 100_000);
    p.discontinuity = false;
    s.append(&p).unwrap();
    assert_eq!(s.stats.valid_packets, 3);
}
#[test]
fn counter_overflow_is_rejected_before_audio_or_coverage_mutates() {
    for (frame, qpc) in [(u64::MAX - 3, EPOCH), (1, u64::MAX - 3)] {
        let mut s = state(48_000);
        let mut p = packet(48_000);
        p.device_frame = frame;
        p.qpc_100ns = Some(qpc);
        assert!(s.append(&p).is_err());
        assert_eq!(s.stats.valid_packets, 0);
        assert_eq!(
            s.ring
                .coverage(EPOCH, EPOCH + 100_000)
                .unwrap()
                .missing_frames,
            480
        );
    }
}

#[test]
fn one_smoothly_slipping_source_revokes_group_before_another_clip_can_snapshot() {
    let ticket = CaptureStop::default();
    let drift = Arc::new(AtomicBool::new(false));
    let inject = drift.clone();
    let route = |name: &str| AudioSelection {
        label: name.into(),
        device: crate::audio_devices::AudioDevice {
            id: format!("fixture/{name}"),
            name: name.into(),
            flow: crate::audio_devices::AudioFlow::Render,
        },
    };
    // Matched first 100ms, then Game compresses its QPC rate by 2% while Chat stays valid.
    let mut s = AudioSession::arm_test_packets(
        71,
        vec![route("Game"), route("Chat")],
        1000,
        1 << 20,
        ticket.clone(),
        move |r| {
            let slipping = r.label == "Game";
            let f = inject.clone();
            let mut n = 0u64;
            Ok((
                AudioFormat {
                    sample_rate: 48000,
                    channels: 1,
                    channel_mask: 0,
                },
                Box::new(move || {
                    if n >= 10 && (!f.load(Ordering::Acquire) || !slipping) {
                        return Ok(None);
                    }
                    let q = if n < 10 {
                        EPOCH + n * 100_000
                    } else {
                        EPOCH + 10 * 100_000 + (n - 10) * 98_000
                    };
                    let mut p = packet(48000);
                    p.qpc_100ns = Some(q);
                    p.device_frame += n * 480;
                    n += 1;
                    Ok(Some(p))
                }),
            ))
        },
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !s
        .routes
        .iter()
        .all(|r| r.state.lock().unwrap().stats.valid_packets >= 10)
    {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    let from = EPOCH;
    let to = from + 500_000;
    drop(s.snapshot(from, to).unwrap());
    drift.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ticket.cancelled() {
        assert!(Instant::now() < deadline);
        thread::park_timeout(Duration::from_millis(2));
    }
    let why = s.status().unwrap_err();
    assert!(
        why.contains("Game") && why.contains("timing disagree"),
        "{why}"
    );
    assert!(
        s.snapshot(from, to).is_err(),
        "old retained data must not authorize a new save after route failure"
    );
    s.stop();
}
