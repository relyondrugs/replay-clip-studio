//! Separate local wire protocols for the owned v1 fixture and explicitly selected
//! v2 source. Each reader rejects the other version/scope, without fallback.
//! All fields are little-endian; v1 HELLO is 56 bytes, v2 HELLO is 72 bytes.
//! Both use 56-byte records followed by a bounded H.264 Annex-B AU or typed EOS.
//! No device access or publication. Caller supplies independently verified identity.
use crate::native_replay::AccessUnit;
use std::io::{self, Read};
use std::sync::Arc;

const HDR: usize = 56;
pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
const MAX_TICKS: u64 = 5_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub source_pid: u32,
    pub source_hwnd: u64,
    pub generation: u64,
    pub first_qpc_100ns: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Completed,
    RequestedStop,
}

#[derive(Debug)]
pub enum Record {
    Unit(AccessUnit),
    End(EndReason),
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Reading,
    Ended,
    Failed,
}

pub struct NativeStream<R> {
    input: R,
    session: Session,
    seq: u64,
    next_qpc: u64,
    state: State,
}

/// Captured at explicit selection/producer spawn, never derived from the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedIdentity {
    pub source_hwnd: u64,
    pub source_pid: u32,
    pub source_creation_filetime: u64,
    pub generation: u64,
    pub producer_pid: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedEnd {
    RequestedStop,
    SourceLost,
    Resized,
    ProducerError,
}

#[derive(Debug)]
pub enum SelectedRecord {
    Unit(AccessUnit),
    End(SelectedEnd),
}

pub struct SelectedStream<R> {
    reader: NativeStream<R>,
    identity: SelectedIdentity,
}

// Transport-only type: each public reader maps EOS independently.
enum Wire<E> {
    Unit(AccessUnit),
    End(E),
}

fn bad(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}
fn u16_at(h: &[u8; HDR], at: usize) -> u16 {
    u16::from_le_bytes(h[at..at + 2].try_into().unwrap())
}
fn u32_at(h: &[u8; HDR], at: usize) -> u32 {
    u32::from_le_bytes(h[at..at + 4].try_into().unwrap())
}
fn u64_at(h: &[u8; HDR], at: usize) -> u64 {
    u64::from_le_bytes(h[at..at + 8].try_into().unwrap())
}

// This is a framing-level check: derive the two wire flags from Annex-B NAL
// headers, don't believe a clean-point claim. NativeReplay performs deeper
// SPS/PPS/slice validation before admitting the result to a saveable GOP.
fn annex_flags(data: &[u8]) -> io::Result<u32> {
    fn prefix(bytes: &[u8], from: usize) -> Option<usize> {
        bytes[from..]
            .windows(3)
            .position(|s| s == [0, 0, 1])
            .map(|i| from + i)
    }
    let mut pos = prefix(data, 0).ok_or_else(|| bad("missing Annex-B start code"))?;
    if data[..pos].iter().any(|&b| b != 0) {
        return Err(bad("unexpected bytes before first NAL"));
    }
    let (mut idr, mut p, mut sps, mut pps) = (false, false, false, false);
    for _ in 0..1024 {
        let begin = pos + 3;
        let next = prefix(data, begin);
        let mut end = next.unwrap_or(data.len());
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end - begin < 2 || data[begin] & 0x80 != 0 {
            return Err(bad("invalid Annex-B NAL header/body"));
        }
        match data[begin] & 31 {
            1 => p = true,
            5 => idr = true,
            7 => sps = true,
            8 => pps = true,
            6 | 9 | 12 => (),
            _ => return Err(bad("unsupported NAL type for this producer")),
        }
        if let Some(n) = next {
            pos = n;
        } else {
            if idr == p || sps != pps {
                return Err(bad("missing or conflicting H.264 picture/parameter sets"));
            }
            return Ok(u32::from(idr) | (u32::from(sps && pps) << 1));
        }
    }
    Err(bad("too many NALs"))
}

