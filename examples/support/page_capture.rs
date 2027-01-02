//! Capture: the preview with its editing tools, Latest clips beside it, and scenes,
//! sources, sound and the replay buffer along the bottom.
use super::*;
use pad_studio::PadStudio;
use camera_setup::CameraSetup;
use live_studio::{Row, Shape, display_label, kind_title, list_windows};
use replay_clip_core::{
    audio_devices::{AudioDevice, AudioFlow},
    camera_targets::{self, CameraTarget},
    compositor_runtime::{Blend, BrowserSpec, Kind, Source},
    display_targets::{self, DisplayTarget},
    game_finder::PRESETS,
    window_identity::PinnedWindowIdentity,
};
use std::collections::BTreeMap;

const STAGE: Color32 = Color32::from_rgb(6, 6, 7);
const FLOOR: f32 = -60.0;

#[derive(Default)]
pub(crate) struct Stage {
    /// Screen points per canvas unit; 0 fits the window.
    zoom: f32,
    pan: Vec2,
    drag: Option<Drag>,
    guides: [Option<f32>; 2],
    copied: Option<Row>,
    placed: Option<(Shape, bool, bool)>,
    /// The preview in a second window; true covers the whole screen.
    pub(crate) popout: Option<bool>,
    dialog: Option<Dialog>,
    meters: BTreeMap<String, Meter>,
    lists: Lists,
    save_button: Option<Rect>,
}
impl Stage {
    pub(crate) fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }
}
/// What can be picked right now; refreshed while a menu is open.
#[derive(Default)]
struct Lists {
    windows: Vec<WindowTarget>,
    displays: Vec<DisplayTarget>,
    cameras: Vec<CameraTarget>,
    sound: Vec<AudioDevice>,
    at: [Option<Instant>; 4],
}
impl Lists {
    fn due(&mut self, i: usize, secs: u64) -> bool {
        let due = self.at[i].is_none_or(|t| t.elapsed() > Duration::from_secs(secs));
        if due {
            self.at[i] = Some(Instant::now());
        }
        due
    }
    fn windows(&mut self, qa: Option<&str>) -> Vec<WindowTarget> {
        if self.due(0, 2) {
            self.windows = list_windows(qa);
        }
        self.windows.clone()
    }
    fn displays(&mut self) -> Vec<DisplayTarget> {
        if self.due(1, 2) {
            self.displays = display_targets::list().unwrap_or_default();
        }
        self.displays.clone()
    }
    fn cameras(&mut self) -> Vec<CameraTarget> {
        if self.due(2, 8) {
            self.cameras = camera_targets::list().unwrap_or_default();
            #[cfg(feature = "ui-script")]
            if std::env::var_os("REPLAY_STUDIO_FAKE_CAMERA").is_some() {
                self.cameras = vec![CameraTarget { id: "test".into(), name: "Test camera".into() }];
            }
        }
        self.cameras.clone()
    }
    fn sound(&mut self) -> Vec<AudioDevice> {
        if self.due(3, 3) {
            self.sound = audio_devices::list_audio_devices().unwrap_or_default();
        }
        self.sound.clone()
    }
}
enum Dialog {
    Place {
        key: u64,
        marked: bool,
    },
    Color {
        key: u64,
        marked: bool,
    },
    Text {
        key: u64,
        marked: bool,
    },
    Pad {
        key: u64,
        marked: bool,
        pads: Box<PadStudio>,
    },
    Camera {
        key: u64,
        marked: bool,
        ask: Box<CameraSetup>,
    },
    /// Before the virtual camera is added to Windows for the first time.
    FirstCamera,
    Web {
        key: u64,
        url: String,
        css: String,
        size: [u32; 2],
        error: Option<String>,
    },
}
enum Drag {
    Pan(Vec2, Pos2),
    Marquee(Pos2),
    Move {
        from: Pos2,
        items: Vec<(u64, Shape)>,
        bounds: Rect,
        moved: bool,
        pick: Option<u64>,
    },
    Size {
        key: u64,
        side: [i8; 2],
        was: Shape,
        moved: bool,
    },
    Turn {
        key: u64,
        was: Shape,
        moved: bool,
    },
}

// ------------------------------------------------------------------- meters
/// Fall and hold as in OBS: 20 dB in 1.7 s by default, the peak line stays 20 s.
struct Meter {
    level: [f32; 2],
    peak: [f32; 2],
    since: [Instant; 2],
    clip: Option<Instant>,
    last: Instant,
}
impl Meter {
    fn new(now: Instant) -> Self {
        Self {
            level: [FLOOR; 2],
            peak: [FLOOR; 2],
            since: [now; 2],
            clip: None,
            last: now,
        }
    }
    /// True while something is still moving and another picture is needed.
    fn step(&mut self, input: [f32; 2], clipped: bool, fall: f32, now: Instant) -> bool {
        let dt = now.duration_since(self.last).as_secs_f32().min(0.25);
        self.last = now;
        let mut moving = false;
        for i in 0..2 {
            let v = input[i];
            let l = &mut self.level[i];
            // Up within about two pictures, down at a steady speed.
            *l = if v >= *l {
                let next = *l + (v - *l) * (1.0 - (-dt / 0.012).exp());
                if v - next < 0.1 { v } else { next }
            } else {
                v.max(*l - fall * dt)
            };
            moving |= (*l - v).abs() > 0.01;
            if v >= self.peak[i] || now.duration_since(self.since[i]).as_secs() >= 20 {
                (self.peak[i], self.since[i]) = (v, now);
            }
        }
        if clipped || input[0].max(input[1]) >= -0.5 {
            self.clip = Some(now);
        }
        moving
    }
    fn loud(&self, now: Instant) -> bool {
        self.clip
            .is_some_and(|t| now.duration_since(t).as_secs_f32() < 1.5)
    }
}
fn zone(db: f32) -> usize {
    match db {
        d if d >= -9.0 => 2,
        d if d >= -20.0 => 1,
        _ => 0,
    }
}
/// Test builds only: writes how many meter pictures were drawn.
#[cfg(feature = "ui-script")]
fn count_meter() {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if let Some(f) = std::env::var_os("REPLAY_STUDIO_METER_LOG") {
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = std::fs::write(f, n.to_string());
    }
}
fn paint_meter(p: &egui::Painter, area: Rect, up: bool, m: &Meter, muted: bool) {
    const LIT: [u32; 3] = [0x56d68a, 0xf0c542, 0xee4b3c];
    const DARK: [u32; 3] = [0x21492f, 0x5a4a1b, 0x5c2622];
    const GREY: [u32; 3] = [0x5d6063, 0x8a8d90, 0xb0b2b4];
    let rgb = |c: u32| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let lit = if muted { GREY } else { LIT };
    let (len, thick) = match up {
        true => (area.height(), area.width()),
        false => (area.width(), area.height()),
    };
    let bar = ((thick - 2.0) / 2.0).max(1.0);
    let to = |db: f32| (1.0 - db / FLOOR).clamp(0.0, 1.0) * len;
    for side in 0..2 {
        let across = side as f32 * (bar + 2.0);
        let part = |a: f32, b: f32, c: u32| {
            let r = if up {
                Rect::from_min_max(
                    pos2(area.left() + across, area.bottom() - b),
                    pos2(area.left() + across + bar, area.bottom() - a),
                )
            } else {
                Rect::from_min_max(
                    pos2(area.left() + a, area.top() + across),
                    pos2(area.left() + b, area.top() + across + bar),
                )
            };
            p.rect_filled(r, 0.0, rgb(c));
        };
        let now = to(m.level[side]);
        for (z, (low, high)) in [(FLOOR, -20.0), (-20.0, -9.0), (-9.0, 0.0)].into_iter().enumerate() {
            let (a, b) = (to(low), to(high));
            let end = now.clamp(a, b); // to a part of a pixel, so it glides
            if end > a {
                part(a, end, lit[z]);
            }
            if end < b {
                part(end, b, DARK[z]);
            }
        }
        if m.peak[side] > FLOOR + 1.0 {
            let at = to(m.peak[side]).max(2.0);
            part(at - 2.0, at, lit[zone(m.peak[side])]);
        }
    }
}
/// Fader position and dB use the same curve everywhere.
pub(crate) fn fader(db: f32) -> f32 {
    if db <= FLOOR + 0.5 {
        0.0
    } else {
        10f32.powf(db / 60.0).min(1.0)
    }
}
pub(crate) fn fader_db(at: f32) -> f32 {
    if at <= 0.0 {
        FLOOR
    } else {
        (60.0 * at.log10()).max(FLOOR)
    }
}
pub(crate) fn db_text(db: f32) -> String {
    if db <= FLOOR + 0.5 {
        "-∞ dB".into()
    } else {
        format!("{:.1} dB", if db.abs() < 0.05 { 0.0 } else { db })
    }
}
pub(crate) fn sound_icon(s: &audio_plan::PlannedSource) -> &'static str {
    let l = s.selection.label.to_lowercase();
    match s.selection.device.flow {
        AudioFlow::Capture => "mic",
        _ if l.starts_with("chat") || l.contains("voice") => "chat",
        _ if l.starts_with("media") || l.contains("music") => "music",
        _ if l.starts_with("game") => "pad",
        _ => "vol",
    }
}
fn kind_icon(k: Kind) -> &'static str {
    match k {
        Kind::Game | Kind::Pad => "pad",
        Kind::Window => "win",
        Kind::Display => "cap",
        Kind::Camera => "cam",
        Kind::Text => "txt",
        Kind::Image => "img",
        Kind::Media => "lib",
        _ => "web",
    }
}

// ----------------------------------------------------------------- snapping
/// Smallest move that puts one of `at` on one of `lines`, and that line.
fn near(at: &[f32], lines: &[f32], reach: f32) -> Option<(f32, f32)> {
    let mut best: Option<(f32, f32)> = None;
    for a in at {
        for l in lines {
            let d = l - a;
            if d.abs() <= reach && best.is_none_or(|b| d.abs() < b.0.abs()) {
                best = Some((d, *l));
            }
        }
    }
    best
}
/// Resizes from one side or corner. The opposite side stays where it is, also
/// when the source is turned or cropped.
fn resized(was: &Shape, side: [i8; 2], to: Pos2, keep: bool) -> Shape {
    let own = was.own(to - was.at);
    let seen = was.seen();
    let [hx, hy] = side.map(f32::from);
    let mut k = vec2(1.0, 1.0);
    if hx != 0.0 {
        let fixed = if hx > 0.0 { seen.left() } else { seen.right() };
        k.x = ((own.x - fixed) * hx).max(12.0) / seen.width().max(1.0);
    }
    if hy != 0.0 {
        let fixed = if hy > 0.0 { seen.top() } else { seen.bottom() };
        k.y = ((own.y - fixed) * hy).max(12.0) / seen.height().max(1.0);
    }
    if keep && hx != 0.0 && hy != 0.0 {
        k = Vec2::splat(k.x.max(k.y));
    }
    let mut s = *was;
    s.size = s.size * k;
    let anchor = |r: Rect| {
        vec2(
            r.center().x - hx * r.width() / 2.0,
            r.center().y - hy * r.height() / 2.0,
        )
    };
    s.at += was.out(anchor(seen)) - s.out(anchor(s.seen()));
    s
}
/// Moves one or two edges of what can be seen; the picture itself stays put.
fn cropped(was: &Shape, side: [i8; 2], to: Pos2) -> Shape {
    let own = was.own(to - was.at);
    let h = was.size / 2.0;
    let mut s = *was;
    let room = |other: f32| (0.95 - other).clamp(0.0, 0.9);
    let tidy = |v: f32| if v < 0.004 { 0.0 } else { v };
    match side[0] {
        -1 => s.crop[0] = tidy(((own.x + h.x) / was.size.x).clamp(0.0, room(s.crop[1]))),
        1 => s.crop[1] = tidy(((h.x - own.x) / was.size.x).clamp(0.0, room(s.crop[0]))),
        _ => (),
    }
    match side[1] {
        -1 => s.crop[2] = tidy(((own.y + h.y) / was.size.y).clamp(0.0, room(s.crop[3]))),
        1 => s.crop[3] = tidy(((h.y - own.y) / was.size.y).clamp(0.0, room(s.crop[2]))),
        _ => (),
    }
    s
}
fn child(ui: &mut Ui, r: Rect, name: &str) -> Ui {
    let mut c = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(name)
            .max_rect(r)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    c.set_clip_rect(r.intersect(ui.clip_rect()));
    c
}
fn dashed(p: &egui::Painter, a: Pos2, b: Pos2, s: Stroke, dash: f32) {
    p.extend(egui::Shape::dashed_line(&[a, b], s, dash, dash));
}

impl App {
    pub(crate) fn capture(&mut self, ui: &mut Ui) {
        self.studio.take_frame(ui.ctx());
        let area = ui.max_rect();
        let dock_h = if ui.ctx().content_rect().height() <= 640.0 {
            212.0
        } else {
            244.0
        };
        let (top, dock) = area.split_top_bottom_at_y(area.bottom() - dock_h);
        let show = self.extras.latest && ui.ctx().content_rect().width() >= 1180.0;
        let (stage, side) = top.split_left_right_at_x(top.right() - if show { 304.0 } else { 0.0 });
        self.stage_view(&mut child(ui, stage, "stage"));
        let mut first = None;
        if show {
            vline(ui.painter(), side.left() + 0.5, side);
            first = self.latest_clips(&mut child(ui, side.shrink2(vec2(16.0, 0.0)), "latest"));
        }
        self.docks(ui, dock);
        self.fly(ui.ctx(), first);
        self.capture_dialog(ui.ctx());
        self.popout(ui.ctx());
    }

