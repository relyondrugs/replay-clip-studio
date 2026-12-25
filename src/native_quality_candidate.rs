//! Opt-in host transport for the separate native quality candidate. The ordinary
//! NativeBroker constructors continue to use only the production 48-byte peer.
//! This module exposes no process path, default source, or automatic Arm.
//! Future GUI/benchmarks should distinguish the acknowledged target from actual
//! delivered frames/encoded bitrate. No claim of real-world game performance.
use super::{
    Ack, BrokerWire, Identity, NativeBroker, Op, WindowTarget, bad, command, decode_ack_fields,
};
use std::{
    io::{self, Read, Write},
    ops::Deref,
};
const LEN: usize = 56;
pub const HELPER_BASENAME: &str = "replay-window-broker-quality-candidate.exe";

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Profile {
    Fps30At8Mbps,
    Fps60At16Mbps,
}
impl Profile {
    pub fn target(self) -> (u32, u32) {
        match self {
            Self::Fps30At8Mbps => (30, 8_000_000),
            Self::Fps60At16Mbps => (60, 16_000_000),
        }
    }
    /// Hard compressed-video cap, not a reservation. Fixed profile/range only:
    /// the nominal payload plus ~11.8% bitrate/GOP headroom, in binary MiB.
    /// A larger-than-budget GOP may shorten actual buffered time; do not
    /// silently lower bitrate or claim full duration. Audio/exports are separate.
    pub fn video_budget_bytes(self, seconds: u32) -> io::Result<usize> {
        let blocks = match seconds {
            15 => 1,
            30 => 2,
            60 => 4,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Select 15, 30 or 60 seconds",
                ));
            }
        };
        let base_mib = match self {
            Self::Fps30At8Mbps => 16,
            Self::Fps60At16Mbps => 32,
        };
        Ok((blocks * base_mib) << 20)
    }
    pub fn try_from_target(fps: u32, bps: u32) -> io::Result<Self> {
        match (fps, bps) {
            (30, 8_000_000) => Ok(Self::Fps30At8Mbps),
            (60, 16_000_000) => Ok(Self::Fps60At16Mbps),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unsupported candidate quality profile",
            )),
        }
    }
}
pub(super) fn send(p: Profile, w: &mut impl Write, op: Op, id: Identity) -> io::Result<()> {
    let mut b = [0u8; LEN];
    b[..48].copy_from_slice(&command(op, id));
    // Frozen v1 identity fields and reserved zero stay in their original slots.
    b[4..8].copy_from_slice(&[2, 0, 56, 0]);
    let (fps, bps) = p.target();
    b[48..52].copy_from_slice(&fps.to_le_bytes());
    b[52..56].copy_from_slice(&bps.to_le_bytes());
    w.write_all(&b)
}
pub(super) fn ack(p: Profile, r: &mut impl Read, id: Identity) -> io::Result<Ack> {
    let mut b = [0u8; LEN];
    r.read_exact(&mut b[..8])?;
    if &b[..8] != b"RCAK\x02\x00\x38\x00" {
        return Err(bad(
            "Expected exact 56-byte candidate ACK; no protocol fallback",
        ));
    }
    r.read_exact(&mut b[8..])?;
    let fps = u32::from_le_bytes(b[48..52].try_into().unwrap());
    let bps = u32::from_le_bytes(b[52..56].try_into().unwrap());
    if (fps, bps) != p.target() {
        return Err(bad("Candidate ACK changed the requested quality profile"));
    }
    // Both versions carry identical source and producer identity and status fields.
    // Only the already validated candidate prefix may reach the common decoder.
    decode_ack_fields(b[..48].try_into().unwrap(), id)
}

