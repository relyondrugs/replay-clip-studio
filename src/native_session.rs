//! Admission and save gate for exactly one already-authorized RCLP/2 window.
//! No helper is launched and no source is opened. Keep one owner per fresh,
//! host-issued generation. The helper retains the WGC item; its Closed/resize
//! events and Stop must call revoke without waiting for a pipe read. The host
//! must independently cancel stalled I/O and limit outstanding snapshot exports.

use crate::native_replay::{NativeReplay, Snapshot};
use crate::native_stream::{SelectedEnd, SelectedIdentity, SelectedRecord, SelectedStream};
use crate::window_identity::PinnedWindowIdentity;
use std::io::{self, Read};
use std::sync::{Arc, Mutex, MutexGuard};

const DEFAULT_SECONDS: u32 = 30;
pub(crate) const STABLE_BYTE_CAP: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Termination {
    Stopped,
    SourceLost,
    Resized,
    ProducerError,
    InvalidStream,
    ReaderDropped,
}
impl From<SelectedEnd> for Termination {
    fn from(e: SelectedEnd) -> Self {
        match e {
            SelectedEnd::RequestedStop => Self::Stopped,
            SelectedEnd::SourceLost => Self::SourceLost,
            SelectedEnd::Resized => Self::Resized,
            SelectedEnd::ProducerError => Self::ProducerError,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    Unit,
    End(Termination),
}

enum Life {
    Running(NativeReplay),
    Ended(Termination),
}

trait Lease: Send + Sync {
    fn source(&self) -> (u64, u32, u64);
    fn valid(&self) -> bool;
    fn revoke_pin(&self);
}

impl Lease for PinnedWindowIdentity {
    fn source(&self) -> (u64, u32, u64) {
        (self.hwnd() as u64, self.pid(), self.creation_filetime())
    }
    fn valid(&self) -> bool {
        self.is_valid()
    }
    fn revoke_pin(&self) {
        self.revoke();
    }
}

struct Core {
    expected: SelectedIdentity,
    lease: Box<dyn Lease>,
    life: Mutex<Life>,
}

fn closed() -> io::Error {
    io::Error::other("Selected session is no longer active")
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Core {
    fn lock(&self) -> MutexGuard<'_, Life> {
        self.life.lock().unwrap_or_else(|e| {
            let mut g = e.into_inner();
            *g = Life::Ended(Termination::InvalidStream);
            g
        })
    }
    fn end(&self, reason: Termination) -> Termination {
        // Drop the only mutable ring while holding the same lock used to admit a save.
        let final_reason = {
            let mut g = self.lock();
            match *g {
                Life::Ended(existing) => existing,
                Life::Running(_) => {
                    *g = Life::Ended(reason);
                    reason
                }
            }
        };
        self.lease.revoke_pin();
        final_reason
    }
    fn check(&self) -> io::Result<()> {
        if matches!(*self.lock(), Life::Ended(_)) {
            return Err(closed());
        }
        // OS metadata validation may block. Stop must not wait for it.
        if !self.lease.valid() {
            self.end(Termination::SourceLost);
            return Err(io::Error::other(
                "Selected window identity is no longer valid",
            ));
        }
        Ok(())
    }
}

/// Sole owner of the active session. It may be shared as Arc<NativeSession>.
/// Dropping the last owner revokes the session, not just the UI representation.
pub struct NativeSession(Arc<Core>);
/// Owned by one transport reader. It cannot replace the stream or push a raw AU.
/// Pipe I/O is never performed while holding the session's lock.
pub struct SelectedPump<R> {
    core: Arc<Core>,
    stream: Option<SelectedStream<R>>,
}

impl NativeSession {
    pub fn bind<R: Read>(
        pin: PinnedWindowIdentity,
        expected: SelectedIdentity,
        stream: SelectedStream<R>,
    ) -> io::Result<(Self, SelectedPump<R>)> {
        Self::bind_inner(Box::new(pin), expected, stream)
    }
    pub(crate) fn bind_with_limits<R: Read>(
        pin: PinnedWindowIdentity,
        expected: SelectedIdentity,
        stream: SelectedStream<R>,
        seconds: u32,
        byte_cap: usize,
    ) -> io::Result<(Self, SelectedPump<R>)> {
        Self::bind_limits(Box::new(pin), expected, stream, seconds, byte_cap)
    }
    fn bind_inner<R: Read>(
        lease: Box<dyn Lease>,
        expected: SelectedIdentity,
        stream: SelectedStream<R>,
    ) -> io::Result<(Self, SelectedPump<R>)> {
        Self::bind_length(lease, expected, stream, DEFAULT_SECONDS)
    }
    fn bind_length<R: Read>(
        lease: Box<dyn Lease>,
        expected: SelectedIdentity,
        stream: SelectedStream<R>,
        seconds: u32,
    ) -> io::Result<(Self, SelectedPump<R>)> {
        Self::bind_limits(lease, expected, stream, seconds, STABLE_BYTE_CAP)
    }
    fn bind_limits<R: Read>(
        lease: Box<dyn Lease>,
        expected: SelectedIdentity,
        stream: SelectedStream<R>,
        seconds: u32,
        byte_cap: usize,
    ) -> io::Result<(Self, SelectedPump<R>)> {
        const MIB: usize = 1 << 20;
        if !matches!(seconds, 15 | 30 | 60)
            || ![16 * MIB, 32 * MIB, 64 * MIB, 128 * MIB].contains(&byte_cap)
        {
            lease.revoke_pin();
            return Err(invalid(
                "Unsupported replay retention or compressed-video budget",
            ));
        }
        if stream.identity() != expected
            || expected.source_pid == expected.producer_pid
            || lease.source()
                != (
                    expected.source_hwnd,
                    expected.source_pid,
                    expected.source_creation_filetime,
                )
            || !lease.valid()
        {
            lease.revoke_pin();
            return Err(invalid(
                "Selected source, stream, or independently spawned helper did not match",
            ));
        }
        let ring = NativeReplay::new(
            expected.generation,
            u64::from(seconds) * 10_000_000,
            byte_cap,
        )
        .map_err(|_| invalid("Bad replay limits or generation"))?;
        let core = Arc::new(Core {
            expected,
            lease,
            life: Mutex::new(Life::Running(ring)),
        });
        Ok((
            Self(core.clone()),
            SelectedPump {
                core,
                stream: Some(stream),
            },
        ))
    }
    /// End immediately. Duplicate terminal notifications never revive the ring
    /// or replace the first observed reason. This does not block on drain/EOF.
    pub fn revoke(&self, reason: Termination) {
        self.0.end(reason);
    }
    pub fn stop(&self) {
        self.revoke(Termination::Stopped);
    }
    pub fn termination(&self) -> Option<Termination> {
        match *self.0.lock() {
            Life::Ended(r) => Some(r),
            Life::Running(_) => None,
        }
    }
    pub fn buffered_bytes(&self) -> usize {
        match &*self.0.lock() {
            Life::Ended(_) => 0,
            Life::Running(r) => r.bytes(),
        }
    }
    pub(crate) fn bounds(&self) -> Option<(u64, u64)> {
        match &*self.0.lock() {
            Life::Running(r) => r.bounds(),
            Life::Ended(_) => None,
        }
    }
    /// Admits an explicit Save only if this generation still owns valid data.
    /// Previously returned snapshots own immutable Arcs, independent of Stop.
    pub fn snapshot(&self, generation: u64, requested_100ns: u64) -> io::Result<Snapshot> {
        if generation != self.0.expected.generation || requested_100ns == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Stale generation or empty replay request",
            ));
        }
        self.0.check()?;
        let g = self.0.lock();
        match &*g {
            Life::Ended(_) => Err(closed()),
            Life::Running(r) => r
                .snapshot_for(generation, requested_100ns)
                .map_err(|e| io::Error::other(format!("Replay not available: {e:?}"))),
        }
    }
}
impl Drop for NativeSession {
    fn drop(&mut self) {
        self.stop();
    }
}

