//! In-process D3D11/Media Foundation recorder for scenes of explicitly chosen sources.
//!
//! One MTA worker owns the recorder. A session exists only while the person has a
//! preview, replay or recording on; ending it releases every device and buffer.
//! Audio endpoints are opened only by Arm or Record, and only the picked ones. Any
//! source loss or recorder error stops capture; nothing else is ever substituted.
use crate::{
    audio_devices::AudioFlow,
    audio_session::AudioSelection,
    camera_targets::CameraTarget,
    clip_edit,
    clip_provenance::{self, Stem, StemRole},
    display_targets::DisplayTarget,
    live_window::{EncodeTarget, OutputResolution, VideoOptions},
    replay_dispatch::{CaptureSave, Part, ReplayDispatch, SaveReport},
    window_identity::PinnedWindowIdentity,
};
use replay_browser_overlay::{Host, Page};
use replay_release_engine::{
    EngineCommand, NativeEngine, NativeEvent,
    gate::{
        self, AudioRoute, CameraDeviceLease, DisplayLease, Flow, LayerKind, Scene, WindowLease, endpoints,
    },
    native_ui::{ConfirmedSource, NativePreview, NativeUiRuntime},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub use replay_release_engine::{
    camera_info,
    gate::{Blend, FitMode, Layer, LayerKind as Kind, Profile, Transition},
    native_ui::{PreviewFrame, RecordingPhase, ReplayPhase},
};

#[path = "compositor_remote.rs"]
mod remote;
pub use remote::{
    Feed, selection_from_json, selection_to_json, source_from_json, source_to_json,
    levels_from_json, levels_to_json, status_from_json, status_to_json,
};

const START_TIMEOUT: Duration = Duration::from_secs(15);
const STOP_TIMEOUT: Duration = Duration::from_secs(20);
/// Turning replay off is quick. Finishing a long recording on a slow disk is not.
const OFF_TIMEOUT: Duration = Duration::from_secs(8);
const FINISH_TIMEOUT: Duration = Duration::from_secs(60);
/// The preview sends pictures all the time, also of a still screen.
const PICTURE_TIMEOUT: Duration = Duration::from_secs(20);
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Half an hour of replay takes a while on a slow drive.
const SAVE_TIMEOUT: Duration = Duration::from_secs(180);
const IDLE_WAIT: Duration = Duration::from_millis(100);
const STATUS_GAP: Duration = Duration::from_secs(1);
/// About 60 meter updates a second, only while someone is looking.
const METER_GAP: Duration = Duration::from_millis(16);
/// How often finished web pages are looked for.
const PAGE_WAIT: Duration = Duration::from_millis(12);

/// The exact thing the person picked for one layer.
#[derive(Clone)]
pub enum Source {
    /// Drawn by the recorder itself: text or a game controller.
    Text,
    Window(Arc<PinnedWindowIdentity>),
    Display(DisplayTarget),
    Camera(CameraTarget),
    File(PathBuf),
    Browser(BrowserSpec),
}
/// A web page drawn off screen in its own private browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserSpec {
    pub url: String,
    pub css: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}
impl BrowserSpec {
    pub fn new(url: &str, css: &str, width: u32, height: u32, fps: u32) -> Result<Self, String> {
        let url = replay_browser_overlay::check_url(url)?;
        if css.len() > 16_384 || css.contains('\0') {
            return Err("That CSS is too long.".into());
        }
        Ok(Self {
            url,
            css: css.into(),
            width: width.clamp(64, 1920),
            height: height.clamp(64, 1080),
            fps: fps.clamp(1, 30),
        })
    }
}
/// Layers are back to front. A layer ID must change whenever its source changes.
#[derive(Clone)]
pub struct SceneSpec {
    pub id: String,
    pub layers: Vec<(Layer, Source)>,
    pub transition: Transition,
}
#[derive(Clone)]
pub struct AudioInput {
    pub selection: AudioSelection,
    pub gain_db: f32,
    pub muted: bool,
    /// Noise filter: 0 off, 1 light, 2 strong.
    pub filter: u8,
}
/// Something to tell the person once.
#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    Recorded(PathBuf),
    Picture(PathBuf),
    Problem(String),
}

type SaveReply = Sender<Result<PathBuf, String>>;
enum Command {
    Scene(SceneSpec),
    Audio(Vec<AudioInput>),
    /// Pictures a second for the preview; 0 turns it off.
    Preview(u32),
    /// The recorder has something to say.
    Event,
    /// Someone is looking at the sound meters, so ask for levels often.
    Meters(bool),
    /// The person asked to hear-check the chosen devices without recording.
    Listen(bool),
    /// The virtual camera that other programs can show.
    CameraOut(bool),
    Arm(Profile),
    Record(Profile),
    RecordStop,
    Save(SaveReply, Part),
    /// A full-size picture of everything, or of one layer.
    Screenshot { name: String, layer: Option<String> },
    /// Ends replay only.
    StopReplay,
    Stop,
    Quit,
    /// Remote sessions only: end this side, keep the recorder running.
    Leave,
}

/// Values reported by the recorder itself, not estimates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecorderStats {
    pub encoder: String,
    pub width: u64,
    pub height: u64,
    pub fps: f64,
    pub held_ms: u64,
    pub ring_bytes: u64,
    pub recorded_ms: u64,
}
/// Loudness of one sound input in dB, after its volume and mute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub db: f32,
    /// Loudest moment of the last second or so; catches peaks between two reads.
    pub hold: f32,
    /// Left and right on their own.
    pub sides: [f32; 2],
    pub clip: bool,
    pub lost: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub replay: ReplayPhase,
    pub recording: RecordingPhase,
    pub can_save: bool,
    pub stats: RecorderStats,
    pub failed: Option<String>,
    /// Hardware encoders the recorder found: id, then format and name ("HEVC: ...").
    pub encoders: Vec<(String, String)>,
    /// What each open source delivers: layer id, width, height, problem.
    pub sources: Vec<(String, u32, u32, String)>,
    /// Graphics cards in this computer: id and name.
    pub cards: Vec<(String, String)>,
    /// The virtual camera is on, and a program is showing it.
    pub camera: (bool, bool),
}
impl Status {
    pub fn busy(&self) -> bool {
        self.replay != ReplayPhase::Idle || self.recording != RecordingPhase::Idle
    }
}

