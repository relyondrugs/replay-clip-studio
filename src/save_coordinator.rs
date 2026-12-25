//! Shared save gate for button and background hotkey dispatch. No UI, OS hooks,
//! capture or file operations here. A request first acquires an immutable,
//! session-specific snapshot handle (the caller's job); one worker performs the
//! potentially slow save. "Accepted" means a worker was launched, not saved.
use std::{
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct SessionToken(u64);
static SERIAL: AtomicU64 = AtomicU64::new(1);
fn serial() -> u64 {
    let mut n = SERIAL.load(Ordering::Relaxed);
    loop {
        let next = n.checked_add(1).expect("save identifier space exhausted");
        match SERIAL.compare_exchange_weak(n, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return n,
            Err(actual) => n = actual,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum SubmitError {
    Inactive,
    Busy,
    NoSnapshot,
    Cancelled,
    WorkerUnavailable,
}
impl fmt::Display for SubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Inactive => "capture session is no longer active",
            Self::Busy => "another clip save is in progress",
            Self::NoSnapshot => "no complete replay is available",
            Self::Cancelled => "save preparation was cancelled",
            Self::WorkerUnavailable => "could not start the save worker",
        })
    }
}
impl std::error::Error for SubmitError {}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CancelStatus {
    NothingPending,
    Cancelled,
    AlreadySaving,
}

/// A private one-slot channel for precisely this request (never a global backlog).
/// Dropping the receipt discards the result, not the accepted save.
pub struct SaveReceipt<T = PathBuf> {
    result: Receiver<io::Result<T>>,
}
impl<T> SaveReceipt<T> {
    pub fn wait(self) -> io::Result<T> {
        self.result
            .recv()
            .unwrap_or_else(|_| Err(io::Error::other("save worker stopped")))
    }
    pub fn try_result(&self) -> Result<io::Result<T>, TryRecvError> {
        self.result.try_recv()
    }
}

#[derive(Clone, Copy)]
struct Claim {
    id: u64,
    session: SessionToken,
    phase: Phase,
}
#[derive(Clone, Copy)]
enum Phase {
    Preparing,
    Cancelled,
    Saving,
}
#[derive(Default)]
struct State {
    active: Option<SessionToken>,
    claim: Option<Claim>,
}
struct Shared {
    state: Mutex<State>,
    notify: Option<Arc<dyn Fn() + Send + Sync>>,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}
/// Releases the gate on normal return, rejected commit, factory panic or spawn
/// failure. Keep the gate occupied until a cancelled factory actually returns.
struct Lease {
    shared: Arc<Shared>,
    id: u64,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut s = self.shared.lock();
        if s.claim.is_some_and(|c| c.id == self.id) {
            s.claim = None;
        }
    }
}