    // ---------------------------------------------------------------- preview
    fn stage_view(&mut self, ui: &mut Ui) {
        let area = ui.max_rect();
        let p = ui.painter().clone();
        p.rect_filled(area, 0.0, STAGE);
        let r = ui.interact(area, ui.id().with("canvas"), Sense::click_and_drag());
        let canvas = self.studio.canvas;
        let room = area.size().max(vec2(20.0, 20.0));
        let fit = (room.x / canvas.x).min(room.y / canvas.y);
        if self.stage.zoom == 0.0 {
            self.stage.pan = Vec2::ZERO;
        }
        let k = if self.stage.zoom > 0.0 {
            self.stage.zoom
        } else {
            fit
        };
        let paper = Rect::from_center_size(area.center() + self.stage.pan, canvas * k);
        p.rect_filled(paper, 0.0, Color32::BLACK);
        if let Some(t) = &self.studio.texture {
            let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            p.image(t.id(), paper, uv, Color32::WHITE);
        }
        let to_screen = |q: Pos2| paper.min + q.to_vec2() * k;
        let to_canvas = |q: Pos2| ((q - paper.min) / k).to_pos2();

        self.stage_input(ui, &r, k, fit, to_canvas);

        // Lines and handles.
        if self.extras.safe {
            let faint = pen(1.0, Color32::from_white_alpha(120));
            let a = paper.shrink2(paper.size() * 0.05);
            p.rect_stroke(a, 0.0, faint, StrokeKind::Inside);
            let b = paper.shrink2(paper.size() * 0.1);
            let c = [
                b.left_top(),
                b.right_top(),
                b.right_bottom(),
                b.left_bottom(),
            ];
            for i in 0..4 {
                dashed(&p, c[i], c[(i + 1) % 4], faint, 5.0);
            }
        }
        for (i, g) in self.stage.guides.iter().enumerate() {
            if let Some(g) = g {
                let s = pen(1.0, ACCENT);
                match i {
                    0 => p.vline(to_screen(pos2(*g, 0.0)).x, paper.y_range(), s),
                    _ => p.hline(paper.x_range(), to_screen(pos2(0.0, *g)).y, s),
                };
            }
        }
        let locked_all = self.extras.lock_preview;
        for row in self
            .studio
            .scene()
            .rows
            .iter()
            .filter(|r| self.studio.selected.contains(&r.key))
        {
            let s = self.studio.shape(row);
            let c = s.corners().map(to_screen);
            let held = row.layer.locked || locked_all;
            let edge = pen(1.5, if held { DIM } else { TEXT });
            for i in 0..4 {
                let (a, b) = (c[i], c[(i + 1) % 4]);
                if row.layer.visible {
                    p.line_segment([a, b], edge);
                } else {
                    dashed(&p, a, b, edge, 5.0);
                }
                let side = [2, 1, 3, 0][i]; // top, right, bottom, left
                if s.crop[side] > 0.0 && self.extras.crop_lines {
                    dashed(&p, a, b, pen(3.0, ACCENT), 6.0);
                }
            }
            if !held && self.studio.selected.len() == 1 {
                let (handles, turn) = handles(&s, to_screen);
                p.line_segment([handles[1].1, turn], pen(1.0, TEXT));
                for (_, h) in handles {
                    let b = Rect::from_center_size(h, Vec2::splat(9.0));
                    p.rect_filled(b, 1.0, TEXT);
                    p.rect_stroke(b, 1.0, pen(1.0, BG), StrokeKind::Outside);
                }
                p.circle(turn, 5.0, TEXT, pen(1.0, BG));
            }
        }
        if let (Some(Drag::Marquee(from)), Some(at)) = (&self.stage.drag, r.interact_pointer_pos())
        {
            let m = Rect::from_two_pos(to_screen(*from), at);
            p.rect_filled(m, 0.0, Color32::from_white_alpha(14));
            p.rect_stroke(m, 0.0, pen(1.0, TEXT), StrokeKind::Inside);
        }
        if let Some(row) = self.studio.one() {
            let s = self.studio.shape(row);
            let mid = s.at + s.out(s.seen().center().to_vec2());
            let at = mid - s.seen().size() / 2.0;
            let z = s.seen().size();
            let mut text = format!("{:.0} × {:.0} at {:.0}, {:.0}", z.x, z.y, at.x, at.y);
            if s.rot.abs() > 0.05 {
                text += &format!(", turned {:.0}°", s.rot);
            }
            let q = area.left_bottom() + vec2(12.0, -9.0);
            let g = p.layout_no_wrap(text, num(13.0), MUTED);
            let r = Align2::LEFT_BOTTOM.anchor_size(q, g.size());
            p.rect_filled(
                r.expand2(vec2(6.0, 3.0)),
                4.0,
                Color32::from_black_alpha(190),
            );
            p.galley(r.min, g, MUTED);
        }
        let text = format!("{:.0}%", k * 100.0);
        let zr = Rect::from_min_max(
            area.right_bottom() - vec2(56.0, 28.0),
            area.right_bottom() - vec2(6.0, 4.0),
        );
        let z = ui.interact(zr, ui.id().with("zoom"), Sense::click());
        z.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Preview size"));
        let c = if self.stage.zoom > 0.0 {
            TEXT
        } else {
            mix(MUTED, TEXT, warm(ui, &z))
        };
        // Out of the way while nobody is changing the preview.
        if self.stage.zoom > 0.0 || ui.rect_contains_pointer(area) {
            p.rect_filled(zr, 4.0, Color32::from_black_alpha(190));
            p.text(zr.center(), Align2::CENTER_CENTER, text, num(13.0), c);
        }
        drop_menu(&z, |ui| self.zoom_menu(ui));
        self.stage_message(ui, area);
        right_menu(&r, |ui| {
            if self.studio.selected.is_empty() {
                self.preview_menu(ui);
            } else {
                self.source_menu(ui);
            }
        });
    }
    /// What to do next when there is no picture.
    fn stage_message(&mut self, ui: &mut Ui, area: Rect) {
        let rows = &self.studio.scene().rows;
        let lost = rows
            .iter()
            .any(|r| r.source.is_none() && !r.hint.is_empty());
        let ready = self.studio.has_picture();
        if self.studio.texture.is_some() && (!lost || ready) {
            // Black without a word looks broken: say why there is no picture.
            if let Some(why) = self.studio.no_picture() {
                let r = Rect::from_center_size(area.center(), vec2(460.0, 44.0)).intersect(area);
                ui.painter().rect_filled(r, 8.0, Color32::from_black_alpha(200));
                line(ui.painter(), r.center(), Align2::CENTER_CENTER, &why, body(15.0), TEXT, r.width() - 24.0);
            }
            return;
        }
        let place = self.studio.game_name().is_some();
        let hidden = !rows.is_empty() && rows.iter().all(|r| !r.layer.visible);
        let waiting = self.preset_name().filter(|_| !ready && place && !hidden);
        let waiting = waiting.map(|n| format!("Waiting for {n} to open"));
        let why = self.studio.why.clone();
        let (text, act) = if let Some(w) = &waiting {
            (w.as_str(), "")
        } else if hidden {
            ("Everything in this scene is hidden", "")
        } else if rows.is_empty() && self.studio.scenes.len() > 1 {
            ("This scene is empty", "Add a source")
        } else if rows.is_empty() {
            ("Nothing to capture yet", "Pick a game")
        } else if !ready && lost {
            ("Your sources are saved. Connect them to start", "Connect")
        } else if !ready {
            ("This scene has nothing connected", "Pick a game")
        } else if !self.studio.preview {
            ("Preview is off. Recording still works", "Show preview")
        } else {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            match &why {
                Some(w) => (w.as_str(), ""),
                None if self.desktop.covered() => ("The preview is paused while other windows hide the app", ""),
                None if self.studio.no_picture_since.is_some_and(|t| t.elapsed() > Duration::from_secs(10)) => {
                    ("Still no picture. Updating your graphics driver can help", "")
                }
                None => ("Starting the preview", ""),
            }
        };
        let c = area.center();
        let mut u = child(ui, Rect::from_center_size(c, vec2(460.0, 90.0)), "message");
        u.vertical_centered(|ui| {
            label(ui, text, body(15.0), MUTED);
            ui.add_space(8.0);
            if act.is_empty() {
                return;
            }
            let b = button(
                ui,
                act,
                Look {
                    main: true,
                    after: if matches!(act, "Pick a game" | "Add a source") { "down" } else { "" },
                    ..Default::default()
                },
            );
            match act {
                "Pick a game" => drop_menu(&b, |ui| self.game_menu(ui)),
                "Add a source" => drop_menu(&b, |ui| self.add_menu(ui)),
                "Connect" if b.clicked() => {
                    self.studio.reconnect(self.qa_title.as_deref());
                    self.studio.preview = true;
                }
                "Show preview" if b.clicked() => {
                    self.studio.preview = true;
                    wake();
                }
                _ => (),
            }
        });
    }
    fn stage_input(
        &mut self,
        ui: &Ui,
        r: &Response,
        k: f32,
        fit: f32,
        to_canvas: impl Fn(Pos2) -> Pos2,
    ) {
        use egui::PointerButton::{Middle, Primary, Secondary};
        let (mods, space, wheel) =
            ui.input(|i| (i.modifiers, i.key_down(egui::Key::Space), i.zoom_delta()));
        if r.hovered() && wheel != 1.0 {
            self.stage.zoom = (k * if wheel > 1.0 { 1.12 } else { 1.0 / 1.12 }).clamp(0.1, 4.0);
        }
        let Some(at) = r.interact_pointer_pos().or(r.hover_pos()) else {
            self.stage.drag = None;
            return;
        };
        let here = to_canvas(at);
        let lock = self.extras.lock_preview;
        let hit = |s: &live_studio::Studio, p: Pos2| {
            let mut rows = s.scene().rows.iter().rev();
            rows.find(|r| r.layer.visible && !r.layer.locked && s.shape(r).hit(p))
                .map(|r| r.key)
        };
        if r.hovered() && ui.input(|i| i.pointer.button_pressed(Secondary)) && !lock {
            match hit(&self.studio, here) {
                Some(key) if !self.studio.selected.contains(&key) => {
                    self.studio.selected = vec![key]
                }
                None => self.studio.selected.clear(),
                _ => (),
            }
        }
        // Handles of the one picked source.
        let one = self.studio.one().filter(|r| !r.layer.locked && !lock);
        let mut grip = None;
        if let Some(row) = one {
            let s = self.studio.shape(row);
            let origin = at - here.to_vec2() * k;
            let (handles, turn) = handles(&s, |q| origin + q.to_vec2() * k);
            if turn.distance(at) < 9.0 {
                grip = Some(Drag::Turn {
                    key: row.key,
                    was: s,
                    moved: false,
                });
            } else if let Some((side, _)) = handles
                .iter()
                .find(|(_, h)| (h.x - at.x).abs() <= 7.0 && (h.y - at.y).abs() <= 7.0)
            {
                let turned = s.out(vec2(f32::from(side[0]), f32::from(side[1])));
                let a = turned.angle().to_degrees().rem_euclid(180.0);
                use egui::CursorIcon as C;
                ui.ctx().set_cursor_icon(match a {
                    a if !(22.5..157.5).contains(&a) => C::ResizeHorizontal,
                    a if a < 67.5 => C::ResizeNwSe,
                    a if a < 112.5 => C::ResizeVertical,
                    _ => C::ResizeNeSw,
                });
                grip = Some(Drag::Size {
                    key: row.key,
                    side: *side,
                    was: s,
                    moved: false,
                });
            }
        }
        let pressed = |b| r.hovered() && ui.input(|i| i.pointer.button_pressed(b));
        if pressed(Middle) || pressed(Primary) && space {
            if self.stage.zoom == 0.0 {
                self.stage.zoom = fit;
            }
            self.stage.drag = Some(Drag::Pan(self.stage.pan, at));
        } else if pressed(Primary) && !lock {
            r.request_focus();
            let top = hit(&self.studio, here);
            if grip.is_some() {
                self.stage.drag = grip;
            } else if mods.command || mods.shift {
                if let Some(key) = top {
                    let l = &mut self.studio.selected;
                    match l.iter().position(|q| *q == key) {
                        Some(i) => {
                            l.remove(i);
                        }
                        None => l.push(key),
                    }
                }
            } else {
                let picked = &self.studio.selected;
                let over = self.studio.scene().rows.iter().any(|r| {
                    picked.contains(&r.key) && !r.layer.locked && self.studio.shape(r).hit(here)
                });
                if !over && let Some(key) = top {
                    self.studio.selected = vec![key];
                }
                if over || top.is_some() {
                    let rows = self.studio.scene().rows.iter();
                    let items: Vec<_> = rows
                        .filter(|r| self.studio.selected.contains(&r.key) && !r.layer.locked)
                        .map(|r| (r.key, self.studio.shape(r)))
                        .collect();
                    let bounds = items
                        .iter()
                        .fold(Rect::NOTHING, |b, i| b.union(i.1.bounds()));
                    self.stage.drag = Some(Drag::Move {
                        from: here,
                        items,
                        bounds,
                        moved: false,
                        pick: top,
                    });
                } else {
                    self.studio.selected.clear();
                    self.stage.drag = Some(Drag::Marquee(here));
                }
            }
        }
        if r.double_clicked()
            && !lock
            && let Some(key) = hit(&self.studio, here)
        {
            self.studio.selected = vec![key];
            self.stage.drag = None;
            self.stage.dialog = Some(Dialog::Place { key, marked: false });
            return;
        }
        let Some(mut drag) = self.stage.drag.take() else {
            return;
        };
        self.stage.guides = [None; 2];
        let reach = self.extras.snap_px as f32 / k;
        let snap = self.extras.snap && !mods.command;
        match &mut drag {
            Drag::Pan(was, from) => self.stage.pan = *was + (at - *from),
            Drag::Marquee(from) => {
                let area = Rect::from_two_pos(*from, here);
                if area.width().max(area.height()) > 3.0 / k {
                    let rows = self.studio.scene().rows.iter();
                    self.studio.selected = rows
                        .filter(|r| r.layer.visible && !r.layer.locked)
                        .filter(|r| self.studio.shape(r).bounds().intersects(area))
                        .map(|r| r.key)
                        .collect();
                }
            }
            Drag::Move {
                from,
                items,
                bounds,
                moved,
                ..
            } => {
                let mut d = here - *from;
                if *moved || d.length() >= 3.0 / k {
                    if !std::mem::replace(moved, true) {
                        self.studio.mark();
                    }
                    if mods.shift {
                        if d.x.abs() > d.y.abs() {
                            d.y = 0.0
                        } else {
                            d.x = 0.0
                        }
                    }
                    if snap {
                        let [xs, ys] = self.snap_lines();
                        let b = bounds.translate(d);
                        if let Some((by, l)) =
                            near(&[b.left(), b.center().x, b.right()], &xs, reach)
                        {
                            d.x += by;
                            self.stage.guides[0] = Some(l);
                        }
                        if let Some((by, l)) =
                            near(&[b.top(), b.center().y, b.bottom()], &ys, reach)
                        {
                            d.y += by;
                            self.stage.guides[1] = Some(l);
                        }
                    }
                    for (key, was) in items.iter() {
                        let mut s = *was;
                        s.at += d;
                        self.studio.place(*key, s);
                    }
                }
            }
            Drag::Size {
                key,
                side,
                was,
                moved,
            } => {
                if ui.input(|i| i.pointer.delta()) != Vec2::ZERO || *moved {
                    if !std::mem::replace(moved, true) {
                        self.studio.mark();
                    }
                    let mut to = here;
                    let mut on = [false; 2];
                    if snap && was.rot.abs() < 0.05 {
                        let [xs, ys] = self.snap_lines();
                        if side[0] != 0
                            && let Some((by, l)) = near(&[to.x], &xs, reach)
                        {
                            to.x += by;
                            on[0] = true;
                            self.stage.guides[0] = Some(l);
                        }
                        if side[1] != 0
                            && let Some((by, l)) = near(&[to.y], &ys, reach)
                        {
                            to.y += by;
                            on[1] = true;
                            self.stage.guides[1] = Some(l);
                        }
                    }
                    let s = if mods.alt {
                        cropped(was, *side, to)
                    } else {
                        // One snapped edge decides the size of a corner drag.
                        let keep = !mods.shift;
                        if keep && side[0] != 0 && side[1] != 0 && on[0] != on[1] {
                            let solo = if on[0] { [side[0], 0] } else { [0, side[1]] };
                            let one = resized(was, solo, to, false);
                            let k = if on[0] {
                                one.size.x / was.size.x
                            } else {
                                one.size.y / was.size.y
                            };
                            let seen = was.seen();
                            let far = vec2(
                                seen.center().x + f32::from(side[0]) * seen.width() * (k - 0.5),
                                seen.center().y + f32::from(side[1]) * seen.height() * (k - 0.5),
                            );
                            resized(was, *side, was.at + far, true)
                        } else {
                            resized(was, *side, to, keep)
                        }
                    };
                    self.studio.place(*key, s);
                }
            }
            Drag::Turn { key, was, moved } => {
                if ui.input(|i| i.pointer.delta()) != Vec2::ZERO || *moved {
                    if !std::mem::replace(moved, true) {
                        self.studio.mark();
                    }
                    let mid = was.bounds().center();
                    let mut a = (here - mid).angle().to_degrees() + 90.0;
                    if !mods.command {
                        let eighth = (a / 45.0).round() * 45.0;
                        if mods.shift {
                            a = (a / 15.0).round() * 15.0;
                        } else if (a - eighth).abs() < 5.0 {
                            a = eighth;
                        }
                    }
                    let mut s = *was;
                    s.turn_to(a.round());
                    self.studio.place(*key, s);
                }
            }
        }
        if ui.input(|i| i.pointer.any_down()) {
            self.stage.drag = Some(drag);
        } else {
            self.stage.guides = [None; 2];
            if let Drag::Move {
                moved: false,
                pick: Some(key),
                ..
            } = drag
            {
                self.studio.selected = vec![key];
            }
        }
    }
    fn snap_lines(&self) -> [Vec<f32>; 2] {
        let c = self.studio.canvas;
        let (mut x, mut y) = (vec![], vec![]);
        if self.extras.snap_edges {
            x.extend([0.0, c.x]);
            y.extend([0.0, c.y]);
        }
        if self.extras.snap_center {
            x.push(c.x / 2.0);
            y.push(c.y / 2.0);
        }
        if self.extras.snap_sources {
            for r in &self.studio.scene().rows {
                if r.layer.visible && !self.studio.selected.contains(&r.key) {
                    let b = self.studio.shape(r).bounds();
                    x.extend([b.left(), b.right()]);
                    y.extend([b.top(), b.bottom()]);
                }
            }
        }
        [x, y]
    }
    pub(crate) fn capture_keys(&mut self, ctx: &egui::Context) {
        for id in [
            "src:eye",
            "src:lock",
            "src:fit",
            "src:reset",
            "src:stretch",
            "src:center",
        ] {
            if self.pressed(ctx, id) {
                self.studio.act(id);
            }
        }
        if self.pressed(ctx, "src:edit") {
            match self.studio.one().map(|r| r.key) {
                Some(key) => self.stage.dialog = Some(Dialog::Place { key, marked: false }),
                None => self.note = Some("Pick one source first".into()),
            }
        }
        if Self::typing(ctx) {
            return;
        }
        // Arrow keys and copying belong to a focused slider or button first.
        let none = ctx.memory(|m| m.focused()).is_none() || self.stage_focused(ctx);
        let (mut by, mut del, mut copy, mut paste, mut all) =
            (Vec2::ZERO, false, false, false, false);
        ctx.input(|i| {
            for e in &i.events {
                match e {
                    egui::Event::Copy => copy = true,
                    egui::Event::Paste(_) => paste = true,
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers: m,
                        ..
                    } => {
                        let step = if m.shift { 10.0 } else { 1.0 };
                        match key {
                            egui::Key::ArrowLeft => by.x -= step,
                            egui::Key::ArrowRight => by.x += step,
                            egui::Key::ArrowUp => by.y -= step,
                            egui::Key::ArrowDown => by.y += step,
                            egui::Key::Delete => del = true,
                            egui::Key::A if m.command => all = true,
                            // An empty clipboard sends no paste event.
                            egui::Key::V if m.command => paste = true,
                            _ => (),
                        }
                    }
                    _ => (),
                }
            }
        });
        if by != Vec2::ZERO && none && !self.studio.selected.is_empty() && !self.extras.lock_preview
        {
            self.studio.nudge(by);
        }
        if del {
            self.studio.remove_picked();
        }
        if copy {
            self.copy_source();
        }
        if paste {
            self.paste_source();
        }
        if all {
            let rows = &self.studio.scene().rows;
            self.studio.selected = rows
                .iter()
                .filter(|r| !r.layer.locked)
                .map(|r| r.key)
                .collect();
        }
    }
    fn stage_focused(&self, ctx: &egui::Context) -> bool {
        // The canvas takes focus on a click and has no keys of its own.
        let id = ctx.memory(|m| m.focused());
        id.is_some_and(|f| {
            ctx.read_response(f)
                .is_some_and(|r| r.rect.height() > 120.0)
        })
    }
    fn copy_source(&mut self) {
        if let Some(r) = self.studio.one() {
            self.note = Some(format!("{} copied", r.name));
            self.stage.copied = Some(r.clone());
        }
    }
    fn paste_source(&mut self) {
        let Some(mut row) = self.stage.copied.clone() else {
            return;
        };
        // A new pick of the same thing, so both are drawn on their own.
        if let Some(s) = row.source.clone() {
            let hint = row.hint.clone();
            row.bind(s, hint);
        }
        if let Some(key) = self.studio.insert(row) {
            let mut s = self.studio.shape(self.studio.row(key).unwrap());
            s.at += vec2(40.0, 40.0);
            self.studio.place(key, s);
        }
    }

    // ------------------------------------------------------------------ menus
    /// The list at the top left: games by name, then everything else.
    pub(crate) fn game_menu(&mut self, ui: &mut Ui) {
        let list = self.stage.lists.windows(self.qa_title.as_deref());
        let own: Vec<_> = self
            .extras
            .games
            .iter()
            .map(|g| {
                let name = g.file_stem().unwrap_or_default().to_string_lossy();
                (g.to_string_lossy().into_owned(), name.into_owned())
            })
            .collect();
        let all = PRESETS.iter().map(|n| (n.to_string(), n.to_string()));
        let mut chosen = None;
        for (id, name) in all.chain(own.clone()) {
            let window = list.iter().find(|w| self.is_preset(&id, w));
            let open = window.is_some();
            let mut logo = self.game_art.of(ui.ctx(), &id);
            if let Some(w) = window {
                self.game_art.open(ui.ctx(), &id, || window_targets::program_of(w.pid));
                logo = self.game_art.of(ui.ctx(), &id);
            }
            let o = Item {
                mark: Some(Mark(logo, &name)),
                on: self.extras.preset == id,
                key: if open { "Open" } else { "" },
                ..Default::default()
            };
            if item(ui, &name.chars().take(30).collect::<String>(), o) {
                chosen = Some(id);
            }
        }
        if let Some(id) = chosen {
            self.choose_preset(id);
        }
        menu_line(ui);
        let ico = |icon| Item {
            icon,
            ..Default::default()
        };
        submenu(ui, "Whole screen", ico("cap"), |ui| {
            for d in self.stage.lists.displays() {
                if pick(ui, &display_label(&d)) {
                    self.choose_screen(d);
                }
            }
        });
        submenu(ui, "Another window", ico("win"), |ui| {
            if let Some(w) = one_window(ui, &list) {
                self.choose_window(&w);
            }
        });
        submenu(ui, "Add a game", ico("plus"), |ui| {
            menu_title(ui, "Open the game first, then pick it");
            if let Some(w) = one_window(ui, &list) {
                self.add_game(&w);
            }
        });
        if tick(ui, "Turn replay on with any game", self.extras.any_game) {
            self.extras.any_game = !self.extras.any_game;
            self.games.act_again();
            self.save_all_preferences();
        }
        if !own.is_empty() {
            submenu(ui, "Remove a game", ico("cls"), |ui| {
                for (i, (id, name)) in own.iter().enumerate() {
                    if pick(ui, name) {
                        self.extras.games.remove(i);
                        if self.extras.preset == *id {
                            self.extras.preset.clear();
                        }
                        self.save_all_preferences();
                    }
                }
            });
        }
    }
    fn screen_items(&mut self, ui: &mut Ui, bind: Option<u64>) {
        for d in self.stage.lists.displays() {
            let name = display_label(&d);
            if pick(ui, &name) {
                self.connect(bind, Kind::Display, Source::Display(d), name);
            }
        }
    }
    fn window_items(&mut self, ui: &mut Ui, bind: Option<u64>, kind: Kind) {
        let list = self.stage.lists.windows(self.qa_title.as_deref());
        for w in &list {
            let title: String = w.title.chars().take(44).collect();
            if pick(ui, &title) {
                match PinnedWindowIdentity::pin(w) {
                    Ok(p) => self.connect(bind, kind, Source::Window(Arc::new(p)), w.title.clone()),
                    Err(e) => self.note = Some(format!("That window cannot be captured: {e}")),
                }
            }
        }
        if list.is_empty() {
            item(
                ui,
                "No open windows",
                Item {
                    off: true,
                    ..Default::default()
                },
            );
        }
    }
    fn camera_items(&mut self, ui: &mut Ui, bind: Option<u64>) {
        let list = self.stage.lists.cameras();
        for c in &list {
            if pick(ui, &c.name) {
                self.connect(
                    bind,
                    Kind::Camera,
                    Source::Camera(c.clone()),
                    c.name.clone(),
                );
            }
        }
        if list.is_empty() {
            item(
                ui,
                "No camera found",
                Item {
                    off: true,
                    ..Default::default()
                },
            );
        }
    }
    /// A fresh pick for a source that exists, or a new source.
    fn connect(&mut self, bind: Option<u64>, kind: Kind, source: Source, hint: String) {
        match bind {
            Some(key) => {
                self.studio.mark();
                if let Some(r) = self.studio.row_mut(key) {
                    r.bind(source, hint);
                }
                self.studio.changed();
            }
            None => {
                self.studio.add(kind, Some((source, hint)));
            }
        }
    }
    pub(crate) fn add_menu(&mut self, ui: &mut Ui) {
        let ico = |k| Item {
            icon: kind_icon(k),
            ..Default::default()
        };
        submenu(ui, "Game", ico(Kind::Game), |ui| {
            self.window_items(ui, None, Kind::Game)
        });
        submenu(ui, "Window", ico(Kind::Window), |ui| {
            self.window_items(ui, None, Kind::Window)
        });
        submenu(ui, "Whole screen", ico(Kind::Display), |ui| {
            self.screen_items(ui, None)
        });
        submenu(ui, "Camera", ico(Kind::Camera), |ui| {
            self.camera_items(ui, None)
        });
        if item(ui, "Text", ico(Kind::Text))
            && let Some(key) = self.studio.add(Kind::Text, None)
        {
            self.stage.dialog = Some(Dialog::Text { key, marked: true });
        }
        if item(ui, "Controller", ico(Kind::Pad))
            && let Some(key) = self.studio.add(Kind::Pad, None)
        {
            self.stage.dialog = Some(Dialog::Pad { key, marked: true, pads: Default::default() });
        }
        for (name, kind) in [("Image", Kind::Image), ("Video", Kind::Media)] {
            if item(ui, name, ico(kind))
                && let Some(key) = self.studio.add(kind, None)
            {
                self.studio.pick_file(self.hwnd, key);
            }
        }
        if item(ui, "Web page", ico(Kind::Browser))
            && let Some(key) = self.studio.add(Kind::Browser, None)
        {
            self.open_source_settings(key);
        }
    }
    fn zoom_menu(&mut self, ui: &mut Ui) {
        for (name, z) in [
            ("Fit the window", 0.0),
            ("50%", 0.5),
            ("100%", 1.0),
            ("200%", 2.0),
        ] {
            if tick(ui, name, self.stage.zoom == z) {
                (self.stage.zoom, self.stage.pan) = (z, Vec2::ZERO);
            }
        }
    }
    fn preview_menu(&mut self, ui: &mut Ui) {
        let key = |s: &Self, id: &str| pretty(s.extras.bind(id));
        submenu(ui, "Add source", Item::default(), |ui| self.add_menu(ui));
        let off = self.stage.copied.is_none();
        if item(
            ui,
            "Paste",
            Item {
                key: "Ctrl V",
                off,
                ..Default::default()
            },
        ) {
            self.paste_source();
        }
        menu_line(ui);
        let k = key(self, "action:toggle_preview");
        if item(
            ui,
            "Preview on",
            Item {
                on: self.studio.preview,
                key: &k,
                ..Default::default()
            },
        ) {
            self.studio.preview = !self.studio.preview;
            wake();
        }
        self.flag_item(ui, "Lock preview", "lock_preview");
        submenu(ui, "Preview size", Item::default(), |ui| self.zoom_menu(ui));
        submenu(ui, "Snapping", Item::default(), |ui| {
            self.flag_item(ui, "Snapping on", "snap");
            menu_line(ui);
            self.flag_item(ui, "Snap to screen edges", "snap_edges");
            self.flag_item(ui, "Snap to center", "snap_center");
            self.flag_item(ui, "Snap to other sources", "snap_sources");
        });
        self.flag_item(ui, "Show safe areas", "safe");
        menu_line(ui);
        let live = self.studio.previewing();
        for (name, full) in [
            ("Show full screen", true),
            ("Open in its own window", false),
        ] {
            if item(
                ui,
                name,
                Item {
                    off: !live,
                    ..Default::default()
                },
            ) {
                self.stage.popout = Some(full);
            }
        }
        let k = key(self, "action:screenshot");
        let off = !live && !self.active();
        if item(
            ui,
            "Take a screenshot",
            Item {
                key: &k,
                off,
                ..Default::default()
            },
        ) {
            self.screenshot(None);
        }
        menu_line(ui);
        let (undo, redo) = self.studio.can_undo();
        for (name, id, can) in [("Undo", "app:undo", undo), ("Redo", "app:redo", redo)] {
            let k = key(self, id);
            if item(
                ui,
                name,
                Item {
                    key: &k,
                    off: !can,
                    ..Default::default()
                },
            ) {
                self.studio.step(name == "Undo");
            }
        }
    }
    pub(crate) fn flag_item(&mut self, ui: &mut Ui, name: &str, flag: &str) {
        let on = self.extras.flag(flag).is_some_and(|f| *f);
        if tick(ui, name, on) {
            if let Some(f) = self.extras.flag(flag) {
                *f = !on;
            }
            self.save_all_preferences();
        }
    }
    fn source_menu(&mut self, ui: &mut Ui) {
        let Some(row) = self
            .studio
            .selected
            .last()
            .and_then(|k| self.studio.row(*k))
            .cloned()
        else {
            return;
        };
        let (key, l) = (row.key, &row.layer);
        let k = |id: &str| pretty(self.extras.bind(id));
        let keys = [
            "src:edit",
            "src:reset",
            "src:fit",
            "src:stretch",
            "src:center",
            "src:eye",
            "src:lock",
        ]
        .map(k);
        let held = l.locked;
        let many = self.studio.selected.len();
        menu_title(
            ui,
            &if many > 1 {
                format!("{many} sources")
            } else {
                row.name.clone()
            },
        );
        submenu(
            ui,
            "Position and size",
            Item {
                off: held,
                ..Default::default()
            },
            |ui| {
                let one = many == 1;
                if item(
                    ui,
                    "Edit position and size…",
                    Item {
                        key: &keys[0],
                        off: !one,
                        ..Default::default()
                    },
                ) {
                    self.stage.dialog = Some(Dialog::Place { key, marked: false });
                }
                menu_line(ui);
                if item(
                    ui,
                    "Copy position and size",
                    Item {
                        off: !one,
                        ..Default::default()
                    },
                ) {
                    self.stage.placed = Some((self.studio.shape(&row), l.flip_h, l.flip_v));
                    self.note = Some("Position and size copied".into());
                }
                let copied = self.stage.placed;
                if item(
                    ui,
                    "Paste position and size",
                    Item {
                        off: copied.is_none(),
                        ..Default::default()
                    },
                ) && let Some((s, h, v)) = copied
                {
                    self.studio.edit(|r, natural, canvas| {
                        s.put(&mut r.layer, natural, canvas);
                        (r.layer.flip_h, r.layer.flip_v) = (h, v);
                    });
                }
                for (name, id, key, on) in [
                    ("Reset", "src:reset", &keys[1][..], false),
                    ("", "", "", false),
                    ("Turn 90° right", "turn:right", "", false),
                    ("Turn 90° left", "turn:left", "", false),
                    ("Turn 180°", "turn:half", "", false),
                    ("", "", "", false),
                    ("Flip sideways", "flip:h", "", l.flip_h),
                    ("Flip upside down", "flip:v", "", l.flip_v),
                    ("", "", "", false),
                    ("Fit to screen", "src:fit", &keys[2], false),
                    ("Stretch to screen", "src:stretch", &keys[3], false),
                    ("Center", "src:center", &keys[4], false),
                    ("Center up and down", "center:v", "", false),
                    ("Center side to side", "center:h", "", false),
                ] {
                    if name.is_empty() {
                        menu_line(ui);
                    } else if item(
                        ui,
                        name,
                        Item {
                            key,
                            on,
                            ..Default::default()
                        },
                    ) {
                        self.studio.act(id);
                    }
                }
            },
        );
        let off = held || l.crop == [0.0; 4];
        if item(
            ui,
            "Remove crop",
            Item {
                off,
                ..Default::default()
            },
        ) {
            self.studio.act("src:uncrop");
        }
        submenu(ui, "Order", Item::default(), |ui| {
            for (name, to) in [
                ("Bring to front", 2),
                ("Bring forward", 1),
                ("Send backward", -1),
                ("Send to back", -2),
            ] {
                if pick(ui, name) {
                    self.studio.order(key, to);
                }
            }
        });
        menu_line(ui);
        self.pick_again(ui, &row);
        submenu(
            ui,
            "Blending",
            Item {
                off: held,
                ..Default::default()
            },
            |ui| {
                for b in Blend::ALL {
                    if tick(ui, &format!("{b:?}"), l.blend == b) {
                        self.studio.edit(|r, _, _| r.layer.blend = b);
                    }
                }
            },
        );
        submenu(
            ui,
            "Scaling",
            Item {
                off: held,
                ..Default::default()
            },
            |ui| {
                for (name, sharp) in [("Smooth", false), ("Sharp pixels", true)] {
                    if tick(ui, name, l.sharp == sharp) {
                        self.studio.edit(|r, _, _| r.layer.sharp = sharp);
                    }
                }
            },
        );
        if item(
            ui,
            "Color and opacity…",
            Item {
                off: held,
                ..Default::default()
            },
        ) {
            self.stage.dialog = Some(Dialog::Color { key, marked: false });
        }
        menu_line(ui);
        if item(
            ui,
            "Copy",
            Item {
                key: "Ctrl C",
                ..Default::default()
            },
        ) {
            self.studio.selected = vec![key];
            self.copy_source();
        }
        let off = self.stage.copied.is_none();
        if item(
            ui,
            "Paste",
            Item {
                key: "Ctrl V",
                off,
                ..Default::default()
            },
        ) {
            self.paste_source();
        }
        if pick(ui, "Rename…") {
            self.ask(Ask::RenameSource(key), &row.name);
        }
        let off =
            !(self.studio.previewing() || self.active()) || row.source.is_none() || !l.visible;
        if item(
            ui,
            "Screenshot of this source",
            Item {
                off,
                ..Default::default()
            },
        ) {
            self.screenshot(Some(key));
        }
        menu_line(ui);
        for (name, id, key) in [
            (if l.visible { "Hide" } else { "Show" }, "src:eye", &keys[5]),
            (if held { "Unlock" } else { "Lock" }, "src:lock", &keys[6]),
        ] {
            if item(
                ui,
                name,
                Item {
                    key,
                    ..Default::default()
                },
            ) {
                self.studio.act(id);
            }
        }
        if item(
            ui,
            "Remove",
            Item {
                key: "Del",
                red: true,
                off: held,
                ..Default::default()
            },
        ) {
            self.studio.remove_picked();
        }
    }
    /// What a source shows can be chosen again without losing its place.
    fn pick_again(&mut self, ui: &mut Ui, row: &Row) {
        let bind = Some(row.key);
        match row.layer.kind {
            Kind::Game | Kind::Window => submenu(ui, "Choose window", Item::default(), |ui| {
                self.window_items(ui, bind, row.layer.kind);
            }),
            Kind::Display => submenu(ui, "Choose screen", Item::default(), |ui| {
                self.screen_items(ui, bind)
            }),
            Kind::Camera => {
                submenu(ui, "Choose camera", Item::default(), |ui| {
                    self.camera_items(ui, bind)
                });
                if pick(ui, "Camera settings…") {
                    self.open_source_settings(row.key);
                }
            }
            Kind::Image | Kind::Media => {
                if pick(ui, "Choose file…") {
                    self.studio.pick_file(self.hwnd, row.key);
                }
                if row.layer.kind == Kind::Media {
                    if tick(ui, "Repeat", row.layer.loop_media) {
                        self.studio
                            .edit(|r, _, _| r.layer.loop_media = !r.layer.loop_media);
                    }
                }
            }
            Kind::Text => {
                if pick(ui, "Edit text…") {
                    self.open_source_settings(row.key);
                }
            }
            Kind::Pad => {
                if pick(ui, "Change controller…") {
                    self.open_source_settings(row.key);
                }
            }
            _ => {
                if pick(ui, "Edit web page…") {
                    self.open_source_settings(row.key);
                }
            }
        }
    }
    fn open_source_settings(&mut self, key: u64) {
        let Some(r) = self.studio.row(key) else {
            return;
        };
        self.stage.dialog = match r.layer.kind {
            Kind::Text => Some(Dialog::Text { key, marked: false }),
            Kind::Pad => Some(Dialog::Pad { key, marked: false, pads: Default::default() }),
            Kind::Camera => Some(Dialog::Camera { key, marked: false, ask: Default::default() }),
            Kind::Browser => Some(Dialog::Web {
                key,
                url: r.url.clone(),
                css: r.css.clone(),
                size: [r.layer.browser_w, r.layer.browser_h],
                error: None,
            }),
            _ => None,
        };
    }

    // ---------------------------------------------------------------- dialogs
    pub(crate) fn capture_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.stage.dialog.take() else {
            return;
        };
        if let Dialog::FirstCamera = d {
            if !self.first_camera(ctx) {
                self.stage.dialog = Some(d);
            }
            return;
        }
        let key = match &d {
            Dialog::FirstCamera => return,
            Dialog::Place { key, .. }
            | Dialog::Color { key, .. }
            | Dialog::Text { key, .. }
            | Dialog::Pad { key, .. }
            | Dialog::Camera { key, .. }
            | Dialog::Web { key, .. } => *key,
        };
        let Some(row) = self.studio.row(key).cloned() else {
            return;
        };
        let mut looks_changed = false;
        let studio = &mut self.studio;
        let close = match &mut d {
            Dialog::Place { marked, .. } => {
                dialog(ctx, "place", "Position and size", 380.0, |ui| {
                    let was = studio.shape(&row);
                    let natural = studio
                        .natural(key)
                        .map_or(was.size, |(w, h)| vec2(w as f32, h as f32));
                    let mut s = was;
                    let mut opacity = row.layer.opacity;
                    egui::Grid::new("place")
                        .num_columns(4)
                        .spacing([10.0, 8.0])
                        .show(ui, |ui| {
                            let mid = s.at + s.out(s.seen().center().to_vec2());
                            let z = s.seen().size();
                            let (mut x, mut y) = (mid.x - z.x / 2.0, mid.y - z.y / 2.0);
                            let (mut w, mut h) = (z.x, z.y);
                            let (x0, y0, w0, h0) = (x, y, w, h);
                            number(ui, "Left", &mut x, -5760.0..=5760.0);
                            number(ui, "Top", &mut y, -5760.0..=5760.0);
                            ui.end_row();
                            number(ui, "Width", &mut w, 12.0..=7680.0);
                            number(ui, "Height", &mut h, 12.0..=7680.0);
                            ui.end_row();
                            if w != w0 || h != h0 {
                                // The left and top edge stay where they are.
                                s.size = s.size * vec2(w / w0, h / h0);
                            }
                            if [x, y, w, h] != [x0, y0, w0, h0] {
                                let now = s.at + s.out(s.seen().center().to_vec2());
                                s.at += pos2(x + w / 2.0, y + h / 2.0) - now;
                            }
                            let mut turn = s.rot;
                            number(ui, "Turn", &mut turn, -180.0..=180.0);
                            if turn != s.rot {
                                s.turn_to(turn);
                            }
                            number(ui, "Opacity %", &mut opacity, 0.0..=100.0);
                            ui.end_row();
                        });
                    ui.add_space(6.0);
                    note(ui, "Crop, in source pixels");
                    egui::Grid::new("crop")
                        .num_columns(4)
                        .spacing([10.0, 8.0])
                        .show(ui, |ui| {
                            for (i, name) in [(0, "Left"), (2, "Top"), (1, "Right"), (3, "Bottom")]
                            {
                                let full = if i < 2 { natural.x } else { natural.y };
                                let most = (0.95 - s.crop[i ^ 1]).clamp(0.0, 0.9) * full;
                                let mut v = s.crop[i] * full;
                                let old = v;
                                number(ui, name, &mut v, 0.0..=most.floor());
                                if v != old {
                                    s.crop[i] = v / full;
                                }
                                if i == 2 {
                                    ui.end_row();
                                }
                            }
                        });
                    if s != was || opacity != row.layer.opacity {
                        if !std::mem::replace(marked, true) {
                            studio.mark();
                        }
                        if let Some(r) = studio.row_mut(key) {
                            r.layer.opacity = opacity;
                        }
                        studio.place(key, s);
                    }
                    match dialog_buttons(ui, &[("Reset", false), ("Done", true)]) {
                        Some(0) => {
                            studio.selected = vec![key];
                            studio.act("src:reset");
                            false
                        }
                        hit => hit.is_some(),
                    }
                })
            }
            Dialog::Color { marked, .. } => {
                dialog(ctx, "color", "Color and opacity", 400.0, |ui| {
                    let mut l = row.layer.clone();
                    // Shown as 0 to 200 %, where 100 changes nothing.
                    for (name, v, add, home) in [
                        ("Opacity", &mut l.opacity, 0.0, 100.0),
                        ("Brightness", &mut l.brightness, 100.0, 100.0),
                        ("Contrast", &mut l.contrast, 100.0, 100.0),
                        ("Color", &mut l.saturation, 100.0, 100.0),
                    ] {
                        ui.horizontal(|ui| {
                            ui.set_height(30.0);
                            ui.scope(|ui| {
                                ui.set_width(86.0);
                                ui.label(name);
                            });
                            let mut now = *v + add;
                            if slider(ui, &mut now, 0.0..=100.0 + add, home, 220.0, name).changed()
                            {
                                *v = now.round() - add;
                            }
                            label(ui, &format!("{:.0}%", *v + add), num(14.0), MUTED);
                        });
                    }
                    if l != row.layer {
                        if !std::mem::replace(marked, true) {
                            studio.mark();
                        }
                        if let Some(r) = studio.row_mut(key) {
                            r.layer = l;
                        }
                        studio.changed();
                    }
                    match dialog_buttons(ui, &[("Reset", false), ("Done", true)]) {
                        Some(0) => {
                            studio.selected = vec![key];
                            studio.edit(|r, _, _| {
                                let l = &mut r.layer;
                                (l.opacity, l.brightness, l.contrast, l.saturation) =
                                    (100.0, 0.0, 0.0, 0.0);
                            });
                            false
                        }
                        hit => hit.is_some(),
                    }
                })
            }
            Dialog::Text { marked, .. } => dialog(ctx, "text", "Text", 400.0, |ui| {
                let mut l = row.layer.clone();
                let hint = egui::RichText::new("Text to show").color(DIM);
                let out = egui::TextEdit::multiline(&mut l.text)
                    .hint_text(hint)
                    .char_limit(2000)
                    .desired_rows(3)
                    .margin(egui::Margin::symmetric(10, 8))
                    .desired_width(ui.available_width())
                    .show(ui);
                // Ready to type over as soon as it opens.
                let seen = out.response.id.with(("seen", row.key));
                if !ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default(seen), true)) {
                    use egui::text::{CCursor, CCursorRange};
                    let all =
                        CCursorRange::two(CCursor::new(0), CCursor::new(l.text.chars().count()));
                    let mut state = out.state;
                    state.cursor.set_char_range(Some(all));
                    state.store(ui.ctx(), out.response.id);
                    out.response.request_focus();
                }
                ui.horizontal(|ui| {
                    ui.set_height(30.0);
                    ui.label("Letter size");
                    if slider(
                        ui,
                        &mut l.font_size,
                        8.0..=200.0,
                        34.0,
                        200.0,
                        "Letter size",
                    )
                    .changed()
                    {
                        l.font_size = l.font_size.round();
                    }
                    label(ui, &format!("{:.0}", l.font_size), num(14.0), MUTED);
                });
                ui.horizontal(|ui| {
                    ui.set_height(30.0);
                    ui.label("Color");
                    let mut c = live_studio::parse_color(&l.color);
                    if ui.color_edit_button_srgb(&mut c).changed() {
                        l.color = format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
                    }
                    ui.add_space(20.0);
                    ui.label("Box behind it");
                    switch(ui, &mut l.bg, "Box behind it");
                });
                if l != row.layer {
                    if !std::mem::replace(marked, true) {
                        studio.mark();
                    }
                    if let Some(r) = studio.row_mut(key) {
                        r.layer = l;
                        r.bind(Source::Text, String::new());
                    }
                    studio.changed();
                }
                dialog_buttons(ui, &[("Done", true)]).is_some()
            }),
            Dialog::Pad { marked, pads, .. } => {
                let mut l = row.layer.clone();
                let kept = self.extras.pads.len();
                let close = pads.show(ctx, &mut l, &mut self.extras.pads, self.hwnd);
                looks_changed = self.extras.pads.len() != kept;
                // While something is dragged only the window shows it.
                if l != row.layer && (close || !ctx.input(|i| i.pointer.any_down())) {
                    if !std::mem::replace(marked, true) {
                        studio.mark();
                    }
                    if let Some(r) = studio.row_mut(key) {
                        r.layer = l;
                        r.bind(Source::Text, String::new());
                    }
                    studio.changed();
                }
                close
            }
            Dialog::FirstCamera => true,
            Dialog::Camera { marked, ask, .. } => {
                let mut l = row.layer.clone();
                let link = match &row.source {
                    Some(Source::Camera(c)) => Some(c.id.clone()),
                    _ => None,
                };
                let problem = studio.problems.iter().find(|p| p.0 == key).map(|p| p.1.clone());
                let close = ask.show(ctx, &mut l, link.as_deref(), problem.as_deref(), studio.texture.as_ref());
                if l != row.layer {
                    if !std::mem::replace(marked, true) {
                        studio.mark();
                    }
                    if let Some(r) = studio.row_mut(key) {
                        r.layer = l;
                    }
                    studio.changed();
                }
                close
            }
            Dialog::Web {
                url,
                css,
                size,
                error,
                ..
            } => dialog(ctx, "web", "Web page", 440.0, |ui| {
                field(ui, url, "https://", ui.available_width(), 2000);
                egui::Grid::new("web")
                    .num_columns(4)
                    .spacing([10.0, 8.0])
                    .show(ui, |ui| {
                        let mut wh = size.map(|n| n as f32);
                        number(ui, "Width", &mut wh[0], 64.0..=1920.0);
                        number(ui, "Height", &mut wh[1], 64.0..=1080.0);
                        *size = wh.map(|n| n as u32);
                    });
                note(
                    ui,
                    "Extra page style (CSS), for example to hide a background",
                );
                field(ui, css, "Optional", ui.available_width(), 16_000);
                if let Some(e) = &error {
                    ui.label(egui::RichText::new(e).size(13.5).color(DANGER));
                }
                match dialog_buttons(ui, &[("Cancel", false), ("Show this page", true)]) {
                    Some(1) => match BrowserSpec::new(url, css, size[0], size[1], row.web_fps) {
                        Ok(spec) => {
                            studio.mark();
                            if let Some(r) = studio.row_mut(key) {
                                (r.url, r.css) = (url.clone(), css.clone());
                                (r.layer.browser_w, r.layer.browser_h) = (spec.width, spec.height);
                                r.bind(Source::Browser(spec), url.clone());
                            }
                            studio.changed();
                            true
                        }
                        Err(e) => {
                            *error = Some(e);
                            false
                        }
                    },
                    hit => hit.is_some(),
                }
            }),
        };
        if looks_changed {
            self.save_all_preferences();
        }
        if !close && self.stage.dialog.is_none() {
            self.stage.dialog = Some(d);
        }
    }
    /// The picture in a second window, for another monitor or full screen.
    fn popout(&mut self, ctx: &egui::Context) {
        let Some(full) = self.stage.popout else {
            return;
        };
        let Some(t) = self.studio.texture.clone() else {
            if !self.studio.preview {
                self.stage.popout = None;
            }
            return;
        };
        let b = egui::ViewportBuilder::default()
            .with_title("Replay Studio preview")
            .with_icon(app_icon())
            .with_inner_size([960.0, 540.0])
            .with_fullscreen(full);
        let mut close = false;
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("preview"), b, |ctx, _| {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(Color32::BLACK))
                .show(ctx, |ui| {
                    let area = ui.max_rect();
                    let s = t.size_vec2();
                    let k = (area.width() / s.x).min(area.height() / s.y);
                    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                    let r = Rect::from_center_size(area.center(), s * k);
                    ui.painter().image(t.id(), r, uv, Color32::WHITE);
                    let hit = ui.interact(area, ui.id().with("all"), Sense::click());
                    close = hit.double_clicked()
                        || ui.input(|i| {
                            i.key_pressed(egui::Key::Escape) || i.viewport().close_requested()
                        });
                });
        });
        if close {
            self.stage.popout = None;
            ctx.request_repaint();
        }
    }

    // ----------------------------------------------------------- latest clips
    fn latest_clips(&mut self, ui: &mut Ui) -> Option<Rect> {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.set_height(28.0);
            label(ui, "Latest clips", bold(16.0), TEXT);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, "cls", "Hide latest clips").clicked() {
                    self.extras.latest = false;
                    self.save_all_preferences();
                    self.note = Some("Hidden. Settings, General brings it back".into());
                }
            });
        });
        let list: Vec<Clip> = self
            .clips
            .iter()
            .take(8)
            .map(page_library::copy_of)
            .collect();
        if list.is_empty() {
            note(ui, "Clips you save show up here.");
        }
        // Older cards slide down while a new one arrives.
        let t = self
            .latest
            .as_ref()
            .map_or(1.0, |(_, at)| at.elapsed().as_secs_f32() / 0.48);
        let mut first = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, c) in list.iter().enumerate() {
                    let w = ui.available_width();
                    let h = (w * 9.0 / 16.0).round() + 42.0;
                    if i > 0 && t < 1.0 && self.extras.animations {
                        ui.ctx().request_repaint();
                    }
                    let back = if i > 0 && self.extras.animations {
                        (1.0 - ease(t)) * h
                    } else {
                        0.0
                    };
                    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                    let arriving = i == 0 && self.arriving(&c.path);
                    let mut u = child(ui, r.translate(vec2(0.0, -back)), &format!("card{i}"));
                    if arriving {
                        u.set_opacity(0.0);
                    }
                    self.card(&mut u, c, w, false);
                    if i == 0 {
                        first = Some(Rect::from_min_size(r.min, vec2(w, w * 9.0 / 16.0)));
                    }
                }
            });
        first
    }
    fn arriving(&self, path: &std::path::Path) -> bool {
        self.extras.animations
            && self
                .latest
                .as_ref()
                .is_some_and(|(p, t)| p == path && t.elapsed().as_secs_f32() < 0.56)
    }
    /// A saved clip flies from the button to its place in the list.
    fn fly(&mut self, ctx: &egui::Context, to: Option<Rect>) {
        let Some((path, at)) = self.latest.clone() else {
            return;
        };
        let t = at.elapsed().as_secs_f32();
        if t > 1.3 {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(if t < 0.56 { 1 } else { 100 }));
        let (Some(from), Some(to)) = (self.stage.save_button, to) else {
            return;
        };
        if t >= 0.56 || !self.extras.animations {
            return;
        }
        let e = t / 0.56;
        let e = e * e * (3.0 - 2.0 * e);
        let c = from.center().lerp(to.center(), e);
        let r = Rect::from_center_size(c, to.size() * (0.5 + 0.5 * e));
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, "fly".into()));
        let shade = Color32::WHITE.gamma_multiply((t / 0.11).min(1.0));
        p.rect_filled(r, 6.0, RAISED.gamma_multiply((t / 0.11).min(1.0)));
        let still = self.thumbs.iter().find(|(k, _)| k.path == path);
        match still.and_then(|(_, t)| t.as_ref()) {
            Some(tex) => cover(&p, tex, r, 6.0),
            None => icon(&p, r.center(), 26.0, "lib", shade),
        }
        p.rect_stroke(r, 6.0, pen(1.5, shade), StrokeKind::Inside);
    }

    // ------------------------------------------------------------------ docks
    fn docks(&mut self, ui: &mut Ui, area: Rect) {
        hline(ui.painter(), area, area.top() + 0.5);
        let narrow = ui.ctx().content_rect().width() < 1010.0;
        let replay = if narrow { 212.0 } else { 278.0 };
        let free = area.width() - replay;
        let unit = free / 3.4;
        let (a, b) = if narrow {
            (112.0, 150.0)
        } else {
            (150.0, 190.0)
        };
        let scenes = (unit * 0.7).max(a);
        let sources = unit.max(b);
        let mut x = area.left();
        for (i, w) in [scenes, sources, free - scenes - sources, replay]
            .into_iter()
            .enumerate()
        {
            let r = Rect::from_min_size(pos2(x, area.top()), vec2(w, area.height()));
            if i > 0 {
                vline(ui.painter(), x + 0.5, r);
            }
            x += w;
            // Rows reach closer to the edge than words do.
            let side = if i < 2 { 8.0 } else { 14.0 };
            let mut u = child(ui, r.shrink2(vec2(side, 6.0)), &format!("dock{i}"));
            u.spacing_mut().item_spacing = vec2(4.0, 2.0);
            match i {
                0 => self.scenes_dock(&mut u),
                1 => self.sources_dock(&mut u),
                2 => self.sound_dock(&mut u),
                _ => self.replay_dock(&mut u),
            }
        }
    }
    fn scenes_dock(&mut self, ui: &mut Ui) {
        head(ui, "Scenes", 8.0, |ui| {
            if icon_button(ui, "plus", "Add scene").clicked() {
                let mut n = self.studio.scenes.len() + 1;
                while self
                    .studio
                    .scenes
                    .iter()
                    .any(|s| s.name == format!("Scene {n}"))
                {
                    n += 1;
                }
                self.ask(Ask::NewScene(false), &format!("Scene {n}"));
            }
        });
        let list: Vec<(u64, String)> = self
            .studio
            .scenes
            .iter()
            .map(|s| (s.key, s.name.clone()))
            .collect();
        let now = self.studio.scene().key;
        let h = (ui.available_height() - 42.0).max(30.0);
        egui::ScrollArea::vertical()
            .id_salt("scenes")
            .max_height(h)
            .min_scrolled_height(h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, (key, name)) in list.iter().enumerate() {
                    let r = row(ui, "", name, *key == now, 36.0);
                    if r.clicked() {
                        self.studio.switch_to(*key);
                    }
                    right_menu(&r, |ui| {
                        menu_title(ui, name);
                        if pick(ui, "Rename…") {
                            self.ask(Ask::RenameScene(*key), name);
                        }
                        if pick(ui, "Duplicate") {
                            self.studio.switch_to(*key);
                            self.ask(Ask::NewScene(true), &format!("{name} copy"));
                        }
                        if item(
                            ui,
                            "Move up",
                            Item {
                                off: i == 0,
                                ..Default::default()
                            },
                        ) {
                            self.studio.move_scene(*key, false);
                        }
                        if item(
                            ui,
                            "Move down",
                            Item {
                                off: i + 1 == list.len(),
                                ..Default::default()
                            },
                        ) {
                            self.studio.move_scene(*key, true);
                        }
                        menu_line(ui);
                        if item(
                            ui,
                            "Delete",
                            Item {
                                red: true,
                                off: list.len() < 2,
                                ..Default::default()
                            },
                        ) {
                            self.studio.delete_scene(*key);
                        }
                    });
                }
            });
        let fade = self.studio.fade();
        let text = fade.map_or("Cut".into(), |ms| format!("Fade, {ms} ms"));
        let b = button(
            ui,
            &text,
            Look {
                after: if ui.available_width() < 125.0 { "" } else { "down" },
                height: 34.0,
                width: ui.available_width(),
                ..Default::default()
            },
        );
        drop_menu(&b, |ui| {
            menu_title(ui, "Changing scenes");
            for ms in [None, Some(150), Some(250), Some(500), Some(1000)] {
                let name = ms.map_or("Cut".into(), |n| format!("Fade, {n} ms"));
                if tick(ui, &name, fade == ms) {
                    self.studio.set_fade(ms);
                }
            }
        });
    }
    fn sources_dock(&mut self, ui: &mut Ui) {
        head(ui, "Sources", 8.0, |ui| {
            let b = icon_button(ui, "plus", "Add source");
            drop_menu(&b, |ui| self.add_menu(ui));
        });
        let rows: Vec<Row> = self.studio.scene().rows.iter().rev().cloned().collect();
        let area = ui.available_rect_before_wrap();
        let back = ui.interact(area, ui.id().with("empty"), Sense::click());
        if back.clicked() {
            self.studio.selected.clear();
        }
        right_menu(&back, |ui| self.add_menu(ui));
        if rows.is_empty() {
            note(ui, "Nothing here yet. Press + to add a game.");
        }
        // Screens and cameras never open by themselves after a restart.
        if self.studio.unconnected() {
            let look = Look {
                height: 30.0,
                width: ui.available_width(),
                ..Default::default()
            };
            let b = button(ui, "Connect saved sources", look);
            if b.on_hover_text("Opens the screens, cameras and windows you used last time").clicked() {
                self.studio.reconnect(self.qa_title.as_deref());
                self.studio.preview = true;
            }
        }
        let total = rows.len();
        let mut drop_at = None;
        egui::ScrollArea::vertical()
            .id_salt("sources")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (i, r) in rows.iter().enumerate() {
                    let on = self.studio.selected.contains(&r.key);
                    let (rect, hit) = ui.allocate_exact_size(
                        vec2(ui.available_width(), 36.0),
                        Sense::click_and_drag(),
                    );
                    hit.widget_info(|| {
                        egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, &r.name)
                    });
                    row_back(ui, &hit, on);
                    let p = ui.painter().clone();
                    let shade = if r.layer.visible { TEXT } else { DIM };
                    icon(
                        &p,
                        pos2(rect.left() + 17.0, rect.center().y),
                        16.0,
                        kind_icon(r.layer.kind),
                        MUTED,
                    );
                    let problem = self
                        .studio
                        .problems
                        .iter()
                        .find(|(k, _)| *k == r.key)
                        .map(|p| p.1.clone());
                    let lost = r.source.is_none();
                    let warn = problem.is_some() || lost;
                    if warn {
                        p.circle_filled(pos2(rect.left() + 25.0, rect.top() + 10.0), 3.0, GOLD);
                    }
                    line(
                        &p,
                        pos2(rect.left() + 34.0, rect.center().y),
                        Align2::LEFT_CENTER,
                        &r.name,
                        body(14.0),
                        shade,
                        rect.width() - 96.0,
                    );
                    let button = |x: f32| {
                        Rect::from_center_size(
                            pos2(rect.right() - x, rect.center().y),
                            Vec2::splat(26.0),
                        )
                    };
                    let mut quick = None;
                    let hovered = ui.rect_contains_pointer(rect);
                    if r.layer.locked || hovered {
                        let (n, l) = if r.layer.locked {
                            ("lock", "Unlock")
                        } else {
                            ("unlock", "Lock")
                        };
                        if icon_at(ui, button(44.0), n, &format!("{l} {}", r.name), MUTED).clicked()
                        {
                            quick = Some("src:lock");
                        }
                    }
                    let (n, l) = if r.layer.visible {
                        ("eye", "Hide")
                    } else {
                        ("eyeoff", "Show")
                    };
                    if icon_at(ui, button(16.0), n, &format!("{l} {}", r.name), MUTED).clicked() {
                        quick = Some("src:eye");
                    }
                    if let Some(id) = quick {
                        let keep = std::mem::replace(&mut self.studio.selected, vec![r.key]);
                        self.studio.act(id);
                        self.studio.selected = keep;
                    } else if hit.double_clicked() {
                        self.studio.selected = vec![r.key];
                        self.stage.dialog = Some(Dialog::Place {
                            key: r.key,
                            marked: false,
                        });
                    } else if hit.clicked() {
                        let l = &mut self.studio.selected;
                        if ui.input(|i| i.modifiers.command) {
                            match l.iter().position(|k| *k == r.key) {
                                Some(i) => {
                                    l.remove(i);
                                }
                                None => l.push(r.key),
                            }
                        } else {
                            *l = vec![r.key];
                        }
                    }
                    if hit.secondary_clicked() && !on {
                        self.studio.selected = vec![r.key];
                    }
                    // Dragging a row changes what is in front.
                    if hit.dragged()
                        && let Some(q) = ui.input(|i| i.pointer.latest_pos())
                    {
                        let to = (i as f32 + ((q.y - rect.top()) / 38.0).floor())
                            .clamp(0.0, total as f32 - 1.0)
                            as usize;
                        let y = rect.top()
                            + (to as f32 - i as f32 + if to > i { 1.0 } else { 0.0 }) * 38.0
                            - 1.0;
                        if to != i {
                            ui.painter().hline(rect.x_range(), y, pen(2.0, ACCENT));
                        }
                    }
                    if hit.drag_stopped()
                        && let Some(q) = ui.input(|n| n.pointer.latest_pos())
                    {
                        let to = (i as f32 + ((q.y - rect.top()) / 38.0).floor())
                            .clamp(0.0, total as f32 - 1.0)
                            as usize;
                        drop_at = Some((total - 1 - i, total - 1 - to));
                    }
                    right_menu(&hit, |ui| self.source_menu(ui));
                    if warn {
                        let text = problem.unwrap_or_else(|| {
                            format!(
                                "Not connected. Right-click to choose the {} again",
                                kind_title(r.layer.kind).to_lowercase()
                            )
                        });
                        hit.on_hover_text(text);
                    }
                }
            });
        if let Some((from, to)) = drop_at {
            self.studio.shift(from, to);
        }
    }

    // ------------------------------------------------------------------ sound
    pub(crate) fn sound_menu(&mut self, ui: &mut Ui) {
        let used: Vec<_> = self
            .audio_plan
            .sources()
            .iter()
            .map(|s| s.selection.device.id.clone())
            .collect();
        let list = self.stage.lists.sound();
        if used.is_empty() && !self.studio.last_audio().is_empty() {
            if pick(ui, "Same as last time") {
                self.use_last_sound();
            }
            menu_line(ui);
        }
        let about = |icon| Item { icon, ..Default::default() };
        if !used.iter().any(|u| u == "app:@game") && item(ui, "Only the game", about("pad")) {
            self.add_program("@game", "The game");
        }
        submenu(ui, "Only one program", about("win"), |ui| {
            let mut all: Vec<(String, String)> = vec![];
            for w in self.stage.lists.windows(self.qa_title.as_deref()) {
                let p = window_targets::program_of(w.pid);
                let Some(f) = p.as_ref().and_then(|p| p.file_name()?.to_str()) else { continue };
                if !all.iter().any(|a| a.0.eq_ignore_ascii_case(f)) {
                    all.push((f.to_owned(), f.rsplit_once('.').map_or(f, |f| f.0).to_owned()));
                }
            }
            // These often have no window while they play.
            for (f, n) in [("Discord.exe", "Discord"), ("Spotify.exe", "Spotify")] {
                if !all.iter().any(|a| a.0.eq_ignore_ascii_case(f)) {
                    all.push((f.to_owned(), n.to_owned()));
                }
            }
            all.sort_by_key(|a| a.1.to_lowercase());
            for (f, n) in &all {
                let on = used.iter().any(|u| u.strip_prefix("app:").is_some_and(|u| u.eq_ignore_ascii_case(f)));
                if item(ui, &n.chars().take(30).collect::<String>(), Item { on, off: on, ..Default::default() }) {
                    self.add_program(f, n);
                }
            }
        });
        menu_line(ui);
        for (title, base, ico, flow) in [
            ("Game sound", "Game", "pad", AudioFlow::Render),
            ("Voice chat", "Chat", "chat", AudioFlow::Render),
            ("Music and other sound", "Media", "music", AudioFlow::Render),
            ("Microphone or input", "Mic", "mic", AudioFlow::Capture),
        ] {
            submenu(
                ui,
                title,
                Item {
                    icon: ico,
                    ..Default::default()
                },
                |ui| {
                    let mut any = false;
                    for d in list.iter().filter(|d| d.flow == flow) {
                        any = true;
                        let on = used.contains(&d.id);
                        if item(
                            ui,
                            &d.name,
                            Item {
                                on,
                                off: on,
                                ..Default::default()
                            },
                        ) {
                            let taken = |n: &str| {
                                self.audio_plan
                                    .sources()
                                    .iter()
                                    .any(|s| s.selection.label == n)
                            };
                            let mut name = base.to_owned();
                            let mut n = 2;
                            while taken(&name) {
                                name = format!("{base} {n}");
                                n += 1;
                            }
                            self.note = Some(match self.audio_plan.add(d, name.clone()) {
                                Ok(()) if self.studio.recording() => {
                                    format!("{name} added. This recording has it in the mix only")
                                }
                                Ok(()) if self.active() => {
                                    format!("{name} added. Clips have it from now on")
                                }
                                Ok(()) => format!("{name} gets its own track in every clip"),
                                Err(e) => e,
                            });
                        }
                    }
                    if !any {
                        item(
                            ui,
                            "No device found",
                            Item {
                                off: true,
                                ..Default::default()
                            },
                        );
                    }
                },
            );
        }
    }
    /// The sound of one program by itself, whichever device it plays on.
    fn add_program(&mut self, file: &str, name: &str) {
        let twice = self.audio_plan.sources().iter().find(|s| {
            s.selection.device.flow == AudioFlow::Render && !s.selection.device.id.starts_with("app:")
        });
        let twice = twice.map(|s| s.selection.label.clone());
        let label = if file == "@game" { "Game" } else { name };
        let d = AudioDevice { id: format!("app:{file}"), name: name.into(), flow: AudioFlow::Render };
        let mut free = label.to_owned();
        let mut n = 2;
        while self.audio_plan.sources().iter().any(|s| s.selection.label == free) {
            free = format!("{label} {n}");
            n += 1;
        }
        self.note = Some(match (self.audio_plan.add(&d, free.clone()), twice) {
            (Err(e), _) => e,
            (_, Some(t)) => format!("{free} added. {t} has that sound too, so remove {t} or it is heard twice"),
            _ => format!("{free} gets its own track in every clip"),
        });
    }
    pub(crate) fn channel_menu(&mut self, ui: &mut Ui, s: &audio_plan::PlannedSource) {
        let d = &s.selection.device;
        menu_title(ui, &s.selection.label);
        if pick(ui, if s.muted { "Unmute" } else { "Mute" }) {
            self.set_muted(&d.id, !s.muted);
        }
        if pick(ui, "Volume to 0 dB") {
            self.studio.gains.insert(d.id.clone(), 0.0);
            self.studio.touch();
        }
        if pick(ui, "Clear peak line") {
            self.stage.meters.remove(&d.id);
        }
        if d.flow == AudioFlow::Capture {
            submenu(ui, "Noise filter", Item::default(), |ui| {
                let now = self.studio.filters.get(&d.id).copied().unwrap_or(0);
                for (n, name) in [(0, "Off"), (1, "Light, for a fan or hum"), (2, "Strong, also for a keyboard")] {
                    if tick(ui, name, now == n) {
                        match n {
                            0 => self.studio.filters.remove(&d.id),
                            n => self.studio.filters.insert(d.id.clone(), n),
                        };
                        self.studio.touch();
                        wake();
                    }
                }
            });
        }
        menu_line(ui);
        let off = self.active();
        if item(
            ui,
            "Rename…",
            Item {
                off,
                ..Default::default()
            },
        ) {
            self.ask(Ask::RenameSound(d.id.clone()), &s.selection.label);
        }
        submenu(
            ui,
            "Change device",
            Item {
                off,
                ..Default::default()
            },
            |ui| {
                let used: Vec<_> = self
                    .audio_plan
                    .sources()
                    .iter()
                    .map(|s| s.selection.device.id.clone())
                    .collect();
                for n in self.stage.lists.sound().iter().filter(|n| n.flow == d.flow) {
                    let off = n.id != d.id && used.contains(&n.id);
                    if item(
                        ui,
                        &n.name,
                        Item {
                            on: n.id == d.id,
                            off,
                            ..Default::default()
                        },
                    ) && n.id != d.id
                    {
                        let _ = self.audio_plan.remove(&d.id);
                        if let Err(e) = self.audio_plan.add(n, s.selection.label.clone()) {
                            self.note = Some(e);
                        }
                    }
                }
            },
        );
        submenu(ui, "Meters", Item::default(), |ui| {
            for (name, up) in [("Up", true), ("Across", false)] {
                if tick(ui, name, self.extras.mixer_vertical == up) {
                    self.extras.mixer_vertical = up;
                    self.save_all_preferences();
                }
            }
        });
        if self.view == View::Capture && pick(ui, "Sound settings") {
            self.settings.open(page_settings::Tab::Sound);
            self.go(View::Settings);
        }
        menu_line(ui);
        if item(
            ui,
            "Remove",
            Item {
                red: true,
                off,
                ..Default::default()
            },
        ) {
            let _ = self.audio_plan.remove(&d.id);
        }
    }
    pub(crate) fn set_muted(&mut self, id: &str, muted: bool) {
        if let Err(e) = self.audio_plan.set_muted(id, muted) {
            self.note = Some(e);
        }
        wake();
    }
    fn sound_dock(&mut self, ui: &mut Ui) {
        head(ui, "Sound", 0.0, |ui| {
            let b = icon_button(ui, "plus", "Add sound");
            drop_menu(&b, |ui| self.sound_menu(ui));
            if icon_button(ui, "bars", "Meters up or across").clicked() {
                self.extras.mixer_vertical = !self.extras.mixer_vertical;
                self.save_all_preferences();
            }
            if !self.audio_plan.sources().is_empty() {
                let on = self.studio.listen;
                let tip = match on {
                    true => "Stop checking sound",
                    false => "Check sound without recording",
                };
                let shade = if on { TEXT } else { MUTED };
                if icon_button_sized(ui, "ear", tip, 28.0, shade, on).clicked() {
                    self.studio.listen = !on;
                    wake();
                }
            }
        });
        let list = self.audio_plan.sources().to_vec();
        self.stage
            .meters
            .retain(|id, _| list.iter().any(|s| s.selection.device.id == *id));
        if list.is_empty() {
            note(ui, "No sound yet. Press + to add your game or a mic.");
            if !self.studio.last_audio().is_empty() {
                ui.add_space(4.0);
                if button(
                    ui,
                    "Same sound as last time",
                    Look {
                        height: 32.0,
                        ..Default::default()
                    },
                )
                .clicked()
                {
                    self.use_last_sound();
                }
            }
            return;
        }
        let up = self.extras.mixer_vertical;
        let area = ui.available_rect_before_wrap();
        let scroll = if up {
            egui::ScrollArea::horizontal()
        } else {
            egui::ScrollArea::vertical()
        };
        scroll
            .id_salt("sound")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if up {
                    let w = (area.width() / list.len() as f32 - 4.0).clamp(76.0, 150.0);
                    let bar = if (w + 4.0) * list.len() as f32 > area.width() + 4.0 { 10.0 } else { 4.0 };
                    ui.horizontal(|ui| {
                        for s in &list {
                            let (r, _) = ui
                                .allocate_exact_size(vec2(w, area.height() - bar), Sense::hover());
                            self.channel(ui, s, r, true);
                        }
                    });
                } else {
                    let bar = if list.len() as f32 * 66.0 > area.height() { 10.0 } else { 0.0 };
                    for s in &list {
                        let (r, _) = ui
                            .allocate_exact_size(vec2(ui.available_width() - bar, 64.0), Sense::hover());
                        self.channel(ui, s, r, false);
                    }
                }
            });
    }
    fn channel(&mut self, ui: &mut Ui, s: &audio_plan::PlannedSource, r: Rect, up: bool) {
        let id = &s.selection.device.id;
        let name = &s.selection.label;
        let now = Instant::now();
        let level = self.studio.level(id);
        let live = level.is_some() && !s.muted;
        let input = level.filter(|_| live).map_or([FLOOR; 2], |l| l.sides);
        let m = self
            .stage
            .meters
            .entry(id.clone())
            .or_insert_with(|| Meter::new(now));
        // Fast, medium and slow, in dB a second.
        let fall = [40.0 / 1.7, 20.0 / 1.7, 24.0 / 2.8][self.extras.meter_fall.min(2) as usize];
        if m.step(input, live && level.is_some_and(|l| l.clip), fall, now) {
            // About 60 pictures a second: egui takes one picture's time off this wait.
            #[cfg(feature = "ui-script")]
            count_meter();
            ui.ctx().request_repaint_after(Duration::from_millis(32));
        }
        let loud = m.loud(now);
        if loud {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        let back = ui.interact(r, ui.id().with(("ch", id)), Sense::click());
        right_menu(&back, |ui| self.channel_menu(ui, s));
        let m = self
            .stage
            .meters
            .entry(id.clone())
            .or_insert_with(|| Meter::new(now));
        let p = ui.painter().clone();
        let shade = if s.muted { DIM } else { TEXT };
        let y = r.top() + 11.0;
        // Little room goes to the name; pointing at the slider tells the volume.
        let tight = !up && r.width() < 210.0;
        icon(
            &p,
            pos2(r.left() + 9.0, y),
            15.0,
            sound_icon(s),
            if s.muted { DIM } else { MUTED },
        );
        let lost = level.is_some_and(|l| l.lost);
        let gone = format!("{name} (not available)");
        let name = if lost { gone.as_str() } else { name };
        let t = line(
            &p,
            pos2(r.left() + 22.0, y),
            Align2::LEFT_CENTER,
            name,
            bold(14.0),
            shade,
            match up {
                true => r.width() - 36.0,
                false if tight => r.width() - 84.0,
                false => r.width() - 146.0,
            },
        );
        let red = Color32::from_rgb(0xee, 0x4b, 0x3c);
        p.circle_filled(
            pos2(t.right() + 9.0, y),
            3.0,
            if loud || lost { red } else { RAISED },
        );
        let mut v = fader(self.studio.gains.get(id).copied().unwrap_or(0.0));
        let old = v;
        let marks = [0.0f32, -9.0, -20.0, -40.0, -60.0];
        let (meter, rail, mute, text) = if up {
            let body = Rect::from_min_max(
                pos2(r.left(), r.top() + 28.0),
                pos2(r.right(), r.bottom() - 30.0),
            );
            let mid = r.center().x;
            let meter =
                Rect::from_min_max(pos2(mid - 14.0, body.top()), pos2(mid + 8.0, body.bottom()));
            for d in marks {
                let y = meter.top() + d / FLOOR * meter.height();
                p.text(
                    pos2(meter.left() - 6.0, y),
                    Align2::RIGHT_CENTER,
                    format!("{d:.0}"),
                    num(11.0),
                    DIM,
                );
            }
            let rail = Rect::from_min_max(
                pos2(mid + 16.0, body.top() - 3.0),
                pos2(mid + 38.0, body.bottom() + 3.0),
            );
            let mute = Rect::from_center_size(
                pos2(r.right() - 16.0, r.bottom() - 13.0),
                Vec2::splat(26.0),
            );
            (meter, rail, mute, pos2(r.left() + 6.0, r.bottom() - 13.0))
        } else {
            let meter = Rect::from_min_max(
                pos2(r.left(), r.top() + 24.0),
                pos2(r.right() - 48.0, r.top() + 36.0),
            );
            let rail = Rect::from_min_max(
                pos2(meter.left(), r.top() + 40.0),
                pos2(meter.right(), r.top() + 58.0),
            );
            let mute =
                Rect::from_center_size(pos2(r.right() - 17.0, r.top() + 32.0), Vec2::splat(34.0));
            p.rect_filled(mute, 6.0, RAISED);
            (meter, rail, mute, pos2(meter.right(), y))
        };
        paint_meter(&p, meter, up, m, s.muted);
        let hit = ui.interact(rail, ui.id().with(("fader", id)), Sense::click_and_drag());
        let hit = track(
            ui,
            hit,
            rail,
            &mut v,
            0.0..=1.0,
            1.0,
            up,
            &format!("{name} volume"),
        );
        if tight {
            hit.on_hover_text(db_text(fader_db(v)));
        }
        if v != old {
            self.studio.gains.insert(id.clone(), fader_db(v));
            self.studio.touch();
            wake();
        }
        if !tight {
            p.text(
                text,
                if up { Align2::LEFT_CENTER } else { Align2::RIGHT_CENTER },
                db_text(fader_db(v)),
                num(13.0),
                if s.muted { DIM } else { MUTED },
            );
        }
        let (n, l) = if s.muted {
            ("mute", "Unmute")
        } else {
            ("vol", "Mute")
        };
        if icon_at(
            ui,
            mute,
            n,
            &format!("{l} {name}"),
            if s.muted { DANGER } else { MUTED },
        )
        .clicked()
        {
            self.set_muted(id, !s.muted);
        }
    }

    // ----------------------------------------------------------------- replay
    fn replay_dock(&mut self, ui: &mut Ui) {
        let mut on = self.replay_on();
        head(ui, "Replay buffer", 0.0, |ui| {
            if switch_hot(ui, &mut on, "Replay buffer").changed() {
                self.toggle_replay();
            }
        });
        let w = ui.available_width();
        ui.spacing_mut().item_spacing.y = 6.0;
        let mut secs = self.video_options.replay_ms / 1000;
        let busy = self.studio.replaying();
        let c = ui.add_enabled_ui(!busy, |ui| {
            let b = button(ui, &format!("Last {}", length_name(secs)), Look { after: "down", width: w, ..Default::default() });
            let mut changed = false;
            drop_menu(&b, |ui| {
                for n in LENGTHS {
                    if tick(ui, &length_name(n), secs == n) {
                        (secs, changed) = (n, true);
                    }
                }
            });
            changed
        });
        if c.inner {
            self.video_options.replay_ms = secs * 1000;
            self.save_all_preferences();
        }
        if busy {
            c.response
                .on_hover_text("Turn replay off to change the length");
        }
        let s = self.studio.status();
        let on = self.studio.replaying() && self.replay_on();
        let stats = s
            .as_ref()
            .filter(|_| on)
            .map(|s| s.stats.clone())
            .unwrap_or_default();
        let held = stats.held_ms.min(self.video_options.replay_ms);
        // Whole seconds, and no glide: a moving target would keep the window redrawing.
        let part = match held + 900 < self.video_options.replay_ms {
            true => (held / 1000) as f32 / secs.max(1) as f32,
            false => 1.0,
        };
        let (bar, _) = ui.allocate_exact_size(vec2(w, 6.0), Sense::hover());
        ui.painter().rect_filled(bar, 3.0, HOVER);
        let mut full = bar;
        full.set_width(bar.width() * part);
        ui.painter().rect_filled(full, 3.0, ACCENT);
        let text = if busy && !on {
            "Turning off".to_owned()
        } else if self.replay_waiting() {
            match self.preset_name().filter(|_| self.studio.all_closed()) {
                Some(g) => format!("Starts when {g} opens"),
                None => "Starting".to_owned(),
            }
        } else if !on {
            "Off. Nothing is kept.".to_owned()
        } else if held + 900 < self.video_options.replay_ms {
            format!("Filling, {} of {}", clock(held), clock(secs * 1000))
        } else {
            format!("{} ready to save", length_name(secs))
        };
        let saved = self
            .latest
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed().as_secs_f32() < 1.2);
        let key = pretty(&self.binding.text());
        let look = Look {
            main: true,
            height: if ui.available_height() > 160.0 { 50.0 } else { 44.0 },
            width: w,
            ..Default::default()
        };
        let b = if saved {
            button(ui, "Saved", Look { icon: "ok", ..look })
        } else {
            let can = self.can_save_now() && !self.dispatch.busy();
            let text = if self.dispatch.busy() {
                "Saving"
            } else {
                "Save clip"
            };
            ui.add_enabled_ui(can, |ui| button(ui, text, Look { key: &key, ..look }))
                .inner
        };
        self.stage.save_button = Some(b.rect);
        if b.clicked() && !saved {
            self.save_clip();
        }
        let rec = self.studio.recording();
        let cam = self.studio.camera;
        let roomy = w > 220.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let half = (w - 8.0) / 2.0;
            let text = match self.recorded_ms().filter(|_| rec) {
                Some(ms) if roomy => format!("Stop recording  {}", clock(ms)),
                Some(ms) => format!("Stop  {}", clock(ms)),
                None if rec => "Stop".into(),
                None => "Record".into(),
            };
            let text = format!("      {text}");
            let look = Look { height: 36.0, width: if rec { w - 88.0 } else { half }, ..Default::default() };
            let b = button(ui, &text, look);
            let tw = width(ui.painter(), &text, bold(14.0));
            let dot = pos2(b.rect.center().x - tw / 2.0 + 4.0, b.rect.center().y);
            ui.painter().circle_filled(dot, 5.0, ACCENT);
            if b.clicked() {
                self.toggle_recording();
            }
            if rec && icon_button_sized(ui, "pin", "Bookmark this moment", 36.0, TEXT, true).clicked() {
                self.bookmark();
            }
            let text = if rec { "" } else { "Virtual cam" };
            let sign = if rec || roomy { "cam" } else { "" };
            let look = Look { icon: sign, on: cam, height: 36.0, width: if rec { 36.0 } else { half }, ..Default::default() };
            let b = button(ui, text, look);
            let what = if cam { "Stop virtual camera" } else { "Start virtual camera" };
            describe(&b, egui::WidgetType::Button, what);
            if b.clicked() {
                self.toggle_camera();
            }
            b.on_hover_text(format!("{what}. {}", self.camera_about()));
        });
        let mut text = text;
        if on && roomy {
            text += &match stats.ring_bytes as f64 / 1e6 {
                n if n >= 1000.0 => format!(", {:.1} GB", n / 1000.0),
                n => format!(", {n:.0} MB"),
            };
        }
        let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
        line(ui.painter(), r.center(), Align2::CENTER_CENTER, &text, body(13.0), MUTED, w);
    }
    /// What the virtual camera does at this moment.
    pub(crate) fn camera_about(&self) -> &'static str {
        match self.studio.status().filter(|_| self.studio.camera).map(|s| s.camera.1) {
            Some(true) => "On. A program is showing your scene",
            Some(false) => "On. Pick Replay Clip Studio Camera in Discord, Zoom or your browser",
            None => "Shows your scene as a webcam in Discord, Zoom or your browser",
        }
    }
    pub(crate) fn toggle_camera(&mut self) {
        if self.studio.camera {
            self.studio.camera = false;
        } else if desktop_shell::camera::installed().is_none() {
            self.stage.dialog = Some(Dialog::FirstCamera);
        } else {
            self.start_camera();
        }
        wake();
    }
    fn start_camera(&mut self) {
        // Again each time, so that a new version of the app brings its own.
        match desktop_shell::camera::add(&camera_home()) {
            Ok(()) => self.studio.camera = true,
            Err(e) => self.note = Some(format!("Virtual camera not added: {e}")),
        }
    }
    /// True when it is answered.
    fn first_camera(&mut self, ctx: &egui::Context) -> bool {
        let mut hit = None;
        let close = dialog(ctx, "first-camera", "Virtual camera", 420.0, |ui| {
            let text = "Discord, Zoom, browsers and most other 64-bit programs can show your scene as a webcam.\n\nThis adds \u{201c}Replay Clip Studio Camera\u{201d} to your Windows account. You can take it away again in Settings, Virtual camera.\n\nA program that is already open may need a restart to see it.";
            ui.add(egui::Label::new(egui::RichText::new(text).size(14.0).color(MUTED)).wrap());
            hit = dialog_buttons(ui, &[("Cancel", false), ("Add and start", true)]);
            hit.is_some()
        });
        if hit == Some(1) {
            self.start_camera();
            wake();
        }
        close
    }
}
/// Beside the recorder that the app unpacked.
pub(crate) fn camera_home() -> std::path::PathBuf {
    #[cfg(feature = "ui-script")]
    if let Some(p) = std::env::var_os("REPLAY_STUDIO_HOME") {
        return std::path::PathBuf::from(p).join("app");
    }
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    base.join("Replay Clip Studio Native").join("app")
}