struct State {
    status: Status,
    /// Starts asked for, and how many of them the recorder had taken when it last
    /// reported. In between, the start counts as begun: a save made ready for it
    /// must not be dropped, even while a recording is already running.
    asked: u64,
    taken: u64,
    arming: bool,
    starting: bool,
    frame: Option<PreviewFrame>,
    notices: VecDeque<Notice>,
    /// In the order the sound inputs were given; empty when nothing records.
    levels: Vec<Level>,
    /// Sound tracks of the running capture, in track order after the mix.
    roles: Vec<StemRole>,
}
impl State {
    fn ask(&mut self, record: bool) {
        self.asked += 1;
        self.arming |= !record;
        self.starting |= record;
    }
    /// The recorder has dealt with this many starts. True if none is left open.
    fn answered(&mut self, taken: u64) -> bool {
        self.taken = self.taken.max(taken);
        let open = self.arming || self.starting;
        if self.taken < self.asked {
            return false;
        }
        (self.arming, self.starting) = (false, false);
        open
    }
}
struct Shared {
    state: Mutex<State>,
    finished: AtomicBool,
    notify: Box<dyn Fn() + Send + Sync>,
}
impl Shared {
    fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            state: Mutex::new(State {
                status: Status {
                    camera: (false, false),
                    replay: ReplayPhase::Idle,
                    recording: RecordingPhase::Idle,
                    can_save: false,
                    stats: RecorderStats::default(),
                    failed: None,
                    encoders: vec![],
                    sources: vec![],
                    cards: vec![],
                },
                asked: 0,
                taken: 0,
                arming: false,
                starting: false,
                frame: None,
                notices: VecDeque::new(),
                levels: vec![],
                roles: vec![],
            }),
            finished: AtomicBool::new(false),
            notify: Box::new(notify),
        }
    }
    fn fail(&self, why: String) {
        let mut s = self.state.lock().unwrap();
        s.status.can_save = false;
        s.frame = None;
        // Keep the first cause; later cleanup errors are consequences of it.
        s.status.failed.get_or_insert(why);
        drop(s);
        (self.notify)();
    }
    fn notice(&self, n: Notice) {
        let mut s = self.state.lock().unwrap();
        if s.notices.len() < 16 {
            s.notices.push_back(n);
        }
        drop(s);
        (self.notify)();
    }
}