#[derive(Clone)]
pub struct SaveCoordinator(Arc<Shared>);
impl Default for SaveCoordinator {
    fn default() -> Self {
        Self::new()
    }
}
impl SaveCoordinator {
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(State::default()),
            notify: None,
        }))
    }
    /// Lightweight notification AFTER the receipt becomes readable, including on
    /// save failure. Intended to wake the event loop, not to run the export.
    pub fn with_notify(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(State::default()),
            notify: Some(Arc::new(notify)),
        }))
    }
    /// Creating a generation invalidates older tokens. A committed older save
    /// still owns the gate and can finish using its own immutable snapshot.
    pub fn begin_session(&self) -> SessionToken {
        let new = SessionToken(serial());
        self.0.lock().active = Some(new);
        new
    }
    /// Rejects all later requests and not-yet-committed preparations from token.
    /// Never interrupts an already committed save or a newer session.
    pub fn end_session(&self, token: SessionToken) -> bool {
        let mut s = self.0.lock();
        if s.active != Some(token) {
            return false;
        }
        s.active = None;
        true
    }
    pub fn is_busy(&self) -> bool {
        self.0.lock().claim.is_some()
    }
    /// Cancel only a preliminary request, without disarming the capture session.
    pub fn cancel_pending(&self, token: SessionToken) -> CancelStatus {
        let mut s = self.0.lock();
        match s.claim.as_mut().filter(|c| c.session == token) {
            Some(c) if matches!(c.phase, Phase::Saving) => CancelStatus::AlreadySaving,
            Some(c) => {
                c.phase = Phase::Cancelled;
                CancelStatus::Cancelled
            }
            None => CancelStatus::NothingPending,
        }
    }
    /// snapshot runs immediately on the REQUESTING thread, after reserving the
    /// gate; pass a quick handle factory, not a file export or wait for frames.
    /// Its captured source must belong to token; never look up "current source"
    /// later from within the worker. save runs on a new, single-use worker.
    pub fn request<S, F, W>(
        &self,
        token: SessionToken,
        snapshot: F,
        save: W,
    ) -> Result<SaveReceipt<PathBuf>, SubmitError>
    where
        S: Send + 'static,
        F: FnOnce() -> Option<S>,
        W: FnOnce(S) -> io::Result<PathBuf> + Send + 'static,
    {
        self.request_value(token, snapshot, save)
    }
    pub fn request_value<S, F, W, T>(
        &self,
        token: SessionToken,
        snapshot: F,
        save: W,
    ) -> Result<SaveReceipt<T>, SubmitError>
    where
        S: Send + 'static,
        F: FnOnce() -> Option<S>,
        W: FnOnce(S) -> io::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.request_value_guarded(token, None, snapshot, save)
    }
    // The guard is invalidated by the native source before publishing terminal
    // state. Its final read is the save admission linearization point.
    pub fn request_value_guarded<S, F, W, T>(
        &self,
        token: SessionToken,
        admitted: Option<&dyn Fn() -> bool>,
        snapshot: F,
        save: W,
    ) -> Result<SaveReceipt<T>, SubmitError>
    where
        S: Send + 'static,
        F: FnOnce() -> Option<S>,
        W: FnOnce(S) -> io::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let id = {
            let mut s = self.0.lock();
            if s.active != Some(token) || admitted.is_some_and(|flag| !flag()) {
                return Err(SubmitError::Inactive);
            }
            if s.claim.is_some() {
                return Err(SubmitError::Busy);
            }
            let id = serial();
            s.claim = Some(Claim {
                id,
                session: token,
                phase: Phase::Preparing,
            });
            id
        };
        let lease = Lease {
            shared: self.0.clone(),
            id,
        };
        let snap = snapshot(); // caller code, never under the coordinator mutex
        let snap = {
            let mut s = self.0.lock();
            if s.active != Some(token) || admitted.is_some_and(|flag| !flag()) {
                return Err(SubmitError::Inactive);
            }
            let c = s
                .claim
                .as_mut()
                .filter(|c| c.id == id)
                .ok_or(SubmitError::Cancelled)?;
            if !matches!(c.phase, Phase::Preparing) {
                return Err(SubmitError::Cancelled);
            }
            let snap = snap.ok_or(SubmitError::NoSnapshot)?;
            c.phase = Phase::Saving;
            snap
        };
        let (done, result) = mpsc::sync_channel(1);
        let shared = self.0.clone();
        thread::Builder::new()
            .name("clip-save".into())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| save(snap)))
                    .unwrap_or_else(|_| Err(io::Error::other("save worker panicked")));
                drop(lease);
                let _ = done.send(outcome);
                if let Some(notify) = &shared.notify {
                    notify();
                }
            })
            .map_err(|_| SubmitError::WorkerUnavailable)?;
        Ok(SaveReceipt { result })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake(n: u32) -> io::Result<PathBuf> {
        Ok(PathBuf::from(format!("synthetic-{n}.mp4")))
    }
    #[test]
    fn source_terminal_between_snapshot_and_commit_rejects_save() {
        let coordinator = SaveCoordinator::new();
        let token = coordinator.begin_session();
        let admitted = std::sync::atomic::AtomicBool::new(true);
        let result: Result<SaveReceipt<()>, _> = coordinator.request_value_guarded(
            token,
            Some(&|| admitted.load(Ordering::SeqCst)),
            || {
                admitted.store(false, Ordering::SeqCst);
                Some(7)
            },
            |_| panic!("terminal generation must not reach worker"),
        );
        assert!(matches!(result, Err(SubmitError::Inactive)));
        assert!(!coordinator.is_busy());
    }
    #[test]
    fn single_writer_and_receipt_without_ui() {
        let (notify, notified) = mpsc::channel();
        let c = SaveCoordinator::with_notify(move || {
            let _ = notify.send(());
        });
        let a = c.begin_session();
        let (gate, wait) = mpsc::channel();
        let receipt = c
            .request(
                a,
                || Some(7),
                move |n| {
                    wait.recv().unwrap();
                    fake(n)
                },
            )
            .unwrap();
        assert!(matches!(receipt.try_result(), Err(TryRecvError::Empty)));
        assert!(matches!(
            c.clone()
                .request(a, || panic!("busy may not snapshot"), fake),
            Err(SubmitError::Busy)
        ));
        assert_eq!(c.cancel_pending(a), CancelStatus::AlreadySaving);
        assert!(c.end_session(a));
        let b = c.begin_session();
        assert!(!c.end_session(a));
        assert!(matches!(
            c.request(b, || Some(99), fake),
            Err(SubmitError::Busy)
        ));
        gate.send(()).unwrap();
        notified.recv().unwrap();
        assert_eq!(
            receipt.try_result().unwrap().unwrap(),
            PathBuf::from("synthetic-7.mp4")
        );
        assert!(!c.is_busy());
        assert_eq!(
            c.request(b, || Some(8), fake).unwrap().wait().unwrap(),
            PathBuf::from("synthetic-8.mp4")
        );
    }
    #[test]
    fn cancel_and_stop_during_snapshot() {
        let c = SaveCoordinator::new();
        let a = c.begin_session();
        let x = c.clone();
        let (entered, ack) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let th = thread::spawn(move || {
            x.request(
                a,
                || {
                    entered.send(()).unwrap();
                    wait.recv().unwrap();
                    Some(1)
                },
                |_| panic!("cancelled worker must not execute"),
            )
        });
        ack.recv().unwrap();
        assert_eq!(c.cancel_pending(a), CancelStatus::Cancelled);
        resume.send(()).unwrap();
        assert!(matches!(th.join().unwrap(), Err(SubmitError::Cancelled)));
        assert!(!c.is_busy());
        assert!(matches!(
            c.request(
                a,
                || {
                    assert!(c.end_session(a));
                    Some(1)
                },
                |_| panic!("stopped work")
            ),
            Err(SubmitError::Inactive)
        ));
        assert!(!c.is_busy());
    }
    #[test]
    fn no_snapshot_error_and_worker_failure_do_not_wedge() {
        let c = SaveCoordinator::new();
        let a = c.begin_session();
        assert!(matches!(
            c.request(a, || None, fake),
            Err(SubmitError::NoSnapshot)
        ));
        assert!(!c.is_busy());
        let r = c
            .request(
                a,
                || Some(()),
                |_| Err(io::Error::other("synthetic write failure")),
            )
            .unwrap();
        assert_eq!(r.wait().unwrap_err().to_string(), "synthetic write failure");
        let r = c
            .request(a, || Some(()), |_| panic!("synthetic panic"))
            .unwrap();
        assert!(r.wait().is_err());
        assert!(!c.is_busy());
    }
    #[test]
    fn stale_or_foreign_token_never_calls_factory_and_dropped_receipt_finishes() {
        let c = SaveCoordinator::new();
        let a = c.begin_session();
        let b = c.begin_session();
        let d = SaveCoordinator::new();
        let foreign = d.begin_session();
        for bad in [a, foreign] {
            assert!(matches!(
                c.request(bad, || panic!("no snapshot"), fake),
                Err(SubmitError::Inactive)
            ));
        }
        let (sent, done) = mpsc::channel();
        let (gate, wait) = mpsc::channel();
        let r = c
            .request(
                b,
                || Some(3),
                move |n| {
                    wait.recv().unwrap();
                    sent.send(n).unwrap();
                    fake(n)
                },
            )
            .unwrap();
        drop(r);
        gate.send(()).unwrap();
        assert_eq!(done.recv().unwrap(), 3);
    }
    #[test]
    fn panic_in_factory_releases_gate() {
        let c = SaveCoordinator::new();
        let s = c.begin_session();
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let _ = c.request(s, || panic!("synthetic factory panic"), fake);
            }))
            .is_err()
        );
        assert!(!c.is_busy());
    }
}
