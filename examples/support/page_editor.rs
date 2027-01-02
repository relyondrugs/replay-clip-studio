//! The clip editor. Every track, picture and sound, keeps its own list of parts.
use super::*;
use clip_edit::{Cut, FILM, Lane, MAX_PARTS};
use clip_player::Player;
use replay_clip_core::clip_layers::{Extra, Parts};
use replay_clip_core::clip_style::{Frame, Look as Tint, Shape};
use selected_clip_preview::{Cursor, Deck};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[path = "editor_layers.rs"]
mod layers;
use layers::{Grab, Pick, Slide, Things};

const GAP: u64 = 100;
const RULER: f32 = 20.0;
const ROW: f32 = 40.0;
const VIDEO_ROW: f32 = 48.0;
const TOOLS: f32 = 52.0;
const PART: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x30);
const LANE: Color32 = Color32::from_rgb(0x19, 0x19, 0x1b);
/// One for each sound track. None is close to the orange of what is selected.
const WAVES: [Color32; 8] = [
    Color32::from_rgb(0x6e, 0xa8, 0xff), // blue: game
    Color32::from_rgb(0x5c, 0xcf, 0x8a), // green: microphone
    Color32::from_rgb(0xb5, 0x90, 0xff), // violet: chat
    Color32::from_rgb(0xf0, 0xcb, 0x62), // yellow: media
    Color32::from_rgb(0xf2, 0x8c, 0xb8), // pink
    Color32::from_rgb(0x4c, 0xc9, 0xd1), // teal
    Color32::from_rgb(0xb6, 0xd3, 0x56), // lime
    Color32::from_rgb(0xc9, 0xc9, 0xcb), // gray
];
const EDGE: Color32 = Color32::from_rgb(0x6b, 0x6b, 0x70);

