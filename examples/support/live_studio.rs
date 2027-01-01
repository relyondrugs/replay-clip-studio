//! Scenes, sources, live preview and session control for the low-memory recorder.
//! Loading a setup restores names, layout, text and file paths only. Windows,
//! screens and cameras must be chosen again, or reconnected with one click.
use eframe::egui::{self, Pos2, Rect, Vec2, pos2, vec2};
use replay_clip_core::{
    audio_plan::AudioPlan,
    camera_targets,
    compositor_runtime::{
        self as rt, AudioInput, Blend, FitMode, Kind, Layer, Profile, RecordingPhase, ReplayPhase,
        SceneSpec, Session, Source, Status, Transition,
    },
    desktop_shell,
    display_targets::{self, DisplayTarget},
    replay_dispatch::{CaptureSave, ReplayDispatch},
    window_identity::PinnedWindowIdentity,
    window_targets::{self, WindowTarget},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const MAX_SCENES: usize = 16;
const MAX_ROWS: usize = 16;
const MAX_FILE: u64 = 512 * 1024;
pub(crate) const IMAGES: &str = "*.png;*.jpg;*.jpeg;*.bmp;*.webp;*.gif";
pub(crate) const VIDEOS: &str = "*.mp4;*.webm;*.mov;*.mkv;*.avi;*.wmv;*.gif";

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Game => "game",
        Kind::Window => "window",
        Kind::Display => "display",
        Kind::Camera => "camera",
        Kind::Text => "text",
        Kind::Image => "image",
        Kind::Media => "media",
        Kind::Browser => "browser",
        Kind::Pad => "pad",
    }
}
pub(crate) fn kind_title(k: Kind) -> &'static str {
    match k {
        Kind::Game => "Game",
        Kind::Window => "Window",
        Kind::Display => "Screen",
        Kind::Camera => "Camera",
        Kind::Text => "Text",
        Kind::Image => "Image",
        Kind::Media => "Video",
        Kind::Browser => "Web page",
        Kind::Pad => "Controller",
    }
}
const KINDS: [Kind; 9] = [
    Kind::Game,
    Kind::Window,
    Kind::Display,
    Kind::Camera,
    Kind::Image,
    Kind::Media,
    Kind::Text,
    Kind::Browser,
    Kind::Pad,
];

/// Numbers every pick, across both copies of the program.
static REV: AtomicU32 = AtomicU32::new(0);

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) key: u64,
    /// Changes with every new pick, so the recorder never reuses an old grant.
    rev: u32,
    pub(crate) name: String,
    /// What was chosen last, as shown to the person. Not permission to open it.
    pub(crate) hint: String,
    pub(crate) source: Option<Source>,
    pub(crate) url: String,
    pub(crate) css: String,
    pub(crate) web_fps: u32,
    pub(crate) layer: Layer,
}
impl Row {
    fn new(key: u64, kind: Kind) -> Self {
        let mut layer = Layer::new("", kind);
        if matches!(kind, Kind::Text) {
            layer.scale = 40.0;
        }
        layer.visible = true;
        if kind == Kind::Text {
            layer.text = "Your text".into();
            layer.bg = false;
        }
        if kind == Kind::Pad {
            // Small, in the lower left corner.
            (layer.scale, layer.pos_x, layer.pos_y) = (30.0, -34.0, 31.0);
            layer.text = String::new();
            layer.color = "#ff5a26".into();
            layer.bg = false;
        }
        Self {
            key,
            rev: 0,
            name: kind_title(kind).into(),
            hint: String::new(),
            source: kind.is_drawn().then_some(Source::Text),
            url: "https://".into(),
            css: String::new(),
            web_fps: 15,
            layer,
        }
    }
    pub(crate) fn bind(&mut self, source: Source, hint: String) {
        self.rev = REV.fetch_add(1, Ordering::Relaxed) + 1;
        self.source = Some(source);
        self.hint = hint;
    }
    fn layer_id(&self) -> String {
        format!("l{}-{}", self.key, self.rev)
    }
    /// Drops a closed window or a missing screen instead of looking for another one.
    /// A minimised game or a new screen size is still the same source.
    fn ready(&mut self) -> bool {
        let ok = match &self.source {
            None => false,
            Some(Source::Window(w)) => w.still_there(),
            Some(Source::Display(d)) => d.is_valid(),
            Some(Source::File(p)) => p.is_file(),
            Some(_) => true,
        };
        if !ok {
            self.source = None;
        }
        ok
    }
}
/// Where a source is on the canvas: its whole picture before cropping, in canvas
/// units, turned around its own middle. Crop is a fraction of each side:
/// left, right, top, bottom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shape {
    pub(crate) at: Pos2,
    pub(crate) size: Vec2,
    pub(crate) rot: f32,
    pub(crate) crop: [f32; 4],
}
impl Shape {
    /// The same arithmetic as the recorder's own compositor.
    pub(crate) fn of(l: &Layer, natural: Option<(u32, u32)>, canvas: Vec2) -> Self {
        let text = l.kind == Kind::Text;
        let tall = if l.scale_y > 0.0 {
            l.scale_y
        } else if text {
            (l.scale * 0.48).round().max(14.0)
        } else {
            l.scale
        };
        let mut size = canvas * vec2(l.scale, tall) / 100.0;
        if (text || l.fit == FitMode::Contain)
            && let Some((w, h)) = natural
        {
            let n = vec2(w as f32, h as f32);
            size = n * (size.x / n.x).min(size.y / n.y);
        }
        Self {
            at: (canvas * vec2(50.0 + l.pos_x, 50.0 + l.pos_y) / 100.0).to_pos2(),
            size,
            rot: l.rotation,
            crop: l.crop.map(|c| c / 100.0),
        }
    }
    pub(crate) fn put(self, l: &mut Layer, natural: Option<(u32, u32)>, canvas: Vec2) {
        let pct = |v: f32, of: f32, lo: f32, hi: f32| (v / of * 100.0).clamp(lo, hi);
        l.scale = pct(self.size.x, canvas.x, 1.0, 400.0);
        l.scale_y = pct(self.size.y, canvas.y, 1.0, 400.0);
        l.pos_x = (pct(self.at.x, canvas.x, -100.0, 200.0)) - 50.0;
        l.pos_y = (pct(self.at.y, canvas.y, -100.0, 200.0)) - 50.0;
        l.rotation = self.rot;
        l.crop = self.crop.map(|c| (c * 100.0).clamp(0.0, 90.0));
        if l.kind != Kind::Text && l.fit != FitMode::Cover {
            let own = natural.map(|(w, h)| w as f32 / h as f32);
            let now = self.size.x / self.size.y;
            // Its own proportions stay right even if the window changes size later.
            l.fit = if own.is_some_and(|o| (o / now - 1.0).abs() < 0.004) {
                FitMode::Contain
            } else {
                FitMode::Fill
            };
        }
    }
    /// Turns a distance from the shape's own directions into canvas directions.
    pub(crate) fn out(&self, v: Vec2) -> Vec2 {
        egui::emath::Rot2::from_angle(self.rot.to_radians()) * v
    }
    pub(crate) fn own(&self, v: Vec2) -> Vec2 {
        egui::emath::Rot2::from_angle(-self.rot.to_radians()) * v
    }
    /// What crop leaves, as a fraction of the size.
    pub(crate) fn kept(&self) -> Vec2 {
        let [l, r, t, b] = self.crop;
        vec2((1.0 - l - r).max(0.02), (1.0 - t - b).max(0.02))
    }
    /// The visible part, relative to the middle and before turning.
    pub(crate) fn seen(&self) -> Rect {
        let [l, r, t, b] = self.crop;
        let h = self.size / 2.0;
        Rect::from_min_max(
            pos2(-h.x + l * self.size.x, -h.y + t * self.size.y),
            pos2(h.x - r * self.size.x, h.y - b * self.size.y),
        )
    }
    pub(crate) fn corners(&self) -> [Pos2; 4] {
        let s = self.seen();
        [
            s.left_top(),
            s.right_top(),
            s.right_bottom(),
            s.left_bottom(),
        ]
        .map(|c| self.at + self.out(c.to_vec2()))
    }
    /// Upright box around the visible part.
    pub(crate) fn bounds(&self) -> Rect {
        Rect::from_points(&self.corners())
    }
    fn upright(&self) -> Vec2 {
        let b = self.bounds().size();
        b.max(vec2(1.0, 1.0))
    }
    pub(crate) fn hit(&self, p: Pos2) -> bool {
        self.seen().contains(self.own(p - self.at).to_pos2())
    }
    /// Moves so the middle of the visible part lands here.
    fn move_middle(&mut self, x: Option<f32>, y: Option<f32>) {
        let c = self.bounds().center();
        self.at.x += x.map_or(0.0, |x| x - c.x);
        self.at.y += y.map_or(0.0, |y| y - c.y);
    }
    /// Turns around the middle of what can be seen.
    pub(crate) fn turn_to(&mut self, deg: f32) {
        let c = self.bounds().center();
        self.rot = (deg + 180.0).rem_euclid(360.0) - 180.0;
        self.move_middle(Some(c.x), Some(c.y));
    }
}
/// Window titles can be very long; the list only needs the start.
fn short(title: &str) -> String {
    let t: String = title.chars().filter(|c| !c.is_control()).take(40).collect();
    if t.trim().is_empty() {
        "Window".into()
    } else {
        t.trim().into()
    }
}

