//! Bounded, device-free PCM replay: one instance per explicitly selected audio route
//! and capture session. No clock is taken from the thread doing the reading.
//!
//! All timestamps are on the SAME monotonic QPC timeline expressed in 100 ns
//! units. Supply the first sample's WASAPI timestamp; drop packets with invalid
//! timestamps instead of placing them at receipt time. Supply actual video
//! start/end on that timeline, not the time someone pressed the save hotkey.
//! PCM is native-rate, native-channel interleaved signed i16. Recreate the ring
//! on a format, source or clock change. A synchronized host owns the ring; it
//! should bound outstanding owned snapshots independently of the ring budget.
use std::io;

const TICKS: u128 = 10_000_000;

#[derive(Debug, PartialEq, Eq)]
pub struct AlignedPcm {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

/// Coverage on the native sample grid; silence received from a device is observed.
/// The longest range is [start,end) in absolute sample-frame numbers (not QPC ticks).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SampleCoverage {
    pub total_frames: u64,
    pub missing_frames: u64,
    pub longest_missing_frames: u64,
    pub longest_missing_range: Option<(u64, u64)>,
}

#[derive(Default)]
struct GapCounter {
    report: SampleCoverage,
    prior_gap: Option<(u64, u64)>,
}
impl GapCounter {
    fn gap(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        self.report.missing_frames += end - start;
        let begin = self
            .prior_gap
            .filter(|(_, b)| *b == start)
            .map_or(start, |(a, _)| a);
        self.prior_gap = Some((begin, end));
        if end - begin > self.report.longest_missing_frames {
            self.report.longest_missing_frames = end - begin;
            self.report.longest_missing_range = Some((begin, end));
        }
    }
    // Whole observed or missing words cost one loop iteration, including runs
    // crossing a 64-bit word, the physical wrap, and an evicted/unobserved edge.
    fn word(&mut self, mut bits: u64, mut start: u64, mut n: usize) {
        while n > 0 {
            let observed = bits & 1 != 0;
            let run = (if observed {
                bits.trailing_ones()
            } else {
                bits.trailing_zeros()
            }) as usize;
            let run = run.min(n);
            if !observed {
                self.gap(start, start + run as u64);
            }
            n -= run;
            start += run as u64;
            if n != 0 {
                bits >>= run;
            }
        }
    }
}

pub struct AudioReplay {
    rate: u32,
    channels: u16,
    keep_ticks: u64,
    capacity_frames: usize,
    data: Vec<i16>,
    observed: Vec<u64>, // One bit per native frame, not per channel.
    end_frame: Option<u64>,
}

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn zero_pcm(count: usize) -> io::Result<Vec<i16>> {
    let mut out = Vec::new();
    out.try_reserve_exact(count).map_err(io::Error::other)?;
    out.resize(count, 0);
    Ok(out)
}

impl AudioReplay {
    fn layout(
        sample_rate: u32,
        channels: u16,
        keep_ms: u64,
    ) -> io::Result<(u64, usize, usize, usize, usize)> {
        if !(1..=384_000).contains(&sample_rate) || !(1..=32).contains(&channels) || keep_ms == 0 {
            return Err(invalid("invalid sample rate, channels or retention"));
        }
        let ticks = keep_ms
            .checked_mul(10_000)
            .ok_or_else(|| invalid("retention overflow"))?;
        let n = (u128::from(keep_ms) * u128::from(sample_rate)).div_ceil(1000);
        let frames = usize::try_from(n).map_err(|_| invalid("retention too large"))?;
        let samples = frames
            .checked_mul(usize::from(channels))
            .ok_or_else(|| invalid("PCM size overflow"))?;
        let words = frames.div_ceil(64);
        let bytes = samples
            .checked_mul(size_of::<i16>())
            .and_then(|pcm| {
                words
                    .checked_mul(size_of::<u64>())
                    .and_then(|map| pcm.checked_add(map))
            })
            .ok_or_else(|| invalid("ring size overflow"))?;
        Ok((ticks, frames, samples, words, bytes))
    }
    /// Fixed PCM + observation bitmap storage in bytes, excluding the small struct itself.
    pub fn required_bytes(sample_rate: u32, channels: u16, keep_ms: u64) -> io::Result<usize> {
        Ok(Self::layout(sample_rate, channels, keep_ms)?.4)
    }
    /// Allocate once, refusing to shrink retention or exceed the supplied total budget.
    pub fn new(
        sample_rate: u32,
        channels: u16,
        keep_ms: u64,
        max_bytes: usize,
    ) -> io::Result<Self> {
        let (keep_ticks, capacity_frames, count, words, bytes) =
            Self::layout(sample_rate, channels, keep_ms)?;
        if bytes > max_bytes {
            return Err(invalid("PCM and coverage exceed ring byte budget"));
        }
        let mut observed = Vec::new();
        observed
            .try_reserve_exact(words)
            .map_err(io::Error::other)?;
        observed.resize(words, 0);
        Ok(Self {
            rate: sample_rate,
            channels,
            keep_ticks,
            capacity_frames,
            data: zero_pcm(count)?,
            observed,
            end_frame: None,
        })
    }

