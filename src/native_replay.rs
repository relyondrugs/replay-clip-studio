//! Device-free bounded ring of H.264 access units for a *single* native session.
//! Timestamps are absolute QPC converted to 100 ns (same timebase as WASAPI).
//! This path uses actual compositor timestamps, no B-frames, callback clocks or
//! guessed last-frame duration. The producer closes a frame with the NEXT accepted
//! compositor timestamp, supplies one complete encoded AU per push, and never uses
//! an encoder "clean point" flag as a substitute for SPS + PPS + a real IDR.
//! Admission checks framing/header relationships, not every coded macroblock; mux/decode
//! QA remains required. Snapshots pin compressed Arcs; the caller must bound jobs in flight.
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Debug)]
pub struct AccessUnit {
    pub generation: u64,
    pub capture_qpc_100ns: u64,
    pub presentation_qpc_100ns: u64,
    pub duration_100ns: u64,
    pub annex_b: Arc<[u8]>,
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub generation: u64,
    pub start_qpc_100ns: u64,
    pub end_qpc_100ns: u64,
    pub units: Vec<AccessUnit>,
    pub bytes: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    InvalidConfig,
    StaleGeneration,
    InvalidTime,
    Discontinuity,
    NeedIdr,
    MalformedAnnexB,
    InvalidParameterSet,
    InvalidSlice,
    UnsupportedCodec,
    ChangedConfig,
    Capacity,
    NoSuffix,
}
type R<T> = Result<T, RingError>;
const MAX_AU_BYTES: usize = 8 * 1024 * 1024;
const MAX_AUS: usize = 16384;
const MAX_NALS: usize = 1024;
const MAX_PARAM: usize = 4096;
// A >500ms WGC pause is not silently represented as sampled gameplay.
const MAX_AU_TICKS: u64 = 5_000_000;

struct Bits {
    buf: Vec<u8>,
    pos: usize,
}
impl Bits {
    fn read_from(data: &[u8], cap: usize) -> R<Self> {
        let mut buf = Vec::with_capacity(data.len().min(cap));
        let mut zeros = 0;
        let mut i = 0;
        while i < data.len() && buf.len() < cap {
            let b = data[i];
            i += 1;
            if zeros == 2 && b == 3 {
                if i >= data.len() || data[i] > 3 {
                    return Err(RingError::MalformedAnnexB);
                }
                zeros = 0;
                continue;
            }
            buf.push(b);
            zeros = if b == 0 { (zeros + 1).min(2) } else { 0 };
        }
        Ok(Self { buf, pos: 0 })
    }
    fn n(&mut self, n: usize) -> Option<u32> {
        if n > 32 || self.pos + n > self.buf.len() * 8 {
            return None;
        }
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | u32::from((self.buf[self.pos / 8] >> (7 - (self.pos % 8))) & 1);
            self.pos += 1;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut z = 0;
        while self.n(1)? == 0 {
            z += 1;
            if z > 30 {
                return None;
            }
        }
        Some((1u32 << z) - 1 + self.n(z)?)
    }
    fn se(&mut self) -> Option<i32> {
        let v = self.ue()?;
        Some(if v % 2 == 1 {
            ((v + 1) / 2) as i32
        } else {
            -((v / 2) as i32)
        })
    }
}