#[derive(Clone)]
pub(crate) struct SceneRow {
    pub(crate) key: u64,
    pub(crate) name: String,
    pub(crate) fade_ms: Option<u32>,
    /// Back to front.
    pub(crate) rows: Vec<Row>,
}

type Picked = (u64, u64, Kind, io::Result<Option<PathBuf>>);

pub(crate) struct Studio {
    pub(crate) scenes: Vec<SceneRow>,
    current: usize,
    /// Keys of the picked sources, newest last.
    pub(crate) selected: Vec<u64>,
    undo: Vec<(Vec<SceneRow>, u64)>,
    redo: Vec<(Vec<SceneRow>, u64)>,
    next: u64,
    path: Option<PathBuf>,
    unsaved: bool,
    /// The person last used this recorder.
    pub(crate) chosen: bool,
    /// Sound devices used last time: id, shown name, "Game" or "Mic".
    last_audio: Vec<(String, String, String)>,
    /// Which of those were muted.
    last_muted: Vec<String>,
    /// Used last time but not on this PC right now; kept until the setup changes.
    absent: Vec<(String, String, String)>,
    /// The list in the window is the real one, so changes to it are remembered.
    audio_known: bool,
    /// Where the window was, and how the library was sorted.
    pub(crate) window: Option<[f32; 4]>,
    pub(crate) order: u8,
    pub(crate) gains: BTreeMap<String, f32>,
    /// Noise filter of each input: 1 light, 2 strong. Not there means off.
    pub(crate) filters: BTreeMap<String, u8>,
    session: Option<Session>,
    retiring: Option<Session>,
    /// On whenever the window opens; only the person turns it off.
    pub(crate) preview: bool,
    /// After a failure the preview waits a moment before it tries again.
    rest: Option<Instant>,
    /// Since when the preview should show something and does not.
    pub(crate) no_picture_since: Option<Instant>,
    fails: usize,
    /// Why there is no preview, until there is one again.
    pub(crate) why: Option<String>,
    sent_preview: u32,
    /// Pictures a second in the preview; the same as the recording.
    pub(crate) preview_fps: u32,
    sent_meters: bool,
    /// Levels without recording. Only a button press turns it on; never saved.
    pub(crate) listen: bool,
    sent_listen: bool,
    /// The virtual camera. Only a button press turns it on; never saved.
    pub(crate) camera: bool,
    /// What the recorder was told last, and when.
    sent_camera: Option<(bool, Instant)>,
    /// Encoders the recorder reported last, kept after it closes.
    pub(crate) encoders: Vec<(String, String)>,
    pub(crate) texture: Option<egui::TextureHandle>,
    /// Size of the picture in the units sources are placed in; always 1920 wide.
    pub(crate) canvas: Vec2,
    /// What each source delivers, in pixels, as last reported.
    sizes: HashMap<u64, (u32, u32)>,
    /// Sources that have no picture at all, with the reason in `problems`.
    blank: Vec<u64>,
    pub(crate) problems: Vec<(u64, String)>,
    /// Graphics cards, the chosen one, and mouse and frame in captured windows.
    pub(crate) cards: Vec<(String, String)>,
    pub(crate) card: String,
    pub(crate) cursor: bool,
    pub(crate) border: bool,
    probe: Option<Instant>,
    push_scene: bool,
    sent_audio: Vec<AudioInput>,
    sent_scene: Option<u64>,
    files: (mpsc::Sender<Picked>, mpsc::Receiver<Picked>),
    pub(crate) note: Option<String>,
}
impl Studio {
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        let mut s = Self {
            scenes: vec![SceneRow {
                key: 1,
                name: "Main".into(),
                fade_ms: None,
                rows: vec![],
            }],
            current: 0,
            selected: vec![],
            undo: vec![],
            redo: vec![],
            next: 2,
            path,
            unsaved: false,
            chosen: true,
            last_audio: vec![],
            last_muted: vec![],
            absent: vec![],
            audio_known: false,
            window: None,
            order: 0,
            gains: BTreeMap::new(),
            filters: BTreeMap::new(),
            session: None,
            retiring: None,
            preview: true,
            rest: None,
            no_picture_since: None,
            fails: 0,
            why: None,
            sent_preview: 0,
            preview_fps: 60,
            sent_meters: false,
            listen: false,
            sent_listen: false,
            camera: false,
            sent_camera: None,
            encoders: vec![],
            texture: None,
            canvas: vec2(1920.0, 1080.0),
            sizes: HashMap::new(),
            blank: vec![],
            problems: vec![],
            cards: vec![],
            card: String::new(),
            cursor: true,
            border: false,
            probe: None,
            push_scene: true,
            sent_audio: vec![],
            sent_scene: None,
            files: mpsc::channel(),
            note: None,
        };
        if let Some(p) = s.path.clone() {
            match read(&p) {
                Ok(Some(v)) => {
                    if let Err(e) = s.restore(&v) {
                        s.path = None; // never overwrite a file we could not read
                        s.note = Some(format!("Scenes not loaded: {e}"));
                    }
                }
                Ok(None) => (),
                Err(e) => {
                    s.path = None;
                    s.note = Some(format!("Scenes not loaded: {e}"));
                }
            }
        }
        s
    }

    // ------------------------------------------------------------ session
    pub(crate) fn status(&self) -> Option<Status> {
        self.session.as_ref().map(Session::status)
    }
    pub(crate) fn capturing(&self) -> bool {
        self.status().is_some_and(|s| s.busy())
    }
    pub(crate) fn replaying(&self) -> bool {
        self.status().is_some_and(|s| s.replay != ReplayPhase::Idle)
    }
    /// On or starting, but not on its way off.
    pub(crate) fn replay_runs(&self) -> bool {
        self.status()
            .is_some_and(|s| matches!(s.replay, ReplayPhase::Arming | ReplayPhase::Armed))
    }
    /// Why the preview is black, when none of the visible sources has a picture.
    pub(crate) fn no_picture(&self) -> Option<String> {
        let mut why = None;
        for r in self.scene().rows.iter().filter(|r| r.layer.visible && r.source.is_some()) {
            if !self.blank.contains(&r.key) {
                return None; // it has a picture, or is only just starting
            }
            why = self.problems.iter().find(|(k, _)| *k == r.key).map(|p| p.1.clone());
        }
        why
    }
    pub(crate) fn recording(&self) -> bool {
        self.status()
            .is_some_and(|s| s.recording != RecordingPhase::Idle)
    }
    pub(crate) fn stopping(&self) -> bool {
        self.retiring.is_some()
    }
    pub(crate) fn has_picture(&self) -> bool {
        self.scenes[self.current]
            .rows
            .iter()
            .any(|r| r.layer.visible && r.source.is_some())
    }
    fn ensure(&mut self, folder: &Path, store: &Path) -> io::Result<&Session> {
        if self.retiring.is_some() {
            return Err(io::Error::other("Still finishing the last capture"));
        }
        if self.session.is_none() {
            self.session = Some(crate::window_link::start_session(
                folder.to_owned(),
                store.to_owned(),
                self.card.clone(),
            )?);
            self.push_scene = true;
            self.sent_scene = None;
            self.sent_audio.clear();
            self.sent_preview = 0;
            self.sent_meters = false;
            self.sent_listen = false;
            self.sent_camera = None;
        }
        self.flush();
        Ok(self.session.as_ref().unwrap())
    }
    fn flush(&mut self) {
        if !std::mem::take(&mut self.push_scene) || self.session.is_none() {
            return;
        }
        let capturing = self.capturing();
        let scene = &mut self.scenes[self.current];
        let mut layers = vec![];
        for r in &mut scene.rows {
            if r.layer.visible && r.ready() {
                let mut l = r.layer.clone();
                l.id = r.layer_id();
                l.capture_cursor &= self.cursor;
                l.show_border = self.border;
                l.name = r.name.clone();
                layers.push((l, r.source.clone().unwrap()));
            }
        }
        // A source that went away keeps its last picture until it is back. Another scene,
        // or one the person emptied, really is empty.
        let lost = scene.rows.iter_mut().any(|r| r.layer.visible && !r.ready());
        if capturing && layers.is_empty() && lost && self.sent_scene == Some(scene.key) {
            return;
        }
        self.sent_scene = Some(scene.key);
        let spec = SceneSpec {
            id: format!("s{}", scene.key),
            layers,
            transition: scene
                .fade_ms
                .map_or(Transition::Cut, |ms| Transition::Fade { ms }),
        };
        self.session.as_ref().unwrap().scene(spec);
    }
    /// All configured devices; a muted one stays silent but keeps its own track.
    fn inputs(&self, plan: &AudioPlan) -> Vec<AudioInput> {
        plan.sources()
            .iter()
            .map(|s| AudioInput {
                selection: s.selection.clone(),
                gain_db: self
                    .gains
                    .get(&s.selection.device.id)
                    .copied()
                    .unwrap_or(0.0),
                muted: s.muted,
                filter: self.filters.get(&s.selection.device.id).copied().unwrap_or(0),
            })
            .collect()
    }
    fn begin(&mut self, plan: &AudioPlan, folder: &Path, store: &Path) -> io::Result<()> {
        let index = self.current;
        let mut any = false;
        for r in &mut self.scenes[index].rows {
            any |= r.ready() && r.layer.visible;
        }
        if !any && !self.capturing() {
            return Err(io::Error::other(match self.unconnected() {
                true => "What this scene shows is not open or not connected",
                false => "Add a source to this scene first",
            }));
        }
        let inputs = self.inputs(plan);
        if !self.capturing() {
            self.remember_audio(plan);
        }
        self.ensure(folder, store)?.audio(inputs.clone());
        self.sent_audio = inputs;
        Ok(())
    }
    /// Saves the sound setup when it changed. A device that is unplugged stays in it
    /// until another one is added.
    pub(crate) fn remember_audio(&mut self, plan: &AudioPlan) {
        self.audio_known |= !plan.sources().is_empty();
        if !self.audio_known {
            return; // nothing connected yet; the last setup stays saved
        }
        let mut list = vec![];
        let mut muted = vec![];
        for s in plan.sources() {
            let d = &s.selection.device;
            list.push((d.id.clone(), d.name.clone(), s.selection.label.clone()));
            if s.muted {
                muted.push(d.id.clone());
            }
        }
        if list.iter().any(|n| !self.last_audio.iter().any(|l| l.0 == n.0)) {
            self.absent.clear();
        }
        self.absent.retain(|a| !list.iter().any(|n| n.0 == a.0));
        for a in &self.absent {
            list.push(a.clone());
            if self.last_muted.contains(&a.0) {
                muted.push(a.0.clone());
            }
        }
        if list != self.last_audio || muted != self.last_muted {
            (self.last_audio, self.last_muted) = (list, muted);
            self.unsaved = true;
        }
    }
    pub(crate) fn was_muted(&self, id: &str) -> bool {
        self.last_muted.iter().any(|m| m == id)
    }
    pub(crate) fn set_absent(&mut self, list: Vec<(String, String, String)>) {
        self.absent = list;
        self.audio_known = true;
    }
    pub(crate) fn sound_absent(&self) -> bool {
        !self.absent.is_empty()
    }
    /// Saved sources of this scene that have to be connected again by hand.
    pub(crate) fn unconnected(&self) -> bool {
        let kinds = [Kind::Display, Kind::Camera, Kind::Window];
        let lost = |r: &Row| r.source.is_none() && !r.hint.is_empty();
        (self.scene().rows.iter()).any(|r| kinds.contains(&r.layer.kind) && lost(r))
    }
    pub(crate) fn arm(
        &mut self,
        profile: Profile,
        plan: &AudioPlan,
        folder: &Path,
        store: &Path,
        dispatch: &ReplayDispatch,
    ) -> io::Result<CaptureSave> {
        self.begin(plan, folder, store)?;
        let s = self.session.as_ref().unwrap();
        s.arm(profile);
        Ok(s.save_session(dispatch))
    }
    pub(crate) fn record(
        &mut self,
        profile: Profile,
        plan: &AudioPlan,
        folder: &Path,
        store: &Path,
    ) -> io::Result<()> {
        self.begin(plan, folder, store)?;
        self.session.as_ref().unwrap().record(profile);
        Ok(())
    }
    pub(crate) fn stop_recording(&self) {
        if let Some(s) = &self.session {
            s.stop_recording();
        }
    }
    /// Ends replay only; a recording keeps running.
    pub(crate) fn stop_replay(&self) {
        if let Some(s) = &self.session {
            s.stop_replay();
        }
    }
    /// Ends replay and recording. An open preview keeps running.
    pub(crate) fn stop_capture(&self) {
        if let Some(s) = &self.session {
            s.stop();
        }
    }
    /// Releases every source, device and buffer. A clip being written finishes.
    pub(crate) fn shut_down(&mut self) {
        self.drop_texture();
        if let Some(s) = self.session.take() {
            s.quit();
            self.retiring = Some(s);
        }
    }
    /// Newest measured level per configured device; none while nobody looks.
    pub(crate) fn level(&self, device: &str) -> Option<rt::Level> {
        #[cfg(feature = "ui-script")]
        if let Some(l) = fake_level(device) {
            return Some(l);
        }
        let at = self
            .sent_audio
            .iter()
            .position(|a| a.selection.device.id == device)?;
        self.session.as_ref()?.levels().get(at).copied()
    }
    pub(crate) fn drop_texture(&mut self) {
        self.texture = None;
    }
    /// Runs with or without a window. `visible` is whether a preview can be seen.
    pub(crate) fn service(
        &mut self,
        visible: bool,
        plan: &AudioPlan,
        folder: &Path,
        store: &Path,
    ) -> Vec<rt::Notice> {
        while let Ok((scene, key, kind, result)) = self.files.1.try_recv() {
            match result {
                Ok(Some(p)) => {
                    let hint = p.to_string_lossy().into_owned();
                    if let Some(r) = self
                        .scenes
                        .iter_mut()
                        .filter(|s| s.key == scene)
                        .flat_map(|s| &mut s.rows)
                        .find(|r| r.key == key && r.layer.kind == kind)
                    {
                        r.bind(Source::File(p), hint);
                        self.changed();
                    }
                }
                Ok(None) => (),
                Err(e) => self.note = Some(format!("Could not open that file: {e}")),
            }
        }
        let mut notices = vec![];
        if let Some(old) = &self.retiring {
            let done = old.finished();
            notices = old.notices();
            if done {
                self.retiring = None;
            }
        }
        if !self.encoders.is_empty()
            || self
                .probe
                .is_some_and(|t| t.elapsed() > Duration::from_secs(12))
        {
            self.probe = None;
        }
        let probing = self.probe.is_some();
        if probing && self.session.is_none() && self.retiring.is_none() {
            if let Err(e) = self.ensure(folder, store) {
                self.probe = None;
                self.note = Some(format!("Graphics cards not listed: {e}"));
            }
        }
        let pause = Duration::from_secs([3, 3, 10, 30][self.fails.min(3)]);
        if self.rest.is_some_and(|t| t.elapsed() > pause) {
            self.rest = None;
        }
        let show = visible && self.preview && self.has_picture() && self.rest.is_none();
        match show && self.texture.is_none() {
            true => _ = self.no_picture_since.get_or_insert_with(Instant::now),
            false => self.no_picture_since = None,
        }
        if show && self.session.is_none() && self.retiring.is_none() {
            if let Err(e) = self.ensure(folder, store) {
                self.rest = Some(Instant::now());
                self.why = Some(format!("Preview unavailable: {e}")); // stays on the empty picture
                self.note = self.why.clone();
            }
        }
        self.flush();
        if !self.preview || !self.has_picture() {
            self.texture = None; // otherwise the last picture bridges a short pause
        }
        let listen = self.listen && visible && !plan.sources().is_empty() && self.rest.is_none();
        if listen && self.session.is_none() && self.retiring.is_none() {
            if let Err(e) = self.ensure(folder, store) {
                self.listen = false;
                self.note = Some(format!("Sound meters unavailable: {e}"));
            }
        }
        // While it only waits after trouble it stays on, like the preview.
        let camera = self.camera && self.rest.is_none();
        if camera && self.session.is_none() && self.retiring.is_none() {
            if let Err(e) = self.ensure(folder, store) {
                self.camera = false;
                self.note = Some(format!("Virtual camera not started: {e}"));
            }
        }
        let Some(s) = &self.session else {
            return notices;
        };
        let fps = if show { self.preview_fps } else { 0 };
        if fps != self.sent_preview {
            s.preview(fps);
            self.sent_preview = fps;
        }
        let status = s.status();
        let meters = visible && (status.busy() || listen);
        if listen != self.sent_listen {
            s.listen(listen);
            self.sent_listen = listen;
        }
        if self.sent_camera.map_or(camera, |c| c.0 != camera) {
            s.camera_out(camera);
            self.sent_camera = Some((camera, Instant::now()));
        } else if camera && !status.camera.0 && self.sent_camera.is_some_and(|c| c.1.elapsed() > Duration::from_secs(4)) {
            self.camera = false; // the recorder said why
        }
        if meters != self.sent_meters {
            s.meters(meters);
            self.sent_meters = meters;
        }
        if !status.encoders.is_empty() && self.encoders != status.encoders {
            self.encoders = status.encoders.clone();
            self.cards = status.cards.clone();
        }
        if show || status.busy() {
            self.problems.clear();
            self.blank.clear();
            for r in self.scenes.iter().flat_map(|s| &s.rows) {
                let id = r.layer_id();
                if let Some((_, w, h, e)) = status.sources.iter().find(|x| x.0 == id) {
                    if *w > 0 && *h > 0 {
                        self.sizes.insert(r.key, (*w, *h));
                    }
                    if !e.is_empty() {
                        self.problems.push((r.key, e.clone()));
                        if *w == 0 {
                            self.blank.push(r.key);
                        }
                    }
                }
            }
        }
        notices.extend(s.notices());
        if status.busy() || listen {
            let now = self.inputs(plan);
            let same = now.len() == self.sent_audio.len()
                && now.iter().zip(&self.sent_audio).all(|(a, b)| {
                    a.selection == b.selection && a.gain_db == b.gain_db && a.muted == b.muted && a.filter == b.filter
                });
            if !same {
                self.session.as_ref().unwrap().audio(now.clone());
                if status.busy() && now.len() > self.sent_audio.len() {
                    self.remember_audio(plan);
                }
                self.sent_audio = now;
            }
        }
        if let Some(why) = status.failed {
            self.listen = false; // never opened again by itself
            self.shut_down();
            self.rest = Some(Instant::now());
            self.fails += 1;
            let text = format!("Capture stopped: {why}");
            if self.why.replace(why).as_ref() != self.why.as_ref() || self.fails < 2 {
                notices.push(rt::Notice::Problem(text));
            }
        } else if !status.busy() && !show && !probing && !listen && !camera {
            // Nothing is using the recorder: give its memory back.
            self.shut_down();
        }
        notices
    }
    pub(crate) fn take_frame(&mut self, ctx: &egui::Context) {
        let Some(f) = self.session.as_ref().and_then(Session::take_frame) else {
            return;
        };
        (self.fails, self.why) = (0, None);
        #[cfg(feature = "ui-script")]
        count_frame();
        self.canvas = vec2(1920.0, 1920.0 * f.height as f32 / f.width.max(1) as f32);
        let img = egui::ColorImage::from_rgba_premultiplied( // always opaque

            [f.width as usize, f.height as usize],
            &f.rgba,
        );
        match &mut self.texture {
            Some(t) => t.set(img, egui::TextureOptions::LINEAR),
            None => {
                self.texture =
                    Some(ctx.load_texture("live-preview", img, egui::TextureOptions::LINEAR))
            }
        }
    }

    // -------------------------------------------------------------- edits
    pub(crate) fn changed(&mut self) {
        self.unsaved = true;
        self.push_scene = true;
        crate::wake();
    }
    pub(crate) fn scene(&self) -> &SceneRow {
        &self.scenes[self.current]
    }
    pub(crate) fn switch_to(&mut self, key: u64) {
        if let Some(i) = self.scenes.iter().position(|s| s.key == key)
            && i != self.current
        {
            self.current = i;
            let any = self.scenes[i]
                .rows
                .iter_mut()
                .fold(false, |a, r| (r.ready() && r.layer.visible) | a);
            if self.capturing() && !any {
                self.note = Some(format!(
                    "{} is empty. Clips show black until you add a source.",
                    self.scenes[i].name
                ));
            }
            self.selected.clear();
            self.changed();
        }
    }
    pub(crate) fn row(&self, key: u64) -> Option<&Row> {
        self.scene().rows.iter().find(|r| r.key == key)
    }
    pub(crate) fn row_mut(&mut self, key: u64) -> Option<&mut Row> {
        let rows = &mut self.scenes[self.current].rows;
        rows.iter_mut().find(|r| r.key == key)
    }
    /// The one picked source, if exactly one is.
    pub(crate) fn one(&self) -> Option<&Row> {
        match self.selected[..] {
            [k] => self.row(k),
            _ => None,
        }
    }
    pub(crate) fn previewing(&self) -> bool {
        self.sent_preview > 0
    }
    pub(crate) fn shape(&self, r: &Row) -> Shape {
        Shape::of(&r.layer, self.sizes.get(&r.key).copied(), self.canvas)
    }
    pub(crate) fn natural(&self, key: u64) -> Option<(u32, u32)> {
        self.sizes.get(&key).copied()
    }
    pub(crate) fn place(&mut self, key: u64, s: Shape) {
        let (n, canvas) = (self.natural(key), self.canvas);
        if let Some(r) = self.row_mut(key) {
            s.put(&mut r.layer, n, canvas);
        }
        self.changed();
    }

    // --------------------------------------------------------------- undo
    /// Remembers the scenes as they are now, before a change.
    pub(crate) fn mark(&mut self) {
        if self.undo.len() >= 60 {
            self.undo.remove(0);
        }
        self.undo.push(self.snap());
        self.redo.clear();
    }
    fn snap(&self) -> (Vec<SceneRow>, u64) {
        (self.scenes.clone(), self.scene().key)
    }
    pub(crate) fn can_undo(&self) -> (bool, bool) {
        (!self.undo.is_empty(), !self.redo.is_empty())
    }
    pub(crate) fn step(&mut self, back: bool) {
        let from = if back { &mut self.undo } else { &mut self.redo };
        let Some((mut scenes, key)) = from.pop() else {
            return;
        };
        let at = scenes.iter().position(|s| s.key == key).unwrap_or(0);
        for r in &mut scenes[at].rows {
            r.ready();
        }
        let now = self.snap();
        if back {
            self.redo.push(now);
        } else {
            self.undo.push(now);
        }
        self.scenes = scenes;
        self.current = at;
        let rows = &self.scenes[at].rows;
        self.selected.retain(|k| rows.iter().any(|r| r.key == *k));
        self.changed();
    }

    /// Changes every picked, unlocked source. False if there was none.
    pub(crate) fn edit(&mut self, mut f: impl FnMut(&mut Row, Option<(u32, u32)>, Vec2)) -> bool {
        let picked = self.selected.clone();
        let rows = &self.scene().rows;
        if !rows
            .iter()
            .any(|r| picked.contains(&r.key) && !r.layer.locked)
        {
            self.note = Some(
                if picked.is_empty() {
                    "Pick a source first."
                } else {
                    "This source is locked."
                }
                .into(),
            );
            return false;
        }
        self.mark();
        let (canvas, sizes) = (self.canvas, self.sizes.clone());
        for r in &mut self.scenes[self.current].rows {
            if picked.contains(&r.key) && !r.layer.locked {
                f(r, sizes.get(&r.key).copied(), canvas);
            }
        }
        self.changed();
        true
    }
    /// Menu entries and keyboard actions on the picked sources.
    pub(crate) fn act(&mut self, what: &str) {
        if matches!(what, "src:eye" | "src:lock") {
            let picked = self.selected.clone();
            if picked.is_empty() {
                return;
            }
            self.mark();
            for r in &mut self.scenes[self.current].rows {
                if picked.contains(&r.key) {
                    let l = &mut r.layer;
                    if what == "src:eye" {
                        l.visible = !l.visible;
                    } else {
                        l.locked = !l.locked;
                    }
                }
            }
            self.changed();
            return;
        }
        let what = what.to_owned();
        self.edit(|r, natural, canvas| {
            let l = &mut r.layer;
            match &what[..] {
                "src:reset" => {
                    let fresh = Row::new(0, l.kind).layer;
                    (l.pos_x, l.pos_y, l.scale, l.scale_y) = (0.0, 0.0, fresh.scale, 0.0);
                    (l.rotation, l.flip_h, l.flip_v) = (0.0, false, false);
                    l.crop = [0.0; 4];
                    l.fit = FitMode::Contain;
                    return;
                }
                "src:uncrop" => {
                    l.crop = [0.0; 4];
                    return;
                }
                "flip:h" => {
                    l.flip_h = !l.flip_h;
                    return;
                }
                "flip:v" => {
                    l.flip_v = !l.flip_v;
                    return;
                }
                _ => (),
            }
            let mut s = Shape::of(l, natural, canvas);
            match &what[..] {
                "turn:right" => s.turn_to(s.rot + 90.0),
                "turn:left" => s.turn_to(s.rot - 90.0),
                "turn:half" => s.turn_to(s.rot + 180.0),
                "src:fit" => {
                    let v = s.upright();
                    s.size *= (canvas.x / v.x).min(canvas.y / v.y);
                    s.move_middle(Some(canvas.x / 2.0), Some(canvas.y / 2.0));
                }
                "src:stretch" => {
                    let side = (s.rot / 90.0).round() as i32 % 2 != 0;
                    let to = if side {
                        vec2(canvas.y, canvas.x)
                    } else {
                        canvas
                    };
                    s.size = to / s.kept();
                    s.move_middle(Some(canvas.x / 2.0), Some(canvas.y / 2.0));
                }
                "src:center" => {
                    s.move_middle(Some(canvas.x / 2.0), Some(canvas.y / 2.0));
                }
                "center:h" => s.move_middle(Some(canvas.x / 2.0), None),
                "center:v" => s.move_middle(None, Some(canvas.y / 2.0)),
                _ => return,
            }
            s.put(l, natural, canvas);
        });
    }
    /// Moves the picked sources by whole canvas units.
    pub(crate) fn nudge(&mut self, by: Vec2) {
        self.edit(|r, n, canvas| {
            let mut s = Shape::of(&r.layer, n, canvas);
            s.at += by;
            s.put(&mut r.layer, n, canvas);
        });
    }
    /// `to`: 2 front, 1 forward, -1 backward, -2 back.
    pub(crate) fn order(&mut self, key: u64, to: i32) {
        let rows = &self.scene().rows;
        let Some(at) = rows.iter().position(|r| r.key == key) else {
            return;
        };
        let last = rows.len() - 1;
        let new = match to {
            2 => last,
            1 => (at + 1).min(last),
            -1 => at.saturating_sub(1),
            _ => 0,
        };
        self.shift(at, new);
    }
    /// Puts the source at one place in the back-to-front list somewhere else.
    pub(crate) fn shift(&mut self, at: usize, new: usize) {
        if at != new && at.max(new) < self.scene().rows.len() {
            self.mark();
            let rows = &mut self.scenes[self.current].rows;
            let r = rows.remove(at);
            rows.insert(new, r);
            self.changed();
        }
    }
    /// Adds a source at the front and picks it.
    /// What the current scene is made of, without any names or titles.
    pub(crate) fn kinds(&self) -> Vec<&'static str> {
        (self.scene().rows.iter()).map(|r| kind_title(r.layer.kind)).collect()
    }
    pub(crate) fn add(&mut self, kind: Kind, pick: Option<(Source, String)>) -> Option<u64> {
        let mut row = Row::new(0, kind);
        let rows = &self.scene().rows;
        let n = rows.iter().filter(|r| r.layer.kind == kind).count();
        if n > 0 {
            row.name = format!("{} {}", kind_title(kind), n + 1);
        }
        if let Some((s, hint)) = pick {
            if matches!(kind, Kind::Game | Kind::Window | Kind::Camera) {
                row.name = short(&hint);
            }
            row.bind(s, hint);
        }
        self.insert(row)
    }
    pub(crate) fn insert(&mut self, mut row: Row) -> Option<u64> {
        if self.scene().rows.len() >= MAX_ROWS {
            self.note = Some(format!("A scene holds up to {MAX_ROWS} sources."));
            return None;
        }
        self.mark();
        let key = self.next;
        self.next += 1;
        row.key = key;
        self.scenes[self.current].rows.push(row);
        self.selected = vec![key];
        self.changed();
        Some(key)
    }
    pub(crate) fn remove_picked(&mut self) {
        let gone: Vec<u64> = self
            .scene()
            .rows
            .iter()
            .filter(|r| self.selected.contains(&r.key) && !r.layer.locked)
            .map(|r| r.key)
            .collect();
        if gone.is_empty() {
            return;
        }
        let name = self
            .row(gone[0])
            .map(|r| r.name.clone())
            .unwrap_or_default();
        self.mark();
        self.scenes[self.current]
            .rows
            .retain(|r| !gone.contains(&r.key));
        self.selected.clear();
        self.note = Some(match gone.len() {
            1 => format!("{name} removed. Ctrl Z brings it back."),
            n => format!("{n} sources removed. Ctrl Z brings them back."),
        });
        self.changed();
    }
    /// A file chosen in the Windows dialog, for one image or video source.
    pub(crate) fn pick_file(&self, owner: Option<usize>, key: u64) {
        let Some(kind) = self.row(key).map(|r| r.layer.kind) else {
            return;
        };
        let (title, filter) = if kind == Kind::Image {
            ("Choose an image", ("Images", IMAGES))
        } else {
            ("Choose a video", ("Videos", VIDEOS))
        };
        let (tx, scene) = (self.files.0.clone(), self.scene().key);
        desktop_shell::pick_file(owner, title, Some(filter), move |p| {
            let _ = tx.send((scene, key, kind, p));
            crate::wake();
        });
    }

    // ------------------------------------------------------------- scenes
    fn name_ok(&self, name: &str, except: Option<u64>) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
            return Err("Use a name of 1 to 40 characters.".into());
        }
        if self
            .scenes
            .iter()
            .any(|s| Some(s.key) != except && s.name.eq_ignore_ascii_case(name))
        {
            return Err("That scene name is already used.".into());
        }
        Ok(name.into())
    }
    pub(crate) fn rename_scene(&mut self, key: u64, name: &str) -> Result<(), String> {
        let name = self.name_ok(name, Some(key))?;
        self.mark();
        if let Some(s) = self.scenes.iter_mut().find(|s| s.key == key) {
            s.name = name;
        }
        self.unsaved = true;
        Ok(())
    }
    /// An empty scene, or a copy of the current one.
    pub(crate) fn new_scene(&mut self, name: &str, copy: bool) -> Result<(), String> {
        let name = self.name_ok(name, None)?;
        if self.scenes.len() >= MAX_SCENES {
            return Err(format!("You can have up to {MAX_SCENES} scenes."));
        }
        self.mark();
        let key = self.next;
        self.next += 1;
        let mut rows = vec![];
        if copy {
            rows = self.scene().rows.clone();
            for r in &mut rows {
                r.key = self.next;
                self.next += 1;
            }
        }
        let fade_ms = self.scene().fade_ms;
        self.scenes.push(SceneRow {
            key,
            name,
            fade_ms,
            rows,
        });
        self.unsaved = true;
        self.switch_to(key);
        Ok(())
    }
    pub(crate) fn delete_scene(&mut self, key: u64) {
        let Some(at) = self.scenes.iter().position(|s| s.key == key) else {
            return;
        };
        if self.scenes.len() < 2 {
            self.note = Some("Keep at least one scene.".into());
        } else if at == self.current && self.capturing() {
            self.note = Some("Switch to another scene first. This one is being recorded.".into());
        } else {
            self.mark();
            self.scenes.remove(at);
            if at < self.current || self.current == self.scenes.len() {
                self.current -= 1;
            }
            self.selected.clear();
            self.changed();
        }
    }
    /// One place up or down in the list of scenes.
    pub(crate) fn move_scene(&mut self, key: u64, down: bool) {
        let Some(at) = self.scenes.iter().position(|s| s.key == key) else {
            return;
        };
        let to = if down { at + 1 } else { at.wrapping_sub(1) };
        if to < self.scenes.len() {
            let now = self.scene().key;
            self.mark();
            self.scenes.swap(at, to);
            self.current = self.scenes.iter().position(|s| s.key == now).unwrap_or(0);
            self.unsaved = true;
        }
    }
    pub(crate) fn fade(&self) -> Option<u32> {
        self.scene().fade_ms
    }
    pub(crate) fn set_fade(&mut self, ms: Option<u32>) {
        for s in &mut self.scenes {
            s.fade_ms = ms.map(|n| n.clamp(50, 1000));
        }
        self.unsaved = true;
    }
    /// Lists graphics cards and encoders once. Opens no source and no device.
    pub(crate) fn find_encoders(&mut self) {
        if self.encoders.is_empty() && self.probe.is_none() {
            self.probe = Some(Instant::now());
            crate::wake();
        }
    }
    /// Closes an idle recorder so the next start uses the newly chosen card.
    pub(crate) fn use_card(&mut self, card: &str) {
        if self.card != card {
            self.card = card.into();
            self.encoders.clear();
            self.shut_down();
        }
    }
    /// Full-size PNG into the clip folder: everything, or one source.
    pub(crate) fn screenshot(&mut self, name: String, key: Option<u64>) {
        let live = self.previewing() || self.capturing();
        match &self.session {
            Some(s) if live => {
                let id = key.and_then(|k| self.row(k)).map(Row::layer_id);
                s.screenshot(name, id);
            }
            _ => self.note = Some("Turn the preview on first.".into()),
        }
    }
    /// The window of the first game source, bound for this run only.
    pub(crate) fn game_name(&self) -> Option<&Row> {
        let rows = &self.scene().rows;
        rows.iter().rev().find(|r| r.layer.kind == Kind::Game)
    }
    /// The window behind the scene's game: process, window, and whether it still exists.
    pub(crate) fn game_window(&self) -> Option<(u32, usize, bool)> {
        match &self.game_name()?.source {
            Some(Source::Window(w)) => Some((w.pid(), w.hwnd(), w.still_there())),
            _ => None,
        }
    }
    /// A screen in this scene went away, for example because the PC slept.
    pub(crate) fn screen_lost(&self) -> bool {
        let gone = |r: &Row| r.source.is_none() && !r.hint.is_empty();
        self.scene().rows.iter().any(|r| r.layer.visible && r.layer.kind == Kind::Display && gone(r))
    }
    /// Everything this scene films has closed.
    pub(crate) fn all_closed(&mut self) -> bool {
        let rows = &mut self.scenes[self.current].rows;
        let filmed = rows.iter_mut().filter(|r| r.layer.visible && !r.layer.kind.is_drawn());
        !filmed.fold(false, |any, r| r.ready() | any)
    }
    /// An empty scene, or one with only text or a controller, has nothing that could close.
    pub(crate) fn films_nothing(&self) -> bool {
        let rows = &self.scene().rows;
        !rows.iter().any(|r| r.layer.visible && !r.layer.kind.is_drawn())
    }
    /// Turns visible whole-screen sources off, so only the game is filmed.
    pub(crate) fn hide_screens(&mut self) {
        let on = |r: &Row| r.layer.kind == Kind::Display && r.layer.visible;
        if self.scene().rows.iter().any(on) {
            for r in &mut self.scenes[self.current].rows {
                r.layer.visible &= r.layer.kind != Kind::Display;
            }
            self.changed();
        }
    }
    /// A place for a game that may not be open yet.
    pub(crate) fn expect_game(&mut self, name: &str) {
        self.mark();
        let key = match self.game_name().map(|r| r.key) {
            Some(k) => Some(k),
            None => self.add_behind(None),
        };
        if let Some(r) = key.and_then(|k| self.row_mut(k)) {
            (r.name, r.hint) = (name.to_owned(), name.to_owned());
            r.source = None;
            r.layer.visible = true;
        }
        self.changed();
    }
    /// The whole screen instead of a game. Chosen by hand every time.
    pub(crate) fn set_screen(&mut self, d: DisplayTarget) {
        self.mark();
        let name = display_label(&d);
        let rows = &mut self.scenes[self.current].rows;
        for r in rows.iter_mut().filter(|r| r.layer.kind == Kind::Game) {
            r.layer.visible = false;
        }
        match rows.iter_mut().find(|r| r.layer.kind == Kind::Display) {
            Some(r) => {
                r.layer.visible = true;
                r.bind(Source::Display(d), name);
            }
            None => {
                self.add_behind(Some((Kind::Display, Source::Display(d), name)));
            }
        }
        self.changed();
    }
    /// A game or screen belongs behind a camera or text that is already there.
    fn add_behind(&mut self, what: Option<(Kind, Source, String)>) -> Option<u64> {
        let (kind, pick) = match what {
            Some((k, s, name)) => (k, Some((s, name))),
            None => (Kind::Game, None),
        };
        let key = self.add(kind, pick)?;
        let rows = &mut self.scenes[self.current].rows;
        if let Some(at) = rows.iter().position(|r| r.key == key) {
            let r = rows.remove(at);
            rows.insert(0, r);
        }
        self.changed();
        Some(key)
    }
    /// Process and caption of every window in the picture, games first.
    pub(crate) fn filmed_windows(&self) -> Vec<(u32, String)> {
        let rows = self.scene().rows.iter().rev().filter(|r| r.layer.visible);
        let mut out: Vec<_> = rows
            .filter_map(|r| match &r.source {
                Some(Source::Window(w)) => Some((r.layer.kind, w.pid(), r.hint.clone())),
                _ => None,
            })
            .collect();
        out.sort_by_key(|w| w.0 != Kind::Game);
        out.into_iter().map(|w| (w.1, w.2)).collect()
    }
    /// The screen being filmed, or the window whose screen counts: a game first,
    /// then a whole screen, then any other window.
    pub(crate) fn filmed_place(&self) -> desktop_shell::sign::On {
        use desktop_shell::sign::On;
        let rows = self.scene().rows.iter().filter(|r| r.layer.visible);
        rows.filter_map(|r| match &r.source {
            Some(Source::Window(w)) if r.layer.kind == Kind::Game => Some((0, On::Window(w.hwnd()))),
            Some(Source::Display(d)) => {
                Some((1, On::Screen(d.current().map_or(d.hmonitor, |d| d.hmonitor))))
            }
            Some(Source::Window(w)) => Some((2, On::Window(w.hwnd()))),
            _ => None,
        })
        .min_by_key(|p| p.0)
        .map_or(On::Front, |p| p.1)
    }
    pub(crate) fn films_a_screen(&self) -> bool {
        let mut rows = self.scene().rows.iter();
        rows.any(|r| r.layer.visible && matches!(r.source, Some(Source::Display(_))))
    }
    /// Points the scene's game source at this window, or adds one.
    pub(crate) fn set_game(&mut self, w: &WindowTarget, name: &str) -> Result<(), String> {
        let pin = PinnedWindowIdentity::pin(w).map_err(|e| e.to_string())?;
        let source = Source::Window(Arc::new(pin));
        match self.game_name().map(|r| r.key) {
            Some(k) => {
                let r = self.row_mut(k).unwrap();
                r.name = short(name);
                r.bind(source, w.title.clone());
                r.layer.visible = true;
            }
            None => {
                let key = self.add_behind(Some((Kind::Game, source, w.title.clone())));
                if let Some(r) = key.and_then(|k| self.row_mut(k)) {
                    r.name = short(name);
                }
            }
        }
        self.changed();
        Ok(())
    }
    /// One explicit click: only an exact, unique match is connected again.
    pub(crate) fn reconnect(&mut self, qa: Option<&str>) {
        let windows = list_windows(qa);
        let displays = display_targets::list().unwrap_or_default();
        let cameras = self
            .scenes
            .iter()
            .flat_map(|s| &s.rows)
            .any(|r| r.layer.kind == Kind::Camera && r.source.is_none());
        let cameras = if cameras {
            camera_targets::list().unwrap_or_default()
        } else {
            vec![]
        };
        let mut left = 0;
        for r in self.scenes.iter_mut().flat_map(|s| &mut s.rows) {
            if r.ready() {
                continue;
            }
            let hint = r.hint.clone();
            let found = match r.layer.kind {
                Kind::Window | Kind::Game => {
                    let mut m = windows.iter().filter(|w| w.title == hint);
                    match (m.next(), m.next()) {
                        (Some(w), None) => PinnedWindowIdentity::pin(w)
                            .ok()
                            .map(|w| Source::Window(Arc::new(w))),
                        _ => None,
                    }
                }
                Kind::Display => displays
                    .iter()
                    .find(|d| display_label(d) == hint)
                    .cloned()
                    .map(Source::Display),
                Kind::Camera => {
                    let mut m = cameras.iter().filter(|c| c.name == hint);
                    match (m.next(), m.next()) {
                        (Some(c), None) => Some(Source::Camera(c.clone())),
                        _ => None,
                    }
                }
                _ => None,
            };
            match found {
                Some(s) => r.bind(s, hint),
                None if r.layer.kind == Kind::Game => (), // waited for, not chosen again
                None => left += 1,
            }
        }
        self.note = (left > 0).then(|| {
            format!(
                "{left} source{} not found. Choose {} by hand.",
                if left == 1 { "" } else { "s" },
                if left == 1 { "it" } else { "them" }
            )
        });
        self.changed();
    }
    pub(crate) fn last_audio(&self) -> &[(String, String, String)] {
        &self.last_audio
    }

    // ---------------------------------------------- between window and tray
    /// The saved form plus this run's exact picks, which are never written to disk.
    pub(crate) fn carry(&self) -> Value {
        let picks: Vec<_> = self
            .scenes
            .iter()
            .flat_map(|s| &s.rows)
            .map(|r| json!([r.key, r.rev, r.source.as_ref().map(rt::source_to_json)]))
            .collect();
        json!({"saved": self.to_json(), "picks": picks, "selected": self.selected,
            "note": self.note, "absent": self.absent, "audioKnown": self.audio_known, "camera": self.camera})
    }
    pub(crate) fn adopt(&mut self, v: &Value) {
        if self.restore(&v["saved"]).is_err() {
            return;
        }
        for p in v["picks"].as_array().into_iter().flatten() {
            let row = self
                .scenes
                .iter_mut()
                .flat_map(|s| &mut s.rows)
                .find(|r| p[0] == r.key);
            if let Some(r) = row {
                r.rev = p[1].as_u64().unwrap_or(0) as u32;
                REV.fetch_max(r.rev, Ordering::Relaxed);
                r.source = rt::source_from_json(&p[2]);
            }
        }
        self.selected = v["selected"]
            .as_array()
            .map_or(vec![], |a| a.iter().filter_map(Value::as_u64).collect());
        self.absent.clear();
        for a in v["absent"].as_array().into_iter().flatten() {
            let t = |i: usize| a[i].as_str().unwrap_or_default().to_owned();
            self.absent.push((t(0), t(1), t(2)));
        }
        self.audio_known = v["audioKnown"] == true;
        self.camera = v["camera"] == true;
        self.undo.clear();
        self.redo.clear();
        self.preview = true;
        self.note = v["note"].as_str().map(str::to_owned);
    }
    /// A recorder that is already running with this setup.
    pub(crate) fn keep_session(
        &mut self,
        s: Session,
        quit: bool,
        dispatch: &ReplayDispatch,
    ) -> Option<CaptureSave> {
        if quit {
            self.retiring = Some(s);
            return None;
        }
        let save = (s.status().replay != ReplayPhase::Idle).then(|| s.save_session(dispatch));
        self.session = Some(s);
        self.push_scene = false;
        self.sent_audio.clear(); // sent again with the first update
        self.sent_camera = None;
        self.sent_preview = u32::MAX; // so that "off" is always passed on
        save
    }
    pub(crate) fn give_session(&mut self) -> Option<(Session, bool)> {
        let live = self.session.take().map(|s| (s, false));
        live.or_else(|| self.retiring.take().map(|s| (s, true)))
    }
    pub(crate) fn let_go(&mut self) {
        if let Some((s, _)) = self.give_session() {
            s.leave();
        }
    }

    // -------------------------------------------------------------- saving
    pub(crate) fn touch(&mut self) {
        self.unsaved = true;
    }
    /// Writes only after an edit has settled.
    pub(crate) fn save_if_needed(&mut self) {
        if !std::mem::take(&mut self.unsaved) {
            return;
        }
        let Some(p) = &self.path else { return };
        if let Err(e) = write(p, &self.to_json()) {
            self.note = Some(format!("Scenes not saved: {e}"));
        }
    }
    fn to_json(&self) -> Value {
        let scenes: Vec<_> = self
            .scenes
            .iter()
            .map(|s| {
                let rows: Vec<_> = s
                    .rows
                    .iter()
                    .map(|r| {
                        let l = &r.layer;
                        json!({"key": r.key, "kind": kind_name(l.kind), "name": r.name,
                        "last": r.hint, "url": r.url, "css": r.css, "webFps": r.web_fps,
                        "webW": l.browser_w, "webH": l.browser_h,
                        "visible": l.visible, "locked": l.locked, "cursor": l.capture_cursor,
                        "opacity": l.opacity, "x": l.pos_x, "y": l.pos_y, "scale": l.scale,
                        "crop": l.crop, "fit": match l.fit {
                            FitMode::Contain => "contain", FitMode::Cover => "cover",
                            FitMode::Fill => "fill" },
                        "text": l.text, "fontSize": l.font_size, "color": l.color, "bg": l.bg,
                        "loop": l.loop_media, "muted": l.muted, "playing": l.playing,
                        "scaleY": l.scale_y, "turn": l.rotation, "flipH": l.flip_h,
                        "flipV": l.flip_v, "sharp": l.sharp,
                        "blend": Blend::ALL.iter().position(|b| *b == l.blend),
                        "bright": l.brightness, "contrast": l.contrast,
                        "satur": l.saturation})
                    })
                    .collect();
                json!({"key": s.key, "name": s.name, "fadeMs": s.fade_ms, "sources": rows})
            })
            .collect();
        json!({"version": 1, "recorder": self.chosen, "current": self.scenes[self.current].key,
            "next": self.next, "scenes": scenes, "gains": self.gains, "filters": self.filters,
            "lastSound": self.last_audio, "lastMuted": self.last_muted,
            "window": self.window, "order": self.order})
    }
    fn restore(&mut self, v: &Value) -> Result<(), String> {
        let bad = || "the saved file is not valid".to_owned();
        if v["version"] != 1 {
            return Err(bad());
        }
        let list = v["scenes"].as_array().ok_or_else(bad)?;
        if list.is_empty() || list.len() > MAX_SCENES {
            return Err(bad());
        }
        let text = |v: &Value, max: usize| -> Result<String, String> {
            v.as_str()
                .filter(|s| s.len() <= max && !s.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(bad)
        };
        let mut keys = std::collections::HashSet::new();
        let mut scenes = vec![];
        for s in list {
            let key = s["key"].as_u64().ok_or_else(bad)?;
            let rows = s["sources"].as_array().ok_or_else(bad)?;
            if !keys.insert(key) || rows.len() > MAX_ROWS {
                return Err(bad());
            }
            let mut out = vec![];
            for r in rows {
                let key = r["key"].as_u64().ok_or_else(bad)?;
                if !keys.insert(key) {
                    return Err(bad());
                }
                let kind = KINDS
                    .into_iter()
                    .find(|k| r["kind"] == kind_name(*k))
                    .ok_or_else(bad)?;
                let num = |k: &str, lo: f32, hi: f32| -> Result<f32, String> {
                    r[k].as_f64()
                        .map(|n| (n as f32).clamp(lo, hi))
                        .ok_or_else(bad)
                };
                let flag = |k: &str| r[k].as_bool().ok_or_else(bad);
                let mut row = Row::new(key, kind);
                row.name = text(&r["name"], 200)?;
                row.hint = text(&r["last"], 32_768)?;
                row.url = text(&r["url"], 4096)?;
                row.css = text(&r["css"], 65_536)?;
                row.web_fps = num("webFps", 1.0, 30.0)? as u32;
                let l = &mut row.layer;
                l.browser_w = num("webW", 64.0, 1920.0)? as u32;
                l.browser_h = num("webH", 64.0, 1080.0)? as u32;
                (l.visible, l.locked) = (flag("visible")?, flag("locked")?);
                l.capture_cursor = flag("cursor")?;
                l.opacity = num("opacity", 0.0, 100.0)?;
                l.pos_x = num("x", -150.0, 150.0)?;
                l.pos_y = num("y", -150.0, 150.0)?;
                l.scale = num("scale", 1.0, 400.0)?;
                for i in 0..4 {
                    l.crop[i] = r["crop"][i]
                        .as_f64()
                        .map(|n| (n as f32).clamp(0.0, 90.0))
                        .ok_or_else(bad)?;
                }
                if l.crop[0] + l.crop[1] > 90.0 || l.crop[2] + l.crop[3] > 90.0 {
                    l.crop = [0.0; 4];
                }
                l.fit = match r["fit"].as_str() {
                    Some("cover") => FitMode::Cover,
                    Some("fill") => FitMode::Fill,
                    _ => FitMode::Contain,
                };
                l.text = text(&r["text"], 8000)?;
                l.font_size = num("fontSize", 8.0, 200.0)?;
                let c = parse_color(&text(&r["color"], 7)?);
                l.color = format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
                l.bg = flag("bg")?;
                l.loop_media = flag("loop")?;
                l.muted = flag("muted")?;
                l.playing = flag("playing")?;
                // Added later; a file without them keeps the plain look.
                let extra = |k: &str, lo: f32, hi: f32| {
                    let n = r[k].as_f64().filter(|n| n.is_finite());
                    n.map_or(0.0, |n| (n as f32).clamp(lo, hi))
                };
                l.scale_y = extra("scaleY", 0.0, 400.0);
                l.rotation = extra("turn", -360.0, 360.0);
                (l.flip_h, l.flip_v) = (r["flipH"] == true, r["flipV"] == true);
                l.sharp = r["sharp"] == true;
                l.blend = Blend::ALL
                    .get(r["blend"].as_u64().unwrap_or(0) as usize)
                    .copied()
                    .unwrap_or(Blend::Normal);
                l.brightness = extra("bright", -100.0, 100.0);
                l.contrast = extra("contrast", -100.0, 100.0);
                l.saturation = extra("satur", -100.0, 100.0);
                // A file is not a device: it is read only when a preview, replay
                // or recording is started by the person.
                if matches!(kind, Kind::Image | Kind::Media) && Path::new(&row.hint).is_file() {
                    row.source = Some(Source::File(PathBuf::from(&row.hint)));
                }
                out.push(row);
            }
            scenes.push(SceneRow {
                key,
                name: text(&s["name"], 200)?,
                fade_ms: match s["fadeMs"].as_u64() {
                    None => None,
                    Some(n @ 50..=1000) => Some(n as u32),
                    Some(_) => return Err(bad()),
                },
                rows: out,
            });
        }
        let next = v["next"].as_u64().ok_or_else(bad)?;
        self.next = next.max(keys.iter().max().unwrap() + 1);
        self.current = scenes
            .iter()
            .position(|s| v["current"] == s.key)
            .unwrap_or(0);
        self.scenes = scenes;
        self.chosen = v["recorder"] == true;
        if let Some(g) = v["gains"].as_object() {
            for (k, n) in g.iter().take(64) {
                if let Some(n) = n.as_f64() {
                    self.gains.insert(k.clone(), (n as f32).clamp(-60.0, 12.0));
                }
            }
        }
        self.filters = (v["filters"].as_object().into_iter().flatten().take(64))
            .filter_map(|(k, n)| Some((k.clone(), n.as_u64().filter(|n| *n > 0)?.min(2) as u8)))
            .collect();
        let at = |i: usize| v["window"][i].as_f64().map(|n| n as f32);
        self.window = match (at(0), at(1), at(2), at(3)) {
            (Some(x), Some(y), Some(w), Some(h)) => Some([
                x.clamp(-32_000.0, 32_000.0),
                y.clamp(-32_000.0, 32_000.0),
                w.clamp(720.0, 16_000.0),
                h.clamp(550.0, 16_000.0),
            ]),
            _ => None,
        };
        self.order = v["order"].as_u64().unwrap_or(0).min(3) as u8;
        self.last_muted = (v["lastMuted"].as_array().into_iter().flatten())
            .filter_map(|m| m.as_str().map(str::to_owned))
            .take(8)
            .collect();
        self.last_audio.clear();
        for a in v["lastSound"].as_array().into_iter().flatten().take(8) {
            self.last_audio
                .push((text(&a[0], 16_384)?, text(&a[1], 1024)?, text(&a[2], 200)?));
        }
        Ok(())
    }
}
/// Test builds only: made-up speech, so that no real device is needed to see the meters.
#[cfg(feature = "ui-script")]
fn fake_level(device: &str) -> Option<rt::Level> {
    static START: std::sync::LazyLock<Option<Instant>> = std::sync::LazyLock::new(|| {
        std::env::var_os("REPLAY_STUDIO_FAKE_SOUND").map(|_| Instant::now())
    });
    let t = (*START)?.elapsed().as_secs_f32() + device.len() as f32;
    let words = ((t * 5.0).sin() * (t * 1.3).sin()).max(0.0);
    let db = if words > 0.05 { -38.0 + 34.0 * words } else { -60.0 };
    Some(rt::Level {
        db,
        hold: db,
        sides: [db, db - 2.0],
        clip: false,
        lost: device.ends_with("Stream"),
    })
}
/// Test builds only: when each preview picture arrived, in milliseconds.
#[cfg(feature = "ui-script")]
fn count_frame() {
    use std::io::Write;
    static LOG: std::sync::LazyLock<Option<(Instant, std::sync::Mutex<std::fs::File>)>> =
        std::sync::LazyLock::new(|| {
            let f = std::fs::File::create(std::env::var_os("REPLAY_STUDIO_FRAME_LOG")?).ok()?;
            Some((Instant::now(), std::sync::Mutex::new(f)))
        });
    if let Some((t, f)) = &*LOG {
        let _ = writeln!(f.lock().unwrap(), "{:.1}", t.elapsed().as_secs_f64() * 1000.0);
    }
}
pub(crate) fn list_windows(qa: Option<&str>) -> Vec<WindowTarget> {
    // A test copy must never see a real game.
    #[cfg(feature = "ui-script")]
    let only = std::env::var("REPLAY_STUDIO_ONLY").ok();
    #[cfg(feature = "ui-script")]
    let qa = qa.or(only.as_deref());
    window_targets::list()
        .into_iter()
        .filter(|w| qa.is_none_or(|q| w.title == q))
        .collect()
}
pub(crate) fn display_label(d: &DisplayTarget) -> String {
    let name = d.device_name.trim_start_matches(r"\\.\");
    let r = &d.rect;
    let main = if r.left == 0 && r.top == 0 {
        ", main"
    } else {
        ""
    };
    format!("{name} ({} x {}{main})", r.right - r.left, r.bottom - r.top)
}
pub(crate) fn parse_color(s: &str) -> [u8; 3] {
    let at = |i: usize| {
        s.get(i..i + 2)
            .and_then(|h| u8::from_str_radix(h, 16).ok())
            .unwrap_or(255)
    };
    [at(1), at(3), at(5)]
}
/// Whether this copy of the app understands a saved scenes file.
pub(crate) fn readable(p: &Path) -> io::Result<()> {
    match read(p)? {
        Some(v) => Studio::new(None).restore(&v).map_err(io::Error::other),
        None => Ok(()),
    }
}
fn read(p: &Path) -> io::Result<Option<Value>> {
    match std::fs::metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(m) if m.len() > MAX_FILE => return Err(io::Error::other("the file is too large")),
        Ok(_) => (),
    }
    serde_json::from_slice(&std::fs::read(p)?)
        .map(Some)
        .map_err(io::Error::other)
}
fn write(p: &Path, v: &Value) -> io::Result<()> {
    let tmp = p.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(v).map_err(io::Error::other)?)?;
    std::fs::rename(&tmp, p).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_scenes_restore_layout_but_no_device() {
        let mut s = Studio::new(None);
        s.add(Kind::Camera, None);
        s.scenes[0].rows[0].hint = "Some camera".into();
        s.scenes[0].rows[0].layer.pos_x = 25.0;
        s.add(Kind::Text, None);
        s.scenes[0].rows[0].layer.rotation = 90.0;
        s.scenes[0].rows[0].layer.blend = Blend::Screen;
        s.add(Kind::Pad, None);
        s.scenes[0].rows[0].layer.text = "playstation pic-middle=C:/a%20b.gif fit-middle=1.5,0,0,0".into();
        s.new_scene("Second", true).unwrap();
        s.scenes[1].fade_ms = Some(500);
        assert!(s.new_scene("second", false).is_err());
        let v = s.to_json();
        let mut t = Studio::new(None);
        t.restore(&v).unwrap();
        assert_eq!(t.to_json(), v);
        assert_eq!(t.scenes.len(), 2);
        assert!(t.scenes[0].rows[0].source.is_none());
        assert!(t.scenes[0].rows[1].source.is_some());
        assert!(t.scenes[0].rows[2].source.is_some());
        assert_eq!(t.scenes[0].rows[0].layer.text, s.scenes[0].rows[0].layer.text);
        assert!(t.session.is_none());
        let mut bad = v.clone();
        bad["scenes"][0]["sources"][0]["key"] = json!(1);
        assert!(Studio::new(None).restore(&bad).is_err());
    }
    #[test]
    fn a_damaged_file_is_kept() {
        let p = std::env::temp_dir().join(format!("replay-scenes-{}.json", std::process::id()));
        std::fs::write(&p, b"{not json").unwrap();
        let mut s = Studio::new(Some(p.clone()));
        assert!(s.note.is_some());
        s.touch();
        s.save_if_needed();
        assert_eq!(std::fs::read(&p).unwrap(), b"{not json");
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn locked_sources_do_not_move() {
        let mut s = Studio::new(None);
        s.add(Kind::Text, None);
        s.scenes[0].rows[0].layer.pos_x = 30.0;
        s.act("src:lock");
        s.act("src:reset");
        assert_eq!(s.scenes[0].rows[0].layer.pos_x, 30.0);
        s.act("src:lock");
        s.act("src:reset");
        assert_eq!(s.scenes[0].rows[0].layer.pos_x, 0.0);
    }

    #[test]
    fn shapes_survive_the_recorder_units() {
        let canvas = vec2(1920.0, 1080.0);
        let mut l = Layer::new("", Kind::Game);
        // A 4:3 picture is fitted inside the full box.
        let s = Shape::of(&l, Some((640, 480)), canvas);
        assert_eq!(s.size, vec2(1440.0, 1080.0));
        let mut t = s;
        t.size = vec2(300.0, 500.0); // stretched freely
        t.at = pos2(200.0, 900.0);
        t.rot = 30.0;
        t.crop = [0.1, 0.2, 0.0, 0.3];
        t.put(&mut l, Some((640, 480)), canvas);
        assert_eq!(l.fit, FitMode::Fill);
        let back = Shape::of(&l, Some((640, 480)), canvas);
        assert!((back.size - t.size).length() < 0.1 && (back.at - t.at).length() < 0.1);
        assert!(
            back.crop
                .iter()
                .zip(t.crop)
                .all(|(a, b)| (a - b).abs() < 1e-4)
        );
        // Its own proportions again: the picture is fitted, never distorted.
        t.size = vec2(400.0, 300.0);
        t.put(&mut l, Some((640, 480)), canvas);
        assert_eq!(l.fit, FitMode::Contain);
    }
    #[test]
    fn fit_and_undo() {
        let mut s = Studio::new(None);
        s.add(Kind::Game, None);
        s.scenes[0].rows[0].layer.crop = [50.0, 0.0, 0.0, 0.0];
        s.act("src:fit");
        let seen = s.shape(&s.scenes[0].rows[0]).bounds();
        assert!((seen.center() - pos2(960.0, 540.0)).length() < 1.0);
        assert!((seen.height() - 1080.0).abs() < 1.0);
        s.act("turn:right");
        assert_eq!(s.scenes[0].rows[0].layer.rotation, 90.0);
        s.step(true);
        assert_eq!(s.scenes[0].rows[0].layer.rotation, 0.0);
        s.step(false);
        assert_eq!(s.scenes[0].rows[0].layer.rotation, 90.0);
        s.remove_picked();
        assert!(s.scenes[0].rows.is_empty());
        s.step(true);
        assert_eq!(s.scenes[0].rows.len(), 1);
    }
}