    pub fn clear(&mut self) {
        self.data.fill(0);
        self.observed.fill(0);
        self.end_frame = None;
    }

    pub fn retained_bytes(&self) -> usize {
        self.data.len() * size_of::<i16>() + self.observed.len() * size_of::<u64>()
    }

    // Round ABSOLUTE endpoints on the shared sample grid, then subtract. Never
    // repeatedly round packet lengths or restart time at each callback.
    fn frame_at(&self, tick: u64) -> u64 {
        ((u128::from(tick) * u128::from(self.rate) + TICKS / 2) / TICKS) as u64
    }

    /// Split a range (known to fit one ring) at the physical wrap point.
    fn split(&self, frame: u64, frames: usize) -> (usize, usize) {
        let pos = (frame % self.capacity_frames as u64) as usize;
        let ch = usize::from(self.channels);
        (pos * ch, frames.min(self.capacity_frames - pos) * ch)
    }

    fn zero_at(&mut self, first: u64, frames: usize) {
        let (ofs, a) = self.split(first, frames);
        let b = frames * usize::from(self.channels) - a;
        self.data[ofs..ofs + a].fill(0);
        self.data[..b].fill(0);
    }

    // Update only the corresponding physical bits. Padding in the final word never
    // participates, even when the ring capacity is not a multiple of 64.
    fn mark(&mut self, first: u64, frames: usize, seen: bool) {
        let mut slot = (first % self.capacity_frames as u64) as usize;
        let mut left = frames;
        while left > 0 {
            let bit = slot % 64;
            let n = left.min(64 - bit).min(self.capacity_frames - slot);
            let mask = (u64::MAX >> (64 - n)) << bit;
            let word = &mut self.observed[slot / 64];
            if seen {
                *word |= mask;
            } else {
                *word &= !mask;
            }
            left -= n;
            slot += n;
            if slot == self.capacity_frames {
                slot = 0;
            }
        }
    }

    /// Summarize packet coverage in exactly the same half-open interval as snapshot().
    /// Missing data outside the retained ring, inside timestamp holes, and before/after
    /// the first/last real packet all count. Never infers coverage from PCM amplitude.
    pub fn coverage(&self, start_qpc: u64, end_qpc: u64) -> io::Result<SampleCoverage> {
        let (start, end) = self.frame_range(start_qpc, end_qpc)?;
        let mut g = GapCounter::default();
        g.report.total_frames = end - start;
        if let Some(head) = self.end_frame {
            let a = start.max(head.saturating_sub(self.capacity_frames as u64));
            let b = end.min(head);
            if b > a {
                g.gap(start, a);
                let mut cursor = a;
                let mut slot = (a % self.capacity_frames as u64) as usize;
                while cursor < b {
                    let bit = slot % 64;
                    let n = ((b - cursor) as usize)
                        .min(64 - bit)
                        .min(self.capacity_frames - slot);
                    g.word(self.observed[slot / 64] >> bit, cursor, n);
                    cursor += n as u64;
                    slot += n;
                    if slot == self.capacity_frames {
                        slot = 0;
                    }
                }
                g.gap(b, end);
                return Ok(g.report);
            }
        }
        g.gap(start, end);
        Ok(g.report)
    }
    fn frame_range(&self, start_qpc: u64, end_qpc: u64) -> io::Result<(u64, u64)> {
        if end_qpc <= start_qpc || end_qpc - start_qpc > self.keep_ticks {
            return Err(invalid("invalid or oversized video interval"));
        }
        Ok((self.frame_at(start_qpc), self.frame_at(end_qpc)))
    }

    /// Add a packet without copying into an unbounded queue. A repeated/late
    /// prefix is ignored; a jump forward inserts silence, never a time shift.
    pub fn push(&mut self, qpc_100ns: u64, samples: &[i16]) -> io::Result<()> {
        let ch = usize::from(self.channels);
        if !samples.len().is_multiple_of(ch) {
            return Err(invalid("partial interleaved frame"));
        }
        self.place(qpc_100ns, (samples.len() / ch) as u64, Some(samples))
    }

    /// Advance a known WASAPI silent packet without allocating a block of zeros.
    pub fn push_silence(&mut self, qpc_100ns: u64, frames: u32) -> io::Result<()> {
        self.place(qpc_100ns, u64::from(frames), None)
    }

