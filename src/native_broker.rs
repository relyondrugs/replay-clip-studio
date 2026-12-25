//! Host side of the private selected-window broker. Never enumerates targets or
//! launches on import. Bind retains a single WGC item in the trusted bundled
//! helper; only an explicit subsequent arm authorizes capture. No desktop fallback.
//! RCCT/1 (stdin), RCAK/1 (stderr), and selected RCLP/2 (stdout) use separate
//! anonymous pipes. The fixed sibling helper must not spawn children or relay
//! its handles. No raw media, stdin writer, or mutable session escapes this owner.
use crate::native_replay::Snapshot;
use crate::native_session::{NativeSession, Progress, Termination};
use crate::native_stream::{SelectedIdentity as Identity, SelectedRecord, SelectedStream};
use crate::window_identity::PinnedWindowIdentity;
use crate::window_targets::WindowTarget;
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(any(test, feature = "native-quality-candidate"))]
#[path = "native_quality_candidate.rs"]
pub mod quality_candidate;

const START: Duration = Duration::from_secs(8);
const GRACE: Duration = Duration::from_millis(450);
const TICK: Duration = Duration::from_millis(40);
const FRAME: usize = 48;
static NEXT: AtomicU64 = AtomicU64::new(1);
fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn closed() -> io::Error {
    io::Error::other("broker is no longer active")
}
fn fresh() -> io::Result<u64> {
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| io::Error::other("broker generation exhausted"))
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Op {
    Bind = 1,
    Arm = 2,
    Stop = 3,
}
fn command(op: Op, id: Identity) -> [u8; FRAME] {
    let mut b = [0; FRAME];
    b[..4].copy_from_slice(b"RCCT");
    b[4..6].copy_from_slice(&1u16.to_le_bytes());
    b[6..8].copy_from_slice(&(FRAME as u16).to_le_bytes());
    b[8..12].copy_from_slice(&(op as u32).to_le_bytes());
    b[12..16].copy_from_slice(&id.source_pid.to_le_bytes());
    b[16..24].copy_from_slice(&id.source_hwnd.to_le_bytes());
    b[24..32].copy_from_slice(&id.source_creation_filetime.to_le_bytes());
    b[32..40].copy_from_slice(&id.generation.to_le_bytes());
    b
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Ack {
    Bound,
    Armed,
    Terminal(Termination),
    Rejected,
}
fn read_ack(r: &mut impl Read, id: Identity) -> io::Result<Ack> {
    let mut b = [0; FRAME];
    r.read_exact(&mut b)?;
    if &b[..8] != b"RCAK\x01\x00\x30\x00" {
        return Err(bad(
            "bad broker ACK header or foreign source/generation/producer",
        ));
    }
    decode_ack_fields(&b, id)
}
fn decode_ack_fields(b: &[u8; FRAME], id: Identity) -> io::Result<Ack> {
    let u32at = |i| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let u64at = |i| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    if u64at(16) != id.generation
        || u32at(24) != id.source_pid
        || u32at(28) != id.producer_pid
        || u64at(32) != id.source_hwnd
        || u64at(40) != id.source_creation_filetime
    {
        return Err(bad(
            "bad broker ACK header or foreign source/generation/producer",
        ));
    }
    Ok(match (u32at(8), u32at(12)) {
        (1, 0) => Ack::Bound,
        (2, 0) => Ack::Armed,
        (3, 1) => Ack::Terminal(Termination::Stopped),
        (3, 2) => Ack::Terminal(Termination::SourceLost),
        (3, 3) => Ack::Terminal(Termination::Resized),
        (3, 4) => Ack::Terminal(Termination::ProducerError),
        (4, 4) => Ack::Rejected,
        _ => return Err(bad("bad broker response kind/reason")),
    })
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BrokerPhase {
    Binding,
    Bound,
    ArmPending,
    StartingVideo,
    Streaming,
    Ended(Termination),
}
// Clones are read-only. This per-generation latch is irreversible and does not
// depend on UI delivery, callback scheduling, or a second lock in the save worker.
#[derive(Clone)]
pub struct AdmissionFlag(Arc<AtomicBool>);
impl AdmissionFlag {
    pub fn is_open(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}
// A closed set of exact bundled executable identities; no path or fallback can
// be supplied by a caller. Only control framing differs: one shared lifecycle,
// verified PID/pin, RCLP media parser, cancellation and save admission.
#[derive(Copy, Clone)]
enum BrokerWire {
    Stable,
    #[cfg(any(test, feature = "native-quality-candidate"))]
    Quality(quality_candidate::Profile),
}
impl BrokerWire {
    fn budget_bytes(self, seconds: u32) -> io::Result<usize> {
        if !matches!(seconds, 15 | 30 | 60) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Select 15, 30 or 60 seconds",
            ));
        }
        match self {
            Self::Stable => Ok(crate::native_session::STABLE_BYTE_CAP),
            #[cfg(any(test, feature = "native-quality-candidate"))]
            Self::Quality(p) => p.video_budget_bytes(seconds),
        }
    }
    fn basename(self) -> &'static str {
        match self {
            Self::Stable => "replay-window-broker.exe",
            #[cfg(any(test, feature = "native-quality-candidate"))]
            Self::Quality(_) => quality_candidate::HELPER_BASENAME,
        }
    }
    fn send(self, w: &mut impl Write, op: Op, id: Identity) -> io::Result<()> {
        match self {
            Self::Stable => w.write_all(&command(op, id)),
            #[cfg(any(test, feature = "native-quality-candidate"))]
            Self::Quality(p) => quality_candidate::send(p, w, op, id),
        }
    }
    fn receive(self, r: &mut impl Read, id: Identity, shared: &Shared) -> bool {
        let reply = match self {
            Self::Stable => read_ack(r, id),
            #[cfg(any(test, feature = "native-quality-candidate"))]
            Self::Quality(p) => quality_candidate::ack(p, r, id),
        };
        match reply.and_then(|a| shared.end_control(a)) {
            Ok(terminal) => terminal,
            Err(_) => {
                shared.end(Termination::InvalidStream);
                true
            }
        }
    }
}
struct Gate {
    #[cfg(any(test, feature = "native-quality-candidate"))]
    saw_arm_ack: bool,
    admission: AdmissionFlag,
    phase: BrokerPhase,
    deadline: Option<Instant>,
    live: Option<Arc<NativeSession>>,
    reaped: bool,
    ack_terminal: Option<Termination>,
    media_terminal: Option<Termination>,
    handler: Option<Box<dyn FnOnce(Termination) + Send + 'static>>,
    handler_registered: bool,
    early_child_exit: bool,
}
impl Gate {
    fn new(now: Instant) -> Self {
        Self {
            admission: AdmissionFlag(Arc::new(AtomicBool::new(true))),
            #[cfg(any(test, feature = "native-quality-candidate"))]
            saw_arm_ack: false,
            phase: BrokerPhase::Binding,
            deadline: Some(now + START),
            live: None,
            reaped: false,
            ack_terminal: None,
            media_terminal: None,
            handler: None,
            handler_registered: false,
            early_child_exit: false,
        }
    }
    // The safety decision is irreversible. Refine only presentation when a
    // reaped child had already written TWO matching, independently verified
    // terminal notifications, delivered after Windows signaled its exit.
    fn reported_phase(&self) -> BrokerPhase {
        if self.early_child_exit
            && self.reaped
            && self.phase == BrokerPhase::Ended(Termination::ProducerError)
        {
            if let (Some(a), Some(m)) = (self.ack_terminal, self.media_terminal) {
                if a == m {
                    return BrokerPhase::Ended(a);
                }
            }
        }
        self.phase
    }
    fn on_bound(&mut self) -> io::Result<()> {
        if self.phase != BrokerPhase::Binding {
            return Err(bad("unexpected or repeated bind acknowledgment"));
        }
        self.phase = BrokerPhase::Bound;
        self.deadline = None;
        Ok(())
    }
    fn request_arm(&mut self, now: Instant) -> io::Result<()> {
        if self.phase != BrokerPhase::Bound {
            return Err(io::Error::other(
                "explicit arm requires an acknowledged new selection",
            ));
        }
        self.phase = BrokerPhase::ArmPending;
        self.deadline = Some(now + START);
        Ok(())
    }
    fn on_arm(&mut self) -> io::Result<()> {
        if self.phase != BrokerPhase::ArmPending {
            return Err(bad("unsolicited Arm acknowledgment"));
        }
        #[cfg(any(test, feature = "native-quality-candidate"))]
        {
            self.saw_arm_ack = true;
        }
        self.phase = BrokerPhase::StartingVideo;
        Ok(())
    }
    fn expire(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|t| now >= t) {
            self.end(Termination::ProducerError);
            true
        } else {
            false
        }
    }
    fn end(&mut self, reason: Termination) {
        self.admission.0.store(false, Ordering::SeqCst);
        if !matches!(self.phase, BrokerPhase::Ended(_)) {
            self.phase = BrokerPhase::Ended(reason);
        }
        self.deadline = None;
        if let Some(s) = self.live.take() {
            s.revoke(reason);
        }
    }
}
struct Shared {
    state: Mutex<Gate>,
    changed: Condvar,
}
impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(Gate::new(Instant::now())),
            changed: Condvar::new(),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Gate> {
        self.state.lock().unwrap_or_else(|e| {
            let mut s = e.into_inner();
            s.end(Termination::InvalidStream);
            s
        })
    }
    fn flush_end(&self) {
        let notify = {
            let mut g = self.lock();
            match g.phase {
                BrokerPhase::Ended(r) => g.handler.take().map(|f| (f, r)),
                _ => None,
            }
        };
        if let Some((f, r)) = notify {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(r)));
        }
        self.changed.notify_all();
    }
    fn child_exited(&self) {
        {
            let mut s = self.lock();
            if !matches!(s.phase, BrokerPhase::Ended(_)) {
                s.early_child_exit = true;
            }
            s.end(Termination::ProducerError);
        }
        self.flush_end();
    }
    fn end(&self, r: Termination) {
        self.lock().end(r);
        self.flush_end();
    }
    fn register(&self, f: Box<dyn FnOnce(Termination) + Send + 'static>) -> io::Result<()> {
        {
            let mut g = self.lock();
            if g.handler_registered {
                return Err(io::Error::other("terminal handler already registered"));
            }
            g.handler_registered = true;
            g.handler = Some(f);
        }
        self.flush_end();
        Ok(())
    }
    fn end_control(&self, ack: Ack) -> io::Result<bool> {
        let mut s = self.lock();
        let terminal = match ack {
            Ack::Terminal(r) => {
                s.ack_terminal = Some(r);
                s.end(r);
                true
            }
            Ack::Rejected => {
                s.ack_terminal = Some(Termination::ProducerError);
                s.end(Termination::ProducerError);
                true
            }
            _ if matches!(s.phase, BrokerPhase::Ended(_)) => false,
            Ack::Bound => {
                s.on_bound()?;
                false
            }
            Ack::Armed => {
                s.on_arm()?;
                false
            }
        };
        drop(s);
        self.flush_end();
        Ok(terminal)
    }
}