#[derive(Clone, PartialEq, Debug)]
struct Track {
    name: String,
    /// `None` is the picture.
    stream: Option<u32>,
    vol: f32,
    muted: bool,
    parts: Vec<[u64; 2]>,
    /// Percent for each part. Only the picture's count; the sound follows them.
    speed: Vec<u16>,
    /// Only used on the picture. Kept here so undo covers it too.
    style: Style,
    extra: Extra,
}
/// Colour and shape of the whole clip.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Style {
    look: Tint,
    strength: f32,
    frame: Frame,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            look: Tint::None,
            strength: 1.0,
            frame: Frame::default(),
        }
    }
}
const SPEEDS: [u16; 9] = [25, 50, 75, 100, 125, 150, 200, 300, 400];
fn speed_name(v: u16) -> String {
    format!("{}x", f32::from(v) / 100.0)
}
const SHAPES: [(Shape, &str); 4] = [
    (Shape::Same, "Original"),
    (Shape::Wide, "Wide"),
    (Shape::Tall, "Vertical"),
    (Shape::Square, "Square"),
];
impl Track {
    fn set_parts(&mut self, parts: Vec<[u64; 2]>) {
        self.speed = vec![100; parts.len()];
        self.parts = parts;
    }
    /// Parts that touch and run equally fast play as one, which needs fewer open files.
    fn joined(&self) -> (Vec<[u64; 2]>, Vec<u16>) {
        let (mut parts, mut speed): (Vec<[u64; 2]>, Vec<u16>) = (vec![], vec![]);
        for (p, s) in self.parts.iter().zip(&self.speed) {
            match parts.last_mut() {
                Some(l) if l[1] == p[0] && speed.last() == Some(s) => l[1] = p[1],
                _ => {
                    parts.push(*p);
                    speed.push(*s);
                }
            }
        }
        (parts, speed)
    }
    fn tall(&self) -> f32 {
        if self.stream.is_none() {
            VIDEO_ROW
        } else {
            ROW
        }
    }
    fn at(&self, x: u64) -> Option<usize> {
        self.parts.iter().position(|[a, b]| (*a..=*b).contains(&x))
    }
    /// Moves one edge, never past its neighbours and never closer than 0.1 s.
    fn set_edge(&mut self, part: usize, end: bool, x: u64, duration: u64) {
        let lo = if part == 0 {
            0
        } else {
            self.parts[part - 1][1]
        };
        let hi = self.parts.get(part + 1).map_or(duration, |n| n[0]);
        let g = &mut self.parts[part];
        if end {
            g[1] = x.clamp((g[0] + GAP).min(hi), hi);
        } else {
            g[0] = x.clamp(lo, g[1].saturating_sub(GAP).max(lo));
        }
    }
    /// Start here or End here: the part under the line, else the nearest one it
    /// can still belong to.
    fn edge_here(&mut self, end: bool, x: u64, duration: u64) {
        let part = self.at(x).unwrap_or_else(|| {
            if end {
                self.parts.iter().rposition(|p| p[1] <= x).unwrap_or(0)
            } else {
                self.parts
                    .iter()
                    .position(|p| p[0] >= x)
                    .unwrap_or(self.parts.len() - 1)
            }
        });
        self.set_edge(part, end, x, duration);
    }
    fn split(&mut self, x: u64) -> bool {
        let inside = |p: &[u64; 2]| x >= p[0] + GAP && x + GAP <= p[1];
        let Some(i) = self.parts.iter().position(inside) else {
            return false;
        };
        let end = std::mem::replace(&mut self.parts[i][1], x);
        self.parts.insert(i + 1, [x, end]);
        self.speed.insert(i + 1, self.speed[i]);
        true
    }
}
enum Media {
    Film(Vec<u8>),
    Wave(u32, Vec<u8>),
}
struct EdgeDrag {
    end: bool,
    /// Track and part of every edge that moves along.
    items: Vec<(usize, usize)>,
    snapped: Option<u64>,
}
/// What the column at the right shows.
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Video,
    Sound,
    Add,
    Details,
}
struct SaveAs {
    separate: bool,
    /// Megabytes the file must stay under; 0 is full quality.
    under: u64,
}
struct Playing {
    player: Player,
    /// Where in the result this player began, and what it plays.
    from: u64,
    cut: Cut,
    size: [usize; 2],
}
pub(crate) struct Editor {
    pub(crate) path: PathBuf,
    pub(crate) cursor: Cursor,
    pub(crate) full: bool,
    show_tracks: bool,
    tab: Tab,
    /// The last choice the column was opened for.
    seen: Option<Pick>,
    probe: Option<ClipProbe>,
    info: Option<clip_inspect::ClipInfo>,
    file: FileMark,
    error: Option<String>,
    duration: u64,
    fps: f64,
    tracks: Vec<Track>,
    track: usize,
    part: usize,
    zoom: f32,
    scroll: f32,
    undo: Vec<Vec<Track>>,
    redo: Vec<Vec<Track>>,
    /// The tracks before the drag or slider move that is still going on.
    before: Option<Vec<Track>>,
    drag: Option<EdgeDrag>,
    scrubbing: bool,
    playing: bool,
    player: Option<Playing>,
    film: Option<egui::TextureHandle>,
    waves: HashMap<u32, Vec<u8>>,
    media: Option<Receiver<Media>>,
    stop: Arc<AtomicBool>,
    marks: Vec<u64>,
    save: Option<SaveAs>,
    note: Option<String>,
    /// The sources of this clip that can still be moved.
    parts: Option<Arc<Parts>>,
    /// What is chosen on the picture or under the tracks; else a part of a track is.
    pick: Option<Pick>,
    grab: Option<Grab>,
    slide: Option<Slide>,
    things: Things,
}
/// An edit that was left without saving, for as long as the window is open.
struct Kept {
    path: PathBuf,
    file: FileMark,
    tracks: Vec<Track>,
    undo: Vec<Vec<Track>>,
}
type FileMark = Option<(u64, std::time::SystemTime)>;
/// Changes whenever the file is written again, so an old edit never lands on it.
fn mark_of(path: &Path) -> FileMark {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}
thread_local! {
    static KEPT: std::cell::RefCell<Vec<Kept>> = const { std::cell::RefCell::new(vec![]) };
}
impl Drop for Editor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.file.is_none() || self.tracks.is_empty() {
            return;
        }
        if let Some(b) = self.before.take() {
            self.commit(b);
        }
        let kept = Kept {
            path: std::mem::take(&mut self.path),
            file: self.file,
            tracks: std::mem::take(&mut self.tracks),
            undo: std::mem::take(&mut self.undo),
        };
        // Not reachable only while the app itself is closing.
        let _ = KEPT.try_with(|k| {
            let mut k = k.borrow_mut();
            k.retain(|k| k.path != kept.path);
            if !kept.undo.is_empty() {
                k.push(kept);
            }
            if k.len() > 20 {
                k.remove(0);
            }
        });
    }
}
impl Editor {
    pub(crate) fn play(&mut self) {
        self.playing = true;
    }
    pub(crate) fn open(path: PathBuf, store: &Path, ctx: egui::Context) -> Self {
        let probe = inspect_selection(path.clone(), store.to_owned(), true, None, ctx);
        Self {
            marks: bookmarks::of(&path),
            path,
            cursor: Cursor::default(),
            full: false,
            show_tracks: true,
            tab: Tab::Video,
            seen: None,
            probe: Some(probe),
            info: None,
            file: None,
            error: None,
            duration: 0,
            fps: 60.0,
            tracks: vec![],
            track: 0,
            part: 0,
            zoom: 1.0,
            scroll: 0.0,
            undo: vec![],
            redo: vec![],
            before: None,
            drag: None,
            scrubbing: false,
            playing: false,
            player: None,
            film: None,
            waves: HashMap::new(),
            media: None,
            stop: Default::default(),
            save: None,
            note: None,
            parts: None,
            pick: None,
            grab: None,
            slide: None,
            things: Default::default(),
        }
    }
    pub(crate) fn dialog_open(&self) -> bool {
        self.save.is_some()
    }
    pub(crate) fn set_full(&mut self, on: bool) {
        self.full = on;
        self.show_tracks = !on;
    }
    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.probe {
            match rx.try_recv() {
                Ok(Ok((info, stems))) => {
                    self.probe = None;
                    self.loaded(info, &stems, ctx);
                }
                Ok(Err(e)) => {
                    self.probe = None;
                    self.error = Some(format!("This clip could not be read: {e}"));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.probe = None;
                    self.error = Some("This clip could not be read".into());
                }
                Err(_) => (),
            }
        }
        while let Some(m) = self.media.as_ref().and_then(|r| r.try_recv().ok()) {
            match m {
                Media::Wave(s, points) => {
                    self.waves.insert(s, points);
                }
                Media::Film(px) => {
                    let img =
                        egui::ColorImage::from_rgba_unmultiplied([FILM.0 * FILM.1, FILM.2], &px);
                    self.film = Some(ctx.load_texture("film", img, egui::TextureOptions::LINEAR));
                }
            }
        }
    }
    fn loaded(
        &mut self,
        info: clip_inspect::ClipInfo,
        stems: &[clip_provenance::Stem],
        ctx: &egui::Context,
    ) {
        if !info.editor_ready() {
            self.error = Some("This file has no video that can be edited".into());
            return;
        }
        self.duration = info.duration_ms.unwrap_or(0);
        self.fps = info
            .video
            .as_ref()
            .and_then(|v| v.fps_ratio)
            .map_or(60.0, |(a, b)| f64::from(a) / f64::from(b.max(1)))
            .clamp(1.0, 240.0);
        self.tracks = tracks_of(&info, stems, self.duration);
        self.file = mark_of(&self.path);
        self.parts = (info.video.as_ref())
            .and_then(|v| Parts::of(&self.path)?.sized([v.width, v.height]));
        let kept = KEPT.with(|k| {
            let mut k = k.borrow_mut();
            let i = k.iter().position(|k| k.path == self.path)?;
            Some(k.remove(i))
        });
        if let Some(k) = kept.filter(|k| {
            k.file == self.file
                && k.file.is_some()
                && k.tracks.len() == self.tracks.len()
                && (k.tracks.iter().zip(&self.tracks)).all(|(a, b)| a.stream == b.stream)
        }) && (self.parts.is_some() || k.tracks[0].extra.moved.is_empty())
        {
            (self.tracks, self.undo) = (k.tracks, k.undo);
            self.cursor.move_to(self.tracks[0].parts[0][0]);
            self.note = Some("Your last edit of this clip is still here".into());
        }
        self.info = Some(info);
        // One worker, one file at a time, so opening a clip stays light.
        let (tx, rx) = std::sync::mpsc::channel();
        self.media = Some(rx);
        let (path, stop, ctx) = (self.path.clone(), self.stop.clone(), ctx.clone());
        let duration = self.duration;
        let streams: Vec<u32> = self.tracks.iter().filter_map(|t| t.stream).collect();
        std::thread::spawn(move || {
            let send = |m| {
                let ok = tx.send(m).is_ok();
                ctx.request_repaint();
                ok && !stop.load(Ordering::Acquire)
            };
            for s in streams {
                if let Ok(w) = clip_edit::waveform(&path, s, duration, &stop)
                    && !send(Media::Wave(s, w))
                {
                    return;
                }
            }
            if !stop.load(Ordering::Acquire) {
                // A missing strip only leaves the track plain.
                let _ = clip_edit::film(&path, duration, |px| send(Media::Film(px.to_vec())));
            }
        });
    }
    fn cut(&self) -> Cut {
        let (video, speed) = self.tracks[0].joined();
        let style = self.tracks[0].style;
        Cut {
            video,
            speed,
            frame: style.frame,
            look: style.look,
            strength: style.strength,
            lanes: self.tracks[1..]
                .iter()
                .filter(|t| !t.muted && t.vol > 0.0)
                .map(|t| Lane {
                    stream: t.stream.unwrap(),
                    keep: t.joined().0,
                    gain: t.vol,
                })
                .collect(),
            extra: self.tracks[0].extra.clone(),
            parts: self.parts.clone(),
            ..Default::default()
        }
    }
    /// What the player needs. The shape and everything on top are drawn here and can
    /// change while it plays.
    fn heard(&self) -> Cut {
        let mut cut = self.cut();
        cut.frame = Frame::default();
        cut.extra.added.clear();
        for m in &mut cut.extra.moved {
            if let Some(p) = &mut m.to {
                *p = layers::MIDDLE;
            }
        }
        cut
    }
    fn style(&self) -> Style {
        self.tracks.first().map_or(Style::default(), |t| t.style)
    }
    /// The part of the picture that Speed is about: the chosen one, else the one under
    /// the line.
    fn video_part(&self) -> usize {
        let here = self.tracks[0].at(self.cursor.at());
        let chosen = (self.track == 0).then_some(self.part);
        chosen.or(here).unwrap_or(0).min(self.tracks[0].parts.len() - 1)
    }
    fn set_speed(&mut self, part: Option<usize>, v: u16) {
        self.change(|e| {
            for (i, s) in e.tracks[0].speed.iter_mut().enumerate() {
                if part.is_none_or(|p| p == i) {
                    *s = v;
                }
            }
        });
    }
    /// A change that goes on while the pointer is down; one step to undo.
    fn restyle(&mut self, f: impl FnOnce(&mut Style)) {
        let before = self.tracks.clone();
        f(&mut self.tracks[0].style);
        if self.before.is_none() && before != self.tracks {
            self.before = Some(before);
        }
    }
    fn commit(&mut self, before: Vec<Track>) {
        if before != self.tracks {
            self.undo.push(before);
            if self.undo.len() > 80 {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
    }
    fn change(&mut self, f: impl FnOnce(&mut Self)) {
        let before = self.tracks.clone();
        f(self);
        self.commit(before);
    }
    pub(crate) fn step(&mut self, back: bool) {
        let (from, to) = match back {
            true => (&mut self.undo, &mut self.redo),
            false => (&mut self.redo, &mut self.undo),
        };
        if let Some(t) = from.pop() {
            to.push(std::mem::replace(&mut self.tracks, t));
            self.part = 0;
        }
    }
    fn picked(&self, together: bool) -> Vec<usize> {
        if together {
            (0..self.tracks.len()).collect()
        } else {
            vec![self.track]
        }
    }
    fn act(&mut self, id: &str, together: bool) {
        if self.tracks.is_empty() {
            return;
        }
        let x = self.cursor.at();
        match id {
            "ed:play" => self.playing = !self.playing,
            "ed:in" | "ed:out" => {
                let d = self.duration;
                self.change(|e| {
                    for i in e.picked(together) {
                        e.tracks[i].edge_here(id == "ed:out", x, d);
                    }
                });
            }
            "ed:back" | "ed:next" => {
                self.playing = false;
                self.player = None;
                let n = (x as f64 * self.fps / 1000.0).round();
                let n = if id == "ed:back" { n - 1.0 } else { n + 1.0 };
                let ms = (n.max(0.0) * 1000.0 / self.fps).round() as u64;
                self.cursor.move_to(ms.min(self.duration));
            }
            "jump:back" | "jump:next" | "jump:home" | "jump:end" => {
                self.player = None; // playback goes on from the new place
                let parts = &self.tracks[0].parts;
                self.cursor.move_to(match id {
                    "jump:back" => x.saturating_sub(1000),
                    "jump:next" => (x + 1000).min(self.duration),
                    "jump:home" => parts[0][0],
                    _ => parts[parts.len() - 1][1],
                });
            }
            "ed:split" => {
                if self.tracks.iter().any(|t| t.parts.len() >= MAX_PARTS) {
                    self.note = Some(format!("A track can have {MAX_PARTS} parts"));
                    return;
                }
                let mut any = false;
                self.change(|e| {
                    for i in e.picked(together) {
                        any |= e.tracks[i].split(x);
                    }
                });
                if any {
                    let t = &self.tracks[self.track];
                    self.part = t.parts.iter().position(|p| p[0] == x).unwrap_or(0);
                } else {
                    self.note = Some("Move the white line inside a part first".into());
                }
            }
            "ed:remove" if self.pick.is_some() => self.take_out(),
            "ed:remove" => {
                let t = &self.tracks[self.track];
                if t.parts.len() < 2 {
                    self.note = Some(match t.stream {
                        None => "The video needs at least one part".into(),
                        Some(_) => "Mute the track to take it out".into(),
                    });
                    return;
                }
                self.change(|e| {
                    let t = &mut e.tracks[e.track];
                    let i = e.part.min(t.parts.len() - 1);
                    t.parts.remove(i);
                    t.speed.remove(i);
                    e.part = 0;
                });
            }
            "ed:export" => {
                self.playing = false;
                self.save = Some(SaveAs {
                    separate: false,
                    under: 0,
                });
            }
            _ => (),
        }
    }
    /// Keeps the player in step with the edit, and the shown picture with the line.
    fn run(&mut self, ctx: &egui::Context, deck: &mut Deck, tall: f32) {
        let Some(v) = self.info.as_ref().and_then(|i| i.video.clone()) else {
            return;
        };
        // As sharp as the space it is shown in, and no more work than that.
        let most = match tall {
            t if t > 760.0 => [1920, 1080],
            t if t > 560.0 => [1280, 720],
            _ => [960, 540],
        };
        let size = fit([v.width, v.height], most);
        let style = self.style();
        self.cursor.tint(ctx, style.look, style.strength);
        let moved = self.tracks.first().map_or(&[][..], |t| &t.extra.moved);
        self.cursor.rearrange(ctx, self.parts.as_ref(), moved);
        if !self.playing || self.scrubbing {
            self.player = None;
            self.cursor
                .show_here(ctx, deck, &self.path, self.duration, size);
            self.cursor.get_second(ctx);
            return;
        }
        let (parts, speed) = self.tracks[0].joined();
        // A finished edit restarts playback from the same picture.
        if !ctx.input(|i| i.pointer.any_down())
            && self
                .player
                .as_ref()
                .is_some_and(|p| p.cut != self.heard() || p.size != size)
        {
            self.player = None;
        }
        if self.player.as_mut().is_some_and(|p| p.player.finished()) {
            self.player = None;
            self.cursor.move_to(parts[0][0]);
        }
        if self.player.is_none() {
            deck.cancel();
            let cut = self.heard();
            let mut from = to_result(&parts, &speed, self.cursor.at());
            if from + 40 >= cut.length_ms() {
                from = 0;
            }
            let wake = ctx.clone();
            let fps = self.fps.round().clamp(1.0, 60.0) as u64;
            match Player::start(&self.path, &cut.from(from), size, fps, move || {
                wake.request_repaint()
            }) {
                Ok(player) => {
                    self.player = Some(Playing {
                        player,
                        from,
                        cut,
                        size,
                    })
                }
                Err(e) => {
                    self.playing = false;
                    self.note = Some(format!("Playback did not start: {e}"));
                    return;
                }
            }
        }
        let p = self.player.as_mut().unwrap();
        if let Some(px) = p.player.frame() {
            let at = to_source(&p.cut.video, &p.cut.speed, p.from + p.player.at());
            #[cfg(feature = "ui-script")]
            if let Some(f) = std::env::var_os("REPLAY_STUDIO_PLAY_LOG") {
                use std::io::Write;
                static T: std::sync::LazyLock<std::time::Instant> =
                    std::sync::LazyLock::new(std::time::Instant::now);
                let f = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(f);
                let t = T.elapsed().as_secs_f64() * 1000.0;
                let _ = writeln!(f.unwrap(), "{t:.2} {at} {}", p.size[1]);
            }
            self.cursor.play_frame(ctx, at, p.size, px);
            self.cursor.move_to(at);
        }
        // Wake for the next picture, not in between. egui takes one picture's time (at
        // 60 a second) off this wait. The long one only notices the end.
        let wait = match p.player.next_in() {
            Some(t) => t + Duration::from_micros(16_700),
            None => Duration::from_millis(60),
        };
        ctx.request_repaint_after(wait);
    }
}
/// Position in the finished clip. Inside a gap this is where the next part starts.
fn to_result(parts: &[[u64; 2]], speed: &[u16], x: u64) -> u64 {
    let each = parts.iter().zip(speed);
    each.map(|([a, b], s)| (x.clamp(*a, *b) - a) * 100 / u64::from(*s))
        .sum()
}
fn to_source(parts: &[[u64; 2]], speed: &[u16], mut t: u64) -> u64 {
    for ([a, b], s) in parts.iter().zip(speed) {
        let long = (b - a) * 100 / u64::from(*s);
        if t < long {
            return a + t * u64::from(*s) / 100;
        }
        t -= long;
    }
    parts.last().map_or(0, |p| p[1])
}
/// The largest even size with the video's own shape inside `most`.
fn fit(video: [u32; 2], most: [usize; 2]) -> [usize; 2] {
    let [w, h] = video.map(|n| f64::from(n.max(1)));
    let k = (most[0] as f64 / w).min(most[1] as f64 / h).min(1.0);
    [w * k, h * k].map(|n| ((n / 2.0).round() as usize * 2).max(16))
}
/// Separate tracks when the clip has them; the mix only when it is all there is.
fn tracks_of(
    info: &clip_inspect::ClipInfo,
    stems: &[clip_provenance::Stem],
    duration: u64,
) -> Vec<Track> {
    let track = |name: String, stream| Track {
        name,
        stream,
        vol: 1.0,
        muted: false,
        parts: vec![[0, duration]],
        speed: vec![100],
        style: Style::default(),
        extra: Extra::default(),
    };
    let mut out = vec![track("Video".into(), None)];
    let label = |i: usize, a: &clip_inspect::AudioStream| {
        let l = a.label.trim();
        if clip_inspect::no_name(l) {
            match i {
                _ if info.audio.len() == 1 => "Sound".into(),
                0 => "Main sound".into(),
                1 => "Extra sound".into(),
                _ => format!("Extra sound {i}"),
            }
        } else {
            l.to_owned()
        }
    };
    if !stems.is_empty() {
        for s in stems {
            let own = info
                .audio
                .iter()
                .find(|a| a.index == s.index)
                .map(|a| a.label.trim());
            let name = own.filter(|l| !clip_inspect::no_name(l));
            out.push(track(
                name.unwrap_or(s.role.label()).to_owned(),
                Some(s.index),
            ));
        }
        return out;
    }
    let has_mix = info.audio.iter().any(|a| a.labeled_mix);
    for (i, a) in info.audio.iter().enumerate() {
        if a.labeled_mix && info.audio.len() > 1 {
            continue;
        }
        let mut t = track(label(i, a), Some(a.index));
        // Without labels the first track is usually a mix of the others, so playing
        // all of them would double the sound.
        t.muted = !has_mix && i > 0;
        out.push(t);
    }
    out
}
/// The same kind of sound has the same color in every clip, and no two tracks of one
/// clip share a color while there are enough.
fn wave_colors(tracks: &[Track]) -> Vec<Color32> {
    let mut used = [false; WAVES.len()];
    let mut out: Vec<Option<usize>> = (tracks.iter())
        .map(|t| {
            let want = match track_icon(t) {
                "pad" => 0,
                "mic" => 1,
                "chat" => 2,
                "music" => 3,
                _ => return None,
            };
            (!std::mem::replace(&mut used[want], true)).then_some(want)
        })
        .collect();
    for (n, slot) in out.iter_mut().enumerate() {
        if slot.is_none() && tracks[n].stream.is_some() {
            let free = used.iter().position(|u| !u).unwrap_or(n % WAVES.len());
            used[free] = true;
            *slot = Some(free);
        }
    }
    out.into_iter().map(|n| n.map_or(MUTED, |n| WAVES[n])).collect()
}
fn track_icon(t: &Track) -> &'static str {
    let n = t.name.to_lowercase();
    match t.stream {
        None => "cap",
        _ if n.contains("mic") => "mic",
        _ if n.contains("chat") || n.contains("voice") || n.contains("discord") => "chat",
        _ if n.contains("media") || n.contains("music") => "music",
        _ if n.contains("game") => "pad",
        _ => "vol",
    }
}