impl<R: Read> NativeStream<R> {
    /// Verify the producer's announced identity and exact v1 clock/codec contract.
    pub fn open(
        mut input: R,
        expected_pid: u32,
        expected_generation: u64,
        expected_hwnd: Option<u64>,
    ) -> io::Result<Self> {
        if expected_pid == 0 || expected_generation == 0 || expected_hwnd == Some(0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a nonzero producer identity",
            ));
        }
        let mut h = [0u8; HDR];
        input.read_exact(&mut h)?;
        if &h[..4] != b"RCLP"
            || u16_at(&h, 4) != 1
            || u16_at(&h, 6) != HDR as u16
            || u32_at(&h, 8) != 1
            || u32_at(&h, 48) != 1
            || u32_at(&h, 52) != MAX_PAYLOAD as u32
        {
            return Err(bad(
                "unsupported native session header, scope, codec or payload cap",
            ));
        }
        let session = Session {
            source_pid: u32_at(&h, 12),
            source_hwnd: u64_at(&h, 16),
            generation: u64_at(&h, 24),
            first_qpc_100ns: u64_at(&h, 32),
            width: u32_at(&h, 40),
            height: u32_at(&h, 44),
        };
        if session.source_pid != expected_pid
            || session.generation != expected_generation
            || session.source_hwnd == 0
            || expected_hwnd.is_some_and(|h| h != session.source_hwnd)
            || session.first_qpc_100ns == 0
            || ![session.width, session.height]
                .into_iter()
                .all(|d| (16..=8192).contains(&d) && d.is_multiple_of(2))
        {
            return Err(bad(
                "native session identity, dimensions or initial clock mismatch",
            ));
        }
        Ok(Self {
            input,
            next_qpc: session.first_qpc_100ns,
            session,
            seq: 0,
            state: State::Reading,
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Returns exactly one AU or explicit EOS. Any record error permanently
    /// poisons this reader, including EOF before EOS or an incomplete payload.
    /// A blocking pipe needs an external cancellation/deadline owner.
    pub fn next_record(&mut self) -> io::Result<Record> {
        Ok(
            match self.next_wire(|n| match n {
                0 => Ok(EndReason::Completed),
                1 => Ok(EndReason::RequestedStop),
                _ => Err(bad("unknown fixture EOS reason")),
            })? {
                Wire::Unit(u) => Record::Unit(u),
                Wire::End(e) => Record::End(e),
            },
        )
    }

    fn next_wire<E>(&mut self, reason: impl FnOnce(u32) -> io::Result<E>) -> io::Result<Wire<E>> {
        if self.state != State::Reading {
            return Err(bad("native stream is already terminal"));
        }
        let r = self.read_record().and_then(|x| match x {
            Wire::Unit(u) => Ok(Wire::Unit(u)),
            Wire::End(code) => reason(code).map(Wire::End),
        });
        self.state = match &r {
            Ok(Wire::End(_)) => State::Ended,
            Ok(Wire::Unit(_)) => State::Reading,
            Err(_) => State::Failed,
        };
        r
    }

    fn read_record(&mut self) -> io::Result<Wire<u32>> {
        let mut h = [0u8; HDR];
        self.input.read_exact(&mut h)?;
        if &h[..4] != b"RCAU"
            || u16_at(&h, 6) != HDR as u16
            || u64_at(&h, 8) != self.session.generation
            || u64_at(&h, 16) != self.seq
        {
            return Err(bad(
                "invalid record header, stale generation or skipped sequence",
            ));
        }
        let (capture, present, dt) = (u64_at(&h, 24), u64_at(&h, 32), u64_at(&h, 40));
        let (n, flags) = (u32_at(&h, 48) as usize, u32_at(&h, 52));
        match u16_at(&h, 4) {
            2 if capture == 0 && present == 0 && dt == 0 && n == 0 => {
                return Ok(Wire::End(flags));
            }
            1 => (),
            _ => return Err(bad("invalid native record kind or EOS fields")),
        }
        if n == 0
            || n > MAX_PAYLOAD
            || flags & !3 != 0
            || capture != self.next_qpc
            || present != capture
            || !(1..=MAX_TICKS).contains(&dt)
        {
            return Err(bad("invalid native AU length, flags or clock interval"));
        }
        let end = capture
            .checked_add(dt)
            .ok_or_else(|| bad("native AU clock overflow"))?;
        let next = self
            .seq
            .checked_add(1)
            .ok_or_else(|| bad("native sequence overflow"))?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(n).map_err(io::Error::other)?;
        bytes.resize(n, 0);
        self.input.read_exact(&mut bytes)?;
        if annex_flags(&bytes)? != flags {
            return Err(bad("native AU flags contradict its Annex-B payload"));
        }
        self.seq = next;
        self.next_qpc = end;
        Ok(Wire::Unit(AccessUnit {
            generation: self.session.generation,
            capture_qpc_100ns: capture,
            presentation_qpc_100ns: present,
            duration_100ns: dt,
            annex_b: Arc::from(bytes),
        }))
    }

    /// Require an already observed EOS and no trailing data. For a live pipe,
    /// call only after writer shutdown or with an independent cancellation path;
    /// a malicious or stalled writer need not close after sending EOS.
    pub fn finish(mut self) -> io::Result<()> {
        if self.state != State::Ended {
            return Err(bad("missing native EOS"));
        }
        loop {
            match self.input.read(&mut [0u8; 1]) {
                Ok(0) => return Ok(()),
                Ok(_) => return Err(bad("data after native EOS")),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl<R: Read> SelectedStream<R> {
    /// Opens only SELECTED/2 on the private pipe of the independently spawned
    /// helper. Never opens a capture device or falls back to fixture framing.
    pub fn open(mut input: R, expected: SelectedIdentity) -> io::Result<Self> {
        if expected.source_pid == 0
            || expected.producer_pid == 0
            || expected.source_hwnd == 0
            || expected.generation == 0
            || expected.source_creation_filetime == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing expected selected-source or producer identity",
            ));
        }
        // Reject an incompatible length/version before waiting for an extension.
        // A v1 producer is rejected even if all PID/HWND values happen to match.
        let mut h = [0u8; HDR];
        input.read_exact(&mut h)?;
        if &h[..4] != b"RCLP"
            || u16_at(&h, 4) != 2
            || u16_at(&h, 6) != 72
            || u32_at(&h, 8) != 2
            || u32_at(&h, 48) != 1
            || u32_at(&h, 52) != MAX_PAYLOAD as u32
        {
            return Err(bad("expected a selected-source RCLP/2 header"));
        }
        let session = Session {
            source_pid: u32_at(&h, 12),
            source_hwnd: u64_at(&h, 16),
            generation: u64_at(&h, 24),
            first_qpc_100ns: u64_at(&h, 32),
            width: u32_at(&h, 40),
            height: u32_at(&h, 44),
        };
        if (session.source_pid, session.source_hwnd, session.generation)
            != (
                expected.source_pid,
                expected.source_hwnd,
                expected.generation,
            )
            || session.first_qpc_100ns == 0
            || ![session.width, session.height]
                .into_iter()
                .all(|d| (16..=8192).contains(&d) && d.is_multiple_of(2))
        {
            return Err(bad(
                "selected source, generation, dimensions or first timestamp mismatch",
            ));
        }
        let mut ext = [0u8; 16];
        input.read_exact(&mut ext)?;
        if u32::from_le_bytes(ext[..4].try_into().unwrap()) != expected.producer_pid
            || ext[4..8] != [0; 4]
            || u64::from_le_bytes(ext[8..].try_into().unwrap()) != expected.source_creation_filetime
        {
            return Err(bad(
                "selected producer PID, reserved field or source creation time mismatch",
            ));
        }
        let reader = NativeStream {
            input,
            next_qpc: session.first_qpc_100ns,
            session,
            seq: 0,
            state: State::Reading,
        };
        Ok(Self {
            reader,
            identity: expected,
        })
    }
    pub fn session(&self) -> &Session {
        self.reader.session()
    }
    pub fn identity(&self) -> SelectedIdentity {
        self.identity
    }

    /// Any EOS OR error is terminal for this source; the host MUST invalidate
    /// its save/publication gate (also on local Stop before the next pipe read).
    /// Receipt of an AU alone is not authorization to publish a clip.
    pub fn next_record(&mut self) -> io::Result<SelectedRecord> {
        Ok(
            match self.reader.next_wire(|code| match code {
                1 => Ok(SelectedEnd::RequestedStop),
                2 => Ok(SelectedEnd::SourceLost),
                3 => Ok(SelectedEnd::Resized),
                4 => Ok(SelectedEnd::ProducerError),
                _ => Err(bad("invalid selected-source EOS reason")),
            })? {
                Wire::Unit(u) => SelectedRecord::Unit(u),
                Wire::End(reason) => SelectedRecord::End(reason),
            },
        )
    }

    /// Verifies transport closure ONLY. Does not make loss/resize/error a clean
    /// stop, lift revocation, or authorize output. Call only after writer shutdown.
    pub fn finish(self) -> io::Result<()> {
        self.reader.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    const PID: u32 = 27;
    const GEN: u64 = 11;
    const HWND: u64 = 18;
    const BASE: u64 = 864_000_000_000;
    const I: &[u8] = &[
        0, 0, 0, 1, 0x67, 0xaa, 0, 0, 1, 0x68, 0xbb, 0, 0, 1, 0x65, 0xcc,
    ];
    const P: &[u8] = &[0, 0, 1, 0x41, 0x9a];
    fn w16(h: &mut [u8], at: usize, v: u16) {
        h[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn w32(h: &mut [u8], at: usize, v: u32) {
        h[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn w64(h: &mut [u8], at: usize, v: u64) {
        h[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn session() -> Vec<u8> {
        let mut h = vec![0; 56];
        h[..4].copy_from_slice(b"RCLP");
        w16(&mut h, 4, 1);
        w16(&mut h, 6, 56);
        w32(&mut h, 8, 1);
        w32(&mut h, 12, PID);
        w64(&mut h, 16, HWND);
        w64(&mut h, 24, GEN);
        w64(&mut h, 32, BASE);
        w32(&mut h, 40, 640);
        w32(&mut h, 44, 360);
        w32(&mut h, 48, 1);
        w32(&mut h, 52, MAX_PAYLOAD as u32);
        h
    }
    fn rec(kind: u16, seq: u64, qpc: u64, d: u64, flags: u32, bytes: &[u8]) -> Vec<u8> {
        let mut h = vec![0; 56];
        h[..4].copy_from_slice(b"RCAU");
        w16(&mut h, 4, kind);
        w16(&mut h, 6, 56);
        w64(&mut h, 8, GEN);
        w64(&mut h, 16, seq);
        w64(&mut h, 24, qpc);
        w64(&mut h, 32, qpc);
        w64(&mut h, 40, d);
        w32(&mut h, 48, bytes.len() as u32);
        w32(&mut h, 52, flags);
        h.extend_from_slice(bytes);
        h
    }
    fn parse(h: Vec<u8>) -> io::Result<NativeStream<Cursor<Vec<u8>>>> {
        NativeStream::open(Cursor::new(h), PID, GEN, Some(HWND))
    }
    fn with_rec(r: Vec<u8>) -> NativeStream<Cursor<Vec<u8>>> {
        let mut h = session();
        h.extend(r);
        parse(h).unwrap()
    }
    #[test]
    fn short_pipe_reads_vfr_and_both_terminal_reasons() {
        struct Slow(Cursor<Vec<u8>>);
        impl Read for Slow {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = out.len().min(3);
                self.0.read(&mut out[..n])
            }
        }
        for f in 0..=1 {
            let mut b = session();
            b.extend(rec(1, 0, BASE, 150_300, 3, I));
            b.extend(rec(1, 1, BASE + 150_300, 290_090, 0, P));
            b.extend(rec(2, 2, 0, 0, f, &[]));
            let mut r = NativeStream::open(Slow(Cursor::new(b)), PID, GEN, None).unwrap();
            assert_eq!(r.session().width, 640);
            assert_eq!(r.session().source_hwnd, HWND);
            match r.next_record().unwrap() {
                Record::Unit(a) => {
                    assert_eq!(a.capture_qpc_100ns, BASE);
                    assert_eq!(&*a.annex_b, I)
                }
                _ => panic!(),
            }
            match r.next_record().unwrap() {
                Record::Unit(a) => {
                    assert_eq!(a.presentation_qpc_100ns, BASE + 150_300);
                    assert_eq!(a.duration_100ns, 290_090);
                    assert_eq!(a.generation, GEN)
                }
                _ => panic!(),
            }
            match r.next_record().unwrap() {
                Record::End(v) => assert_eq!(
                    v,
                    if f == 0 {
                        EndReason::Completed
                    } else {
                        EndReason::RequestedStop
                    }
                ),
                _ => panic!(),
            }
            r.finish().unwrap();
        }
    }
    #[test]
    fn session_identity_scope_and_dimensions_are_enforced() {
        for (off, len) in [
            (4, 2),
            (6, 2),
            (8, 4),
            (12, 4),
            (16, 8),
            (24, 8),
            (32, 8),
            (40, 4),
            (44, 4),
            (48, 4),
            (52, 4),
        ] {
            let mut h = session();
            h[off..off + len].fill(0);
            assert!(parse(h).is_err(), "{off}");
        }
        let mut h = session();
        w32(&mut h, 40, 8194);
        assert!(parse(h).is_err());
        assert!(NativeStream::open(Cursor::new(session()), PID, GEN, Some(HWND + 1)).is_err());
        assert!(NativeStream::open(Cursor::new(session()), PID + 1, GEN, None).is_err());
        assert!(NativeStream::open(Cursor::new(session()), PID, GEN + 1, None).is_err());
    }
    #[test]
    fn invalid_header_fails_before_payload_read_and_poisons() {
        for (off, val, n) in [
            (4, 9, 2),
            (6, 57, 2),
            (8, 12, 8),
            (16, 1, 8),
            (24, BASE + 1, 8),
            (32, BASE - 1, 8),
            (40, 0, 8),
            (40, MAX_TICKS + 1, 8),
            (48, 0, 4),
            (48, MAX_PAYLOAD as u64 + 1, 4),
            (52, 4, 4),
        ] {
            let mut h = rec(1, 0, BASE, 1, 0, &[]);
            w32(&mut h, 48, 5);
            h[off..off + n].copy_from_slice(&val.to_le_bytes()[..n]);
            let mut r = with_rec(h);
            assert_eq!(
                r.next_record().unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{off}"
            );
            assert!(r.next_record().is_err());
            assert!(r.finish().is_err());
        }
        let mut h = session();
        w64(&mut h, 32, u64::MAX);
        h.extend(rec(1, 0, u64::MAX, 1, 0, P));
        assert!(parse(h).unwrap().next_record().is_err());
    }
    #[test]
    fn flags_are_observed_not_trusted_and_junk_is_not_skipped() {
        for (f, payload) in [
            (0, I),
            (3, P),
            (0, &[4, 0, 0, 1, 0x41, 2][..]),
            (0, &[0, 0, 1, 0xc1, 1]),
            (0, &[0, 0, 1, 0x41]),
            (0, &[0, 0, 1, 0x67, 1]),
            (0, &[0, 0, 1, 0x41, 1, 0, 0, 1]),
        ] {
            let mut b = rec(1, 0, BASE, 123, f, payload);
            b.extend(rec(1, 0, BASE, 123, 0, P));
            let mut r = with_rec(b);
            assert!(r.next_record().is_err());
            assert!(r.next_record().is_err());
        }
    }
    #[test]
    fn eof_without_eos_short_header_short_payload_and_trailing_bytes_fail() {
        let mut no_eos = with_rec(rec(1, 0, BASE, 170000, 0, P));
        no_eos.next_record().unwrap();
        assert_eq!(
            no_eos.next_record().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        for size in [0, 1, 32, 55, 56, 58] {
            let mut b = rec(1, 0, BASE, 1, 0, P);
            b.truncate(size);
            let mut r = with_rec(b);
            assert_eq!(
                r.next_record().unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
        }
        for bad_end in [
            rec(2, 0, 1, 0, 0, &[]),
            rec(2, 0, 0, 0, 4, &[]),
            rec(2, 0, 0, 0, 0, P),
        ] {
            let mut r = with_rec(bad_end);
            assert!(r.next_record().is_err());
        }
        let mut b = rec(2, 0, 0, 0, 0, &[]);
        b.push(3);
        let mut r = with_rec(b);
        r.next_record().unwrap();
        assert!(r.finish().is_err());
        let r = with_rec(rec(2, 0, 0, 0, 0, &[]));
        assert!(r.finish().is_err());
    }
    #[test]
    fn later_gap_or_duplicate_is_not_exportable() {
        for (seq, t) in [
            (1, BASE + 160000 + 1),
            (0, BASE + 160000),
            (2, BASE + 160000),
        ] {
            let mut b = rec(1, 0, BASE, 160000, 3, I);
            b.extend(rec(1, seq, t, 100, 0, P));
            let mut r = with_rec(b);
            r.next_record().unwrap();
            assert!(r.next_record().is_err());
        }
    }
    const PRODUCER: u32 = 730;
    const BIRTH: u64 = 133_146_192_108_004_000;
    fn target() -> SelectedIdentity {
        SelectedIdentity {
            source_hwnd: HWND,
            source_pid: PID,
            source_creation_filetime: BIRTH,
            generation: GEN,
            producer_pid: PRODUCER,
        }
    }
    fn selected_header() -> Vec<u8> {
        let mut h = session();
        w16(&mut h, 4, 2);
        w16(&mut h, 6, 72);
        w32(&mut h, 8, 2);
        h.extend(PRODUCER.to_le_bytes());
        h.extend([0u8; 4]);
        h.extend(BIRTH.to_le_bytes());
        h
    }
    fn selected(h: Vec<u8>) -> io::Result<SelectedStream<Cursor<Vec<u8>>>> {
        SelectedStream::open(Cursor::new(h), target())
    }
    #[test]
    fn versions_never_substitute_for_each_other() {
        assert!(selected(session()).is_err());
        assert!(parse(selected_header()).is_err());
        for (off, value, width) in [
            (4, 1u64, 2),
            (6, 56, 2),
            (6, 73, 2),
            (8, 1, 4),
            (48, 2, 4),
            (52, 16, 4),
            (60, 1, 4),
        ] {
            let mut h = selected_header();
            h[off..off + width].copy_from_slice(&value.to_le_bytes()[..width]);
            assert!(selected(h).is_err(), "header offset {off}");
        }
        for n in [0, 55, 56, 59, 63, 71] {
            let mut h = selected_header();
            h.truncate(n);
            assert!(selected(h).is_err());
        }
    }
    #[test]
    fn selected_requires_all_identity_values_from_outside_wire() {
        for (off, width, value) in [
            (12, 4, PRODUCER as u64),
            (16, 8, HWND + 1),
            (24, 8, GEN + 1),
            (56, 4, PID as u64),
            (64, 8, BIRTH + 1),
            (64, 8, 0),
        ] {
            let mut h = selected_header();
            h[off..off + width].copy_from_slice(&value.to_le_bytes()[..width]);
            assert!(selected(h).is_err(), "field at {off}");
        }
        for exp in [
            SelectedIdentity {
                source_creation_filetime: 0,
                ..target()
            },
            SelectedIdentity {
                source_hwnd: 0,
                ..target()
            },
            SelectedIdentity {
                producer_pid: 0,
                ..target()
            },
        ] {
            assert!(SelectedStream::open(Cursor::new(selected_header()), exp).is_err());
        }
    }
    #[test]
    fn selected_all_terminations_are_distinct_and_final() {
        for (code, expected) in [
            (1, SelectedEnd::RequestedStop),
            (2, SelectedEnd::SourceLost),
            (3, SelectedEnd::Resized),
            (4, SelectedEnd::ProducerError),
        ] {
            let mut h = selected_header();
            h.extend(rec(1, 0, BASE, 100, 3, I));
            h.extend(rec(2, 1, 0, 0, code, &[]));
            let mut v = selected(h).unwrap();
            assert_eq!(v.identity(), target());
            assert_eq!(v.session().first_qpc_100ns, BASE);
            assert!(matches!(v.next_record().unwrap(), SelectedRecord::Unit(_)));
            assert!(matches!(v.next_record().unwrap(),SelectedRecord::End(r) if r==expected));
            assert!(v.next_record().is_err());
            v.finish().unwrap();
        }
        for code in [0, 5, u32::MAX] {
            let mut h = selected_header();
            h.extend(rec(2, 0, 0, 0, code, &[]));
            let mut v = selected(h).unwrap();
            assert!(v.next_record().is_err());
            assert!(v.finish().is_err());
        }
        let mut h = selected_header();
        h.extend(rec(2, 0, 0, 0, 2, &[]));
        h.extend(rec(1, 1, BASE, 100, 0, P));
        let mut v = selected(h).unwrap();
        assert!(matches!(
            v.next_record(),
            Ok(SelectedRecord::End(SelectedEnd::SourceLost))
        ));
        assert!(v.next_record().is_err());
        assert!(v.finish().is_err(), "data after loss was accepted");
    }
    #[test]
    fn selected_broken_data_or_eof_cannot_resume() {
        let mut packet = rec(1, 0, BASE, 100, 3, I);
        w64(&mut packet, 8, GEN + 1);
        let mut h = selected_header();
        h.extend(packet);
        h.extend(rec(1, 0, BASE, 100, 3, I));
        let mut v = selected(h).unwrap();
        assert!(v.next_record().is_err());
        assert!(v.next_record().is_err());
        assert!(v.finish().is_err());
        let mut v = selected(selected_header()).unwrap();
        assert_eq!(
            v.next_record().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(v.finish().is_err());
    }
}