pub struct Session {
    store: PathBuf,
    shared: Arc<Shared>,
    tx: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

pub fn profile(
    video: VideoOptions,
    encode: EncodeTarget,
    encoder: &str,
) -> io::Result<Profile> {
    video.validate()?;
    encode.validate()?;
    let (width, height) = match encode.resolution {
        OutputResolution::Native | OutputResolution::P1080 => (1920, 1080),
        OutputResolution::P720 => (1280, 720),
        OutputResolution::P1440 => (2560, 1440),
        OutputResolution::P2160 => (3840, 2160),
    };
    Ok(Profile {
        native_size: encode.resolution == OutputResolution::Native,
        width,
        height,
        fps: video.fps,
        bitrate_mbps: encode.bitrate_mbps,
        replay_ms: video.replay_ms as u32,
        encoder_id: if encoder.is_empty() { "auto" } else { encoder }.into(),
        ..Default::default()
    })
}

impl Session {
    /// Starts the worker only. Nothing is captured until a scene is previewed,
    /// armed or recorded.
    pub fn start(
        folder: PathBuf,
        store: PathBuf,
        card: String,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let labels = store.clone();
        let shared = Arc::new(Shared::new(notify));
        let (tx, rx) = mpsc::channel();
        let state = shared.clone();
        let bell = Mutex::new(tx.clone());
        let worker = std::thread::Builder::new()
            .name("replay-compositor".into())
            .spawn(move || {
                struct Finish(Arc<Shared>);
                impl Drop for Finish {
                    fn drop(&mut self) {
                        if std::thread::panicking() {
                            self.0.fail("Recorder worker stopped unexpectedly".into());
                        }
                        self.0.finished.store(true, Ordering::Release);
                        (self.0.notify)();
                    }
                }
                let _finish = Finish(state.clone());
                if let Err(e) = run(&state, &rx, bell, &folder, &labels, &card) {
                    state.fail(e);
                }
            })?;
        Ok(Self {
            store,
            shared,
            tx,
            worker: Some(worker),
        })
    }
    pub fn status(&self) -> Status {
        let s = self.shared.state.lock().unwrap();
        let mut v = s.status.clone();
        if s.arming && v.replay == ReplayPhase::Idle {
            v.replay = ReplayPhase::Arming;
        }
        if s.starting && v.recording == RecordingPhase::Idle {
            v.recording = RecordingPhase::Starting;
        }
        v
    }
    pub fn notices(&self) -> Vec<Notice> {
        self.shared
            .state
            .lock()
            .unwrap()
            .notices
            .drain(..)
            .collect()
    }
    /// Newest frame only; an unread older frame is replaced, never queued.
    pub fn take_frame(&self) -> Option<PreviewFrame> {
        self.shared.state.lock().unwrap().frame.take()
    }
    fn send(&self, c: Command) {
        // A dead worker has already published its failure.
        let _ = self.tx.send(c);
    }
    pub fn scene(&self, s: SceneSpec) {
        self.send(Command::Scene(s));
    }
    /// Gain and mute may change at any time; the device list only while idle.
    pub fn audio(&self, a: Vec<AudioInput>) {
        self.send(Command::Audio(a));
    }
    /// Frame storage exists only while the preview is on.
    pub fn preview(&self, fps: u32) {
        self.send(Command::Preview(fps));
    }
    /// Opens the chosen sound devices so their meters work without recording. Only for a
    /// button press, never by itself. Off closes them unless something records.
    pub fn listen(&self, on: bool) {
        self.send(Command::Listen(on));
    }
    /// Only for a button press: the picture can then be shown by other programs.
    pub fn camera_out(&self, on: bool) {
        self.send(Command::CameraOut(on));
    }
    /// Reads sound levels about 60 times a second while on, once a second while off.
    pub fn meters(&self, on: bool) {
        self.send(Command::Meters(on));
    }
    pub fn levels(&self) -> Vec<Level> {
        self.shared.state.lock().unwrap().levels.clone()
    }
    pub fn arm(&self, p: Profile) {
        self.shared.state.lock().unwrap().ask(false);
        self.send(Command::Arm(p));
    }
    pub fn record(&self, p: Profile) {
        self.shared.state.lock().unwrap().ask(true);
        self.send(Command::Record(p));
    }
    /// `name` is a plain .png file name inside the clip folder.
    pub fn screenshot(&self, name: String, layer: Option<String>) {
        self.send(Command::Screenshot { name, layer });
    }
    pub fn stop_recording(&self) {
        self.send(Command::RecordStop);
    }
    /// Ends replay and empties its buffer. A running recording continues.
    pub fn stop_replay(&self) {
        self.shared.state.lock().unwrap().status.can_save = false;
        self.send(Command::StopReplay);
    }
    /// Ends replay and finalises a running recording; a preview can continue.
    pub fn stop(&self) {
        self.shared.state.lock().unwrap().status.can_save = false;
        self.send(Command::Stop);
    }
    /// Stops everything and releases the recorder without blocking the caller.
    pub fn quit(&self) {
        self.shared.state.lock().unwrap().status.can_save = false;
        self.send(Command::Quit);
    }
    pub fn finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }
    pub fn save_session(&self, dispatch: &ReplayDispatch) -> CaptureSave {
        let gate = self.shared.clone();
        let shared = self.shared.clone();
        let store = self.store.clone();
        let tx = self.tx.clone();
        dispatch.begin_parts(
            Some(Arc::new(move || gate.state.lock().unwrap().status.can_save)),
            move |part| {
                // Sent now, so the clip ends at the key press, not when a worker is free.
                let (reply, done) = mpsc::channel();
                tx.send(Command::Save(reply, part))
                    .map_err(|_| "Recorder has stopped".to_owned())?;
                let (shared, store) = (shared.clone(), store.clone());
                Ok(Box::new(move || finish_save(&done, &shared, &store)))
            },
        )
    }
}
fn read_sources(v: &serde_json::Value) -> Vec<(String, u32, u32, String)> {
    let list = v.as_array().into_iter().flatten().take(64);
    list.filter_map(|s| {
        let n = |k: &str| s[k].as_u64().and_then(|n| u32::try_from(n).ok());
        let error = s["error"].as_str().unwrap_or_default();
        Some((s["id"].as_str()?.into(), n("w")?, n("h")?, error.into()))
    })
    .collect()
}
const GONE: Level = Level {
    db: -60.0,
    hold: -60.0,
    sides: [-60.0; 2],
    clip: false,
    lost: true,
};
/// The recorder lists inputs as "audio-0", "audio-1" and so on, in any order.
fn read_levels(v: &serde_json::Value) -> Vec<Level> {
    let mut list: Vec<(usize, Level)> = vec![];
    for l in v.as_array().into_iter().flatten().take(16) {
        let at = l["id"]
            .as_str()
            .and_then(|s| s.strip_prefix("audio-")?.parse().ok());
        let db = |k: &str| (l[k].as_f64().unwrap_or(-60.0) as f32).clamp(-60.0, 6.0);
        if let Some(i) = at {
            list.push((
                i,
                Level {
                    db: db("peak"),
                    hold: db("peakHold"),
                    sides: [db("left"), db("right")],
                    clip: l["clip"] == true,
                    lost: l["lost"] == true,
                },
            ));
        }
    }
    list.sort_by_key(|(i, _)| *i);
    let mut out = vec![];
    for (i, l) in list {
        while out.len() < i.min(16) {
            out.push(GONE); // not found, but it keeps its place
        }
        out.push(l);
    }
    out
}
fn finish_save(
    done: &Receiver<Result<PathBuf, String>>,
    shared: &Shared,
    store: &Path,
) -> io::Result<SaveReport> {
    let roles = shared.state.lock().unwrap().roles.clone();
    let path = done
        .recv_timeout(SAVE_TIMEOUT)
        .map_err(|_| io::Error::other("Recorder did not confirm the clip"))?
        .map_err(io::Error::other)?;
    let warnings = label_tracks(store, &path, &roles)
        .err()
        .map(|e| format!("Sound tracks could not be labelled: {e}"))
        .into_iter()
        .collect();
    Ok(SaveReport { path, warnings })
}
/// The recorder writes one mix first, then each device in the order it was given.
/// The Editor offers separate tracks only for clips labelled here.
fn label_tracks(store: &Path, clip: &Path, roles: &[StemRole]) -> io::Result<()> {
    if roles.is_empty() {
        return Ok(());
    }
    let info = clip_edit::inspect(clip)?;
    // One device has no separate track, and a recording that began before a device was
    // added has no track for it. Added devices always come last, so the rest still match.
    if info.audio.len() < 2 {
        return Ok(());
    }
    if info.audio.len() > roles.len() + 1 {
        return Err(io::Error::other("unexpected number of tracks"));
    }
    let mut stems: Vec<_> = info.audio[1..]
        .iter()
        .zip(roles)
        .map(|(a, role)| Stem {
            index: a.index,
            role: *role,
        })
        .collect();
    stems.sort_by_key(|s| s.index);
    clip_provenance::write_new(store, clip, &stems).map(|_| ())
}
fn role(label: &str, flow: AudioFlow) -> StemRole {
    use StemRole::*;
    match flow {
        AudioFlow::Capture => Mic,
        AudioFlow::Render => [Game, Chat, Media, Aux]
            .into_iter()
            .find(|r| label.to_lowercase().starts_with(&r.label().to_lowercase()))
            .unwrap_or(Other),
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.quit();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// Removes web page scratch folders whose program has ended, and our own when
/// it is no longer in use. Browser processes can hold files for a moment, so a
/// folder that cannot be removed now is removed by a later run.
fn sweep_web_folders() {
    let Ok(list) = std::fs::read_dir(std::env::temp_dir().join("ReplayClipStudioWeb")) else {
        return;
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, id: u32) -> *mut std::ffi::c_void;
        fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    }
    for e in list.flatten() {
        let Some(id) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        // SAFETY: a query-only handle that is closed right away.
        let alive = id != std::process::id()
            && unsafe {
                let h = OpenProcess(0x1000, 0, id);
                !h.is_null() && CloseHandle(h) != 0
            };
        if !alive && e.file_type().is_ok_and(|t| t.is_dir()) {
            for _ in 0..10 {
                if std::fs::remove_dir_all(e.path()).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}
struct Mta;
impl Mta {
    fn enter() -> Result<Self, String> {
        // SAFETY: balanced by Drop on this same worker thread.
        let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), 0) };
        if hr < 0 {
            return Err(format!("Recorder thread setup failed ({hr:#x})"));
        }
        Ok(Self)
    }
}
impl Drop for Mta {
    fn drop(&mut self) {
        // SAFETY: only constructed after a successful CoInitializeEx.
        unsafe { CoUninitialize() }
    }
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut std::ffi::c_void, flags: u32) -> i32;
    fn CoUninitialize();
}