impl App {
    pub(crate) fn editor_keys(&mut self, ctx: &egui::Context) {
        for id in [
            "ed:play",
            "ed:in",
            "ed:out",
            "ed:back",
            "ed:next",
            "ed:split",
            "ed:export",
        ] {
            if self.pressed(ctx, id) {
                self.edit_action(id);
            }
        }
        if self.pressed(ctx, "ed:full") {
            let on = self.editor.as_ref().is_some_and(|e| !e.full);
            self.set_full(ctx, on);
        }
        if Self::typing(ctx) || self.editor.as_ref().is_some_and(Editor::dialog_open) {
            return;
        }
        for (key, id) in [
            (egui::Key::Delete, "ed:remove"),
            (egui::Key::ArrowLeft, "jump:back"),
            (egui::Key::ArrowRight, "jump:next"),
            (egui::Key::Home, "jump:home"),
            (egui::Key::End, "jump:end"),
        ] {
            if ctx.input_mut(|i| i.consume_key(Default::default(), key)) {
                self.edit_action(id);
            }
        }
    }
    fn edit_action(&mut self, id: &str) {
        let together = self.extras.trim_together;
        if let Some(e) = &mut self.editor {
            e.act(id, together);
        }
    }
    pub(crate) fn edit_page(&mut self, ui: &mut Ui) {
        // Taken out so its parts can be drawn while the app is asked for things.
        let Some(mut e) = self.editor.take() else {
            self.go(View::Library);
            return;
        };
        let ctx = ui.ctx().clone();
        e.poll(&ctx);
        let area = ui.max_rect();
        let rows = e
            .tracks
            .iter()
            .map(|t| t.tall() + 4.0)
            .sum::<f32>()
            .max(VIDEO_ROW + 4.0)
            + e.extra_rows() as f32 * (layers::ROW + 4.0)
            + RULER
            + 8.0;
        let below = if e.show_tracks {
            rows.min(area.height() * 0.4)
        } else {
            20.0
        };
        let (top, tools) = area.split_top_bottom_at_y(area.bottom() - below - TOOLS);
        let (tools, lanes) = tools.split_top_bottom_at_y(tools.top() + TOOLS);
        let side = match ctx.content_rect().width() {
            _ if e.full => 0.0,
            w if w >= 1000.0 => 320.0,
            _ => 272.0,
        };
        let (video, panel) = top.split_left_right_at_x(top.right() - side);
        let tall = video.height().min(video.width() * 9.0 / 16.0)
            * ctx.pixels_per_point()
            * e.style().frame.zoom;
        e.run(&ctx, &mut self.clip_deck, tall);
        self.edit_video(ui, &mut e, video);
        if !e.full {
            self.edit_panel(ui, &mut e, panel);
        }
        self.edit_tools(ui, &mut e, tools);
        e.scrubbing = false;
        if e.show_tracks {
            self.edit_lanes(ui, &mut e, lanes);
        } else {
            seek_bar(ui, &mut e, lanes);
        }
        // Words being typed are one step to undo.
        if !ctx.input(|i| i.pointer.any_down() || i.smooth_scroll_delta.y != 0.0)
            && !Self::typing(&ctx)
            && let Some(before) = e.before.take()
        {
            e.commit(before);
        }
        self.save_dialog(&ctx, &mut e);
        if let Some(n) = e.note.take() {
            self.note = Some(n);
        }
        if self.view == View::Editor && self.editor.is_none() {
            self.editor = Some(e);
        }
    }
    fn edit_video(&mut self, ui: &mut Ui, e: &mut Editor, area: Rect) {
        let p = ui.painter_at(area);
        p.rect_filled(area, 0.0, Color32::BLACK);
        let hit = ui.interact(area, ui.id().with("video"), Sense::click_and_drag());
        e.take_files(ui.ctx());
        let took = e.over_input(ui, &hit);
        if hit.clicked() && !took {
            e.act("ed:play", false);
        }
        if hit.double_clicked() && !took {
            let on = !e.full;
            e.set_full(on);
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
        let cut_out = e
            .tracks
            .first()
            .is_some_and(|t| t.at(e.cursor.at()).is_none());
        if let Some(t) = e.cursor.picture() {
            // The whole picture, whatever shape the window has.
            let shape = e.info.as_ref().and_then(|i| i.video.as_ref());
            let size = shape.map_or(t.size().map(|n| n as u32), |v| [v.width, v.height]);
            let frame = e.style().frame;
            let s = Vec2::from(frame.canvas(size).map(|n| n as f32));
            let k = (area.width() / s.x).min(area.height() / s.y);
            let canvas = Rect::from_center_size(area.center(), s * k);
            let [x, y, w, h] = frame.place(size, canvas.size().into());
            let r = Rect::from_min_size(canvas.min + vec2(x, y), vec2(w, h));
            let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            let id = t.id();
            let free = (canvas.size() - r.size()).abs().max_elem() > 1.0;
            if hit.dragged_by(egui::PointerButton::Primary) && free && !took {
                // The part that is left out shows faintly while it is being moved.
                p.image(id, r, uv, Color32::from_white_alpha(60));
                p.rect_filled(canvas, 0.0, Color32::BLACK);
                let (d, room) = (hit.drag_delta(), canvas.size() - r.size());
                e.restyle(|s| {
                    for (v, d, room) in [
                        (&mut s.frame.x, d.x, room.x),
                        (&mut s.frame.y, d.y, room.y),
                    ] {
                        if room.abs() > 1.0 {
                            *v = (*v + d / room).clamp(0.0, 1.0);
                        }
                    }
                });
            }
            if free && hit.hovered() && !took {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
            }
            let turn = ui.input(|i| i.smooth_scroll_delta.y);
            if hit.hovered() && turn != 0.0 && !(frame.plain() && frame.shape == Shape::Same) {
                e.restyle(|s| s.frame.zoom = (s.frame.zoom * (turn / 400.0).exp()).clamp(1.0, 4.0));
            }
            let p = p.with_clip_rect(canvas.intersect(area));
            let dim = if cut_out { 0.15 } else { 1.0 };
            if frame.blur && !r.expand(0.5).contains_rect(canvas) {
                backdrop(&p, id, size, canvas, dim);
            }
            p.image(id, r, uv, Color32::WHITE.gamma_multiply(dim));
            e.draw_over(ui, &p, canvas, r, size, cut_out);
        }
        let text = match (&e.error, &e.cursor.error) {
            (Some(t), _) | (_, Some(t)) => Some(t.clone()),
            _ if cut_out => Some("This part is cut out".into()),
            _ if e.probe.is_some() => Some("Opening the clip".into()),
            _ => None,
        };
        if let Some(t) = text {
            line(
                &p,
                area.center(),
                Align2::CENTER_CENTER,
                &t,
                body(15.0),
                TEXT,
                area.width() - 40.0,
            );
        }
        let playing = e.playing;
        let mut act = None;
        right_menu(&hit, |ui| {
            let k = pretty(self.extras.bind("ed:play"));
            if item(
                ui,
                if playing { "Pause" } else { "Play" },
                Item {
                    key: &k,
                    ..Default::default()
                },
            ) {
                act = Some("ed:play");
            }
            let k = pretty(self.extras.bind("ed:full"));
            if item(
                ui,
                if e.full {
                    "Exit full screen"
                } else {
                    "Full screen"
                },
                Item {
                    key: &k,
                    ..Default::default()
                },
            ) {
                act = Some("full");
            }
            if pick(ui, "Screenshot this frame") {
                act = Some("shot");
            }
            menu_line(ui);
            let k = pretty(self.extras.bind("ed:export"));
            if item(
                ui,
                "Save clip…",
                Item {
                    key: &k,
                    off: e.tracks.is_empty(),
                    ..Default::default()
                },
            ) {
                act = Some("ed:export");
            }
            if pick(ui, "Copy file") {
                act = Some("copy");
            }
        });
        // Otherwise the column at the right has these.
        if e.full && !e.tracks.is_empty() && !cut_out {
            self.pick_bar(ui, e, area);
        }
        match act {
            Some("copy") => self.copy_clip(&e.path),
            Some("shot") => self.frame_shot(e),
            Some("full") => {
                let on = !e.full;
                e.set_full(on);
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
            }
            Some(id) => e.act(id, self.extras.trim_together),
            None => (),
        }
    }
    /// Everything that can be changed, in tabs, with the way out at both ends.
    fn edit_panel(&mut self, ui: &mut Ui, e: &mut Editor, area: Rect) {
        ui.painter().rect_filled(area, 0.0, BG);
        vline(ui.painter(), area.left() + 0.5, area);
        if e.seen != e.pick {
            e.seen = e.pick.clone();
            match &e.pick {
                Some(Pick::Music) => e.tab = Tab::Sound,
                Some(_) => e.tab = Tab::Add,
                None => (),
            }
        }
        let inner = area.shrink2(vec2(16.0, 0.0));
        let back = Rect::from_center_size(pos2(inner.left() + 10.0, area.top() + 24.0), Vec2::splat(32.0));
        if icon_at(ui, back, "back", "Back to the Library", MUTED).clicked() {
            self.go(View::Library);
        }
        let clip = self.clips.iter().find(|c| c.path == e.path).map(page_library::copy_of);
        let name = match &clip {
            Some(c) => self.clip_title(c),
            None => e.path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
        };
        let at = pos2(back.right() + 6.0, back.center().y);
        line(ui.painter(), at, Align2::LEFT_CENTER, &name, bold(17.0), TEXT, inner.right() - at.x);

        let foot = 68.0;
        let tabs = Rect::from_min_size(pos2(inner.left(), area.top() + 48.0), vec2(inner.width(), 34.0));
        let mut u = ui.new_child(egui::UiBuilder::new().id_salt("tabs").max_rect(tabs));
        let all = [
            (Tab::Video, "Video"),
            (Tab::Sound, "Sound"),
            (Tab::Add, "Add"),
            (Tab::Details, "Details"),
        ];
        segments(&mut u, "tab", &mut e.tab, &all, tabs.width());

        let page = Rect::from_min_max(
            pos2(area.left() + 1.0, tabs.bottom() + 10.0),
            pos2(area.right(), area.bottom() - foot),
        );
        let mut u = ui.new_child(egui::UiBuilder::new().id_salt("page").max_rect(page));
        u.set_clip_rect(page.intersect(ui.clip_rect()));
        let tab = e.tab;
        egui::ScrollArea::vertical()
            .id_salt(("page", tab as u8))
            .auto_shrink([false, false])
            .show(&mut u, |ui| {
                egui::Frame::NONE
                    .inner_margin(egui::Margin { left: 15, right: 16, top: 4, bottom: 10 })
                    .show(ui, |ui| {
                        ui.set_width(inner.width());
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        match tab {
                            Tab::Details => self.details_tab(ui, e, clip.as_ref()),
                            _ if e.tracks.is_empty() => note(ui, "Opening the clip"),
                            Tab::Video => video_tab(ui, e),
                            Tab::Sound => sound_tab(ui, e),
                            Tab::Add => self.add_tab(ui, e),
                        }
                    });
            });

        // Always in reach, whatever tab is open.
        let y = area.bottom() - foot;
        let ready = !e.tracks.is_empty();
        if ready {
            let p = ui.painter();
            p.text(pos2(inner.left(), y + 23.0), Align2::LEFT_CENTER, "New length", body(13.5), MUTED);
            p.text(pos2(inner.left(), y + 42.0), Align2::LEFT_CENTER, length_text(e), num_bold(15.0), TEXT);
        }
        let save = Rect::from_min_max(pos2(inner.left() + 80.0, y + 10.0), pos2(inner.right(), y + 54.0));
        let mut u = ui.new_child(egui::UiBuilder::new().id_salt("save").max_rect(save));
        u.add_enabled_ui(ready, |ui| {
            let big = Look { main: true, height: 44.0, width: save.width(), ..Default::default() };
            let b = button(ui, "Save clip", big);
            if b.on_hover_text(pretty(self.extras.bind("ed:export"))).clicked() {
                e.act("ed:export", false);
            }
        });
    }
    pub(crate) fn copy_clip(&mut self, path: &Path) {
        self.note = Some(match copy_file(path) {
            Ok(()) => "File copied. Paste it anywhere".into(),
            Err(e) => format!("File not copied: {e}"),
        });
    }
    fn frame_shot(&mut self, e: &mut Editor) {
        let stem = e.path.file_stem().unwrap_or_default().to_string_lossy();
        let name = format!(
            "{stem} at {}",
            clock_tenths(e.cursor.at()).replace([':', '.'], "-")
        );
        let dest = free_name(&self.folder, &name, "png");
        let (path, at) = (
            e.path.clone(),
            e.cursor.at().min(e.duration.saturating_sub(20)),
        );
        std::thread::spawn(move || {
            app_desktop::push(app_desktop::Event::Said(
                match clip_edit::save_frame(&path, at, &dest) {
                    Ok(()) => "Screenshot saved in your clips folder".into(),
                    Err(e) => format!("Screenshot not saved: {e}"),
                },
            ));
        });
    }
    fn details_tab(&mut self, ui: &mut Ui, e: &mut Editor, clip: Option<&Clip>) {
        let Some(c) = clip else {
            note(ui, "This clip is not in the Library any more.");
            return;
        };
        let name = self.clip_title(c);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let fav = self.favorites.as_ref().is_some_and(|f| f.contains(c));
            let shade = if fav { GOLD } else { MUTED };
            if icon_button_sized(
                ui,
                "star",
                if fav {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                },
                36.0,
                shade,
                true,
            )
            .clicked()
            {
                self.star(&[c.path.clone()], !fav);
            }
            if icon_button_sized(ui, "pen", "Rename", 36.0, MUTED, true).clicked() {
                self.ask(Ask::RenameClip(c.path.clone()), &name);
            }
            if icon_button_sized(ui, "fold", "Show in folder", 36.0, MUTED, true).clicked() {
                self.reveal(&c.path);
            }
            if icon_button_sized(ui, "trash", "Delete", 36.0, MUTED, true).clicked() {
                e.playing = false;
                self.desktop.confirm = vec![c.path.clone()];
            }
        });
        ui.add_space(6.0);
        let mut rows = vec![("Saved", page_library::saved_at(c))];
        if let Some(v) = e.info.as_ref().and_then(|i| i.video.as_ref()) {
            // AV1 files store 1080 rows rounded up to 1088; players show 1080.
            let h = if v.height == 1088 { 1080 } else { v.height };
            // The first picture of a clip can stand a little longer and pull the average down.
            let fps = if (e.fps - 60.0).abs() < 1.5 {
                60.0
            } else {
                e.fps
            };
            rows.push(("Quality", format!("{h}p, {fps:.0} fps")));
        }
        rows.push(("Size", page_library::size_text(c.bytes)));
        let n = e.tracks.len().saturating_sub(1);
        rows.push((
            "Sound",
            match n {
                0 => "None".into(),
                1 => "1 track".into(),
                n => format!("{n} tracks"),
            },
        ));
        if !e.marks.is_empty() {
            rows.push(("Bookmarks", e.marks.len().to_string()));
        }
        for (k, v) in rows {
            let (r, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
            let (p, most) = (ui.painter(), r.width() - 84.0);
            line(p, r.left_center(), Align2::LEFT_CENTER, k, body(14.0), MUTED, 80.0);
            line(p, r.right_center(), Align2::RIGHT_CENTER, &v, bold(14.0), TEXT, most);
        }
    }
    fn edit_tools(&mut self, ui: &mut Ui, e: &mut Editor, area: Rect) {
        ui.painter().rect_filled(area, 0.0, BG);
        for y in [area.top() + 0.5, area.bottom() - 0.5] {
            ui.painter().hline(area.x_range(), y, pen(1.0, LINE));
        }
        let mut u = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(area.shrink2(vec2(12.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let ui = &mut u;
        let wide = area.width() >= 1100.0;
        let roomy = area.width() >= 1260.0;
        ui.spacing_mut().item_spacing.x = 4.0;
        let ready = !e.tracks.is_empty();
        if !ready {
            ui.disable();
        }
        let mut act = None;
        let small = Look {
            height: 34.0,
            ..Default::default()
        };
        let play = Look {
            icon: if e.playing { "pause" } else { "play" },
            main: true,
            width: 36.0,
            height: 36.0,
            ..Default::default()
        };
        let b = button(ui, "", play);
        describe(&b, egui::WidgetType::Button, "Play or pause");
        let help = "Play or pause. Left and Right jump 1 second, Home and End go to the ends";
        if b.on_hover_text(help).clicked() {
            act = Some("ed:play");
        }
        for (n, l, id) in [
            ("bf", "Back one frame", "ed:back"),
            ("ff", "Forward one frame", "ed:next"),
        ] {
            if icon_button(ui, n, l).clicked() {
                act = Some(id);
            }
        }
        label(ui, &clock_tenths(e.cursor.at()), num(14.0), TEXT);
        label(ui, &format!("of {}", clock(e.duration)), num(14.0), MUTED);
        if wide {
            between(ui);
        } else {
            ui.add_space(6.0);
        }
        for (text, id, icon) in [
            ("Start here", "ed:in", ""),
            ("End here", "ed:out", ""),
            ("Split", "ed:split", "cut"),
        ] {
            let key = if roomy && icon.is_empty() {
                pretty(self.extras.bind(id))
            } else {
                String::new()
            };
            let b = button(
                ui,
                text,
                Look {
                    icon,
                    key: &key,
                    ..small
                },
            );
            if b.on_hover_text(pretty(self.extras.bind(id))).clicked() {
                act = Some(id);
            }
        }
        let on = self.extras.trim_together;
        let b = button(
            ui,
            if wide { "Trim together" } else { "" },
            Look {
                icon: "link",
                on,
                ..small
            },
        );
        if b.on_hover_text("Trim together: moves the same edge on every track")
            .clicked()
        {
            self.extras.trim_together = !on;
            self.save_all_preferences();
            self.note = Some(match on {
                false => "Edges now move together on every track".into(),
                true => "Each track trims on its own".into(),
            });
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // The column with this button is not there in full screen.
            if e.full && button(ui, "Save clip", Look { main: true, ..small }).clicked() {
                act = Some("ed:export");
            }
            let (n, l) = if e.full {
                ("unfull", "Exit full screen")
            } else {
                ("full", "Full screen")
            };
            let b = button(ui, if e.full && wide { l } else { "" }, Look { icon: n, ..small });
            describe(&b, egui::WidgetType::Button, l);
            if b.on_hover_text(l)
                .clicked()
            {
                act = Some("full");
            }
            if e.full {
                let l = if e.show_tracks {
                    "Hide tracks"
                } else {
                    "Show tracks"
                };
                if button(ui, l, small).clicked() {
                    e.show_tracks = !e.show_tracks;
                }
            }
            if ready && e.full && ui.available_width() > 330.0 {
                label(
                    ui,
                    &length_text(e),
                    num(14.0),
                    TEXT,
                );
                label(ui, "New length", body(13.5), MUTED);
            }
            if e.show_tracks && ui.available_width() > 60.0 {
                if icon_button(ui, "plus", "Zoom in").clicked() {
                    e.zoom_by(1.5);
                }
                if icon_button(ui, "minus", "Zoom out").clicked() {
                    e.zoom_by(1.0 / 1.5);
                }
                if e.zoom > 1.0
                    && ui.available_width() > 50.0
                    && button(ui, "Fit", small)
                        .on_hover_text("Show the whole clip")
                        .clicked()
                {
                    (e.zoom, e.scroll) = (1.0, 0.0);
                }
            }
            if ui.available_width() > 70.0 {
                if wide {
                    between(ui);
                }
                for (n, l, back, can) in [
                    ("redo", "Redo", false, !e.redo.is_empty()),
                    ("undo", "Undo", true, !e.undo.is_empty()),
                ] {
                    let b = ui.add_enabled_ui(can, |ui| icon_button(ui, n, l)).inner;
                    if b.clicked() {
                        e.step(back);
                    }
                }
            }
        });
        match act {
            Some("full") => {
                let on = !e.full;
                e.set_full(on);
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
            }
            Some(id) => e.act(id, self.extras.trim_together),
            None => (),
        }
    }
    fn edit_lanes(&mut self, ui: &mut Ui, e: &mut Editor, area: Rect) {
        ui.painter().rect_filled(area, 0.0, BG);
        if e.tracks.is_empty() || e.duration == 0 {
            return;
        }
        let head_w = 164.0;
        let view = Rect::from_min_max(area.min + vec2(head_w, 0.0), area.max - vec2(12.0, 0.0));
        let body_area = Rect::from_min_max(area.min + vec2(0.0, RULER), area.max);
        let (wheel, side, by, ctrl) = ui.input(|i| {
            (
                i.zoom_delta(),
                i.smooth_scroll_delta.x,
                i.pointer.latest_pos(),
                i.modifiers.command,
            )
        });
        if by.is_some_and(|q| view.contains(q)) {
            if wheel != 1.0 {
                // The moment under the pointer stays where it is.
                let k = by.map_or(0.5, |q| (q.x - view.left()) / view.width());
                let there = e.scroll + k / e.zoom;
                e.zoom = (e.zoom * if wheel > 1.0 { 1.2 } else { 1.0 / 1.2 }).clamp(1.0, 12.0);
                e.scroll = there - k / e.zoom;
            } else if side != 0.0 {
                e.scroll -= side / (view.width() * e.zoom);
            }
        }
        // Follow the line while playing.
        let at = e.cursor.at() as f32 / e.duration as f32;
        if e.playing && !(e.scroll..e.scroll + 1.0 / e.zoom).contains(&at) {
            e.scroll = at;
        }
        e.scroll = e.scroll.clamp(0.0, 1.0 - 1.0 / e.zoom);
        let full_w = view.width() * e.zoom;
        let left = view.left() - e.scroll * full_w;
        let d = e.duration as f32;
        let x_of = |ms: u64| left + ms as f32 / d * full_w;
        let ms_of = |x: f32| (((x - left) / full_w).clamp(0.0, 1.0) * d) as u64;

        // The moment under the pointer, before anything is clicked.
        let look = by.filter(|q| {
            e.drag.is_none() && !e.scrubbing && view.contains(*q) && ui.rect_contains_pointer(view)
        });
        // Ruler, with bookmarks.
        let p = ui.painter_at(view.expand2(vec2(6.0, 0.0)));
        let secs = d / 1000.0;
        let step = [1u64, 2, 5, 10, 15, 30]
            .into_iter()
            .find(|s| secs / e.zoom / *s as f32 <= 9.0)
            .unwrap_or(60);
        for t in (step..=(secs as u64)).step_by(step as usize) {
            let x = x_of(t * 1000);
            if x + 16.0 > view.right()
                || (x - x_of(e.cursor.at())).abs() < 20.0
                || look.is_some_and(|q| (q.x - x).abs() < 44.0) {
                continue;
            }
            p.text(
                pos2(x, area.top() + 11.0),
                Align2::CENTER_CENTER,
                clock(t * 1000),
                num(11.5),
                DIM,
            );
        }
        for m in e.marks.iter().filter(|m| **m <= e.duration) {
            let c = pos2(x_of(*m), area.top() + RULER - 3.0);
            p.add(egui::Shape::convex_polygon(
                vec![c + vec2(-4.0, -7.0), c + vec2(4.0, -7.0), c],
                ACCENT,
                Stroke::NONE,
            ));
        }
        let ruler = Rect::from_min_size(view.min, vec2(view.width(), RULER));
        let r = ui.interact(ruler, ui.id().with("ruler"), Sense::click_and_drag());
        if r.is_pointer_button_down_on()
            && let Some(q) = r.interact_pointer_pos()
        {
            // A click on a bookmark lands exactly on it.
            let x = ms_of(q.x);
            let near = e
                .marks
                .iter()
                .copied()
                .find(|m| (x_of(*m) - q.x).abs() < 6.0);
            e.cursor.move_to(near.unwrap_or(x));
            e.scrubbing = true;
        }

        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(body_area));
        u.set_clip_rect(body_area.intersect(ui.clip_rect()));
        egui::ScrollArea::vertical()
            .id_salt("lanes")
            .auto_shrink([false, false])
            .show(&mut u, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for i in 0..e.tracks.len() {
                    let (row, _) = ui.allocate_exact_size(
                        vec2(area.width() - 12.0, e.tracks[i].tall()),
                        Sense::hover(),
                    );
                    let head = Rect::from_min_size(row.min, vec2(head_w - 8.0, row.height()));
                    self.track_head(ui, e, i, head);
                    let lane = Rect::from_min_max(
                        pos2(view.left(), row.top()),
                        pos2(view.right(), row.bottom()),
                    );
                    let r = ui.interact(lane, ui.id().with(("lane", i)), Sense::click_and_drag());
                    self.lane_input(ui, e, i, &r, full_w, &x_of, &ms_of, ctrl);
                    draw_lane(ui, e, i, lane, r.hovered(), left, full_w);
                    let mut act = None;
                    right_menu(&r, |ui| act = self.lane_menu(ui, e, i));
                    if let Some(id) = act {
                        e.act(id, self.extras.trim_together);
                    }
                }
                self.over_rows(ui, e, area, view, head_w, &x_of, &ms_of);
            });
        let p = ui.painter_at(view.expand2(vec2(7.0, 0.0)));
        if let Some(s) = e.drag.as_ref().and_then(|d| d.snapped) {
            p.vline(x_of(s), body_area.y_range(), pen(1.5, ACCENT));
        }
        if let Some(q) = look {
            p.vline(
                q.x,
                egui::Rangef::new(body_area.top(), area.bottom()),
                pen(1.0, MUTED),
            );
            let text = clock_tenths(ms_of(q.x));
            let half = width(&p, &text, num(11.5)) / 2.0 + 6.0;
            let c = pos2(
                q.x.clamp(view.left() + half, view.right() - half),
                area.top() + 10.0,
            );
            let chip = Rect::from_center_size(c, vec2(half * 2.0, 16.0));
            p.rect_filled(chip, 4.0, HOVER);
            p.text(c, Align2::CENTER_CENTER, text, num(11.5), TEXT);
        }
        let x = x_of(e.cursor.at());
        p.vline(x, area.y_range(), pen(2.0, TEXT));
        let c = pos2(x, area.top() + 6.0);
        p.add(egui::Shape::convex_polygon(
            vec![
                c + vec2(-6.0, -6.0),
                c + vec2(6.0, -6.0),
                c + vec2(6.0, 2.0),
                c + vec2(0.0, 8.0),
                c + vec2(-6.0, 2.0),
            ],
            TEXT,
            Stroke::NONE,
        ));
        if e.zoom > 1.0 {
            let bar = Rect::from_min_max(
                pos2(view.left(), area.bottom() - 7.0),
                pos2(view.right(), area.bottom() - 2.0),
            );
            let k = Rect::from_min_size(
                pos2(bar.left() + e.scroll * bar.width(), bar.top()),
                vec2(bar.width() / e.zoom, 5.0),
            );
            let r = ui.interact(k.expand(3.0), ui.id().with("hscroll"), Sense::drag());
            e.scroll += r.drag_delta().x / bar.width();
            ui.painter()
                .rect_filled(k, 2.5, mix(HOVER, MUTED, warm(ui, &r)));
        }
    }
    fn track_head(&mut self, ui: &mut Ui, e: &mut Editor, i: usize, r: Rect) {
        let on = e.track == i && e.pick.is_none();
        let hit = ui.interact(r, ui.id().with(("head", i)), Sense::click());
        if hit.clicked() {
            (e.track, e.part, e.pick) = (i, 0, None);
        }
        let p = ui.painter().clone();
        if on {
            p.rect_filled(r.shrink2(vec2(6.0, 0.0)), 5.0, RAISED);
        }
        let snap = e.tracks.clone();
        let color = wave_colors(&snap)[i];
        let t = &mut e.tracks[i];
        let shade = if t.muted { DIM } else { TEXT };
        icon(
            &p,
            pos2(r.left() + 22.0, r.center().y),
            16.0,
            track_icon(t),
            if t.muted { DIM } else { color },
        );
        let video = t.stream.is_none();
        let name_w = r.width() - if video { 50.0 } else { 76.0 };
        line(
            &p,
            pos2(r.left() + 38.0, r.center().y),
            Align2::LEFT_CENTER,
            &t.name,
            bold(14.0),
            shade,
            name_w,
        );
        if video {
            return;
        }
        let (n, l) = if t.muted {
            ("mute", "Unmute")
        } else {
            ("vol", "Mute")
        };
        let b = Rect::from_center_size(pos2(r.right() - 22.0, r.center().y), Vec2::splat(28.0));
        let flip = icon_at(
            ui,
            b,
            n,
            &format!("{l} {}", t.name),
            if t.muted { DANGER } else { MUTED },
        )
        .clicked();
        if flip {
            t.muted = !t.muted;
        }
        if flip && e.before.is_none() {
            e.before = Some(snap);
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn lane_input(
        &mut self,
        ui: &Ui,
        e: &mut Editor,
        i: usize,
        r: &Response,
        full_w: f32,
        x_of: &impl Fn(u64) -> f32,
        ms_of: &impl Fn(f32) -> u64,
        ctrl: bool,
    ) {
        let Some(q) = r.interact_pointer_pos().or(r.hover_pos()) else {
            return;
        };
        // The edge under the pointer; between two touching parts the pointer's side wins.
        let grip = e.tracks[i]
            .parts
            .iter()
            .enumerate()
            .find_map(|(j, [a, b])| {
                let (a, b) = (x_of(*a), x_of(*b));
                let w = 11f32.min((b - a) / 3.0);
                if (a - 2.0..a + w).contains(&q.x) {
                    Some((j, false))
                } else {
                    (b - w..b + 2.0).contains(&q.x).then_some((j, true))
                }
            });
        if grip.is_some() || e.drag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let x = ms_of(q.x);
        if r.secondary_clicked()
            || (r.is_pointer_button_down_on() && ui.input(|n| n.pointer.any_pressed()))
        {
            e.track = i;
            e.part = e.tracks[i].at(x).unwrap_or(0);
            e.pick = None;
        }
        if !r.is_pointer_button_down_on() || !ui.input(|n| n.pointer.primary_down()) {
            if e.drag.is_some() && !ui.input(|n| n.pointer.any_down()) {
                e.drag = None;
            }
            return;
        }
        if ui.input(|n| n.pointer.primary_pressed()) {
            e.drag = grip.map(|(j, end)| {
                e.part = j;
                let old = e.tracks[i].parts[j][end as usize];
                let mut items = vec![(i, j)];
                if self.extras.trim_together {
                    for (k, t) in e.tracks.iter().enumerate().filter(|(k, _)| *k != i) {
                        let same = |p: &[u64; 2]| p[end as usize].abs_diff(old) < 20;
                        items.extend(t.parts.iter().position(same).map(|j| (k, j)));
                    }
                }
                EdgeDrag {
                    end,
                    items,
                    snapped: None,
                }
            });
            if e.drag.is_some() {
                e.before = Some(e.tracks.clone());
            }
        }
        let Some(mut d) = e.drag.take() else {
            e.cursor.move_to(x);
            e.scrubbing = true;
            return;
        };
        let reach = (7.0 / full_w * e.duration as f32) as u64;
        let mut to = x;
        d.snapped = None;
        if !ctrl {
            let mut stops = vec![e.cursor.at()];
            for (k, t) in e.tracks.iter().enumerate() {
                if !d.items.iter().any(|n| n.0 == k) {
                    stops.extend(t.parts.iter().flatten());
                }
            }
            stops.extend(&e.marks);
            if let Some(s) = stops
                .into_iter()
                .min_by_key(|s| s.abs_diff(x))
                .filter(|s| s.abs_diff(x) <= reach)
            {
                (to, d.snapped) = (s, Some(s));
            }
        }
        if r.dragged() {
            for (k, j) in &d.items {
                e.tracks[*k].set_edge(*j, d.end, to, e.duration);
            }
        }
        e.drag = Some(d);
    }
    fn lane_menu(&mut self, ui: &mut Ui, e: &mut Editor, i: usize) -> Option<&'static str> {
        let mut act = None;
        let t = e.tracks[i].clone();
        menu_title(ui, &t.name);
        for (name, id) in [
            ("Start here", "ed:in"),
            ("End here", "ed:out"),
            ("Split here", "ed:split"),
        ] {
            let k = pretty(self.extras.bind(id));
            if item(
                ui,
                name,
                Item {
                    key: &k,
                    ..Default::default()
                },
            ) {
                act = Some(id);
            }
        }
        if item(
            ui,
            "Remove this part",
            Item {
                key: "Del",
                red: true,
                off: t.parts.len() < 2,
                ..Default::default()
            },
        ) {
            act = Some("ed:remove");
        }
        menu_line(ui);
        if t.stream.is_none() {
            let part = e.video_part();
            submenu(ui, "Speed", Item::default(), |ui| speed_menu(ui, e, part));
        }
        if t.stream.is_some() {
            if pick(ui, if t.muted { "Unmute" } else { "Mute" }) {
                e.change(|e| e.tracks[i].muted = !t.muted);
            }
            submenu(ui, "Volume", Item::default(), |ui| {
                for v in [0, 50, 100, 150, 200] {
                    if tick(ui, &format!("{v}%"), (t.vol * 100.0).round() as i32 == v) {
                        e.change(|e| e.tracks[i].vol = v as f32 / 100.0);
                    }
                }
            });
            if pick(ui, "Match the video trim") {
                e.change(|e| {
                    let parts = e.tracks[0].parts.clone();
                    e.tracks[i].set_parts(parts);
                });
            }
        }
        if pick(ui, "Put this track back to full") {
            e.change(|e| {
                e.tracks[i].set_parts(vec![[0, e.duration]]);
                e.part = 0;
            });
        }
        if pick(ui, "Start over with the whole clip") {
            e.change(|e| {
                for t in &mut e.tracks {
                    t.set_parts(vec![[0, e.duration]]);
                    t.style = Style::default();
                    t.extra = Extra::default();
                }
                (e.part, e.pick) = (0, None);
            });
        }
        menu_line(ui);
        for (name, id, back, can) in [
            ("Undo", "app:undo", true, !e.undo.is_empty()),
            ("Redo", "app:redo", false, !e.redo.is_empty()),
        ] {
            let k = pretty(self.extras.bind(id));
            if item(
                ui,
                name,
                Item {
                    key: &k,
                    off: !can,
                    ..Default::default()
                },
            ) {
                e.step(back);
            }
        }
        act
    }
    fn save_dialog(&mut self, ctx: &egui::Context, e: &mut Editor) {
        let Some(mut s) = e.save.take() else { return };
        let bytes = std::fs::metadata(&e.path).map_or(0, |m| m.len());
        let len = e.cut().length_ms();
        let mut hit = None;
        // Only MP4 clips are changed in place; others always become a new one.
        let mp4 = (e.path.extension()).is_some_and(|x| x.eq_ignore_ascii_case("mp4"));
        let close = dialog(ctx, "save", "Save clip", 480.0, |ui| {
            fn pair<T: PartialEq + Copy>(ui: &mut Ui, name: &str, v: &mut T, all: &[(T, &str)]) {
                ui.horizontal(|ui| {
                    ui.set_height(40.0);
                    let (r, _) = ui.allocate_exact_size(vec2(62.0, 34.0), Sense::hover());
                    line(
                        ui.painter(),
                        r.left_center(),
                        Align2::LEFT_CENTER,
                        name,
                        body(14.0),
                        TEXT,
                        62.0,
                    );
                    choice(ui, name, v, all, ui.available_width());
                });
            }
            let sound = [(false, "Mixed"), (true, "Separate tracks")];
            pair(ui, "Sound", &mut s.separate, &sound);
            let mut shape = e.style().frame.shape;
            pair(ui, "Shape", &mut shape, &SHAPES);
            if shape != e.style().frame.shape {
                e.change(|e| e.tracks[0].style.frame.shape = shape);
            }
            let sizes = [
                (0, "Best"),
                (10, "10 MB"),
                (25, "25 MB"),
                (50, "50 MB"),
                (100, "100 MB"),
            ];
            pair(ui, "Size", &mut s.under, &sizes);
            let guess = bytes as f64 / 1e6 * len as f64 / e.duration.max(1) as f64;
            let size = match s.under {
                0 => format!("about {:.0} MB", guess.max(1.0)),
                n => format!("under {n} MB"),
            };
            note(ui, &format!("{:.1} s, {size}", len as f64 / 1000.0));
            if s.separate {
                note(
                    ui,
                    "Keeps each sound track that is on, so you can edit it again. Some players only play the first track, which is the mix.",
                );
            }
            let both = [("Replace original", false), ("Save as new clip", true)];
            hit = dialog_buttons(ui, if mp4 { &both } else { &both[1..] });
            hit = hit.map(|n| if mp4 { n } else { n + 1 });
            hit.is_some()
        });
        let Some(hit) = hit else {
            if !close {
                e.save = Some(s);
            }
            return;
        };
        let mut cut = e.cut();
        cut.separate = s.separate;
        cut.max_bytes = (s.under > 0).then_some(s.under * 1_000_000);
        // Nothing may keep the file open while it is replaced.
        e.playing = false;
        e.player = None;
        if hit == 0 {
            self.clip_deck.cancel();
            self.rewrite(e.path.clone(), clip_edit::Rewrite::Tracks(cut));
        } else {
            self.save_new(&e.path, cut);
        }
    }
    fn save_new(&mut self, path: &Path, cut: Cut) {
        let source = path.to_owned();
        let store = self.provenance_store.clone();
        self.make_clip(path, "edit", false, move |dest| {
            clip_edit::export_cut(&source, dest, &store, &cut)
        });
    }
    /// A copy that fits where files may not be large, ready to paste into a chat.
    pub(crate) fn small_copy(&mut self, path: &Path, mb: u64) {
        let max = mb * 1_000_000;
        if std::fs::metadata(path).is_ok_and(|m| m.len() <= max) {
            self.copy_clip(path);
            return;
        }
        let source = path.to_owned();
        self.make_clip(path, &format!("{mb} MB"), true, move |dest| {
            clip_edit::small_copy(&source, dest, max)
        });
    }
    /// Puts the clips into one new clip, in this order.
    pub(crate) fn join_clips(&mut self, all: Vec<PathBuf>) {
        let Some(first) = all.first().cloned() else { return };
        self.make_clip(&first, "joined", false, move |dest| clip_edit::join(&all, dest));
    }
    /// Makes a new clip next to the others in the background. `copy` also puts the
    /// finished file on the clipboard.
    fn make_clip(
        &mut self,
        path: &Path,
        kind: &str,
        copy: bool,
        work: impl FnOnce(&Path) -> std::io::Result<()> + Send + 'static,
    ) {
        let Some(permit) = self
            .dispatch
            .reserve_external()
            .filter(|_| self.saving.is_none())
        else {
            self.note = Some("Another clip is being saved. Try again in a moment".into());
            return;
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        // A video added from elsewhere keeps its folder as it is.
        let dest = free_name(&self.folder, &format!("{stem} ({kind})"), "mp4");
        let (tx, rx) = std::sync::mpsc::channel();
        self.saving = Some(rx);
        self.note = Some("Saving your clip".into());
        self.desktop.made = copy.then(|| "Saved and copied. Paste it into a chat".into());
        let source = path.to_owned();
        std::thread::spawn(move || {
            let _permit = permit;
            let done = work(&dest).and_then(|()| {
                if copy {
                    copy_file(&dest)?;
                }
                if let Some(g) = games::name_of(&source) {
                    let _ = games::set_name(&dest, Some(&g)); // only a label
                }
                Ok(dest)
            });
            let _ = tx.send(done);
            wake();
        });
    }
}
impl Editor {
    fn zoom_by(&mut self, k: f32) {
        self.zoom = (self.zoom * k).clamp(1.0, 12.0);
        let at = self.cursor.at() as f32 / self.duration.max(1) as f32;
        self.scroll = (at - 0.5 / self.zoom).clamp(0.0, 1.0 - 1.0 / self.zoom);
    }
}
/// "name.ext", or "name 2.ext" when that exists.
pub(crate) fn free_name(folder: &Path, name: &str, ext: &str) -> PathBuf {
    let mut p = folder.join(format!("{name}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = folder.join(format!("{name} {n}.{ext}"));
        n += 1;
    }
    p
}
fn speed_menu(ui: &mut Ui, e: &mut Editor, part: usize) {
    let now = e.tracks[0].speed[part];
    let several = e.tracks[0].parts.len() > 1;
    menu_title(ui, if several { "This part" } else { "The whole clip" });
    for v in SPEEDS {
        let name = match v {
            100 => "Normal".into(),
            v => speed_name(v),
        };
        if tick(ui, &name, now == v) && now != v {
            e.set_speed(Some(part), v);
        }
    }
    menu_line(ui);
    if several {
        let same = e.tracks[0].speed.iter().all(|s| *s == now);
        if item(
            ui,
            "Same speed for every part",
            Item {
                off: same,
                ..Default::default()
            },
        ) {
            e.set_speed(None, now);
        }
    } else {
        menu_title(ui, "Split the clip to change one part");
    }
}
/// A name, a slider and its value.
fn slider_in(
    ui: &mut Ui,
    row: Rect,
    name: &str,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    home: f32,
) -> bool {
    let y = row.center().y;
    let p = ui.painter();
    line(
        p,
        row.left_center(),
        Align2::LEFT_CENTER,
        name,
        body(14.0),
        TEXT,
        64.0,
    );
    p.text(
        row.right_center(),
        Align2::RIGHT_CENTER,
        format!("{v:.0}%"),
        num(13.0),
        MUTED,
    );
    let rail = Rect::from_min_max(
        pos2(row.left() + 68.0, y - 9.0),
        pos2(row.right() - 42.0, y + 9.0),
    );
    let r = ui.interact(rail, ui.id().with(name), Sense::click_and_drag());
    track(ui, r, rail, v, range, home, false, name).changed()
}
/// The same as the next row of the column.
fn panel_slider(ui: &mut Ui, name: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, home: f32) -> bool {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    slider_in(ui, row, name, v, range, home)
}
/// The name of a group in the column.
fn group(ui: &mut Ui, text: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    line(ui.painter(), r.left_center(), Align2::LEFT_CENTER, text, body(14.0), MUTED, r.width());
}
/// A name with a switch at the right.
fn switch_row(ui: &mut Ui, text: &str, on: &mut bool) -> bool {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    line(ui.painter(), r.left_center(), Align2::LEFT_CENTER, text, body(14.0), TEXT, r.width() - 48.0);
    let at = Rect::from_center_size(pos2(r.right() - 20.0, r.center().y), vec2(40.0, 24.0));
    let mut u = ui.new_child(egui::UiBuilder::new().id_salt(text).max_rect(at));
    switch(&mut u, on, text).changed()
}
/// Speed, shape and look.
fn video_tab(ui: &mut Ui, e: &mut Editor) {
    let style = e.style();
    let part = e.video_part();
    let speed = e.tracks[0].speed[part];
    let several = e.tracks[0].parts.len() > 1;
    ui.horizontal(|ui| {
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(vec2(w - 92.0, 28.0), Sense::hover());
        let text = if several { "Speed of this part" } else { "Speed" };
        line(ui.painter(), r.left_center(), Align2::LEFT_CENTER, text, body(14.0), MUTED, r.width());
        let quick = [50, 100, 150, 200].contains(&speed);
        let text = if quick { "More".into() } else { speed_name(speed) };
        let more = Look { height: 28.0, width: 86.0, after: "down", on: !quick, ..Default::default() };
        drop_menu(&button(ui, &text, more), |ui| speed_menu(ui, e, part));
    });
    let quick = [(50, "0.5x"), (100, "1x"), (150, "1.5x"), (200, "2x")];
    if let Some(v) = chips(ui, "speed", Some(speed), &quick, 4)
        && v != speed
    {
        e.set_speed(Some(part), v);
    }
    ui.add_space(8.0);
    group(ui, "Shape");
    let frame = style.frame;
    if let Some(s) = chips(ui, "shape", Some(frame.shape), &SHAPES, 4)
        && s != frame.shape
    {
        e.change(|e| e.tracks[0].style.frame.shape = s);
    }
    if frame.shape != Shape::Same {
        let mut blur = frame.blur;
        if switch_row(ui, "Whole picture, blurred sides", &mut blur) {
            e.change(|e| e.tracks[0].style.frame.blur = blur);
        }
    }
    ui.add_space(8.0);
    group(ui, "Look");
    let names = Tint::ALL.map(|(l, name)| {
        (l, match l {
            Tint::None => "None",
            Tint::Brighten => "Bright",
            Tint::Mono => "Grey",
            _ => name,
        })
    });
    if let Some(l) = chips(ui, "look", Some(style.look), &names, 3)
        && l != style.look
    {
        e.change(|e| e.tracks[0].style.look = l);
    }
    if style.look != Tint::None {
        let mut v = style.strength * 100.0;
        if panel_slider(ui, "Strength", &mut v, 0.0..=100.0, 100.0) {
            e.restyle(|s| s.strength = v.round() / 100.0);
        }
    }
    ui.add_space(8.0);
    let mut v = frame.zoom * 100.0;
    if panel_slider(ui, "Zoom", &mut v, 100.0..=400.0, 100.0) {
        e.restyle(|s| s.frame.zoom = v.round() / 100.0);
    }
    let middle = Frame { shape: frame.shape, blur: frame.blur, ..Default::default() };
    if middle != frame
        && button(ui, "Back to the middle", Look { height: 32.0, ..Default::default() }).clicked()
    {
        e.change(|e| e.tracks[0].style.frame = middle);
    }
}
/// The volume of every sound.
fn sound_tab(ui: &mut Ui, e: &mut Editor) {
    let snap = e.tracks.clone();
    let colors = wave_colors(&snap);
    let mut moved = false;
    for (i, t) in e.tracks.iter_mut().enumerate().skip(1) {
        let (sign, c) = (track_icon(t), if t.muted { DIM } else { colors[i] });
        moved |= volume_row(ui, i, (sign, c, &t.name), &mut t.vol, Some(&mut t.muted), 100.0);
    }
    if moved && e.before.is_none() {
        e.before = Some(snap);
    }
    let song = e.song();
    if let Some((name, mut gain)) = song.clone()
        && volume_row(ui, 99, ("music", WAVES[3], &name), &mut gain, None, 50.0)
    {
        e.song_volume(gain);
    }
    if e.tracks.len() < 2 && song.is_none() {
        note(ui, "This clip has no sound. You can put music under it in Add.");
    }
}
fn volume_row(
    ui: &mut Ui,
    id: usize,
    (sign, color, name): (&str, Color32, &str),
    vol: &mut f32,
    muted: Option<&mut bool>,
    home: f32,
) -> bool {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::hover());
    let (y, p) = (r.top() + 14.0, ui.painter());
    let off = muted.as_ref().is_some_and(|m| **m);
    icon(p, pos2(r.left() + 8.0, y), 16.0, sign, color);
    let shade = if off { DIM } else { TEXT };
    line(p, pos2(r.left() + 26.0, y), Align2::LEFT_CENTER, name, bold(14.0), shade, r.width() - 112.0);
    let mut v = *vol * 100.0;
    let end = r.right() - if muted.is_some() { 36.0 } else { 0.0 };
    let text = if off { "Muted".into() } else { format!("{v:.0}%") };
    p.text(pos2(end, y), Align2::RIGHT_CENTER, text, num(14.0), MUTED);
    let mut hit = false;
    if let Some(m) = muted {
        let b = Rect::from_center_size(pos2(r.right() - 12.0, y), Vec2::splat(28.0));
        let (n, l, c) = match *m {
            true => ("mute", "Unmute", DANGER),
            false => ("vol", "Mute", MUTED),
        };
        if icon_at(ui, b, n, &format!("{l} {name}"), c).clicked() {
            (*m, hit) = (!*m, true);
        }
    }
    let rail = Rect::from_min_size(pos2(r.left(), r.top() + 30.0), vec2(r.width(), 18.0));
    let s = ui.interact(rail, ui.id().with(("volume", id)), Sense::click_and_drag());
    if track(ui, s, rail, &mut v, 0.0..=200.0, home, false, &format!("{name} volume")).changed() {
        (*vol, hit) = (v.round() / 100.0, true);
    }
    hit
}
/// A soft, darker copy of the picture that fills the shape, like the saved one.
fn backdrop(p: &egui::Painter, id: egui::TextureId, size: [u32; 2], canvas: Rect, dim: f32) {
    const SIDE: i32 = 3;
    let s = vec2(size[0] as f32, size[1] as f32);
    let k = (canvas.width() / s.x).max(canvas.height() / s.y);
    let reach = canvas.size().max_elem() * 0.035 / SIDE as f32;
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    let r = Rect::from_center_size(canvas.center(), s * k).expand(reach * SIDE as f32);
    let mut n = 0;
    for y in -SIDE..=SIDE {
        for x in -SIDE..=SIDE {
            n += 1;
            // Each copy weighs the same in the end.
            let a = 255.0 / n as f32;
            let c = (a * 0.6 * dim) as u8;
            let shade = Color32::from_rgba_premultiplied(c, c, c, a as u8);
            p.image(id, r.translate(vec2(x as f32, y as f32) * reach), uv, shade);
        }
    }
}
/// A thin line between groups of buttons.
fn between(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(13.0, 22.0), Sense::hover());
    ui.painter().vline(r.center().x, r.y_range(), pen(1.0, HOVER));
}
fn length_text(e: &Editor) -> String {
    format!("{:.1} s", e.cut().length_ms() as f64 / 1000.0)
}
fn seek_bar(ui: &mut Ui, e: &mut Editor, area: Rect) {
    let bar = Rect::from_center_size(area.center(), vec2(area.width() - 24.0, 16.0));
    let r = ui.interact(bar, ui.id().with("seek"), Sense::click_and_drag());
    let rail = Rect::from_center_size(bar.center(), vec2(bar.width(), 4.0 + 2.0 * warm(ui, &r)));
    ui.painter().rect_filled(rail, 3.0, HOVER);
    let part = e.cursor.at() as f32 / e.duration.max(1) as f32;
    let mut done = rail;
    done.set_width(rail.width() * part);
    ui.painter().rect_filled(done, 3.0, TEXT);
    if r.is_pointer_button_down_on()
        && let Some(q) = r.interact_pointer_pos()
    {
        let k = ((q.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
        e.cursor.move_to((k * e.duration as f32) as u64);
        e.scrubbing = true;
    }
}
fn draw_lane(ui: &Ui, e: &Editor, i: usize, lane: Rect, hovered: bool, left: f32, full_w: f32) {
    let t = &e.tracks[i];
    let p = ui.painter_at(lane);
    p.rect_filled(lane, 6.0, LANE);
    let dim = if t.muted { 0.35 } else { 1.0 };
    let color = wave_colors(&e.tracks)[i];
    let part = match t.stream {
        Some(_) if !t.muted => BG.lerp_to_gamma(color, 0.15),
        _ => PART,
    };
    let x_of = |ms: u64| left + ms as f32 / e.duration as f32 * full_w;
    let inner = |clip: Rect, shade: f32| {
        let p = ui.painter_at(clip.intersect(lane));
        match t.stream {
            None => draw_film(
                &p,
                e.film.as_ref(),
                clip.intersect(lane),
                left,
                full_w,
                shade,
            ),
            Some(s) => {
                if let Some(w) = e.waves.get(&s) {
                    draw_wave(
                        &p,
                        w,
                        clip.intersect(lane),
                        left,
                        full_w,
                        t.vol,
                        color.gamma_multiply(shade),
                    );
                }
            }
        }
    };
    inner(lane, 0.16 * dim);
    let moving = e
        .drag
        .as_ref()
        .is_some_and(|d| d.items.iter().any(|n| n.0 == i));
    for (j, [a, b]) in t.parts.iter().enumerate() {
        let r = Rect::from_min_max(pos2(x_of(*a), lane.top()), pos2(x_of(*b), lane.bottom()));
        if !r.intersects(lane) {
            continue;
        }
        p.rect_filled(r, 6.0, part);
        inner(r, dim);
        let on = e.track == i && e.part == j && e.pick.is_none();
        let c = if on { ACCENT } else { EDGE };
        if on || hovered || t.stream.is_none() || t.parts.len() > 1 {
            let w = if on { 2.0 } else { 1.0 };
            p.rect_stroke(r, 6.0, pen(w, c), StrokeKind::Inside);
        }
        let w = 11f32.min(r.width() / 3.0);
        if on || hovered {
            for (x, sign) in [(r.left(), 1.0), (r.right(), -1.0)] {
                let h = Rect::from_two_pos(pos2(x, r.top()), pos2(x + w * sign, r.bottom()));
                p.rect_filled(h, 6.0, c);
                let m = pos2(x + w / 2.0 * sign, r.center().y);
                p.vline(
                    m.x,
                    egui::Rangef::new(m.y - 6.0, m.y + 6.0),
                    pen(1.5, if on { BG } else { TEXT }),
                );
            }
        }
        let speed = t.speed.get(j).copied().unwrap_or(100);
        if t.stream.is_none() && speed != 100 && r.width() > 46.0 {
            let text = speed_name(speed);
            let tw = width(&p, &text, num_bold(12.0));
            let chip = Rect::from_min_size(r.min + vec2(14.0, 5.0), vec2(tw + 10.0, 17.0));
            p.rect_filled(chip, 4.0, Color32::from_black_alpha(200));
            p.text(
                chip.center(),
                Align2::CENTER_CENTER,
                text,
                num_bold(12.0),
                TEXT,
            );
        }
        if (hovered || moving) && r.width() > 70.0 {
            let text = format!("{:.1} s", (b - a) as f64 / 1000.0);
            let tw = width(&p, &text, num(12.0));
            let c = r.intersect(lane).center();
            // Makes way for the line under the pointer.
            let by = ui.input(|i| i.pointer.latest_pos());
            if !moving && by.is_some_and(|q| (q.x - c.x).abs() < tw / 2.0 + 10.0) {
                continue;
            }
            p.rect_filled(
                Rect::from_center_size(c, vec2(tw + 12.0, 18.0)),
                4.0,
                Color32::from_black_alpha(190),
            );
            p.text(c, Align2::CENTER_CENTER, text, num(12.0), TEXT);
        }
    }
}
fn draw_wave(
    p: &egui::Painter,
    points: &[u8],
    area: Rect,
    left: f32,
    full_w: f32,
    vol: f32,
    color: Color32,
) {
    if points.is_empty() || !area.is_positive() {
        return;
    }
    let n = points.len() as f32;
    let mut m = egui::Mesh::default();
    const STEP: f32 = 4.0;
    let mut x = left + ((area.left() - left) / STEP).floor() * STEP;
    while x < area.right() {
        let from = ((x - left) / full_w * n).max(0.0) as usize;
        let to = (((x + STEP - left) / full_w * n) as usize)
            .max(from + 1)
            .min(points.len());
        if let Some(v) = points.get(from..to).and_then(|s| s.iter().max()) {
            // Quiet sound is lifted, so speech can be seen next to a loud game.
            let loud = (f32::from(*v) / 255.0 * vol).min(1.0).powf(0.7);
            let h = (loud * (area.height() - 8.0)).max(2.0);
            let c = pos2(x + STEP / 2.0, area.center().y);
            m.add_colored_rect(Rect::from_center_size(c, vec2(2.4, h)), color);
        }
        x += STEP;
    }
    p.add(m);
}
fn draw_film(
    p: &egui::Painter,
    film: Option<&egui::TextureHandle>,
    area: Rect,
    left: f32,
    full_w: f32,
    shade: f32,
) {
    let Some(film) = film else { return };
    let n = FILM.0 as f32;
    let span = full_w / n;
    let w = area.height() * FILM.1 as f32 / FILM.2 as f32;
    let tint = Color32::WHITE.gamma_multiply(shade);
    let mut m = egui::Mesh::with_texture(film.id());
    for i in 0..FILM.0 {
        let start = left + span * i as f32;
        let mut x = start;
        // Repeated instead of stretched when zoomed in.
        while x < start + span - 0.5 {
            let r = Rect::from_min_size(
                pos2(x, area.top()),
                vec2(w.min(start + span - x), area.height()),
            );
            if r.intersects(area) {
                let u = i as f32 / n;
                let uv = Rect::from_min_max(pos2(u, 0.0), pos2(u + r.width() / w / n, 1.0));
                m.add_rect_with_uv(r, uv, tint);
            }
            x += w;
        }
    }
    p.add(m);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tracks_get_the_name_of_their_sound() {
        use clip_provenance::{Stem, StemRole::*};
        let info = |labels: &[&str]| clip_inspect::ClipInfo {
            audio: (labels.iter().enumerate())
                .map(|(i, l)| clip_inspect::AudioStream {
                    index: i as u32 + 1,
                    label: l.to_string(),
                    labeled_mix: *l == "Stereo mix",
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let names = |i: &clip_inspect::ClipInfo, s: &[Stem]| -> Vec<String> {
            tracks_of(i, s, 9).into_iter().skip(1).map(|t| t.name).collect()
        };
        let stems = [Stem { index: 2, role: Game }, Stem { index: 3, role: Mic }];
        // The counted labels of a file without names never hide what was recorded.
        assert_eq!(names(&info(&["Audio 1", "Audio 2", "Audio 3"]), &stems), ["Game", "Mic"]);
        assert_eq!(names(&info(&["Stereo mix", "Discord", "My mic"]), &stems), ["Discord", "My mic"]);
        // A video from elsewhere that has no names at all.
        assert_eq!(names(&info(&["Audio 1", "Audio 2"]), &[]), ["Main sound", "Extra sound"]);
        // A clip from someone else, with the names that are in the file.
        assert_eq!(names(&info(&["Stereo mix", "Game", "Mic"]), &[]), ["Game", "Mic"]);
    }
    #[test]
    fn every_sound_track_has_its_own_color() {
        let named = |names: &[&str]| -> Vec<Track> {
            let sound = |(i, n): (usize, &&str)| Track { name: n.to_string(), stream: (i > 0).then_some(i as u32), ..t(&[[0, 9]]) };
            names.iter().enumerate().map(sound).collect()
        };
        let c = wave_colors(&named(&["Video", "Game", "Chat", "Media", "Mic"]));
        assert_eq!(c[1..], [WAVES[0], WAVES[2], WAVES[3], WAVES[1]]);
        // The same kind twice, and names that say nothing.
        let c = wave_colors(&named(&["Video", "Sound 1", "Mic", "Mic 2", "Game", "Sound 5", "Sound 6", "Sound 7"]));
        for (i, a) in c.iter().enumerate().skip(1) {
            assert!(c[i + 1..].iter().all(|b| a != b), "{i}");
        }
        assert_eq!((c[2], c[4]), (WAVES[1], WAVES[0]));
    }
    fn t(parts: &[[u64; 2]]) -> Track {
        Track {
            name: "Game".into(),
            stream: Some(1),
            vol: 1.0,
            muted: false,
            parts: parts.to_vec(),
            speed: vec![100; parts.len()],
            style: Style::default(),
            extra: Extra::default(),
        }
    }
    #[test]
    fn edges_stop_at_neighbours_and_keep_a_tenth_of_a_second() {
        let mut a = t(&[[0, 2000], [3000, 5000]]);
        a.set_edge(0, true, 4000, 6000);
        assert_eq!(a.parts[0], [0, 3000]);
        a.set_edge(1, false, 1, 6000);
        assert_eq!(a.parts[1], [3000, 5000]);
        a.set_edge(1, true, 0, 6000);
        assert_eq!(a.parts[1], [3000, 3100]);
        a.set_edge(1, true, 9000, 6000);
        assert_eq!(a.parts[1], [3000, 6000]);
        a.set_edge(0, false, 5000, 6000);
        assert_eq!(a.parts[0], [2900, 3000]);
    }
    #[test]
    fn splitting_and_marking_from_the_line() {
        let mut a = t(&[[0, 6000]]);
        assert!(a.split(2000) && !a.split(2050) && !a.split(0));
        assert_eq!(a.parts, [[0, 2000], [2000, 6000]]);
        assert_eq!(a.joined(), (vec![[0, 6000]], vec![100]));
        a.speed[1] = 50;
        assert_eq!(a.joined().1, [100, 50]);
        a.edge_here(false, 3000, 6000);
        assert_eq!(a.parts, [[0, 2000], [3000, 6000]]);
        // In the gap, End here belongs to the part before it.
        a.edge_here(true, 2500, 6000);
        assert_eq!(a.parts[0], [0, 2500]);
    }
    #[test]
    fn positions_skip_the_gaps() {
        let p = [[1000, 2000], [4000, 6000]];
        assert_eq!(
            [0, 1500, 3000, 4500, 9000].map(|x| to_result(&p, &[100, 100], x)),
            [0, 500, 1000, 1500, 3000]
        );
        assert_eq!(
            [0, 999, 1000, 2999, 5000].map(|x| to_source(&p, &[100, 100], x)),
            [1000, 1999, 4000, 5999, 6000]
        );
        // The first part at half speed lasts 2 s, the second at double speed 1 s.
        let s = [50, 200];
        assert_eq!(
            [1500, 3000, 5000, 9000].map(|x| to_result(&p, &s, x)),
            [1000, 2000, 2500, 3000]
        );
        assert_eq!(
            [0, 1000, 2000, 2500, 9000].map(|x| to_source(&p, &s, x)),
            [1000, 1500, 4000, 5000, 6000]
        );
        assert_eq!(fit([1920, 1080], [960, 540]), [960, 540]);
        assert_eq!(fit([1080, 1920], [960, 540]), [304, 540]);
    }
}