    fn place(&mut self, tick: u64, frames: u64, data: Option<&[i16]>) -> io::Result<()> {
        if frames == 0 {
            return Ok(());
        }
        let start = self.frame_at(tick);
        let end = start
            .checked_add(frames)
            .ok_or_else(|| invalid("frame timestamp overflow"))?;
        let prev = self.end_frame.unwrap_or(start);
        if end <= prev {
            return Ok(());
        }
        let oldest = end.saturating_sub(self.capacity_frames as u64);
        // Only zeros still inside the final retained interval matter, even if a
        // device was absent for hours. Work is bounded by the ring capacity.
        let gap_start = prev.max(oldest);
        if start > gap_start {
            self.zero_at(gap_start, (start - gap_start) as usize);
            self.mark(gap_start, (start - gap_start) as usize, false);
        }
        let first = start.max(prev).max(oldest);
        let count = (end - first) as usize;
        if let Some(data) = data {
            let (ofs, a) = self.split(first, count);
            let ch = usize::from(self.channels);
            let kept = &data[(first - start) as usize * ch..];
            self.data[ofs..ofs + a].copy_from_slice(&kept[..a]);
            self.data[..kept.len() - a].copy_from_slice(&kept[a..]);
        } else {
            self.zero_at(first, count);
        }
        self.mark(first, count, true);
        self.end_frame = Some(end);
        Ok(())
    }