fn pairs(v: &serde_json::Value) -> Vec<(String, String)> {
    let list = v.as_array().into_iter().flatten().take(32);
    list.filter_map(|o| {
        let id = o["id"].as_str()?;
        (id != "auto").then(|| (id.into(), o["name"].as_str().unwrap_or(id).into()))
    })
    .collect()
}
/// Why nothing can be recorded, from the recorder's answer to which encoders there are.
fn no_encoder(v: &serde_json::Value) -> Option<String> {
    if v["options"].as_array().is_some_and(|o| !o.is_empty()) && v["error"].is_null() {
        return None;
    }
    let card = v["gpu"].as_str().filter(|s| !s.is_empty()).unwrap_or("Your graphics card");
    let mut text = format!(
        "{card} has no video encoder the app can use. Update its driver, or pick another card in Settings, Recording, Record with."
    );
    if let Some(e) = v["error"].as_str() {
        text += &format!(" ({e})");
    }
    Some(text)
}
/// The chosen encoder, or Automatic when this PC no longer has it. True if it was replaced.
fn existing_encoder(p: &mut Profile, encoders: &[(String, String)]) -> bool {
    let gone = p.encoder_id != "auto" && !encoders.iter().any(|(id, _)| *id == p.encoder_id);
    if gone {
        p.encoder_id = "auto".into();
    }
    gone
}
/// What Windows calls a problem, in words that say what to do.
fn plain_reason(why: &str) -> String {
    let code = |list: &[&str]| list.iter().any(|c| why.to_ascii_uppercase().contains(c));
    let text = if why.starts_with("WIC") {
        "This picture could not be opened. Choose another file."
    } else if why.starts_with("Media reader") {
        "This video could not be opened. Choose another file."
    } else if !why.starts_with("Camera reader") {
        why
    } else if code(&["80070005"]) {
        "Windows blocks the camera. Allow desktop apps under Windows Settings, Privacy, Camera."
    } else if code(&["C00D3704", "C00D3E85", "80070020", "800705AA"]) {
        "Another app is using this camera. Close it there first."
    } else {
        "This camera could not be opened. Unplug it, plug it in and choose it again."
    };
    text.into()
}
fn encoder_names(v: &serde_json::Value) -> Vec<(String, String)> {
    let mut list = pairs(v);
    for (id, name) in &mut list {
        let codec = v.as_array().into_iter().flatten();
        let codec = codec.filter(|o| o["id"] == id.as_str()).map(|o| &o["codec"]);
        *name = match codec.last().and_then(|c| c.as_str()) {
            Some("hevc") => format!("HEVC: {name}"),
            Some("av1") => format!("AV1: {name}"),
            _ => format!("H.264: {name}"),
        };
    }
    list
}
fn run(
    shared: &Arc<Shared>,
    rx: &Receiver<Command>,
    bell: Mutex<Sender<Command>>,
    folder: &Path,
    store: &Path,
    card: &str,
) -> Result<(), String> {
    let _mta = Mta::enter()?; // dropped after the engine below
    sweep_web_folders();
    let mut engine = NativeEngine::open_on(card)?;
    let wanted = |kind: &'static str| move |e: &NativeEvent| matches!(e, NativeEvent::Json(v) if v["event"] == kind);
    if let NativeEvent::Json(v) = engine.wait_event(wanted("ready"), START_TIMEOUT)? {
        shared.state.lock().unwrap().status.cards = pairs(&v["adapters"]);
    }
    engine.on_event(move || {
        let _ = bell.lock().unwrap().send(Command::Event);
    });
    let mut ui = NativeUiRuntime::new(folder)?;
    ui.discover(&mut engine)?;
    let mut worker = Worker {
        shared,
        store: store.to_owned(),
        overlay: None,
        overlay_due: HashMap::new(),
        browsers: vec![],
        names: vec![],
        ui,
        engine,
        granted: HashSet::new(),
        refused: HashMap::new(),
        scene_id: String::new(),
        known: false,
        no_encoder: None,
        looked_again: false,
        told_gone: false,
        begun: Instant::now(),
        later: vec![],
        next_scene: None,
        ending: None,
        picture_at: None,
        stuck: false,
        audio: vec![],
        missing: vec![],
        has_scene: false,
        preview: None,
        preview_wanted: 0,
        preview_fps: 0,
        meters: false,
        stats_at: None,
        saving: None,
        starting: None,
        starts: 0,
        quitting: None,
        labelling: vec![],
    };
    let result = worker.pump(rx);
    if let Some(reply) = worker.saving.take() {
        let _ = reply
            .send(Err(result.clone().err().unwrap_or_else(|| {
                "Capture stopped before the clip was written".into()
            })));
    }
    let Worker {
        engine,
        overlay,
        labelling,
        stuck,
        ..
    } = worker;
    // Waiting for a recorder that hangs would hang everything else with it.
    let closed = if stuck {
        engine.abandon();
        Ok(())
    } else {
        engine.close()
    };
    // Whoever waits for the end also gets every finished recording.
    for t in labelling {
        let _ = t.join();
    }
    if overlay.is_some() {
        drop(overlay);
        sweep_web_folders();
    }
    result.and(closed)
}

