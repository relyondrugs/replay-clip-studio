//! Connect a generation-bound replay to the background save gate without GUI dependencies.
use crate::{
    live_window::SnapshotSource,
    replay_export,
    save_coordinator::{SaveCoordinator, SessionToken},
};
use std::{
    collections::VecDeque,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
/// Pressing twice this quickly means the same moment.
const TWICE: Duration = Duration::from_millis(1500);
/// Replay that has just started or restarted needs a moment.
const PATIENCE: Duration = Duration::from_secs(5);
const LONGEST: Duration = Duration::from_secs(240);
/// What one save takes from the replay. The default is everything that is kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Part {
    /// Only the last moments; 0 is all.
    pub last_ms: u32,
    /// Keeps going this long after the press.
    pub after_ms: u32,
    /// Nothing that an earlier clip already has.
    pub fresh: bool,
}
#[derive(Clone)]
pub struct ReplayDispatch(Arc<Inner>);
struct Inner {
    coordinator: SaveCoordinator,
    state: Mutex<State>,
    notify: Arc<dyn Fn() + Send + Sync>,
}
#[derive(Default)]
struct State {
    external: bool,
    /// When the shortcut last started a clip, and whether another press waits its turn.
    pressed: Option<Instant>,
    waiting: bool,
    notices: VecDeque<Result<SaveReport, String>>,
}
#[derive(Debug)]
pub struct SaveReport {
    pub path: PathBuf,
    pub warnings: Vec<String>,
}
pub type SaveJob = Box<dyn FnOnce() -> io::Result<SaveReport> + Send + 'static>;
type SaveFactory = dyn Fn(Part) -> Result<SaveJob, String> + Send + Sync + 'static;
impl ReplayDispatch {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        let notify = Arc::new(notify);
        let n = notify.clone();
        Self(Arc::new(Inner {
            coordinator: SaveCoordinator::with_notify(move || n()),
            state: Mutex::new(State::default()),
            notify,
        }))
    }
    pub fn begin(&self, source: SnapshotSource, folder: PathBuf) -> CaptureSave {
        let guard = source.clone();
        self.begin_guarded_factory(Some(Arc::new(move || guard.admitted())), move || {
            let snap = source
                .request()
                .ok_or_else(|| "No complete replay is available".to_owned())?;
            let path = folder.clone();
            Ok(Box::new(move || {
                Ok(SaveReport {
                    path: replay_export::save_new(&snap.resolve(), &path)?,
                    warnings: vec![],
                })
            }))
        })
    }
    /// Native/alternate sources freeze immutable SaveJob inputs against this
    /// generation. The worker performs media writes only after admission.
    pub fn begin_factory(
        &self,
        factory: impl Fn() -> Result<SaveJob, String> + Send + Sync + 'static,
    ) -> CaptureSave {
        self.begin_guarded_factory(None, factory)
    }
    pub fn begin_guarded_factory(
        &self,
        admission: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        factory: impl Fn() -> Result<SaveJob, String> + Send + Sync + 'static,
    ) -> CaptureSave {
        self.begin_parts(admission, move |_| factory())
    }
    /// For a source that can also save only a part of what it keeps.
    pub fn begin_parts(
        &self,
        admission: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        factory: impl Fn(Part) -> Result<SaveJob, String> + Send + Sync + 'static,
    ) -> CaptureSave {
        let token = self.0.coordinator.begin_session();
        CaptureSave {
            dispatch: self.clone(),
            token,
            admission,
            factory: Arc::new(factory),
        }
    }
    pub fn replay_busy(&self) -> bool {
        self.0.coordinator.is_busy()
    }
    pub fn busy(&self) -> bool {
        let s = self.0.state.lock().unwrap();
        s.external || self.replay_busy()
    }
    pub fn reserve_external(&self) -> Option<ExternalSavePermit> {
        let mut s = self.0.state.lock().unwrap();
        if s.external || self.replay_busy() {
            return None;
        }
        s.external = true;
        Some(ExternalSavePermit(self.clone()))
    }
    fn notify(&self, notice: Result<SaveReport, String>) {
        {
            let mut s = self.0.state.lock().unwrap();
            s.notices.push_back(notice);
            while s.notices.len() > 16 {
                s.notices.pop_front();
            }
        }
        (self.0.notify)();
    }
    pub fn drain(&self) -> Vec<Result<SaveReport, String>> {
        self.0.state.lock().unwrap().notices.drain(..).collect()
    }
}
pub struct ExternalSavePermit(ReplayDispatch);
impl Drop for ExternalSavePermit {
    fn drop(&mut self) {
        self.0.0.state.lock().unwrap().external = false;
        (self.0.0.notify)();
    }
}
#[derive(Clone)]
pub struct CaptureSave {
    dispatch: ReplayDispatch,
    token: SessionToken,
    admission: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    factory: Arc<SaveFactory>,
}
impl CaptureSave {
    pub fn disarm(&self) {
        self.dispatch.0.coordinator.end_session(self.token);
    }
    pub fn request(&self) -> Result<(), String> {
        self.request_part(Part::default())
    }
    pub fn request_part(&self, part: Part) -> Result<(), String> {
        // Lock ordering is always dispatcher state -> coordinator gate. The
        // export closure publishes after acquisition, not while holding it.
        let state = self.dispatch.0.state.lock().unwrap();
        if state.external {
            return Err("Another export is in progress.".into());
        }
        let report = self.dispatch.clone();
        let mut reason = None;
        let receipt = self
            .dispatch
            .0
            .coordinator
            .request_value_guarded(
                self.token,
                self.admission
                    .as_ref()
                    .map(|v| v.as_ref() as &dyn Fn() -> bool),
                || {
                    // The coordinator now owns the single save slot. External
                    // exports still see it busy; do not block the UI or hold the
                    // dispatch mutex across native/plug-in snapshot code.
                    drop(state);
                    match catch_unwind(AssertUnwindSafe(|| (self.factory)(part))) {
                        Ok(Ok(job)) => Some(job),
                        Ok(Err(e)) => {
                            reason = Some(e);
                            None
                        }
                        Err(_) => {
                            reason =
                                Some("Could not prepare this replay; no clip was saved.".into());
                            None
                        }
                    }
                },
                |job| job(),
            )
            .map_err(|e| reason.unwrap_or_else(|| e.to_string()))?;
        // Completion is consumed off the event loop even if the window is
        // minimized. A panic/error in the export worker also gets reported.
        if std::thread::Builder::new()
            .name("clip-save-receipt".into())
            .spawn(move || {
                report.notify(receipt.wait().map_err(|e| e.to_string()));
            })
            .is_err()
        {
            self.dispatch.notify(Err(
                "Save accepted; completion display unavailable. Check the Library.".into(),
            ));
        }
        Ok(())
    }
    /// The key was pressed. While another clip is still being written, or replay is just
    /// getting ready, the press is kept and saved as soon as that is possible.
    pub fn hotkey(&self) {
        self.hotkey_part(Part::default());
    }
    pub fn hotkey_part(&self, part: Part) {
        if self.press(part).is_ok() {
            return;
        }
        {
            let busy = self.dispatch.busy();
            let mut s = self.dispatch.0.state.lock().unwrap();
            let twice = busy && s.pressed.is_some_and(|t| t.elapsed() < TWICE);
            if twice || std::mem::replace(&mut s.waiting, true) {
                return;
            }
        }
        let me = self.clone();
        let waiter = std::thread::Builder::new().name("clip-waiting".into()).spawn(move || {
            let (start, mut idle) = (Instant::now(), Instant::now());
            let result = loop {
                std::thread::sleep(Duration::from_millis(50));
                let Err(e) = me.press(part) else { break Ok(()) };
                if me.dispatch.busy() {
                    idle = Instant::now();
                }
                if idle.elapsed() > PATIENCE || start.elapsed() > LONGEST {
                    break Err(e);
                }
            };
            me.dispatch.0.state.lock().unwrap().waiting = false;
            if let Err(e) = result {
                me.dispatch.notify(Err(e));
            }
        });
        if let Err(e) = waiter {
            self.dispatch.0.state.lock().unwrap().waiting = false;
            self.dispatch.notify(Err(e.to_string()));
        }
    }
    /// The same without waiting; for a source that ends its own session on failure.
    pub fn hotkey_now(&self) {
        if let Err(e) = self.request() {
            self.dispatch.notify(Err(e));
        }
    }
    fn press(&self, part: Part) -> Result<(), String> {
        self.request_part(part)?;
        self.dispatch.0.state.lock().unwrap().pressed = Some(Instant::now());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_export_gate_releases_on_drop() {
        let d = ReplayDispatch::new(|| {});
        let p = d.reserve_external().unwrap();
        assert!(d.busy());
        assert!(d.reserve_external().is_none());
        drop(p);
        assert!(!d.busy());
        assert!(d.reserve_external().is_some());
    }
    #[test]
    fn a_press_during_a_save_is_kept_and_a_double_press_is_one_clip() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let d = ReplayDispatch::new(|| {});
        let made = Arc::new(AtomicUsize::new(0));
        let n = made.clone();
        let s = d.begin_factory(move || {
            n.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(|| {
                std::thread::sleep(Duration::from_millis(400));
                Ok(SaveReport { path: "fixture.mp4".into(), warnings: vec![] })
            }))
        });
        s.hotkey();
        s.hotkey(); // twice by accident
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(made.load(Ordering::SeqCst), 1);
        // Another moment, while a slow clip is still being written.
        s.hotkey();
        d.0.state.lock().unwrap().pressed = Instant::now().checked_sub(TWICE);
        s.hotkey();
        s.hotkey();
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(made.load(Ordering::SeqCst), 3);
        let all = d.drain();
        assert!(all.len() == 3 && all.iter().all(|r| r.is_ok()), "{all:?}");
    }
    #[test]
    fn panicking_factory_is_reported_and_next_hotkey_still_saves() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        use std::time::{Duration, Instant};
        let (tx, rx) = mpsc::channel();
        let d = ReplayDispatch::new(move || {
            let _ = tx.send(());
        });
        let first = AtomicBool::new(true);
        let inside = d.clone();
        let s = d.begin_factory(move || {
            if first.swap(false, Ordering::Relaxed) {
                panic!("synthetic snapshot failure");
            }
            // Once the factory is running its claim, not a held dispatch lock,
            // excludes concurrent external exports.
            assert!(inside.0.state.try_lock().is_ok());
            assert!(inside.reserve_external().is_none());
            Ok(Box::new(|| {
                Ok(SaveReport {
                    path: PathBuf::from("fixture-recovered.mp4"),
                    warnings: vec![],
                })
            }))
        });
        d.notify(Err(s.request().unwrap_err()));
        let notices = d.drain();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].as_ref().unwrap_err(),
            "Could not prepare this replay; no clip was saved."
        );
        assert!(!d.busy());
        let deadline = Instant::now() + Duration::from_secs(3);
        s.hotkey();
        loop {
            if let Some(report) = d.drain().pop() {
                assert_eq!(report.unwrap().path, PathBuf::from("fixture-recovered.mp4"));
                break;
            }
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("missing save notice");
        }
        assert!(!d.busy());
    }
    #[test]
    fn outcomes_are_bounded_and_drained() {
        let d = ReplayDispatch::new(|| {});
        for n in 0..30 {
            d.notify(Err(n.to_string()));
        }
        let r = d.drain();
        assert_eq!(r.len(), 16);
        assert_eq!(r.last().unwrap().as_ref().unwrap_err(), "29");
        assert!(d.drain().is_empty());
    }

    #[test]
    #[ignore = "generates a tiny local FFmpeg test clip, no screen or audio capture"]
    fn background_request_saves_real_synthetic_video_without_ui() {
        use crate::{Segment, ts_segments::TsSegments};
        use std::{
            io::Cursor,
            time::{Duration, Instant, SystemTime, UNIX_EPOCH},
        };
        let media=crate::tools::command("ffmpeg").env_remove("FFREPORT").args([
            "-hide_banner","-nostdin","-v","error","-f","lavfi","-i","testsrc2=size=160x90:rate=30:duration=2",
            "-map","0:v:0","-an","-c:v","libx264","-threads","2","-preset","ultrafast","-bf","0","-g","30","-force_key_frames","expr:gte(t,n_forced*1)",
            "-f","segment","-segment_time","1","-segment_format","mpegts","-segment_format_options",
            "mpegts_flags=+initial_discontinuity+resend_headers:mpegts_start_pid=256:mpegts_pmt_start_pid=4096",
            "-reset_timestamps","0","-strftime","1","pipe:1"
        ]).output().expect("generator");
        assert!(media.status.success(), "{:?}", media.stderr);
        let mut framed = TsSegments::new(Cursor::new(media.stdout), 30, 8 << 20).unwrap();
        let mut segments = Vec::new();
        while let Some(bytes) = framed.next_segment().unwrap() {
            let at = segments.len() as u64 * 1000;
            segments.push(Segment {
                start_ms: at,
                end_ms: at + 1000,
                encoded: bytes.into(),
            });
        }
        assert_eq!(segments.len(), 2);
        let source = SnapshotSource::synthetic_source(segments);
        let folder = std::env::temp_dir().join(format!(
            "ReplayDispatchTest-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&folder).unwrap();
        let dispatch = ReplayDispatch::new(|| {});
        let session = dispatch.begin(source.clone(), folder.clone());
        let handler = session.clone();
        // Invoke from a non-GUI thread, then disarm immediately while the
        // accepted save finishes. Shortcut thread dispatch is tested separately.
        std::thread::spawn(move || handler.request().unwrap())
            .join()
            .unwrap();
        session.disarm();
        source.halt_synthetic();
        assert!(session.request().is_err());
        let begin = Instant::now();
        let output = loop {
            let notices = dispatch.drain();
            if let Some(result) = notices.into_iter().next() {
                break result.unwrap().path;
            }
            assert!(begin.elapsed() < Duration::from_secs(12));
            std::thread::sleep(Duration::from_millis(30));
        };
        assert_eq!(output.parent().unwrap(), folder.canonicalize().unwrap());
        let probe = crate::tools::command("ffprobe")
            .args([
                "-v",
                "error",
                "-count_frames",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=nb_read_frames",
                "-of",
                "csv=p=0",
            ])
            .arg(&output)
            .output()
            .unwrap();
        assert!(probe.status.success());
        assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "60");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_file(output).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