    /// Make a detached stem for the exact half-open video interval. Missing,
    /// evicted, late and unobserved audio all remain digital silence. The return
    /// value has exactly (grid(end) - grid(start)) interleaved frames.
    pub fn snapshot(&self, start_qpc: u64, end_qpc: u64) -> io::Result<AlignedPcm> {
        let (start, end) = self.frame_range(start_qpc, end_qpc)?;
        let count = (end - start) as usize;
        let ch = usize::from(self.channels);
        let mut samples = zero_pcm(count * ch)?;
        if let Some(head) = self.end_frame {
            let a = start.max(head.saturating_sub(self.capacity_frames as u64));
            let b = end.min(head);
            if b > a {
                let n = (b - a) as usize;
                let (src, front) = self.split(a, n);
                let dst = (a - start) as usize * ch;
                samples[dst..dst + front].copy_from_slice(&self.data[src..src + front]);
                samples[dst + front..dst + n * ch].copy_from_slice(&self.data[..n * ch - front]);
            }
        }
        Ok(AlignedPcm {
            sample_rate: self.rate,
            channels: self.channels,
            samples,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ts(frame: u64, rate: u32) -> u64 {
        ((u128::from(frame) * TICKS + u128::from(rate) / 2) / u128::from(rate)) as u64
    }
    #[test]
    fn stereo_window_keeps_head_gap_and_tail_silence() {
        let mut r = AudioReplay::new(1000, 2, 12, 56).unwrap();
        r.push(20_000, &[1, 11, 2, 12]).unwrap();
        r.push(60_000, &[3, 13, 4, 14]).unwrap();
        let s = r.snapshot(10_000, 90_000).unwrap();
        assert_eq!(s.channels, 2);
        assert_eq!(s.sample_rate, 1000);
        assert_eq!(
            s.samples,
            [0, 0, 1, 11, 2, 12, 0, 0, 0, 0, 3, 13, 4, 14, 0, 0]
        );
    }
    #[test]
    fn wrap_duplicate_overlap_and_eviction() {
        let mut r = AudioReplay::new(1000, 1, 4, 16).unwrap();
        r.push(0, &[1, 2, 3, 4]).unwrap();
        r.push(30_000, &[33, 5, 6]).unwrap();
        r.push(0, &[88, 88]).unwrap();
        assert_eq!(r.snapshot(20_000, 60_000).unwrap().samples, [3, 4, 5, 6]);
        assert_eq!(r.snapshot(0, 40_000).unwrap().samples, [0, 0, 3, 4]);
        r.push(110_000, &[7]).unwrap();
        assert_eq!(r.snapshot(80_000, 120_000).unwrap().samples, [0, 0, 0, 7]);
        assert_eq!(r.retained_bytes(), 16);
    }
    #[test]
    fn oversized_packet_silence_and_clear() {
        let mut r = AudioReplay::new(1000, 1, 3, 14).unwrap();
        r.push(0, &[1, 2, 3, 4, 5]).unwrap();
        assert_eq!(r.snapshot(20_000, 50_000).unwrap().samples, [3, 4, 5]);
        r.push_silence(40_000, 2).unwrap();
        assert_eq!(r.snapshot(30_000, 60_000).unwrap().samples, [4, 5, 0]);
        r.clear();
        assert_eq!(r.snapshot(30_000, 60_000).unwrap().samples, [0, 0, 0]);
    }
    #[test]
    fn fractional_packet_boundaries_do_not_accumulate_at_44100() {
        let rate = 44_100;
        let origin = 3_000_000_000_000;
        let mut r = AudioReplay::new(
            rate,
            1,
            1000,
            AudioReplay::required_bytes(rate, 1, 1000).unwrap(),
        )
        .unwrap();
        let expected: Vec<i16> = (0..44_100).map(|x| (x % 219 + 1) as i16).collect();
        for (k, block) in expected.chunks(73).enumerate() {
            r.push(ts(origin + (k * 73) as u64, rate), block).unwrap();
        }
        let a = ts(origin, rate);
        let b = ts(origin + 44_100, rate);
        let split = a + 3_333_333;
        let mut joined = r.snapshot(a, split).unwrap().samples;
        joined.extend_from_slice(&r.snapshot(split, b).unwrap().samples);
        assert_eq!(joined, expected);
    }
    #[test]
    fn rejects_invalid_budget_layout_and_unbounded_snapshot() {
        assert!(AudioReplay::new(48_000, 2, 30_000, 5_759_999).is_err());
        let mut r = AudioReplay::new(1000, 2, 20, 88).unwrap();
        assert!(r.push(1000, &[7]).is_err());
        assert!(r.snapshot(0, 200_001).is_err());
        assert!(r.snapshot(9, 8).is_err());
        assert!(AudioReplay::new(0, 2, 20, 20).is_err());
    }
    #[test]
    fn only_end_packets_do_not_make_ten_seconds_complete() {
        let (rate, ms) = (48_000, 10_000);
        let budget = AudioReplay::required_bytes(rate, 1, ms).unwrap();
        let mut r = AudioReplay::new(rate, 1, ms, budget).unwrap();
        let start = 1_920_000;
        r.push_silence(ts(start, rate), 48).unwrap();
        r.push(ts(start + 480_000 - 48, rate), &[0; 48]).unwrap();
        let c = r
            .coverage(ts(start, rate), ts(start + 480_000, rate))
            .unwrap();
        assert_eq!(c.total_frames, 480_000);
        assert_eq!(
            (c.missing_frames, c.longest_missing_frames),
            (479_904, 479_904)
        );
        assert_eq!(
            c.longest_missing_range,
            Some((start + 48, start + 480_000 - 48))
        );
        assert_eq!(r.retained_bytes(), budget);
    }

    #[test]
    fn explicit_silence_is_observed_but_evicted_frames_and_late_packets_are_not() {
        let rate = 1000;
        let mut r = AudioReplay::new(
            rate,
            2,
            75,
            AudioReplay::required_bytes(rate, 2, 75).unwrap(),
        )
        .unwrap();
        r.push_silence(ts(60, rate), 9).unwrap(); // [60,69) seen
        r.push_silence(ts(77, rate), 7).unwrap(); // [69,77) hole across bit/ring bounds
        r.push(ts(81, rate), &[1; 14]).unwrap(); // overlap extends to 88
        r.push(ts(70, rate), &[1; 10]).unwrap(); // wholly late, ring discarded it
        let c = r.coverage(ts(57, rate), ts(91, rate)).unwrap();
        assert_eq!(
            (c.total_frames, c.missing_frames, c.longest_missing_range),
            (34, 14, Some((69, 77)))
        );
        r.push_silence(ts(151, rate), 18).unwrap(); // [94,169) retained, only newest 18 seen
        let c = r.coverage(ts(76, rate), ts(151, rate)).unwrap();
        assert_eq!((c.missing_frames, c.longest_missing_frames), (75, 75)); // both evicted and hole
        let c = r.coverage(ts(110, rate), ts(180, rate)).unwrap();
        assert_eq!(
            (c.missing_frames, c.longest_missing_range),
            (52, Some((110, 151)))
        );
        r.clear();
        let c = r.coverage(ts(151, rate), ts(169, rate)).unwrap();
        assert_eq!(
            (c.missing_frames, c.longest_missing_range),
            (18, Some((151, 169)))
        );
    }

    #[test]
    fn storage_budget_includes_bitmap_and_odd_capacity_padding() {
        let exact = AudioReplay::required_bytes(1000, 2, 65).unwrap();
        assert_eq!(exact, 65 * 2 * 2 + 16);
        assert!(AudioReplay::new(1000, 2, 65, exact - 1).is_err());
        let mut r = AudioReplay::new(1000, 2, 65, exact).unwrap();
        r.push_silence(700_000, 65).unwrap();
        let c = r.coverage(700_000, 1_350_000).unwrap();
        assert_eq!((c.missing_frames, c.longest_missing_range), (0, None));
        assert!(r.coverage(0, 650_001).is_err());
        assert_eq!(r.coverage(0, 1).unwrap().total_frames, 0);
    }
}