/// The eight resize handles and the turn handle, on screen.
fn handles(s: &Shape, to: impl Fn(Pos2) -> Pos2) -> ([([i8; 2], Pos2); 8], Pos2) {
    let seen = s.seen();
    let all = [
        [-1, -1],
        [0, -1],
        [1, -1],
        [1, 0],
        [1, 1],
        [0, 1],
        [-1, 1],
        [-1, 0],
    ]
    .map(|h: [i8; 2]| {
        let q = seen.center()
            + vec2(
                f32::from(h[0]) * seen.width(),
                f32::from(h[1]) * seen.height(),
            ) / 2.0;
        (h, to(s.at + s.out(q.to_vec2())))
    });
    let turn = all[1].1 + s.out(vec2(0.0, -26.0));
    (all, turn)
}
fn head(ui: &mut Ui, title: &str, inset: f32, tools: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_height(32.0);
        ui.add_space(inset);
        label(ui, title, bold(16.0), TEXT);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), tools);
    });
}
fn number(ui: &mut Ui, name: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>) {
    let l = ui.label(egui::RichText::new(name).color(MUTED));
    let mut shown = v.round();
    let d = egui::DragValue::new(&mut shown)
        .range(range)
        .max_decimals(0)
        .speed(1.0);
    // Only a real edit writes back, so fractions from dragging stay.
    if ui.add_sized([92.0, 30.0], d).labelled_by(l.id).changed() {
        *v = shown;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shape(rot: f32, crop: [f32; 4]) -> Shape {
        Shape {
            at: pos2(960.0, 540.0),
            size: vec2(800.0, 400.0),
            rot,
            crop,
        }
    }
    #[test]
    fn meters_rise_at_once_fall_like_obs_and_hold_the_peak() {
        let t = Instant::now();
        let mut m = Meter::new(t);
        assert!(m.step([-6.0, -12.0], false, 20.0 / 1.7, t));
        for i in 1..=7 {
            m.step([-6.0, -12.0], false, 20.0 / 1.7, t + Duration::from_micros(i * 16_667));
        }
        assert_eq!(m.level, [-6.0, -12.0]);
        let t = t + Duration::from_micros(7 * 16_667);
        // 1.7 s of silence, drawn at 60 pictures a second.
        for i in 1..=102 {
            assert!(m.step(
                [FLOOR; 2],
                false,
                20.0 / 1.7,
                t + Duration::from_micros(i * 16_667)
            ));
        }
        assert!((m.level[0] + 26.0).abs() < 0.1, "{}", m.level[0]);
        assert_eq!(m.peak, [-6.0, -12.0]);
        assert!(!m.loud(t));
        m.step([FLOOR; 2], false, 12.0, t + Duration::from_secs(20));
        assert_eq!(m.peak, [FLOOR; 2]);
        m.step([-0.4, -30.0], false, 12.0, t + Duration::from_secs(21));
        assert!(m.loud(t + Duration::from_secs(22)) && !m.loud(t + Duration::from_secs(23)));
        assert_eq!([-20.1, -20.0, -9.1, -9.0].map(zone), [0, 1, 1, 2]);
    }
    #[test]
    fn the_fader_and_decibels_agree() {
        assert_eq!(fader_db(1.0), 0.0);
        assert_eq!(db_text(fader_db(0.0)), "-∞ dB");
        for db in [-50.0f32, -20.0, -3.0, 0.0] {
            assert!((fader_db(fader(db)) - db).abs() < 0.01);
        }
    }
    #[test]
    fn resizing_keeps_the_far_side_still_even_turned_and_cropped() {
        for rot in [0.0, 30.0, 90.0, -135.0] {
            let was = shape(rot, [0.1, 0.0, 0.25, 0.0]);
            for (side, opposite) in [([1i8, 1i8], 0), ([-1, -1], 2), ([1, -1], 3), ([-1, 1], 1)] {
                let to = was.corners()[(opposite + 2) % 4] + vec2(35.0, -20.0);
                let s = resized(&was, side, to, true);
                assert!(
                    s.corners()[opposite].distance(was.corners()[opposite]) < 0.1,
                    "{rot} {side:?}"
                );
                assert!((s.size.x / s.size.y - 2.0).abs() < 0.001);
                let free = resized(&was, side, to, false);
                assert!(free.corners()[(opposite + 2) % 4].distance(to) < 0.1);
            }
        }
        let tiny = resized(&shape(0.0, [0.0; 4]), [1, 0], pos2(-500.0, 0.0), true);
        assert!((tiny.size.x - 12.0).abs() < 0.01);
    }
    #[test]
    fn cropping_moves_an_edge_and_never_the_picture() {
        let was = shape(0.0, [0.0; 4]);
        let s = cropped(&was, [-1, 0], pos2(760.0, 0.0));
        assert_eq!((s.at, s.size), (was.at, was.size));
        assert!((s.crop[0] - 0.25).abs() < 0.001);
        assert_eq!(cropped(&s, [-1, 0], pos2(0.0, 0.0)).crop, [0.0; 4]);
        let most = cropped(&s, [1, 0], pos2(0.0, 0.0)).crop;
        assert!(most[0] + most[1] <= 0.9501);
    }
    #[test]
    fn snapping_takes_the_closest_line_in_reach() {
        assert_eq!(near(&[5.0, 95.0], &[0.0, 98.0], 10.0), Some((3.0, 98.0)));
        assert_eq!(near(&[50.0], &[0.0, 100.0], 10.0), None);
    }
}

/// Every open window by its title.
fn one_window(ui: &mut Ui, list: &[WindowTarget]) -> Option<WindowTarget> {
    let mut hit = None;
    for w in list {
        if pick(ui, &w.title.chars().take(44).collect::<String>()) {
            hit = Some(w.clone());
        }
    }
    if list.is_empty() {
        let off = Item {
            off: true,
            ..Default::default()
        };
        item(ui, "No open windows", off);
    }
    hit
}