impl<R: Read> SelectedPump<R> {
    pub fn advance(&mut self) -> io::Result<Progress> {
        self.core.check()?;
        let record = self.stream.as_mut().ok_or_else(closed)?.next_record();
        match record {
            Ok(SelectedRecord::End(e)) => {
                let wire = e.into();
                self.core.end(wire);
                Ok(Progress::End(wire))
            }
            Err(e) => {
                self.core.end(Termination::InvalidStream);
                Err(e)
            }
            Ok(SelectedRecord::Unit(au)) => {
                self.core.check()?; // recheck after a potentially blocking read
                let mut g = self.core.lock();
                let result = match &mut *g {
                    Life::Ended(_) => return Err(closed()),
                    Life::Running(r) => r.push(au),
                };
                if let Err(e) = result {
                    *g = Life::Ended(Termination::InvalidStream);
                    drop(g);
                    self.core.lease.revoke_pin();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Rejected access unit: {e:?}"),
                    ));
                }
                Ok(Progress::Unit)
            }
        }
    }
    /// Transfer only transport ownership, never an active session or save authority.
    /// The broker can thus discard queued records and check the typed EOS + EOF
    /// after local admission has already been revoked on Stop or via the control pipe.
    pub(crate) fn retire(mut self) -> io::Result<SelectedStream<R>> {
        if matches!(*self.core.lock(), Life::Running(_)) {
            return Err(io::Error::other("Cannot retire a running media stream"));
        }
        self.stream.take().ok_or_else(closed)
    }
    /// Only after an EOS AND producer shutdown: check for trailing transport bytes.
    /// This cannot restore admission or turn a loss into a successful Save.
    pub fn finish(mut self) -> io::Result<()> {
        self.core.end(Termination::ReaderDropped);
        self.stream.take().ok_or_else(closed)?.finish()
    }
}
impl<R> Drop for SelectedPump<R> {
    fn drop(&mut self) {
        self.core.end(Termination::ReaderDropped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Fake {
        source: (u64, u32, u64),
        valid: Arc<AtomicBool>,
    }
    impl Lease for Fake {
        fn source(&self) -> (u64, u32, u64) {
            self.source
        }
        fn valid(&self) -> bool {
            self.valid.load(Ordering::Acquire)
        }
        fn revoke_pin(&self) {
            self.valid.store(false, Ordering::Release);
        }
    }
    fn id() -> SelectedIdentity {
        SelectedIdentity {
            source_hwnd: 101,
            source_pid: 21,
            source_creation_filetime: 333,
            generation: 7,
            producer_pid: 42,
        }
    }
    fn lease(live: Arc<AtomicBool>) -> Box<dyn Lease> {
        Box::new(Fake {
            source: (101, 21, 333),
            valid: live,
        })
    }
    fn header() -> Vec<u8> {
        let e = id();
        let mut b = Vec::from(*b"RCLP");
        for n in [2u16, 72] {
            b.extend(n.to_le_bytes());
        }
        for n in [2u32, e.source_pid] {
            b.extend(n.to_le_bytes());
        }
        for n in [e.source_hwnd, e.generation, 1_000_000] {
            b.extend(n.to_le_bytes());
        }
        for n in [32u32, 32, 1, 8 * 1024 * 1024, e.producer_pid, 0] {
            b.extend(n.to_le_bytes());
        }
        b.extend(e.source_creation_filetime.to_le_bytes());
        b
    }
    fn record(kind: u16, seq: u64, flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut b = Vec::from(*b"RCAU");
        b.extend(kind.to_le_bytes());
        b.extend(56u16.to_le_bytes());
        let ts = if kind == 1 { 1_000_000 + seq * 1000 } else { 0 };
        for n in [7, seq, ts, ts, if kind == 1 { 1000 } else { 0 }] {
            b.extend(n.to_le_bytes());
        }
        b.extend((payload.len() as u32).to_le_bytes());
        b.extend(flags.to_le_bytes());
        b.extend(payload);
        b
    }
    fn first() -> Vec<u8> {
        // Same generated black-frame H.264 test AU as native_replay unit tests.
        let nals: &[&[u8]] = &[
            &[9, 0x10],
            &[
                0x67, 0x64, 0, 0x0a, 0xac, 0xb2, 0x12, 0xd8, 8, 0x80, 0, 0, 3, 0, 0x80, 0, 0, 0x0a,
                7, 0x89, 0x13, 0x24,
            ],
            &[0x68, 0xeb, 0xc3, 0xcb, 0x22, 0xc0],
            &[
                0x65, 0x88, 0x84, 0x0f, 0xff, 0xfe, 0xf7, 0x68, 0x9f, 2, 0x9b, 0x5e, 0x61, 0xaa,
                0x80, 0xd7, 0x45, 0x8e, 0xff,
            ],
        ];
        let mut b = Vec::new();
        for n in nals {
            b.extend([0, 0, 0, 1]);
            b.extend(*n);
        }
        record(1, 0, 3, &b)
    }
    fn setup(
        tail: Vec<u8>,
    ) -> (
        NativeSession,
        SelectedPump<Cursor<Vec<u8>>>,
        Arc<AtomicBool>,
    ) {
        let live = Arc::new(AtomicBool::new(true));
        let mut data = header();
        data.extend(first());
        data.extend(tail);
        let s = SelectedStream::open(Cursor::new(data), id()).unwrap();
        let (owner, pump) = NativeSession::bind_inner(lease(live.clone()), id(), s).unwrap();
        (owner, pump, live)
    }
    #[test]
    fn stop_clears_all_history_and_old_snapshots_survive() {
        let (s, mut p, _) = setup(vec![]);
        assert_eq!(p.advance().unwrap(), Progress::Unit);
        assert!(s.snapshot(6, 1000).is_err());
        let saved = s.snapshot(7, 1000).unwrap();
        assert!(saved.bytes > 0);
        s.stop();
        assert_eq!(s.buffered_bytes(), 0);
        assert!(s.snapshot(7, 1000).is_err());
        assert!(p.advance().is_err());
        assert_eq!(s.termination(), Some(Termination::Stopped));
        assert_eq!(saved.units[0].annex_b.len(), saved.bytes);
    }
    #[test]
    fn eos_eof_and_broken_payload_all_drop_history() {
        for (tail, reason) in [
            (record(2, 1, 1, &[]), Termination::Stopped),
            (record(2, 1, 2, &[]), Termination::SourceLost),
            (record(2, 1, 3, &[]), Termination::Resized),
            (record(2, 1, 4, &[]), Termination::ProducerError),
            (vec![], Termination::InvalidStream),
            (record(1, 1, 0, &[1, 2]), Termination::InvalidStream),
            (
                record(
                    1,
                    1,
                    3,
                    &[0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3],
                ),
                Termination::InvalidStream,
            ),
        ] {
            let (s, mut p, _) = setup(tail);
            p.advance().unwrap();
            if reason == Termination::InvalidStream {
                assert!(p.advance().is_err());
            } else {
                assert_eq!(p.advance().unwrap(), Progress::End(reason));
                p.finish().unwrap();
            }
            assert_eq!(s.termination(), Some(reason));
            assert_eq!(s.buffered_bytes(), 0);
            assert!(s.snapshot(7, 1000).is_err());
        }
    }
    #[test]
    fn wrong_lease_generation_and_lost_identity_fail_closed() {
        let data = header();
        let fake = Arc::new(AtomicBool::new(true));
        let wrong = Box::new(Fake {
            source: (101, 21, 334),
            valid: fake.clone(),
        });
        let stream = SelectedStream::open(Cursor::new(data), id()).unwrap();
        assert!(NativeSession::bind_inner(wrong, id(), stream).is_err());
        assert!(!fake.load(Ordering::Acquire));
        let (s, mut p, live) = setup(vec![]);
        p.advance().unwrap();
        live.store(false, Ordering::Release);
        assert!(s.snapshot(7, 1000).is_err());
        assert_eq!(s.termination(), Some(Termination::SourceLost));
        assert_eq!(s.buffered_bytes(), 0);
    }
    #[test]
    fn retirement_cannot_escape_live_admission_and_discarded_units_never_repopulate_ring() {
        let (s, p, _) = setup(vec![]);
        assert!(p.retire().is_err());
        assert_eq!(s.buffered_bytes(), 0);
        let (s, p, _) = setup(record(2, 1, 2, &[]));
        s.revoke(Termination::SourceLost);
        let mut tail = p.retire().unwrap();
        assert!(matches!(
            tail.next_record().unwrap(),
            SelectedRecord::Unit(_)
        ));
        assert!(matches!(
            tail.next_record().unwrap(),
            SelectedRecord::End(SelectedEnd::SourceLost)
        ));
        tail.finish().unwrap();
        assert_eq!(s.bounds(), None);
        assert!(s.snapshot(7, 1000).is_err());
    }
    #[test]
    fn arbitrary_oversized_or_zero_compressed_budget_is_rejected_before_any_admission() {
        for cap in [0usize, 1, (16 << 20) - 1, 129 << 20, usize::MAX] {
            let fake = Arc::new(AtomicBool::new(true));
            let stream = SelectedStream::open(Cursor::new(header()), id()).unwrap();
            assert!(
                NativeSession::bind_limits(lease(fake.clone()), id(), stream, 60, cap).is_err()
            );
            assert!(!fake.load(Ordering::Acquire));
        }
    }
    #[test]
    fn only_explicit_supported_lengths_are_admitted() {
        for seconds in [15u32, 30, 60, 0, 45, 61] {
            let fake = Arc::new(AtomicBool::new(true));
            let stream = SelectedStream::open(Cursor::new(header()), id()).unwrap();
            let result = NativeSession::bind_length(lease(fake.clone()), id(), stream, seconds);
            assert_eq!(result.is_ok(), matches!(seconds, 15 | 30 | 60));
            if result.is_err() {
                assert!(!fake.load(Ordering::Acquire))
            }
        }
    }
    #[test]
    fn dropping_reader_disarms_and_replaces_nothing() {
        let (s, mut p, _) = setup(vec![]);
        p.advance().unwrap();
        drop(p);
        assert_eq!(s.termination(), Some(Termination::ReaderDropped));
        assert_eq!(s.buffered_bytes(), 0);
    }
    #[test]
    fn stop_does_not_wait_for_a_blocked_read_and_late_bytes_are_rejected() {
        use std::sync::mpsc;
        use std::time::Duration;
        struct Paused {
            prefix: Cursor<Vec<u8>>,
            tail: Cursor<Vec<u8>>,
            announce: Option<mpsc::Sender<()>>,
            release: mpsc::Receiver<()>,
        }
        impl Read for Paused {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let n = self.prefix.read(b)?;
                if n != 0 {
                    return Ok(n);
                }
                if let Some(s) = self.announce.take() {
                    s.send(()).unwrap();
                    self.release.recv_timeout(Duration::from_secs(3)).unwrap();
                }
                self.tail.read(b)
            }
        }
        let (a, entered) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let r = Paused {
            prefix: Cursor::new(header()),
            tail: Cursor::new(first()),
            announce: Some(a),
            release: gate,
        };
        let stream = SelectedStream::open(r, id()).unwrap();
        let (s, mut pump) =
            NativeSession::bind_inner(lease(Arc::new(AtomicBool::new(true))), id(), stream)
                .unwrap();
        let worker = std::thread::spawn(move || pump.advance());
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        s.stop();
        release.send(()).unwrap();
        assert!(worker.join().unwrap().is_err());
        assert!(s.snapshot(7, 1000).is_err());
        assert_eq!(s.termination(), Some(Termination::Stopped));
    }
    mod wire_regression {
        include!("native_session_wire_tests.rs");
    }
}
