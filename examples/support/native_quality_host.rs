//! Experimental owned-fixture host adapter. Not registered by the library or GUI.
//! No process or device is opened here. The benchmark owns the exact test child,
//! three separate private pipes, read deadlines, cancellation and process reaping.
//! Control v2 only; never downgrade to the shipped RCCT/RCAK v1 helper.
//! Media stays selected RCLP/2 and uses the existing independently-bound parser.
use replay_clip_core::native_stream::{SelectedEnd, SelectedIdentity, SelectedStream};
use std::io::{self, Read, Write};

pub const HELPER: &str = "replay-window-broker-paced-test.exe";
const N: usize = 56;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Fps30,
    Fps60,
}
impl Profile {
    pub fn target(self) -> (u32, u32) {
        match self {
            Self::Fps30 => (30, 8_000_000),
            Self::Fps60 => (60, 16_000_000),
        }
    }
    pub fn try_from_target(fps: u32, bps: u32) -> io::Result<Self> {
        match (fps, bps) {
            (30, 8_000_000) => Ok(Self::Fps30),
            (60, 16_000_000) => Ok(Self::Fps60),
            _ => Err(bad("unapproved benchmark profile")),
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ack {
    Bound,
    ArmAccepted,
    Terminal(SelectedEnd),
    Rejected,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Fresh,
    Binding,
    Bound,
    Arming,
    Accepted,
    Ended,
    Failed,
}
fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn u32at(b: &[u8; N], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64at(b: &[u8; N], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

pub struct QualityHost {
    id: SelectedIdentity,
    profile: Profile,
    phase: Phase,
    stop_sent: bool,
    accepted: Option<Profile>,
    media_opened: bool,
}
impl QualityHost {
    /// Supply the owned source PID/HWND/birth and real spawned helper PID
    /// independently. No values in the reply can create a binding.
    pub fn new(id: SelectedIdentity, profile: Profile) -> io::Result<Self> {
        if id.source_pid == 0
            || id.source_hwnd == 0
            || id.source_creation_filetime == 0
            || id.generation == 0
            || id.producer_pid == 0
            || id.producer_pid == id.source_pid
        {
            return Err(bad("invalid or identical source/producer"));
        }
        Ok(Self {
            id,
            profile,
            phase: Phase::Fresh,
            stop_sent: false,
            accepted: None,
            media_opened: false,
        })
    }
    /// True only once the accepted profile was echoed by both Bound and ArmAccepted.
    /// These numbers are encoding targets, never measured throughput or bitrate.
    pub fn acknowledged_target(&self) -> Option<(u32, u32)> {
        self.accepted.map(Profile::target)
    }
    pub fn identity(&self) -> SelectedIdentity {
        self.id
    }
    fn send(&mut self, w: &mut impl Write, op: u32) -> io::Result<()> {
        let mut b = [0; N];
        b[..8].copy_from_slice(b"RCCT\x02\x00\x38\x00");
        let (fps, bps) = self.profile.target();
        b[8..12].copy_from_slice(&op.to_le_bytes());
        b[12..16].copy_from_slice(&self.id.source_pid.to_le_bytes());
        b[16..24].copy_from_slice(&self.id.source_hwnd.to_le_bytes());
        b[24..32].copy_from_slice(&self.id.source_creation_filetime.to_le_bytes());
        b[32..40].copy_from_slice(&self.id.generation.to_le_bytes()); // 40..48 reserved zero
        b[48..52].copy_from_slice(&fps.to_le_bytes());
        b[52..56].copy_from_slice(&bps.to_le_bytes());
        let r = w.write_all(&b).and_then(|()| w.flush());
        if r.is_err() {
            self.phase = Phase::Failed
        };
        r
    }
    pub fn bind(&mut self, w: &mut impl Write) -> io::Result<()> {
        if self.phase != Phase::Fresh {
            return Err(bad("already bound or terminal"));
        }
        self.phase = Phase::Binding;
        self.send(w, 1)
    }
    pub fn arm(&mut self, w: &mut impl Write) -> io::Result<()> {
        if self.phase != Phase::Bound || self.stop_sent {
            return Err(bad("explicit Arm requires this helper's Bound ACK"));
        }
        self.phase = Phase::Arming;
        self.send(w, 2)
    }
    pub fn stop(&mut self, w: &mut impl Write) -> io::Result<()> {
        if self.stop_sent || matches!(self.phase, Phase::Fresh | Phase::Failed | Phase::Ended) {
            return Err(bad("no active request to stop"));
        }
        self.stop_sent = true;
        self.send(w, 3)
    }
    pub fn read_ack(&mut self, r: &mut impl Read) -> io::Result<Ack> {
        if matches!(self.phase, Phase::Fresh | Phase::Ended | Phase::Failed) {
            return Err(bad("terminal or unbound response"));
        }
        let read = (|| {
            let mut b = [0; N];
            r.read_exact(&mut b[..8])?;
            // Reject v1 on its prefix, without waiting for eight bytes that never follow.
            if &b[..8] != b"RCAK\x02\x00\x38\x00" {
                return Err(bad("not an exact 56-byte version-2 ACK"));
            }
            r.read_exact(&mut b[8..])?;
            if u64at(&b, 16) != self.id.generation
                || u32at(&b, 24) != self.id.source_pid
                || u32at(&b, 28) != self.id.producer_pid
                || u64at(&b, 32) != self.id.source_hwnd
                || u64at(&b, 40) != self.id.source_creation_filetime
                || (u32at(&b, 48), u32at(&b, 52)) != self.profile.target()
            {
                return Err(bad("response identity/producer/epoch/profile mismatch"));
            }
            let a = match (u32at(&b, 8), u32at(&b, 12)) {
                (1, 0) if self.phase == Phase::Binding => {
                    self.phase = Phase::Bound;
                    Ack::Bound
                }
                (2, 0) if self.phase == Phase::Arming => {
                    self.phase = Phase::Accepted;
                    self.accepted = Some(self.profile);
                    Ack::ArmAccepted
                }
                (3, why @ 1..=4) => {
                    self.phase = Phase::Ended;
                    Ack::Terminal(match why {
                        1 => SelectedEnd::RequestedStop,
                        2 => SelectedEnd::SourceLost,
                        3 => SelectedEnd::Resized,
                        _ => SelectedEnd::ProducerError,
                    })
                }
                (4, 4) if self.phase != Phase::Accepted => {
                    self.phase = Phase::Ended;
                    Ack::Rejected
                }
                _ => return Err(bad("out-of-order reply or invalid terminal reason")),
            };
            Ok(a)
        })();
        if read.is_err() {
            self.phase = Phase::Failed
        }
        read
    }
    /// Exactly once on this accepted test generation. Media bytes themselves
    /// remain the standard selected-source RCLP/2 stream; never use a v1 reader.
    pub fn open_media<R: Read>(&mut self, r: R) -> io::Result<SelectedStream<R>> {
        if self.phase != Phase::Accepted || self.stop_sent || self.media_opened {
            return Err(bad("media not authorized"));
        }
        self.media_opened = true;
        let opened = SelectedStream::open(r, self.id);
        if opened.is_err() {
            self.phase = Phase::Failed
        };
        opened
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // C++ companion examples/native_quality_control_contract.cpp's independent inputs.
    // Literal wire vectors also check endian and reserved fields without round-tripping our encoder.
    const BIND60: &str = "5243435402003800010000003d0100008967452301000000547698addedc0100340100000100000000000000000000003c0000000024f400";
    const ACK60: &str = "5243414b02003800010000000000000034010000010000003d010000090200008967452301000000547698addedc01003c0000000024f400";
    fn bytes(s: &str) -> [u8; N] {
        let x: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(x.len(), 2 * N);
        std::array::from_fn(|i| u8::from_str_radix(&x[i * 2..i * 2 + 2], 16).unwrap())
    }
    fn id() -> SelectedIdentity {
        SelectedIdentity {
            source_pid: 317,
            source_hwnd: 0x0123456789,
            source_creation_filetime: 0x01dcdead987654,
            generation: 0x100000134,
            producer_pid: 521,
        }
    }
    fn response(op: u32, reason: u32, p: Profile) -> [u8; N] {
        let mut a = bytes(ACK60);
        a[8..12].copy_from_slice(&op.to_le_bytes());
        a[12..16].copy_from_slice(&reason.to_le_bytes());
        let (fps, bps) = p.target();
        a[48..52].copy_from_slice(&fps.to_le_bytes());
        a[52..56].copy_from_slice(&bps.to_le_bytes());
        a
    }
    fn begin(p: Profile) -> QualityHost {
        let mut h = QualityHost::new(id(), p).unwrap();
        h.bind(&mut Vec::new()).unwrap();
        h
    }
    #[test]
    fn all_commands_and_both_echoes_match_cpp_golden_fields() {
        for p in [Profile::Fps30, Profile::Fps60] {
            let mut h = QualityHost::new(id(), p).unwrap();
            let mut sent = Vec::new();
            assert!(h.arm(&mut sent).is_err());
            assert!(h.open_media(&[][..]).is_err());
            assert!(sent.is_empty());
            let mut gold = bytes(BIND60);
            let (f, b) = p.target();
            gold[48..52].copy_from_slice(&f.to_le_bytes());
            gold[52..].copy_from_slice(&b.to_le_bytes());
            h.bind(&mut sent).unwrap();
            assert_eq!(sent.as_slice(), &gold[..]);
            assert!(h.acknowledged_target().is_none());
            assert_eq!(h.read_ack(&mut &response(1, 0, p)[..]).unwrap(), Ack::Bound);
            assert!(h.acknowledged_target().is_none());
            sent.clear();
            h.arm(&mut sent).unwrap();
            gold[8] = 2;
            assert_eq!(sent.as_slice(), &gold[..]);
            assert_eq!(
                h.read_ack(&mut &response(2, 0, p)[..]).unwrap(),
                Ack::ArmAccepted
            );
            assert_eq!(h.acknowledged_target(), Some(p.target()));
            sent.clear();
            h.stop(&mut sent).unwrap();
            gold[8] = 3;
            assert_eq!(sent.as_slice(), &gold[..]);
            assert!(h.open_media(&[][..]).is_err());
            assert_eq!(
                h.read_ack(&mut &response(3, 1, p)[..]).unwrap(),
                Ack::Terminal(SelectedEnd::RequestedStop)
            );
        }
    }
    #[test]
    fn stale_foreign_or_downgraded_replies_poison_state() {
        let golden = bytes(ACK60);
        for i in [0usize, 4, 6, 8, 12, 16, 24, 28, 32, 40, 48, 52] {
            let mut h = begin(Profile::Fps60);
            let mut a = golden;
            a[i] ^= 0x80;
            assert!(h.read_ack(&mut &a[..]).is_err());
            assert!(h.read_ack(&mut &golden[..]).is_err());
            assert!(h.arm(&mut Vec::new()).is_err());
        }
        let mut legacy = golden;
        legacy[4] = 1;
        legacy[6] = 48;
        let mut input = &legacy[..48];
        assert!(begin(Profile::Fps60).read_ack(&mut input).is_err());
        assert_eq!(input.len(), 40);
        for n in [0, 7, 8, 48, 55] {
            assert!(begin(Profile::Fps60).read_ack(&mut &golden[..n]).is_err())
        }
        assert!(
            begin(Profile::Fps60)
                .read_ack(&mut &response(1, 0, Profile::Fps30)[..])
                .is_err()
        );
        assert!(Profile::try_from_target(60, 8_000_000).is_err());
        assert!(Profile::try_from_target(30, 16_000_000).is_err());
        let mut badid = id();
        badid.producer_pid = badid.source_pid;
        assert!(QualityHost::new(badid, Profile::Fps60).is_err());
    }
    #[test]
    fn cancelled_pending_handshake_never_rearms_or_opens_media() {
        let p = Profile::Fps60;
        let mut h = begin(p);
        h.stop(&mut Vec::new()).unwrap();
        assert_eq!(h.read_ack(&mut &response(1, 0, p)[..]).unwrap(), Ack::Bound);
        assert!(h.arm(&mut Vec::new()).is_err());
        assert!(h.open_media(&[][..]).is_err());
        assert_eq!(
            h.read_ack(&mut &response(3, 1, p)[..]).unwrap(),
            Ack::Terminal(SelectedEnd::RequestedStop)
        );
        assert!(h.bind(&mut Vec::new()).is_err());
        let mut h = begin(p);
        assert!(h.read_ack(&mut &response(2, 0, p)[..]).is_err());
        let mut h = begin(p);
        h.read_ack(&mut &response(1, 0, p)[..]).unwrap();
        h.arm(&mut Vec::new()).unwrap();
        h.stop(&mut Vec::new()).unwrap();
        h.read_ack(&mut &response(2, 0, p)[..]).unwrap();
        assert!(h.open_media(&[][..]).is_err());
    }
}
