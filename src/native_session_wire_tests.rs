// The parent includes this module only under #[cfg(test)]. It uses a private
// synthetic source lease, the real RCLP/2 parser/gate/ring, and the real one-slot
// SaveCoordinator. The "exporters" inspect immutable memory only; no file is
// opened and no device, window, game, hotkey or capture helper is involved.
use super::*;
use crate::save_coordinator::{SaveCoordinator, SubmitError};
use std::{path::PathBuf, sync::mpsc, thread, time::Duration};
const WAIT: Duration = Duration::from_secs(3);

fn second_session() -> (NativeSession, SelectedPump<Cursor<Vec<u8>>>) {
    let mut sid = id();
    sid.generation += 1;
    sid.source_pid += 3;
    sid.source_hwnd += 1;
    sid.source_creation_filetime += 10;
    let mut hello = header();
    hello[12..16].copy_from_slice(&sid.source_pid.to_le_bytes());
    hello[16..24].copy_from_slice(&sid.source_hwnd.to_le_bytes());
    hello[24..32].copy_from_slice(&sid.generation.to_le_bytes());
    hello[64..72].copy_from_slice(&sid.source_creation_filetime.to_le_bytes());
    let mut key = first();
    key[8..16].copy_from_slice(&sid.generation.to_le_bytes());
    hello.extend(key);
    let transport = SelectedStream::open(Cursor::new(hello), sid).unwrap();
    let pin = Box::new(Fake {
        source: (
            sid.source_hwnd,
            sid.source_pid,
            sid.source_creation_filetime,
        ),
        valid: Arc::new(AtomicBool::new(true)),
    });
    NativeSession::bind_inner(pin, sid, transport).unwrap()
}

#[test]
fn committed_snapshot_finishes_after_source_loss_but_cannot_pin_next_source() {
    // Valid IDR, terminal loss, then a late picture that must not enter ANY buffer.
    let mut tail = record(2, 1, 2, &[]);
    tail.extend(record(
        1,
        2,
        0,
        &[0, 0, 1, 0x41, 0x9a, 0x3b, 0x10, 0xef, 0xfe, 0xab, 0x80],
    ));
    let (a, mut pa, _) = setup(tail);
    assert_eq!(pa.advance().unwrap(), Progress::Unit);
    let coordinator = SaveCoordinator::new();
    let ta = coordinator.begin_session();
    let (started, at_worker) = mpsc::channel();
    let (release, blocked) = mpsc::channel::<()>();
    let expected_au = first()[56..].to_vec();
    let receipt = coordinator
        .request(
            ta,
            || a.snapshot(7, 2000).ok(),
            move |snapshot| {
                started.send(()).unwrap();
                blocked.recv_timeout(WAIT).unwrap();
                assert_eq!(snapshot.generation, 7);
                assert_eq!(snapshot.units.len(), 1);
                assert_eq!(snapshot.start_qpc_100ns, 1_000_000);
                assert_eq!(snapshot.end_qpc_100ns, 1_001_000);
                assert_eq!(snapshot.units[0].annex_b.as_ref(), expected_au.as_slice());
                Ok(PathBuf::from("synthetic-receipt-A"))
            },
        )
        .unwrap();
    at_worker.recv_timeout(WAIT).unwrap();
    assert_eq!(
        pa.advance().unwrap(),
        Progress::End(Termination::SourceLost)
    );
    assert!(coordinator.end_session(ta));
    assert_eq!(a.buffered_bytes(), 0);
    assert!(a.snapshot(7, 2000).is_err());
    assert!(pa.advance().is_err());
    assert!(
        pa.finish().is_err(),
        "trailing payload after loss was silently accepted"
    );
    assert_eq!(a.termination(), Some(Termination::SourceLost));

    let (b, mut pb) = second_session();
    let tb = coordinator.begin_session();
    assert_eq!(pb.advance().unwrap(), Progress::Unit);
    assert!(b.snapshot(7, 2000).is_err());
    assert!(matches!(
        coordinator.request::<(), _, _>(
            ta,
            || panic!("stale factory called"),
            |_| panic!("stale export called")
        ),
        Err(SubmitError::Inactive)
    ));
    assert!(matches!(
        coordinator.request::<(), _, _>(
            tb,
            || panic!("busy factory called"),
            |_| panic!("busy export called")
        ),
        Err(SubmitError::Busy)
    ));
    release.send(()).unwrap();
    assert_eq!(
        receipt.wait().unwrap(),
        PathBuf::from("synthetic-receipt-A")
    );

    assert!(!coordinator.end_session(ta), "stale stop must not stop B");
    assert_eq!(b.termination(), None);
    let b_done = coordinator
        .request(
            tb,
            || b.snapshot(8, 2000).ok(),
            |snap| {
                assert_eq!(snap.generation, 8);
                assert!(snap.units.iter().all(|u| u.generation == 8));
                Ok(PathBuf::from("synthetic-receipt-B"))
            },
        )
        .unwrap();
    assert_eq!(b_done.wait().unwrap(), PathBuf::from("synthetic-receipt-B"));
    b.stop();
    assert!(coordinator.end_session(tb));
    assert!(pb.advance().is_err());
}

#[test]
fn local_stop_cancels_preparation_even_if_it_already_cloned_the_access_units() {
    let (s, mut pump, _) = setup(record(
        1,
        1,
        0,
        &[0, 0, 1, 0x41, 0x9a, 0x3b, 0x10, 0xef, 0xfe, 0xab, 0x80],
    ));
    assert_eq!(pump.advance().unwrap(), Progress::Unit);
    let owner = Arc::new(s);
    let coordinator = SaveCoordinator::new();
    let token = coordinator.begin_session();
    let (pinned, in_factory) = mpsc::channel();
    let (release, resume) = mpsc::channel::<()>();
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (worker_gate, worker_owner, worker_writes) =
        (coordinator.clone(), owner.clone(), writes.clone());
    let t = thread::spawn(move || {
        worker_gate.request(
            token,
            || {
                let candidate = worker_owner
                    .snapshot(7, 2000)
                    .expect("factory began before Stop");
                pinned.send(()).unwrap();
                resume.recv_timeout(WAIT).unwrap();
                Some(candidate)
            },
            move |_| {
                worker_writes.fetch_add(1, Ordering::AcqRel);
                Ok(PathBuf::from("must-never-return"))
            },
        )
    });
    in_factory.recv_timeout(WAIT).unwrap();
    // Stop invalidates BOTH the source and two-phase admission. Previously
    // cloning the buffer before Stop is not equivalent to a committed export.
    assert!(coordinator.end_session(token)); // close save admission before disarming the source.
    owner.stop();
    assert_eq!(owner.termination(), Some(Termination::Stopped));
    assert_eq!(owner.buffered_bytes(), 0);
    assert!(owner.snapshot(7, 2000).is_err());
    assert!(
        pump.advance().is_err(),
        "late buffered AU accepted after local Stop"
    );
    release.send(()).unwrap();
    assert!(matches!(
        t.join().unwrap(),
        Err(SubmitError::Cancelled | SubmitError::Inactive)
    ));
    assert_eq!(writes.load(Ordering::Acquire), 0);
    assert!(!coordinator.is_busy());
}