pub struct CandidateBroker {
    inner: NativeBroker,
    profile: Profile,
}
impl CandidateBroker {
    /// Only call on a deliberate source choice. It binds a retained WGC item; a
    /// distinct user action must still call arm(). Missing/incompatible helper
    /// returns an error or terminal state, never an alternative capture route.
    pub fn bind_selected(
        target: &WindowTarget,
        seconds: u32,
        profile: Profile,
    ) -> io::Result<Self> {
        let inner = NativeBroker::bind_wire(target, seconds, BrokerWire::Quality(profile))?;
        Ok(Self { inner, profile })
    }
    pub fn video_budget_bytes(&self) -> usize {
        self.inner.video_cap
    }
    pub fn requested_target(&self) -> (u32, u32) {
        self.profile.target()
    }
    pub fn acknowledged_target(&self) -> Option<(u32, u32)> {
        self.inner
            .shared
            .lock()
            .saw_arm_ack
            .then_some(self.requested_target())
    }
    /// For existing audio/save runtime that takes ownership of the same session.
    pub fn into_inner(self) -> NativeBroker {
        self.inner
    }
}
impl Deref for CandidateBroker {
    type Target = NativeBroker;
    fn deref(&self) -> &NativeBroker {
        &self.inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_broker::{BrokerPhase, FRAME, Shared, Termination};
    use std::time::Instant;
    const BASE: &str = "5243435401003000010000003d0100008967452301000000547698addedc010034010000010000000000000000000000";
    const FULL_ACK: &str = "5243414b02003800010000000000000034010000010000003d010000090200008967452301000000547698addedc01003c0000000024f400";
    fn bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
    fn id() -> Identity {
        Identity {
            source_pid: 317,
            source_hwnd: 0x0123456789,
            source_creation_filetime: 0x01dcdead987654,
            generation: 0x100000134,
            producer_pid: 521,
        }
    }
    #[test]
    fn unchanged_stable_bytes_and_separate_fixed_candidate_sibling() {
        assert_eq!(FRAME, 48);
        let mut b = Vec::new();
        BrokerWire::Stable.send(&mut b, Op::Bind, id()).unwrap();
        assert_eq!(b, bytes(BASE));
        assert_eq!(BrokerWire::Stable.basename(), "replay-window-broker.exe");
        assert_eq!(
            BrokerWire::Quality(Profile::Fps60At16Mbps).basename(),
            "replay-window-broker-quality-candidate.exe"
        );
        for p in [Profile::Fps30At8Mbps, Profile::Fps60At16Mbps] {
            for op in [Op::Bind, Op::Arm, Op::Stop] {
                let mut old = Vec::new();
                BrokerWire::Stable.send(&mut old, op, id()).unwrap();
                let mut v2 = Vec::new();
                BrokerWire::Quality(p).send(&mut v2, op, id()).unwrap();
                assert_eq!(v2.len(), 56);
                assert_eq!(&v2[..8], b"RCCT\x02\x00\x38\x00");
                assert_eq!(&v2[8..48], &old[8..48]);
                assert_eq!(old[8], op as u8);
                assert_eq!(&v2[48..52], &p.target().0.to_le_bytes());
                assert_eq!(&v2[52..], &p.target().1.to_le_bytes());
            }
        }
    }
    #[test]
    fn cap_is_selected_from_frozen_quality_and_duration_with_finite_headroom() {
        for (seconds, low, high) in [(15, 16, 32), (30, 32, 64), (60, 64, 128)] {
            for (p, mib) in [(Profile::Fps30At8Mbps, low), (Profile::Fps60At16Mbps, high)] {
                let bytes = BrokerWire::Quality(p).budget_bytes(seconds).unwrap();
                assert_eq!(bytes, mib << 20);
                let target = u64::from(seconds) * u64::from(p.target().1) / 8;
                assert!((target..=target * 120 / 100).contains(&(bytes as u64)));
            }
            assert_eq!(BrokerWire::Stable.budget_bytes(seconds).unwrap(), 64 << 20);
        }
        for n in [0, 1, 31, 61, u32::MAX] {
            assert!(
                BrokerWire::Quality(Profile::Fps60At16Mbps)
                    .budget_bytes(n)
                    .is_err()
            );
        }
    }
    #[test]
    fn mismatch_or_downgrade_revokes_the_same_real_save_latch() {
        let w = BrokerWire::Quality(Profile::Fps60At16Mbps);
        let a = bytes(FULL_ACK);
        for offset in [0usize, 4, 6, 8, 12, 16, 24, 28, 32, 40, 48, 52] {
            let s = Shared::new();
            let mut wrong = a.clone();
            wrong[offset] ^= 0x80;
            let saved = s.lock().admission.clone();
            assert!(w.receive(&mut &wrong[..], id(), &s));
            assert!(!saved.is_open());
            assert_eq!(
                s.lock().phase,
                BrokerPhase::Ended(Termination::InvalidStream)
            );
            assert!(!s.lock().saw_arm_ack);
        }
        let mut legacy = a[..48].to_vec();
        legacy[4] = 1;
        legacy[6] = 48;
        let mut input = &legacy[..];
        assert!(w.receive(&mut input, id(), &Shared::new()));
        assert_eq!(input.len(), 40);
        let stable = Shared::new();
        assert!(BrokerWire::Stable.receive(&mut &a[..], id(), &stable));
        assert!(!stable.lock().admission.is_open());
        for (fps, bps) in [(60, 8_000_000), (30, 16_000_000), (0, 0), (120, 16_000_000)] {
            assert!(Profile::try_from_target(fps, bps).is_err());
        }
    }
    #[test]
    fn confirmed_arm_requires_matching_bound_explicit_request_then_echo() {
        let w = BrokerWire::Quality(Profile::Fps60At16Mbps);
        let mut a = bytes(FULL_ACK);
        let s = Shared::new();
        assert!(!w.receive(&mut &a[..], id(), &s));
        assert_eq!(s.lock().phase, BrokerPhase::Bound);
        assert!(!s.lock().saw_arm_ack);
        a[8] = 2;
        let early = Shared::new();
        assert!(w.receive(&mut &a[..], id(), &early));
        assert!(!early.lock().admission.is_open());
        s.lock().request_arm(Instant::now()).unwrap();
        assert!(!w.receive(&mut &a[..], id(), &s));
        assert!(s.lock().saw_arm_ack);
        assert_eq!(s.lock().phase, BrokerPhase::StartingVideo);
        a[8] = 3;
        a[12] = 3;
        assert!(w.receive(&mut &a[..], id(), &s));
        assert!(!s.lock().admission.is_open());
        assert_eq!(s.lock().phase, BrokerPhase::Ended(Termination::Resized));
    }
}