struct Worker<'a> {
    shared: &'a Arc<Shared>,
    store: PathBuf,
    /// Started with the first web page and dropped with the last one.
    overlay: Option<Host>,
    overlay_due: HashMap<String, Instant>,
    browsers: Vec<(String, BrowserSpec)>,
    /// The recorder's own id of each visible layer, and ours.
    names: Vec<(String, String)>,
    ui: NativeUiRuntime,
    engine: NativeEngine,
    granted: HashSet<(String, String)>,
    /// Sources that cannot be shown now and why. The others work without them.
    refused: HashMap<(String, String), String>,
    scene_id: String,
    /// The recorder has said which encoders there are. The preview does not need them.
    known: bool,
    /// Why nothing can be recorded, when no encoder was found.
    no_encoder: Option<String>,
    /// This start already made the recorder look for encoders once more.
    looked_again: bool,
    told_gone: bool,
    begun: Instant,
    /// Starts asked for before the recorder could take them; done as soon as it can.
    later: Vec<Command>,
    next_scene: Option<SceneSpec>,
    ending: Option<(Instant, Duration)>,
    /// When the preview last sent a picture.
    picture_at: Option<Instant>,
    stuck: bool,
    audio: Vec<(String, AudioFlow, String)>,
    /// Inputs that were not there when asked for. The others work without them.
    missing: Vec<usize>,
    has_scene: bool,
    preview: Option<NativePreview>,
    preview_wanted: u32,
    preview_fps: u32,
    meters: bool,
    stats_at: Option<Instant>,
    saving: Option<SaveReply>,
    starting: Option<Instant>,
    /// Arm and Record requests taken from the queue so far.
    starts: u64,
    labelling: Vec<std::thread::JoinHandle<()>>,
    quitting: Option<Instant>,
}
impl Worker<'_> {
    fn idle(&self) -> bool {
        self.ui.replay() == ReplayPhase::Idle && self.ui.recording() == RecordingPhase::Idle
    }
    fn pump(&mut self, rx: &Receiver<Command>) -> Result<(), String> {
        let mut next_status = Instant::now();
        loop {
            if self.meters && next_status > Instant::now() + METER_GAP {
                next_status = Instant::now(); // the meters were just opened
            }
            let fast = self.meters;
            let wait = if self.overlay.is_some() {
                PAGE_WAIT
            } else if fast {
                next_status.saturating_duration_since(Instant::now()).min(METER_GAP)
            } else {
                IDLE_WAIT // events ring at once
            };
            let mut next = match rx.recv_timeout(wait) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Command::Quit),
            };
            while let Some(c) = next {
                // A refused request leaves the running capture as it was.
                if let Err(e) = self.command(c) {
                    self.shared.notice(Notice::Problem(e));
                }
                next = rx.try_recv().ok();
            }
            while let Some(event) = self.engine.try_event()? {
                self.event(&event)?;
            }
            if !self.ui.stopping() {
                self.ending = None;
            } else if self.ending.is_none() {
                let limit = match self.ui.recording() {
                    RecordingPhase::Idle => OFF_TIMEOUT,
                    _ => FINISH_TIMEOUT,
                };
                self.ending = Some((Instant::now(), limit));
            }
            if self.ending.is_some_and(|(t, limit)| t.elapsed() > limit) {
                return self.hangs("The recorder did not stop, so it was closed");
            }
            if let Some(since) = self.quitting {
                if self.idle() && self.saving.is_none() && self.known {
                    return Ok(());
                }
                if self.ending.is_none() && since.elapsed() > STOP_TIMEOUT {
                    return self.hangs("The recorder took too long to finish");
                }
            } else {
                self.catch_up();
                self.sync_preview()?;
            }
            if self.starting.is_some_and(|t| t.elapsed() > START_TIMEOUT) {
                return self.hangs("The recorder did not start in time");
            }
            if !self.known && self.begun.elapsed() > READY_TIMEOUT {
                return self.hangs("The graphics driver does not answer");
            }
            let still = self.idle() && self.known && self.ui.preview_enabled();
            if still && self.picture_at.is_some_and(|t| t.elapsed() > PICTURE_TIMEOUT) {
                return self.hangs("The preview stopped responding");
            }
            // The preview also needs each source's real size.
            let watched = !self.idle() || self.preview.is_some() || self.meters;
            if watched && Instant::now() >= next_status {
                let known = self.shared.state.lock().unwrap().status.sources.clone();
                let gap = if fast {
                    METER_GAP
                } else if self.preview.is_some() && (known.is_empty() || known.iter().any(|s| s.1 == 0)) {
                    STATUS_GAP / 5
                } else {
                    STATUS_GAP
                };
                next_status = Instant::now() + gap;
                self.engine
                    .command(self.ui.gate_mut(), EngineCommand::Status)?;
            }
            #[cfg(feature = "ui-script")]
            if let Some(p) = std::env::var_os("REPLAY_STUDIO_BREAK")
                && std::fs::remove_file(p).is_ok()
            {
                return Err("Test failure".into()); // as if the graphics driver reset
            }
            self.pump_overlay();
            self.publish();
        }
    }
    fn hangs(&mut self, why: &str) -> Result<(), String> {
        self.stuck = true;
        Err(why.into())
    }
    /// What was asked for while the recorder was busy ending or still getting ready.
    fn catch_up(&mut self) {
        if self.ui.stopping() {
            return;
        }
        let mut todo: Vec<_> = self.next_scene.take().map(Command::Scene).into_iter().collect();
        if self.known {
            todo.append(&mut self.later);
        }
        for c in todo {
            if let Err(e) = self.act(c) {
                self.shared.notice(Notice::Problem(e));
            }
        }
    }
    fn publish(&self) {
        let mut s = self.shared.state.lock().unwrap();
        let (replay, recording) = (self.ui.replay(), self.ui.recording());
        // A start that waits its turn already shows as one.
        let taken = self.starts - self.later.len() as u64;
        let changed = s.answered(taken)
            || s.status.replay != replay
            || s.status.recording != recording;
        s.status.replay = replay;
        s.status.recording = recording;
        s.status.can_save = self.ui.can_save() && self.quitting.is_none();
        if self.idle() {
            s.status.stats = RecorderStats::default();
            if !self.meters {
                s.levels.clear();
            }
        }
        drop(s);
        if changed {
            (self.shared.notify)();
        }
    }
    fn command(&mut self, command: Command) -> Result<(), String> {
        self.starts += u64::from(matches!(command, Command::Arm(_) | Command::Record(_)));
        if self.quitting.is_some() {
            if let Command::Save(reply, _) = command {
                let _ = reply.send(Err("Recorder is stopping".into()));
            }
            return Ok(());
        }
        self.act(command)
    }
    /// A new start waits its turn while the last capture is still being closed.
    fn ending(&self) -> bool {
        self.ui.stopping() || self.engine.winding_down()
    }
    fn act(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Scene(s) if self.ui.stopping() => self.next_scene = Some(s),
            Command::Scene(s) => return self.scene(s),
            Command::Arm(_) | Command::Record(_) if self.ending() || !self.known => {
                self.later.push(command);
            }
            Command::Arm(_) | Command::Record(_) if self.no_encoder.is_some() => {
                // Right after Windows starts, the graphics driver may not be ready yet.
                if std::mem::replace(&mut self.looked_again, true) {
                    self.looked_again = false;
                    return Err(self.no_encoder.clone().unwrap_or_default());
                }
                self.ui.discover(&mut self.engine)?;
                (self.known, self.begun) = (false, Instant::now());
                self.later.push(command);
            }
            Command::Audio(a) => return self.routes(a),
            Command::Event => (),
            Command::Preview(fps) => self.preview_wanted = fps,
            Command::Listen(on) => {
                self.engine
                    .command(self.ui.gate_mut(), EngineCommand::Watch(on))?;
            }
            Command::CameraOut(on) => {
                self.engine
                    .command(self.ui.gate_mut(), EngineCommand::CameraOut(on))?;
            }
            Command::Meters(on) => {
                self.meters = on;
            }
            Command::Arm(mut p) => {
                self.check_encoder(&mut p);
                self.ui.arm(&mut self.engine, p)?;
                self.starting = Some(Instant::now());
            }
            Command::Record(mut p) => {
                self.check_encoder(&mut p);
                self.ui.start_recording(&mut self.engine, p)?;
                self.starting = Some(Instant::now());
            }
            Command::RecordStop if self.later.iter().any(|c| matches!(c, Command::Record(_))) => {
                self.later.retain(|c| !matches!(c, Command::Record(_)));
            }
            Command::RecordStop => self.ui.stop_recording(&mut self.engine)?,
            Command::Screenshot { name, layer } => {
                let layer = match layer {
                    None => None,
                    Some(l) => Some(
                        self.names
                            .iter()
                            .find(|(_, ours)| *ours == l)
                            .ok_or("Show that source first")?
                            .0
                            .clone(),
                    ),
                };
                self.engine
                    .command(self.ui.gate_mut(), EngineCommand::Screenshot { name, layer })?;
            }
            Command::Save(reply, part) => {
                if self.saving.is_some() {
                    let _ = reply.send(Err("A clip is already being saved".into()));
                } else if let Err(e) = self.ui.save(
                    &mut self.engine,
                    gate::Part { last_ms: part.last_ms, after_ms: part.after_ms, fresh: part.fresh },
                ) {
                    let _ = reply.send(Err(e));
                } else {
                    self.saving = Some(reply);
                }
            }
            Command::StopReplay => {
                self.later.retain(|c| !matches!(c, Command::Arm(_)));
                if self.ui.recording() != RecordingPhase::Starting {
                    self.starting = None;
                }
                self.ui.stop_replay(&mut self.engine)?;
            }
            Command::Stop => {
                self.later.clear();
                self.starting = None;
                self.ui.stop(&mut self.engine)?;
            }
            Command::Quit | Command::Leave => {
                self.later.clear();
                self.starting = None;
                self.quitting = Some(Instant::now());
                self.ui.stop(&mut self.engine)?;
            }
        }
        Ok(())
    }
    fn check_encoder(&mut self, p: &mut Profile) {
        self.looked_again = false;
        let gone = existing_encoder(p, &self.shared.state.lock().unwrap().status.encoders);
        if gone && !std::mem::replace(&mut self.told_gone, true) {
            self.shared.notice(Notice::Problem(
                "The encoder you picked is not on this PC anymore, so Automatic is used. You can pick another in Settings, Recording.".into(),
            ));
        }
    }
    /// Asks for one source. The person chose exactly this one in this run.
    fn permit(&mut self, scene: &str, layer: &Layer, source: &Source) -> Result<(), String> {
            let pick = match source {
                Source::Text => return Err("Choose a source for this layer first".into()),
                Source::Window(w) => {
                    if !w.still_there() {
                        return Err("That window has closed. Choose it again".into());
                    }
                    ConfirmedSource::Window(WindowLease {
                        hwnd: w.hwnd() as u64,
                        pid: w.pid(),
                        process_birth_filetime: w.creation_filetime(),
                    })
                }
                Source::Display(d) => {
                    let d = d
                        .current()
                        .ok_or("That screen is not connected. Choose it again")?;
                    ConfirmedSource::Display(DisplayLease {
                        hmonitor: d.hmonitor as u64,
                        device: d.device_name.clone(),
                        left: d.rect.left,
                        top: d.rect.top,
                        right: d.rect.right,
                        bottom: d.rect.bottom,
                    })
                }
                Source::Camera(c) => ConfirmedSource::Camera(CameraDeviceLease {
                    name: c.name.clone(),
                    index: 0, // the exact symbolic link decides
                    symbolic_link: c.id.clone(),
                }),
                Source::File(p) => ConfirmedSource::Asset(p.clone()),
                Source::Browser(b) => ConfirmedSource::Browser {
                    url: b.url.clone(),
                    frames: self.frame_root()?,
                },
            };
            self.ui.approve_source(scene, &layer.id, layer.kind, pick)
    }
    fn refuse(&mut self, key: (String, String), why: String) {
        if self.refused.get(&key) != Some(&why) {
            self.shared.notice(Notice::Problem(why.clone()));
            self.refused.insert(key, why);
        }
    }
    fn scene(&mut self, mut spec: SceneSpec) -> Result<(), String> {
        // One source that cannot be shown must not take the others with it.
        let mut good = vec![];
        for (layer, source) in std::mem::take(&mut spec.layers) {
            let key = (spec.id.clone(), layer.id.clone());
            if layer.visible && !layer.kind.is_drawn() && !self.granted.contains(&key) {
                if let Err(e) = self.permit(&spec.id, &layer, &source) {
                    self.refuse(key, e);
                    continue;
                }
                self.refused.remove(&key);
                self.granted.insert(key);
            }
            good.push((layer, source));
        }
        spec.layers = good;
        self.scene_id = spec.id.clone();
        self.show_refused();
        // The first scene has nothing to fade from; neither does an empty one.
        if !self.has_scene || !spec.layers.iter().any(|(l, _)| l.visible) {
            spec.transition = Transition::Cut;
        }
        let visible = spec.layers.iter().any(|(l, _)| l.visible);
        crate::pad::feed(spec.layers.iter().any(|(l, _)| l.visible && l.kind == LayerKind::Pad));
        let scene_id = spec.id.clone();
        let rows: Vec<_> = spec
            .layers
            .iter()
            .filter(|(l, _)| l.visible)
            .map(|(l, _)| l.id.clone())
            .collect();
        let pages: Vec<_> = spec
            .layers
            .iter()
            .filter(|(l, _)| l.visible)
            .filter_map(|(l, s)| match s {
                Source::Browser(b) => Some((l.id.clone(), b.clone())),
                _ => None,
            })
            .collect();
        self.ui.set_scene(
            &mut self.engine,
            Scene {
                id: spec.id,
                preview_generation: 0,
                transition: spec.transition,
                layers: spec.layers.into_iter().map(|(l, _)| l).collect(),
            },
        )?;
        self.has_scene = visible;
        self.names = rows
            .into_iter()
            .map(|r| {
                // Text needs no permission, so the recorder names it by its place.
                let id = self.ui.source_id(&scene_id, &r);
                (id.unwrap_or_else(|| format!("{scene_id}/{r}/draft")), r)
            })
            .collect();
        self.browsers = pages
            .into_iter()
            .filter_map(|(row, b)| Some((self.ui.source_id(&scene_id, &row)?, b)))
            .collect();
        if let Err(e) = self.sync_overlay() {
            let e = format!("Web pages cannot be shown: {e}");
            let web = |n: &String| self.browsers.iter().any(|b| b.0 == *n);
            let rows: Vec<_> = self.names.iter().filter(|(n, _)| web(n)).map(|n| n.1.clone()).collect();
            for row in rows {
                self.refuse((scene_id.clone(), row), e.clone());
            }
            self.show_refused();
        }
        Ok(())
    }
    fn refused_here(&self) -> impl Iterator<Item = (String, u32, u32, String)> + '_ {
        let here = self.refused.iter().filter(|((scene, _), _)| *scene == self.scene_id);
        here.map(|((_, row), why)| (row.clone(), 0, 0, why.clone()))
    }
    /// The reason stands next to the source, also while nothing else is running.
    fn show_refused(&self) {
        let list: Vec<_> = self.refused_here().collect();
        if !list.is_empty() {
            let mut s = self.shared.state.lock().unwrap();
            s.status.sources.retain(|x| !list.iter().any(|l| l.0 == x.0));
            s.status.sources.extend(list);
            drop(s);
            (self.shared.notify)();
        }
    }
    fn frame_root(&self) -> Result<PathBuf, String> {
        let p = std::env::temp_dir()
            .join("ReplayClipStudioWeb")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        Ok(p)
    }
    fn sync_overlay(&mut self) -> Result<(), String> {
        if self.browsers.is_empty() {
            self.overlay = None;
            self.overlay_due.clear();
            return Ok(());
        }
        if self.overlay.is_none() {
            self.overlay = Some(Host::start(self.frame_root()?.join("profiles"))?);
        }
        let keep = self.browsers.iter().map(|(id, _)| id.clone()).collect();
        self.overlay.as_ref().unwrap().retain(keep);
        Ok(())
    }
    /// Asks each page for a new picture at its own rate and hands finished ones over.
    fn pump_overlay(&mut self) {
        let Some(host) = &self.overlay else { return };
        while let Some(done) = host.try_result() {
            let result = done
                .result
                .and_then(|s| self.engine.submit_browser_snapshot(self.ui.gate_mut(), s));
            if let Err(e) = result {
                self.ui.gate_mut().cancel_browser_frame(&done.ticket);
                if done.fatal {
                    self.shared
                        .notice(Notice::Problem(format!("Web page: {e}")));
                }
            }
        }
        let now = Instant::now();
        for (id, b) in &self.browsers {
            if self.overlay_due.get(id).is_some_and(|t| *t > now) {
                continue;
            }
            self.overlay_due.insert(
                id.clone(),
                now + Duration::from_millis(1000 / u64::from(b.fps)),
            );
            if let Ok(ticket) = self.engine.request_browser_frame(self.ui.gate_mut(), id) {
                host.capture(
                    Page {
                        id: id.clone(),
                        url: b.url.clone(),
                        css: b.css.clone(),
                        width: b.width,
                        height: b.height,
                    },
                    ticket,
                );
            }
        }
    }
    fn routes(&mut self, inputs: Vec<AudioInput>) -> Result<(), String> {
        let wanted: Vec<_> = inputs
            .iter()
            .map(|a| {
                (
                    a.selection.device.id.clone(),
                    a.selection.device.flow,
                    a.selection.label.clone(),
                )
            })
            .collect();
        if wanted != self.audio || self.idle() && !self.missing.is_empty() {
            // While capture runs, new devices may only follow the ones in use.
            let mut known = 0;
            if self.idle() {
                self.audio.clear();
                self.missing.clear();
            } else if wanted.starts_with(&self.audio) {
                known = self.audio.len();
                self.missing.retain(|i| *i < known);
            } else {
                return Err("Turn replay and recording off to change or remove sound".into());
            }
            for (i, a) in inputs.iter().enumerate().skip(known) {
                let flow = match a.selection.device.flow {
                    AudioFlow::Render => Flow::Render,
                    AudioFlow::Capture => Flow::Capture,
                };
                // One device that is switched off must not silence the microphone.
                if let Err(e) = endpoints::approve_exact(
                    &mut self.engine,
                    self.ui.gate_mut(),
                    &format!("audio-{i}"),
                    &a.selection.device.id,
                    flow,
                ) {
                    if !e.contains("unavailable") {
                        return Err(format!("{}: {e}", a.selection.label));
                    }
                    self.missing.push(i);
                }
            }
            if self.missing.iter().any(|i| *i >= known) {
                let names: Vec<_> = self
                    .missing
                    .iter()
                    .filter(|i| **i >= known)
                    .map(|i| inputs[*i].selection.label.as_str())
                    .collect();
                self.shared.notice(Notice::Problem(format!(
                    "{} not found. {}",
                    names.join(", "),
                    match names.len() == inputs.len() {
                        true => "Nothing records sound until you change the device",
                        false => "Other sound still works",
                    }
                )));
            }
        }
        let here = |(i, _): &(usize, AudioInput)| !self.missing.contains(i);
        self.shared.state.lock().unwrap().roles = inputs
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.missing.contains(i))
            .map(|(_, a)| role(&a.selection.label, a.selection.device.flow))
            .collect();
        let routes = inputs
            .into_iter()
            .enumerate()
            .filter(here)
            .map(|(i, a)| AudioRoute {
                id: format!("audio-{i}"),
                label: a.selection.label,
                gain_db: a.gain_db,
                muted: a.muted,
                enabled: true,
                filter: a.filter,
            })
            .collect();
        self.ui.audio(&mut self.engine, routes)?;
        self.audio = wanted;
        Ok(())
    }
    fn event(&mut self, event: &NativeEvent) -> Result<(), String> {
        if let NativeEvent::Preview { seq, .. } = event {
            self.picture_at = Some(Instant::now());
            match &self.preview {
                Some(p) => {
                    if let Some(frame) = p.drain_frame(&mut self.engine, event)? {
                        self.shared.state.lock().unwrap().frame = Some(frame);
                        (self.shared.notify)();
                    }
                }
                None => self.engine.ack_preview(*seq)?,
            }
            return Ok(());
        }
        let NativeEvent::Json(v) = event else {
            return Ok(());
        };
        let kind = v["event"].as_str().unwrap_or_default();
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        // A clip that could not be written (full disk, for example) must not end
        // the replay.
        if kind == "error" {
            if let Some(reply) = self.saving.take() {
                self.ui.save_failed();
                let _ = reply.send(Err(text("message")));
                return Ok(());
            }
        }
        #[cfg(feature = "ui-script")]
        if kind == "idle" && std::env::var_os("REPLAY_STUDIO_HANG").is_some_and(|p| Path::new(&p).exists()) {
            return Ok(()); // as if a driver never came back
        }
        self.ui.observe(&mut self.engine, event)?;
        match kind {
            "encoder_options" => {
                self.known = true;
                self.no_encoder = no_encoder(v);
                self.shared.state.lock().unwrap().status.encoders = encoder_names(&v["options"]);
                (self.shared.notify)();
            }
            "lost" => self.granted.clear(), // the recorder forgot them as well
            "armed" | "recording_started" => {
                #[cfg(feature = "ui-script")]
                if let (Some(t), Some(p)) = (self.starting, std::env::var_os("REPLAY_STUDIO_START_LOG")) {
                    let _ = std::fs::write(p, format!("{:.0}", t.elapsed().as_secs_f64() * 1000.0));
                }
                self.starting = None
            }
            "status" => {
                let n = |k: &str| v[k].as_u64().unwrap_or(0);
                let mut s = self.shared.state.lock().unwrap();
                // Times and sizes move once a second, however often levels are read.
                if self
                    .stats_at
                    .is_none_or(|t| t.elapsed() > Duration::from_millis(900))
                    || s.status.stats.encoder.is_empty()
                {
                    self.stats_at = Some(Instant::now());
                    s.status.stats = RecorderStats {
                        encoder: text("encoderName"),
                        width: n("width"),
                        height: n("height"),
                        fps: v["actualFps"].as_f64().unwrap_or(0.0),
                        held_ms: n("heldMs"),
                        ring_bytes: n("ringBytes"),
                        recorded_ms: n("recMs"),
                    };
                }
                s.status.camera = (v["cameraOut"] == true, v["cameraSeen"] == true);
                let mut sources = read_sources(&v["sources"]);
                for (id, _, _, why) in &mut sources {
                    *why = plain_reason(why);
                    if let Some((_, ours)) = self.names.iter().find(|(n, _)| n == id) {
                        id.clone_from(ours);
                    }
                }
                for r in self.refused_here() {
                    sources.retain(|s| s.0 != r.0);
                    sources.push(r);
                }
                let mut levels = read_levels(&v["levels"]);
                if let Some(last) = self.missing.iter().max()
                    && levels.len() <= *last
                {
                    levels.resize(last + 1, GONE);
                }
                let moved = self.meters && levels != s.levels || sources != s.status.sources;
                s.status.sources = sources;
                s.levels = levels;
                drop(s);
                if moved {
                    (self.shared.notify)();
                }
            }
            "saved" => {
                if let Some(reply) = self.saving.take() {
                    let _ = reply.send(Ok(PathBuf::from(text("path"))));
                }
            }
            "screenshot" => self.shared.notice(match text("error") {
                e if e.is_empty() => Notice::Picture(PathBuf::from(text("path"))),
                e => Notice::Problem(e),
            }),
            "recorded" => self.recorded(PathBuf::from(text("path"))),
            "recording_error" => self.shared.notice(Notice::Problem(format!(
                "Recording stopped: {}",
                text("message")
            ))),
            "error" => self.shared.notice(Notice::Problem(text("message"))),
            "fatal" => return Err(text("message")),
            // The reason came just before, as an error.
            "idle" => self.starting = None,
            _ => (),
        }
        Ok(())
    }
    fn recorded(&mut self, path: PathBuf) {
        // A long recording takes a while to check; do not hold up replay.
        let (shared, store) = (self.shared.clone(), self.store.clone());
        let roles = shared.state.lock().unwrap().roles.clone();
        self.labelling.push(std::thread::spawn(move || {
            let labelled = label_tracks(&store, &path, &roles);
            shared.notice(Notice::Recorded(path));
            if let Err(e) = labelled {
                shared.notice(Notice::Problem(format!(
                    "Sound tracks could not be labelled: {e}"
                )));
            }
        }));
    }
    fn sync_preview(&mut self) -> Result<(), String> {
        let wanted = self.preview_wanted > 0 && self.has_scene;
        if wanted {
            if self.preview.is_none() {
                self.preview = Some(NativePreview::reattach(&mut self.engine)?);
            }
            let on = self.ui.preview_enabled();
            if on && self.preview_fps != self.preview_wanted
                || !on && self.engine.preview_ticket().is_none()
            {
                self.preview_fps = self.preview_wanted;
                self.picture_at = Some(Instant::now());
                self.ui
                    .set_preview(&mut self.engine, true, 1280, 720, self.preview_fps)?;
            }
        } else if self.preview.is_some() {
            if self.ui.preview_enabled() {
                self.ui
                    .set_preview(&mut self.engine, false, 1280, 720, 30)?;
            }
            // A frame can still be in flight; its event releases it and we retry.
            if self.engine.preview_ticket().is_none()
                && self.engine.detach_preview(self.ui.gate_mut()).is_ok()
            {
                self.preview = None;
                self.shared.state.lock().unwrap().frame = None;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_keeps_the_chosen_quality() {
        let video = VideoOptions {
            fps: 60,
            replay_ms: 30_000,
        };
        let p = profile(
            video,
            EncodeTarget {
                resolution: OutputResolution::P1440,
                bitrate_mbps: 20,
            },
            "",
        )
        .unwrap();
        assert_eq!((p.width, p.height, p.fps), (2560, 1440, 60));
        assert_eq!((p.bitrate_mbps, p.replay_ms), (20, 30_000));
        assert!(!p.native_size);
        assert!(profile(video, EncodeTarget::default(), "").unwrap().native_size);
    }
    #[test]
    fn a_missing_encoder_is_replaced_or_explained() {
        let mut p = Profile { encoder_id: "old".into(), ..Default::default() };
        let have = vec![("new".to_owned(), "H.264: new".to_owned())];
        assert!(existing_encoder(&mut p, &have));
        assert_eq!(p.encoder_id, "auto");
        assert!(!existing_encoder(&mut p, &have));
        p.encoder_id = "new".into();
        assert!(!existing_encoder(&mut p, &have));
        assert_eq!(p.encoder_id, "new");
        let v = |o, e| serde_json::json!({"gpu": "Card X", "options": o, "error": e});
        let one = serde_json::json!([{"id": "auto"}, {"id": "new"}]);
        let none = serde_json::json!([]);
        assert_eq!(no_encoder(&v(&one, None::<&str>)), None);
        assert!(no_encoder(&v(&none, None)).unwrap().starts_with("Card X has no video encoder"));
        assert!(no_encoder(&v(&none, Some("0x1"))).unwrap().ends_with("(0x1)"));
    }
    #[test]
    fn levels_follow_the_input_order() {
        let v = serde_json::json!([
            {"id": "audio-1", "peak": -12.5, "peakHold": -3.0, "left": -12.5, "right": -20.0, "clip": true, "lost": false},
            {"id": "other", "peak": 0.0},
            {"id": "audio-0", "peak": -90.0, "peakHold": null, "clip": false, "lost": true}]);
        let l = read_levels(&v);
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].db, l[0].hold, l[0].lost), (-60.0, -60.0, true));
        assert_eq!((l[1].db, l[1].hold, l[1].clip), (-12.5, -3.0, true));
        assert_eq!(l[1].sides, [-12.5, -20.0]);
        assert!(read_levels(&serde_json::Value::Null).is_empty());
        // The first device is missing: the microphone's level stays the microphone's.
        let l = read_levels(&serde_json::json!([{"id": "audio-1", "peak": -12.5}]));
        assert_eq!((l[0].lost, l[1].lost, l[1].db), (true, false, -12.5));
    }
    #[test]
    fn unsupported_options_never_reach_the_recorder() {
        let video = VideoOptions {
            fps: 144,
            replay_ms: 30_000,
        };
        assert!(profile(video, EncodeTarget::default(), "").is_err());
    }
}