/// Selected helper process, bound to its exact spawn PID and parent-held process
/// pin. Dropping it immediately revokes local save authorization; the independent
/// supervisor owns stop, kill after a grace period, and process reaping.
pub struct NativeBroker {
    id: Identity,
    retention_seconds: u32,
    video_cap: usize,
    shared: Arc<Shared>,
    // This pin moves into NativeSession after the first RCLP/2 header.
    pin: Arc<Mutex<Option<PinnedWindowIdentity>>>,
    // Pre-arm validation only; moved into the media reader just before Arm.
    output: Mutex<Option<ChildStdout>>,
    command: Mutex<std::sync::mpsc::Sender<Op>>,
}
impl NativeBroker {
    /// Call only from the explicit source-selection action, not while populating
    /// a picker or restoring a setting. No windows are enumerated by this API.
    /// Returns while binding. Observe Bound before enabling the Arm button.
    pub fn bind_selected(target: &WindowTarget) -> io::Result<Self> {
        Self::bind_selected_with_seconds(target, 30)
    }
    /// 15/30/60 seconds are upper bounds, subject to a 64 MiB ring and GOP boundaries.
    /// The current helper's encoder is fixed at nominal 30 fps, 8 Mbps.
    pub fn bind_selected_with_seconds(target: &WindowTarget, seconds: u32) -> io::Result<Self> {
        Self::bind_wire(target, seconds, BrokerWire::Stable)
    }
    fn bind_wire(target: &WindowTarget, seconds: u32, wire: BrokerWire) -> io::Result<Self> {
        let video_cap = wire.budget_bytes(seconds)?;
        let pin = PinnedWindowIdentity::pin(target)?;
        let epoch = fresh()?;
        let path = std::env::current_exe()?.with_file_name(wire.basename());
        let child = Command::new(path)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // Own the child before any fallible post-spawn operation.
        let mut owner = OwnedChild(Some(child));
        let c = owner.0.as_mut().unwrap();
        let id = Identity {
            source_hwnd: pin.hwnd() as u64,
            source_pid: pin.pid(),
            source_creation_filetime: pin.creation_filetime(),
            generation: epoch,
            producer_pid: c.id(),
        };
        if id.source_pid == id.producer_pid {
            return Err(bad("source and helper PID unexpectedly match"));
        }
        pin.revalidate()?;
        let mut input = c.stdin.take().ok_or_else(closed)?;
        let stdout = c.stdout.take().ok_or_else(closed)?;
        let mut ack = c.stderr.take().ok_or_else(closed)?;
        let shared = Arc::new(Shared::new());
        let ack_state = shared.clone();
        thread::Builder::new()
            .name("replay-broker-ack".into())
            .spawn(move || while !wire.receive(&mut ack, id, &ack_state) {})?;
        let (tx, rx) = std::sync::mpsc::channel();
        let sup = shared.clone();
        let held = Arc::new(Mutex::new(Some(pin)));
        let held_until_exit = held.clone();
        thread::Builder::new()
            .name("replay-broker-watch".into())
            .spawn(move || {
                if wire.send(&mut input, Op::Bind, id).is_err() {
                    sup.end(Termination::ProducerError)
                }
                // At most one Bind, one Arm, and one Stop are ever submitted. These
                // fixed writes fit in a Windows anonymous pipe even if the child hangs.
                loop {
                    let mut s = sup.lock();
                    s.expire(Instant::now());
                    if matches!(s.phase, BrokerPhase::Ended(_)) {
                        drop(s);
                        break;
                    }
                    drop(s);
                    match rx.recv_timeout(TICK) {
                        Ok(Op::Arm) => {
                            let mut s = sup.lock();
                            // Linearize authorization and the tiny write vs Stop.
                            if s.phase == BrokerPhase::ArmPending
                                && wire.send(&mut input, Op::Arm, id).is_err()
                            {
                                s.end(Termination::ProducerError)
                            }
                        }
                        Ok(Op::Stop) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            sup.end(Termination::Stopped);
                            break;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (),
                        Ok(Op::Bind) => {
                            sup.end(Termination::InvalidStream);
                            break;
                        }
                    }
                    // ACK EOF or our exact child exiting also revokes if media is stalled.
                    match owner.exited() {
                        Ok(true) => {
                            sup.child_exited();
                            break;
                        }
                        Err(_) => {
                            sup.end(Termination::ProducerError);
                            break;
                        }
                        Ok(false) => (),
                    }
                }
                sup.flush_end();
                let _ = wire.send(&mut input, Op::Stop, id);
                // Keep stdin alive until the exact helper exits. An early EOF is not a Stop.
                if let Ok(mut pin) = held_until_exit.lock() {
                    if let Some(p) = pin.take() {
                        p.revoke();
                    }
                }
                if owner.finish(GRACE) {
                    sup.lock().reaped = true;
                    sup.changed.notify_all();
                }
                drop(input);
            })?;
        Ok(Self {
            id,
            shared,
            retention_seconds: seconds,
            video_cap,
            pin: held,
            output: Mutex::new(Some(stdout)),
            command: Mutex::new(tx),
        })
    }
    pub fn phase(&self) -> BrokerPhase {
        self.shared.lock().reported_phase()
    }
    /// Fires once synchronously on terminal transition, outside broker/session locks.
    /// Register on creation; late registration delivers the terminal reason immediately.
    /// Keep this nonblocking (e.g. end SaveCoordinator token, signal audio shutdown).
    pub fn register_terminal_handler(
        &self,
        f: impl FnOnce(Termination) + Send + 'static,
    ) -> io::Result<()> {
        self.shared.register(Box::new(f))
    }
    pub fn ready_ms(&self) -> u64 {
        let g = self.shared.lock();
        if g.phase != BrokerPhase::Streaming {
            return 0;
        };
        let Some((a, b)) = g.live.as_ref().and_then(|s| s.bounds()) else {
            return 0;
        };
        if qpc_now().and_then(|n| recent(b, n)).is_err() {
            return 0;
        };
        (b.saturating_sub(a) / 10000).min(u64::from(self.retention_seconds) * 1000)
    }
    /// Valid only after both channels completed: true for matching typed EOS and
    /// EOF and exact acknowledged reason; never indicates a successful clip export.
    pub fn verified_media_tail(&self) -> bool {
        let g = self.shared.lock();
        g.reaped && g.media_terminal.is_some() && g.media_terminal == g.ack_terminal
    }
    /// Final external commit check: under its own claim lock, SaveCoordinator must
    /// load this latch immediately before accepting the save. Open != a warm replay.
    pub fn admission_flag(&self) -> AdmissionFlag {
        self.shared.lock().admission.clone()
    }
    pub(crate) fn retention_seconds(&self) -> u32 {
        self.retention_seconds
    }
    pub fn generation(&self) -> u64 {
        self.id.generation
    }
    /// Call once, only on explicit Arm. A return value of Ok means the request
    /// was queued, not that a frame was received. Wait for Streaming for video.
    pub fn arm(&self) -> io::Result<()> {
        let preflight = (|| {
            let guard = self.pin.lock().map_err(|_| closed())?;
            guard.as_ref().ok_or_else(closed)?.revalidate()?;
            Ok::<(), io::Error>(())
        })();
        if self.phase() != BrokerPhase::Bound {
            return Err(io::Error::other("source is not available to arm"));
        }
        if let Err(e) = preflight {
            self.shared.end(Termination::SourceLost);
            return Err(e);
        }
        let mut out_guard = self.output.lock().map_err(|_| closed())?;
        let out = out_guard.take().ok_or_else(closed)?;
        if no_prearm_bytes(&out).is_err() {
            self.shared.end(Termination::InvalidStream);
            return Err(bad("pre-arm media is not allowed"));
        }
        {
            let mut g = self.shared.lock();
            g.request_arm(Instant::now())?;
        }
        let pin = self.pin.clone();
        let s = self.shared.clone();
        let id = self.id;
        let seconds = self.retention_seconds;
        let video_cap = self.video_cap;
        if let Err(e) = thread::Builder::new()
            .name("replay-broker-media".into())
            .spawn(move || {
                if read_media(out, id, pin, &s, seconds, video_cap).is_err() {
                    s.end(Termination::InvalidStream)
                }
            })
        {
            self.shared.end(Termination::ProducerError);
            return Err(e);
        }
        if self
            .command
            .lock()
            .map_err(|_| closed())?
            .send(Op::Arm)
            .is_err()
        {
            self.shared.end(Termination::ProducerError);
            return Err(closed());
        }
        Ok(())
    }
    /// No public raw session: a terminal control reply prevents further saves
    /// even when Windows has queued unread video or the media pipe is blocked.
    pub fn snapshot(&self, generation: u64, ticks: u64) -> io::Result<Snapshot> {
        if generation != self.id.generation {
            return Err(closed());
        }
        let live = {
            let g = self.shared.lock();
            if g.phase != BrokerPhase::Streaming {
                return Err(closed());
            };
            g.live.clone().ok_or_else(closed)?
        };
        let result = live.snapshot(generation, ticks)?;
        recent(result.end_qpc_100ns, qpc_now()?)?;
        let g = self.shared.lock();
        if g.phase != BrokerPhase::Streaming {
            return Err(closed());
        }
        Ok(result)
    }
    pub fn stop(&self) {
        self.shared.end(Termination::Stopped);
        if let Ok(tx) = self.command.lock() {
            let _ = tx.send(Op::Stop);
        }
    }
    /// May be polled or used on a shutdown worker, never required on the UI thread.
    pub fn wait_reaped(&self, timeout: Duration) -> bool {
        let state = self.shared.lock();
        self.shared
            .changed
            .wait_timeout_while(state, timeout, |s| !s.reaped)
            .map(|(s, _)| s.reaped)
            .unwrap_or(false)
    }
}
impl Drop for NativeBroker {
    fn drop(&mut self) {
        self.stop();
    }
}
fn recent(end: u64, now: u64) -> io::Result<()> {
    if end == 0 || now.checked_sub(end).is_none_or(|age| age > 10_000_000) {
        Err(io::Error::other("No recent frames from selected window"))
    } else {
        Ok(())
    }
}
fn scaled_qpc(counter: i64, freq: i64) -> io::Result<u64> {
    if counter < 0 || freq <= 0 {
        return Err(bad("invalid performance counter"));
    }
    u64::try_from(counter as u128 * 10_000_000 / freq as u128)
        .map_err(|_| bad("performance counter overflow"))
}
pub(crate) fn qpc_now() -> io::Result<u64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceFrequency(value: *mut i64) -> i32;
        fn QueryPerformanceCounter(value: *mut i64) -> i32;
    }
    let (mut f, mut t) = (0, 0);
    if unsafe { QueryPerformanceFrequency(&mut f) } == 0
        || unsafe { QueryPerformanceCounter(&mut t) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    scaled_qpc(t, f)
}
fn no_prearm_bytes(out: &ChildStdout) -> io::Result<()> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn PeekNamedPipe(
            h: *mut c_void,
            buffer: *mut c_void,
            size: u32,
            read: *mut u32,
            total: *mut u32,
            left: *mut u32,
        ) -> i32;
    }
    let mut n = 0;
    let ok = unsafe {
        PeekNamedPipe(
            out.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut n,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    };
    if n != 0 {
        return Err(bad("media before Arm"));
    };
    Ok(())
}
fn read_media(
    out: ChildStdout,
    id: Identity,
    pin: Arc<Mutex<Option<PinnedWindowIdentity>>>,
    s: &Arc<Shared>,
    seconds: u32,
    video_cap: usize,
) -> io::Result<()> {
    let stream = SelectedStream::open(out, id)?;
    let guard = s.lock();
    // Three pipes are independent: valid HELLO is allowed to race ArmAccepted,
    // never to authorize a frame or a save until both independently arrive.
    let guard = s
        .changed
        .wait_while(guard, |g| g.phase == BrokerPhase::ArmPending)
        .map_err(|_| closed())?;
    if guard.phase != BrokerPhase::StartingVideo {
        drop(guard);
        return drain_tail(stream, s);
    }
    drop(guard);
    let pin = pin
        .lock()
        .map_err(|_| closed())?
        .take()
        .ok_or_else(closed)?;
    let (session, mut pump) = NativeSession::bind_with_limits(pin, id, stream, seconds, video_cap)?;
    let live = Arc::new(session);
    {
        let mut g = s.lock();
        if let BrokerPhase::Ended(r) = g.phase {
            drop(g);
            live.revoke(r);
            return drain_tail(pump.retire()?, s);
        }
        if g.phase != BrokerPhase::StartingVideo {
            return Err(closed());
        }
        g.live = Some(live.clone());
    }
    loop {
        let progress = match pump.advance() {
            Ok(p) => p,
            Err(e) => {
                let reason = live.termination().unwrap_or(Termination::InvalidStream);
                s.end(reason);
                if matches!(
                    reason,
                    Termination::Stopped | Termination::Resized | Termination::SourceLost
                ) || s.lock().early_child_exit
                {
                    return drain_tail(pump.retire()?, s);
                }
                return Err(e);
            }
        };
        match progress {
            Progress::Unit => {
                let mut g = s.lock();
                match g.phase {
                    BrokerPhase::StartingVideo => {
                        g.phase = BrokerPhase::Streaming;
                        g.deadline = None;
                        s.changed.notify_all()
                    }
                    BrokerPhase::Streaming => (),
                    BrokerPhase::Ended(r) => {
                        drop(g);
                        live.revoke(r);
                        return drain_tail(pump.retire()?, s);
                    }
                    _ => return Err(closed()),
                }
            }
            Progress::End(r) => {
                s.end(r);
                pump.finish()?;
                s.lock().media_terminal = Some(r);
                s.changed.notify_all();
                return Ok(());
            }
        }
    }
}
/// No revoked stream may return units to a ring. Drain only bounded queued AUs,
/// verify the producer's actual EOS reason and reject trailing data. The supervisor
/// bounds blocking on the private OS pipe via termination/reaping of its sole writer.
fn drain_tail<R: Read>(mut stream: SelectedStream<R>, s: &Shared) -> io::Result<()> {
    let mut n = 0usize;
    for _ in 0..=256 {
        match stream.next_record()? {
            SelectedRecord::Unit(u) => {
                n = n.saturating_add(u.annex_b.len());
                if n > 16 << 20 {
                    return Err(bad("too much media after revoke"));
                }
            }
            SelectedRecord::End(e) => {
                stream.finish()?;
                s.lock().media_terminal = Some(e.into());
                s.changed.notify_all();
                return Ok(());
            }
        }
    }
    Err(bad("too many media records after revoke"))
}
struct OwnedChild(Option<Child>);
trait Reap {
    fn exited(&mut self) -> io::Result<bool>;
    fn terminate(&mut self) -> io::Result<()>;
}
impl Reap for OwnedChild {
    fn exited(&mut self) -> io::Result<bool> {
        let Some(c) = self.0.as_mut() else {
            return Ok(true);
        };
        if c.try_wait()?.is_some() {
            self.0.take();
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn terminate(&mut self) -> io::Result<()> {
        if let Some(c) = self.0.as_mut() {
            c.kill()
        } else {
            Ok(())
        }
    }
}
fn bounded_reap(p: &mut impl Reap, grace: Duration, force: Duration) -> bool {
    for (limit, kill) in [(grace, false), (force, true)] {
        if p.exited().unwrap_or(false) {
            return true;
        }
        if kill {
            let _ = p.terminate();
        }
        let until = Instant::now() + limit;
        loop {
            if p.exited().unwrap_or(false) {
                return true;
            };
            let now = Instant::now();
            if now >= until {
                break;
            };
            thread::sleep((until - now).min(Duration::from_millis(8)));
        }
    }
    false
}
impl OwnedChild {
    fn finish(&mut self, grace: Duration) -> bool {
        bounded_reap(self, grace, Duration::from_secs(1))
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = thread::Builder::new()
                .name("replay-broker-reap".into())
                .spawn(move || {
                    let _ = c.wait();
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id() -> Identity {
        Identity {
            source_pid: 11,
            source_hwnd: 0x4321,
            source_creation_filetime: 3367,
            generation: 85,
            producer_pid: 19,
        }
    }
    fn ack(op: u32, code: u32) -> [u8; 48] {
        let i = id();
        let mut b = [0; 48];
        b[..8].copy_from_slice(b"RCAK\x01\x00\x30\x00");
        b[8..12].copy_from_slice(&op.to_le_bytes());
        b[12..16].copy_from_slice(&code.to_le_bytes());
        b[16..24].copy_from_slice(&i.generation.to_le_bytes());
        b[24..28].copy_from_slice(&i.source_pid.to_le_bytes());
        b[28..32].copy_from_slice(&i.producer_pid.to_le_bytes());
        b[32..40].copy_from_slice(&i.source_hwnd.to_le_bytes());
        b[40..48].copy_from_slice(&i.source_creation_filetime.to_le_bytes());
        b
    }
    #[test]
    fn control_messages_are_fixed_identity_bound_and_reserved_zero() {
        for op in [Op::Bind, Op::Arm, Op::Stop] {
            let f = command(op, id());
            assert_eq!(&f[..8], b"RCCT\x01\x00\x30\x00");
            assert_eq!(f[8], op as u8);
            assert_eq!(f[12], 11);
            assert_eq!(u64::from_le_bytes(f[16..24].try_into().unwrap()), 0x4321);
            assert_eq!(u64::from_le_bytes(f[24..32].try_into().unwrap()), 3367);
            assert_eq!(f[32], 85);
            assert_eq!(f[40..], [0; 8]);
        }
        let a = ack(1, 0);
        assert_eq!(read_ack(&mut &a[..], id()).unwrap(), Ack::Bound);
        for off in [0, 4, 6, 16, 24, 28, 32, 40] {
            let mut b = a;
            b[off] ^= 1;
            assert!(read_ack(&mut &b[..], id()).is_err())
        }
        assert!(read_ack(&mut &a[..47], id()).is_err());
        assert!(read_ack(&mut &ack(3, 0)[..], id()).is_err());
    }
    #[test]
    fn no_implicit_arm_or_revival_after_source_loss() {
        let s = Shared::new();
        assert!(s.end_control(Ack::Armed).is_err());
        assert!(!s.end_control(Ack::Bound).unwrap());
        assert!(s.end_control(Ack::Bound).is_err());
        assert_eq!(s.lock().phase, BrokerPhase::Bound);
        s.lock().request_arm(Instant::now()).unwrap();
        assert!(!s.end_control(Ack::Armed).unwrap());
        assert_eq!(s.lock().phase, BrokerPhase::StartingVideo);
        assert!(
            s.end_control(Ack::Terminal(Termination::SourceLost))
                .unwrap()
        );
        s.end(Termination::Stopped);
        assert_eq!(s.lock().phase, BrokerPhase::Ended(Termination::SourceLost));
        assert!(s.lock().request_arm(Instant::now()).is_err());
    }
    #[test]
    fn prearm_idle_requires_no_frame_and_arming_has_bounded_startup() {
        let t = Instant::now();
        let mut g = Gate::new(t);
        assert!(g.expire(t + START));
        assert!(g.on_bound().is_err());
        let mut g = Gate::new(t);
        g.on_bound().unwrap();
        assert!(!g.expire(t + START + START));
        g.request_arm(t).unwrap();
        g.on_arm().unwrap();
        assert!(g.expire(t + START));
        assert_eq!(g.phase, BrokerPhase::Ended(Termination::ProducerError));
    }
    #[test]
    fn early_exit_refines_only_display_after_two_matching_terminal_proofs() {
        let s = Shared::new();
        s.child_exited();
        let provisional = BrokerPhase::Ended(Termination::ProducerError);
        assert_eq!(s.lock().reported_phase(), provisional);
        assert!(!s.lock().admission.is_open());
        assert!(s.end_control(Ack::Terminal(Termination::Resized)).unwrap());
        {
            let mut g = s.lock();
            g.reaped = true;
            assert_eq!(g.reported_phase(), provisional);
            g.media_terminal = Some(Termination::SourceLost);
            assert_eq!(g.reported_phase(), provisional);
            g.media_terminal = Some(Termination::Resized);
            assert_eq!(g.reported_phase(), BrokerPhase::Ended(Termination::Resized));
            assert_eq!(g.phase, provisional);
            assert!(!g.admission.is_open());
        }
        let normal = Shared::new();
        normal.end(Termination::Stopped);
        normal.child_exited();
        let mut g = normal.lock();
        g.reaped = true;
        g.ack_terminal = Some(Termination::Resized);
        g.media_terminal = g.ack_terminal;
        assert_eq!(g.reported_phase(), BrokerPhase::Ended(Termination::Stopped));
        assert!(!g.admission.is_open());
    }
    #[test]
    fn stale_or_future_compositor_timestamps_are_not_saveable() {
        assert_eq!(scaled_qpc(30_000_001, 3_000_000).unwrap(), 100_000_003);
        assert!(scaled_qpc(i64::MAX, 1).is_err());
        assert!(scaled_qpc(-1, 10).is_err());
        assert!(recent(8_000_000, 18_000_000).is_ok());
        assert!(recent(8_000_000, 18_000_001).is_err());
        assert!(recent(21_000_000, 20_999_999).is_err());
        assert!(recent(0, 0).is_err());
    }
    #[test]
    fn terminal_handler_runs_once_outside_locks_even_if_registered_late() {
        for late in [false, true] {
            let s = Arc::new(Shared::new());
            let (tx, rx) = std::sync::mpsc::channel();
            if late {
                s.end(Termination::Resized)
            }
            let inner = s.clone();
            s.register(Box::new(move |r| {
                assert_eq!(inner.lock().phase, BrokerPhase::Ended(r));
                tx.send(r).unwrap()
            }))
            .unwrap();
            s.end(Termination::Resized);
            s.end(Termination::Stopped);
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(50)).unwrap(),
                Termination::Resized
            );
            assert!(rx.try_recv().is_err());
            assert!(s.register(Box::new(|_| {})).is_err());
        }
    }
    #[test]
    fn a_blocked_terminal_callback_cannot_leave_new_saves_admissible() {
        let s = Arc::new(Shared::new());
        let keep = s.lock().admission.clone();
        assert!(keep.is_open());
        let (entered, started) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        s.register(Box::new(move |_| {
            entered.send(()).unwrap();
            let _ = go.recv_timeout(Duration::from_secs(3));
        }))
        .unwrap();
        let revoker = s.clone();
        let t = thread::spawn(move || revoker.end(Termination::SourceLost));
        started.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(!keep.is_open());
        assert_eq!(s.lock().phase, BrokerPhase::Ended(Termination::SourceLost));
        release.send(()).unwrap();
        t.join().unwrap();
        s.end(Termination::Stopped);
        assert!(!keep.is_open());
    }
    #[test]
    fn nonresponsive_fake_child_is_killed_and_reaped_without_opening_devices() {
        struct Fake {
            dead: bool,
            kills: usize,
        }
        impl Reap for Fake {
            fn exited(&mut self) -> io::Result<bool> {
                Ok(self.dead)
            }
            fn terminate(&mut self) -> io::Result<()> {
                self.kills += 1;
                self.dead = true;
                Ok(())
            }
        }
        let mut a = Fake {
            dead: false,
            kills: 0,
        };
        assert!(bounded_reap(&mut a, Duration::ZERO, Duration::ZERO));
        assert_eq!(a.kills, 1);
        assert!(bounded_reap(&mut a, Duration::ZERO, Duration::ZERO));
        assert_eq!(a.kills, 1);
        assert_ne!(fresh().unwrap(), fresh().unwrap());
    }
}