// Validate mandatory SPS fields through dimensions/cropping and presence of VUI flag.
// Restrict to progressive, 8-bit, 4:2:0 and ordinary Baseline/Main/High replay output.
fn sps_id(nal: &[u8]) -> R<u32> {
    use RingError::InvalidParameterSet as E;
    if nal.len() < 6 || nal.len() > MAX_PARAM || nal[0] & 0x60 == 0 {
        return Err(E);
    }
    let mut b = Bits::read_from(&nal[1..], MAX_PARAM)?;
    let profile = b.n(8).ok_or(E)?;
    let constraint = b.n(8).ok_or(E)?;
    let level = b.n(8).ok_or(E)?;
    if constraint & 3 != 0 || level == 0 {
        return Err(E);
    }
    let id = b.ue().filter(|v| *v <= 31).ok_or(E)?;
    if profile == 100 {
        if b.ue() != Some(1) || b.ue() != Some(0) || b.ue() != Some(0) {
            return Err(RingError::UnsupportedCodec);
        }
        b.n(1).ok_or(E)?;
        if b.n(1).ok_or(E)? != 0 {
            for i in 0..8 {
                if b.n(1).ok_or(E)? != 0 {
                    let mut last = 8;
                    let mut next = 8;
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            let d = b.se().filter(|v| (-128..=127).contains(v)).ok_or(E)?;
                            next = (last + d + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    } else if !matches!(profile, 66 | 77) {
        return Err(RingError::UnsupportedCodec);
    }
    b.ue().filter(|v| *v <= 12).ok_or(E)?;
    match b.ue().ok_or(E)? {
        0 => {
            b.ue().filter(|v| *v <= 12).ok_or(E)?;
        }
        1 => {
            b.n(1).ok_or(E)?;
            b.se().ok_or(E)?;
            b.se().ok_or(E)?;
            let count = b.ue().filter(|v| *v <= 255).ok_or(E)?;
            for _ in 0..count {
                b.se().ok_or(E)?;
            }
        }
        2 => (),
        _ => return Err(E),
    }
    b.ue().filter(|v| *v <= 16).ok_or(E)?;
    b.n(1).ok_or(E)?;
    let w = b.ue().filter(|v| *v < 4096).ok_or(E)?;
    let h = b.ue().filter(|v| *v < 4096).ok_or(E)?;
    if b.n(1).ok_or(E)? != 1 {
        return Err(RingError::UnsupportedCodec);
    }
    b.n(1).ok_or(E)?;
    if b.n(1).ok_or(E)? != 0 {
        let mut crop = [0u32; 4];
        for x in &mut crop {
            *x = b.ue().ok_or(E)?;
        }
        if u64::from(crop[0]) + u64::from(crop[1]) >= u64::from((w + 1) * 8)
            || u64::from(crop[2]) + u64::from(crop[3]) >= u64::from((h + 1) * 8)
        {
            return Err(E);
        }
    }
    b.n(1).ok_or(E)?;
    Ok(id)
}
fn pps_ids(nal: &[u8]) -> R<(u32, u32)> {
    use RingError::InvalidParameterSet as E;
    if nal.len() < 3 || nal.len() > MAX_PARAM || nal[0] & 0x60 == 0 {
        return Err(E);
    }
    let mut b = Bits::read_from(&nal[1..], MAX_PARAM)?;
    let id = b.ue().filter(|v| *v <= 255).ok_or(E)?;
    let sps = b.ue().filter(|v| *v <= 31).ok_or(E)?;
    b.n(2).ok_or(E)?;
    if b.ue() != Some(0) {
        return Err(RingError::UnsupportedCodec);
    } // no slice groups
    for _ in 0..2 {
        b.ue().filter(|v| *v <= 31).ok_or(E)?;
    }
    b.n(1).ok_or(E)?;
    b.n(2).filter(|v| *v <= 2).ok_or(E)?;
    for _ in 0..3 {
        b.se().ok_or(E)?;
    }
    b.n(3).ok_or(E)?;
    Ok((id, sps))
}

#[derive(Clone, PartialEq, Eq)]
struct Config {
    sps: Vec<u8>,
    pps: Vec<u8>,
    pps_id: u32,
}

struct Picture {
    config: Option<Config>,
    pps: u32,
}
fn next_prefix(b: &[u8], from: usize) -> Option<usize> {
    b[from..]
        .windows(3)
        .position(|w| w == [0, 0, 1])
        .map(|n| from + n)
}
fn picture(data: &[u8]) -> R<Picture> {
    use RingError::*;
    let mut start = next_prefix(data, 0).ok_or(MalformedAnnexB)?;
    if data[..start].iter().any(|&v| v != 0) {
        return Err(MalformedAnnexB);
    }
    let (mut sps, mut pps, mut slice, mut mb, mut count) = (None, None, None, None, 0);
    loop {
        count += 1;
        if count > MAX_NALS {
            return Err(MalformedAnnexB);
        }
        let n = next_prefix(data, start + 3);
        let mut end = n.unwrap_or(data.len());
        while end > start + 3 && data[end - 1] == 0 {
            end -= 1;
        }
        let nal = &data[start + 3..end];
        if nal.len() < 2 || nal[0] & 0x80 != 0 {
            return Err(MalformedAnnexB);
        }
        match nal[0] & 31 {
            7 => {
                if sps.is_some() || pps.is_some() || slice.is_some() {
                    return Err(InvalidParameterSet);
                }
                sps = Some((sps_id(nal)?, nal));
            }
            8 => {
                if pps.is_some() || sps.is_none() || slice.is_some() {
                    return Err(InvalidParameterSet);
                }
                pps = Some((pps_ids(nal)?, nal));
            }
            ty @ (1 | 5) => {
                if ty == 5 && nal[0] & 0x60 == 0 {
                    return Err(InvalidSlice);
                }
                let mut b = Bits::read_from(&nal[1..], 32)?;
                let first = b.ue().ok_or(InvalidSlice)?;
                if mb.map_or(first != 0, |prev| first <= prev) {
                    return Err(InvalidSlice);
                }
                mb = Some(first);
                let raw = b.ue().filter(|v| *v <= 9).ok_or(InvalidSlice)?;
                let class = raw % 5;
                if (ty == 5 && class != 2) || !matches!(class, 0 | 2) {
                    return Err(UnsupportedCodec);
                }
                let id = b.ue().filter(|v| *v <= 255).ok_or(InvalidSlice)?;
                // At least the minimum H.264 frame_num still must follow these fields.
                b.n(4).ok_or(InvalidSlice)?;
                if slice.is_some_and(|s| s != (ty, id)) {
                    return Err(InvalidSlice);
                }
                slice = Some((ty, id));
            }
            9 if count == 1 && nal[0] & 0x60 == 0 => (), // access-unit delimiter, if present
            6 | 12 if nal[0] & 0x60 == 0 => (),          // SEI or filler data
            _ => return Err(UnsupportedCodec),
        }
        if let Some(pos) = n {
            start = pos
        } else {
            break;
        }
    }
    let (ty, id) = slice.ok_or(InvalidSlice)?;
    let config = match (ty, sps, pps) {
        (5, Some((sid, s)), Some(((pid, psid), p))) if sid == psid && pid == id => Some(Config {
            sps: s.to_vec(),
            pps: p.to_vec(),
            pps_id: pid,
        }),
        (1, None, None) => None,
        _ => return Err(InvalidParameterSet),
    };
    Ok(Picture { config, pps: id })
}

struct Gop {
    units: Vec<AccessUnit>,
    bytes: usize,
}
pub struct NativeReplay {
    generation: u64,
    retention: u64,
    limit: usize,
    gops: VecDeque<Gop>,
    bytes: usize,
    units: usize,
    config: Option<Config>,
    high_end: Option<u64>,
    last_capture: Option<u64>,
}
impl NativeReplay {
    pub fn new(generation: u64, retention_100ns: u64, byte_cap: usize) -> R<Self> {
        if generation == 0 || retention_100ns == 0 || byte_cap == 0 {
            return Err(RingError::InvalidConfig);
        }
        Ok(Self {
            generation,
            retention: retention_100ns,
            limit: byte_cap,
            gops: VecDeque::new(),
            bytes: 0,
            units: 0,
            config: None,
            high_end: None,
            last_capture: None,
        })
    }
    fn clear_chain(&mut self) {
        self.gops.clear();
        self.bytes = 0;
        self.units = 0;
    }
    /// Advance on every source/format/encoder change. Old asynchronous callbacks cannot
    /// clear this generation's data. Never reuse a token, including across stop -> start.
    pub fn restart(&mut self, new_generation: u64) -> R<()> {
        if new_generation <= self.generation {
            return Err(RingError::StaleGeneration);
        }
        self.generation = new_generation;
        self.clear_chain();
        self.config = None;
        self.high_end = None;
        self.last_capture = None;
        Ok(())
    }
    /// Caller explicitly signals source loss/dropped capture or encoder output.
    pub fn discontinuity(&mut self, generation: u64) -> R<()> {
        if self.generation != generation {
            return Err(RingError::StaleGeneration);
        }
        self.clear_chain();
        Ok(())
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn unit_count(&self) -> usize {
        self.units
    }
    pub fn bounds(&self) -> Option<(u64, u64)> {
        Some((
            self.gops.front()?.units.first()?.presentation_qpc_100ns,
            self.high_end?,
        ))
    }
    pub fn push(&mut self, au: AccessUnit) -> R<()> {
        if au.generation != self.generation {
            return Err(RingError::StaleGeneration);
        }
        let result = self.accept(au);
        if result.is_err() {
            self.clear_chain();
        }
        result
    }
    fn accept(&mut self, au: AccessUnit) -> R<()> {
        use RingError::*;
        let p = au.presentation_qpc_100ns;
        let c = au.capture_qpc_100ns;
        let d = au.duration_100ns;
        if c == 0
            || p != c
            || d == 0
            || d > MAX_AU_TICKS
            || d > self.retention
            || self.last_capture.is_some_and(|v| c <= v)
        {
            return Err(InvalidTime);
        }
        let end = p.checked_add(d).ok_or(InvalidTime)?;
        if self
            .high_end
            .is_some_and(|v| p < v || (!self.gops.is_empty() && p != v))
        {
            return Err(Discontinuity);
        }
        let size = au.annex_b.len();
        if size > self.limit || size > MAX_AU_BYTES {
            return Err(Capacity);
        }
        let pic = picture(&au.annex_b)?;
        if let Some(cfg) = pic.config {
            if self.config.as_ref().is_some_and(|old| old != &cfg) {
                return Err(ChangedConfig);
            }
            self.config = Some(cfg);
            self.gops.push_back(Gop {
                units: Vec::new(),
                bytes: 0,
            });
        } else {
            if self.gops.is_empty() {
                return Err(NeedIdr);
            }
            if !self
                .config
                .as_ref()
                .is_some_and(|cfg| cfg.pps_id == pic.pps)
            {
                return Err(InvalidParameterSet);
            }
        }
        let last = self.gops.back_mut().ok_or(NeedIdr)?;
        last.bytes = last.bytes.checked_add(size).ok_or(Capacity)?;
        self.bytes = self.bytes.checked_add(size).ok_or(Capacity)?;
        last.units.push(au);
        self.units += 1;
        while let Some(first) = self.gops.front() {
            if self.bytes <= self.limit
                && self.units <= MAX_AUS
                && end - first.units[0].presentation_qpc_100ns <= self.retention
            {
                break;
            }
            let old = self.gops.pop_front().unwrap();
            self.bytes -= old.bytes;
            self.units -= old.units.len();
        }
        if self.gops.is_empty() {
            return Err(Capacity);
        }
        self.high_end = Some(end);
        self.last_capture = Some(c);
        Ok(())
    }

    /// Returns the longest currently decodable suffix not exceeding the requested window.
    /// Its start is rounded FORWARD to an independent GOP; duration is never overstated.
    /// A still-open GOP is eligible when all included AUs have a known real duration.
    pub fn snapshot(&self, requested_100ns: u64) -> R<Snapshot> {
        self.snapshot_for(self.generation, requested_100ns)
    }
    pub fn snapshot_for(&self, generation: u64, requested_100ns: u64) -> R<Snapshot> {
        if generation != self.generation {
            return Err(RingError::StaleGeneration);
        }
        let (_, end) = self.bounds().ok_or(RingError::NoSuffix)?;
        let cutoff = end.saturating_sub(requested_100ns.min(self.retention));
        let first = self
            .gops
            .iter()
            .position(|g| g.units[0].presentation_qpc_100ns >= cutoff)
            .ok_or(RingError::NoSuffix)?;
        let start = self.gops[first].units[0].presentation_qpc_100ns;
        let mut out = Snapshot {
            generation,
            start_qpc_100ns: start,
            end_qpc_100ns: end,
            units: Vec::new(),
            bytes: 0,
        };
        out.units
            .try_reserve_exact(self.gops.iter().skip(first).map(|g| g.units.len()).sum())
            .map_err(|_| RingError::Capacity)?;
        for g in self.gops.iter().skip(first) {
            out.bytes += g.bytes;
            out.units.extend(g.units.iter().cloned());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Small, deterministic black-frame x264 high-profile fixtures. Tests never start
    // FFmpeg, a capture session or any audio/device API.
    const SPS: &[u8] = &[
        0x67, 0x64, 0, 0x0a, 0xac, 0xb2, 0x12, 0xd8, 8, 0x80, 0, 0, 3, 0, 0x80, 0, 0, 0x0a, 7,
        0x89, 0x13, 0x24,
    ];
    const PPS: &[u8] = &[0x68, 0xeb, 0xc3, 0xcb, 0x22, 0xc0];
    const IDR: &[u8] = &[
        0x65, 0x88, 0x84, 0x0f, 0xff, 0xfe, 0xf7, 0x68, 0x9f, 2, 0x9b, 0x5e, 0x61, 0xaa, 0x80,
        0xd7, 0x45, 0x8e, 0xff,
    ];
    const P: &[u8] = &[0x41, 0x9a, 0x3b, 0x10, 0xef, 0xfe, 0xab, 0x80];
    fn bytes(nals: &[&[u8]]) -> Arc<[u8]> {
        let mut b = vec![];
        for (i, n) in nals.iter().enumerate() {
            b.extend_from_slice(if i % 2 == 0 {
                &[0, 0, 0, 1]
            } else {
                &[0, 0, 1]
            });
            b.extend_from_slice(n);
        }
        Arc::from(b)
    }
    fn form(key: bool) -> Arc<[u8]> {
        if key {
            bytes(&[&[9, 0x10], SPS, PPS, IDR])
        } else {
            bytes(&[&[9, 0x30], P])
        }
    }
    fn au(t: u64, d: u64, key: bool) -> AccessUnit {
        AccessUnit {
            generation: 7,
            capture_qpc_100ns: t,
            presentation_qpc_100ns: t,
            duration_100ns: d,
            annex_b: form(key),
        }
    }
    fn plain() -> NativeReplay {
        NativeReplay::new(7, 1_000_000, 4096).unwrap()
    }
    fn err<T>(e: R<T>) -> RingError {
        e.err().unwrap()
    }
    #[test]
    fn vfr_inclusive_exclusive_suffix_and_pinned_bytes() {
        let mut r = plain();
        let base = 56_154_685_986_1;
        r.push(au(base, 133_334, true)).unwrap();
        r.push(au(base + 133_334, 232_000, false)).unwrap();
        r.push(au(base + 365_334, 155_555, true)).unwrap();
        r.push(au(base + 520_889, 185_666, false)).unwrap();
        let all = r.snapshot(900_000).unwrap();
        assert_eq!(all.units.len(), 4);
        assert_eq!(
            (all.start_qpc_100ns, all.end_qpc_100ns),
            (base, base + 706_555)
        );
        assert_eq!(all.bytes, r.bytes());
        let recent = r.snapshot(350_000).unwrap();
        assert_eq!(recent.units.len(), 2);
        assert_eq!(recent.start_qpc_100ns, base + 365_334);
        assert_eq!(recent.end_qpc_100ns, base + 706_555);
        assert_eq!(err(r.snapshot(100)), RingError::NoSuffix);
        r.restart(8).unwrap();
        assert!(r.bounds().is_none());
        assert_eq!(all.units[0].annex_b.as_ref(), form(true).as_ref());
        assert_eq!(err(r.push(au(base, 4, true))), RingError::StaleGeneration);
    }
    #[test]
    fn stale_callbacks_do_not_wipe_new_generation() {
        let mut r = plain();
        r.push(au(1000, 5, true)).unwrap();
        let mut old = au(1005, 5, false);
        old.generation = 6;
        assert_eq!(err(r.push(old)), RingError::StaleGeneration);
        assert_eq!(err(r.discontinuity(6)), RingError::StaleGeneration);
        assert_eq!(err(r.snapshot_for(6, 10)), RingError::StaleGeneration);
        assert_eq!(r.bounds(), Some((1000, 1005)));
        assert_eq!(err(r.restart(7)), RingError::StaleGeneration);
    }
    #[test]
    fn no_snapshot_across_gap_backwards_or_invalid_time() {
        let mut r = plain();
        r.push(au(100, 50, true)).unwrap();
        assert_eq!(err(r.push(au(151, 10, false))), RingError::Discontinuity);
        assert!(r.bounds().is_none());
        assert_eq!(err(r.push(au(161, 10, false))), RingError::NeedIdr);
        r.push(au(171, 10, true)).unwrap();
        assert_eq!(r.bounds(), Some((171, 181)));
        assert_eq!(err(r.push(au(170, 20, true))), RingError::InvalidTime);
        assert!(r.bounds().is_none());
        assert_eq!(err(r.push(au(u64::MAX, 3, true))), RingError::InvalidTime);
        let mut bad = au(999, 50, true);
        bad.capture_qpc_100ns -= 1;
        assert_eq!(err(r.push(bad)), RingError::InvalidTime);
        assert_eq!(err(r.push(au(999, 0, true))), RingError::InvalidTime);
        assert_eq!(
            err(r.push(au(999, MAX_AU_TICKS + 1, true))),
            RingError::InvalidTime
        );
    }
    #[test]
    fn decoder_boundaries_fail_closed() {
        let bad = vec![
            (
                Arc::from(&[0, 0, 0, 8, 0x65, 0x88][..]),
                RingError::MalformedAnnexB,
            ),
            (bytes(&[P]), RingError::NeedIdr),
            (bytes(&[IDR]), RingError::InvalidParameterSet),
            (bytes(&[PPS, SPS, IDR]), RingError::InvalidParameterSet),
            (bytes(&[SPS, PPS, IDR, IDR]), RingError::InvalidSlice),
            (
                bytes(&[SPS, &[0x68, 0x80], IDR]),
                RingError::InvalidParameterSet,
            ),
            (
                bytes(&[&[0x67, 100, 0, 10, 0x80], PPS, IDR]),
                RingError::InvalidParameterSet,
            ),
            (
                bytes(&[SPS, PPS, &[0x65, 0xb4, 0x88]]),
                RingError::InvalidParameterSet,
            ), // slice references a different PPS
            (
                bytes(&[SPS, PPS, &[0xe5, 0x88, 0x84]]),
                RingError::MalformedAnnexB,
            ),
            (bytes(&[&[0x41, 0xa8, 0x80]]), RingError::UnsupportedCodec), // predictive NAL carrying B slice
        ];
        for (bytes, expected) in bad {
            let mut r = plain();
            let mut a = au(100, 10, true);
            a.annex_b = bytes;
            assert_eq!(err(r.push(a)), expected);
            assert_eq!(r.bytes(), 0);
        }
        let mut r = plain();
        r.push(au(100, 10, true)).unwrap();
        let mut other = SPS.to_vec();
        other[3] += 1;
        let mut a = au(110, 10, true);
        a.annex_b = bytes(&[&other, PPS, IDR]);
        assert_eq!(err(r.push(a)), RingError::ChangedConfig);
        assert!(r.snapshot(1000).is_err());
    }
    #[test]
    fn limits_evict_whole_gops_never_predictive_heads() {
        let key = form(true).len();
        let pred = form(false).len();
        let mut r = NativeReplay::new(7, 1000, key + pred + 1).unwrap();
        r.push(au(100, 10, true)).unwrap();
        r.push(au(110, 10, false)).unwrap();
        r.push(au(120, 10, true)).unwrap();
        assert_eq!(r.bytes(), key);
        assert_eq!(r.bounds(), Some((120, 130)));
        r.push(au(130, 10, false)).unwrap();
        assert_eq!(err(r.push(au(140, 10, false))), RingError::Capacity);
        assert!(r.bounds().is_none());
        let mut r = NativeReplay::new(7, 24, 4096).unwrap();
        r.push(au(100, 10, true)).unwrap();
        r.push(au(110, 10, false)).unwrap();
        r.push(au(120, 10, true)).unwrap();
        assert_eq!(r.bounds(), Some((120, 130)));
        assert_eq!(r.unit_count(), 1);
    }
}
