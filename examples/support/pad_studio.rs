//! The window where a controller is made one's own: click a part, give it a color, add a
//! pattern, a picture and lights. What is shown is drawn by the recorder's own code.
use super::*;
use egui::{TextureHandle, TextureOptions};
use live_studio::parse_color;

use replay_clip_core::{compositor_runtime::Layer, desktop_shell, pad};
use std::{collections::BTreeMap, sync::mpsc};

/// The same order as in the recorder. The last word says whether only PlayStation has it.
const PARTS: [(&str, &str, bool); 10] = [
    ("shell", "Shell", false),
    ("lower", "Lower shell", false),
    ("buttons", "Buttons", false),
    ("sticks", "Sticks", false),
    ("dpad", "D-pad", false),
    ("triggers", "Triggers", false),
    ("middle", "Middle", false),
    ("symbols", "Symbols", false),
    ("logo", "Logo", false),
    ("light", "Light bar", true),
];
const XBOX: [&str; 10] =
    ["#26282d", "#1b1c20", "#3a3d45", "#17181b", "#3a3d45", "#1f2125", "#1f2125", "#f4f2ee", "#f4f2ee", "#ff5a26"];
const PLAY: [&str; 10] =
    ["#e9eaee", "#17181b", "#dfe1e7", "#1b1c20", "#dfe1e7", "#1d1e22", "#1f2125", "#5a5f6b", "#f4f2ee", "#ff5a26"];
const PATTERNS: [(&str, &str); 9] = [
    ("", "None"),
    ("stripes", "Stripes"),
    ("camo", "Camo"),
    ("carbon", "Carbon"),
    ("fade", "Fade"),
    ("splash", "Splash"),
    ("dots", "Dots"),
    ("hexagons", "Hexagons"),
    ("marble", "Marble"),
];
const COLORS: [&str; 18] = [
    "#f4f2ee", "#b9bdc7", "#6d727d", "#33363d", "#17181b", "#050506", "#ff5a26", "#e5383b", "#ff4f8b", "#b14cff", "#6a5cff",
    "#2f7bff", "#35d0ff", "#18c29c", "#58c93f", "#c6e03a", "#ffc53d", "#8a5a3c",
];
/// Name, light color, words.
const DESIGNS: [(&str, &str, &str); 14] = [
    ("Studio", "#ff5a26", ""),
    ("Bone", "#ff5a26", "shell=#ece8df lower=#d9d3c6 buttons=#2a2724 symbols=#f4f2ee dpad=#2a2724 sticks=#2a2724 triggers=#2a2724 middle=#2a2724 light=#ff5a26"),
    ("Ember", "#ffc53d", "shell=#1a1413 lower=#120e0d buttons=#ff5a26 symbols=#120e0d dpad=#ff5a26 sticks=#1a1413 triggers=#ff5a26 middle=#120e0d pattern=fade paint=#c7331b light=#ffc53d gloss"),
    ("Forest camo", "#c6e03a", "shell=#3b4430 lower=#22271c buttons=#1a1d15 symbols=#d8dcc8 dpad=#1a1d15 sticks=#1a1d15 triggers=#22271c middle=#22271c pattern=camo paint=#69734f light=#c6e03a"),
    ("Arctic camo", "#35d0ff", "shell=#dfe6ec lower=#aab6c2 buttons=#f7fafc symbols=#4a5a6a dpad=#f7fafc sticks=#4a5a6a triggers=#aab6c2 middle=#aab6c2 pattern=camo paint=#9fb0be light=#35d0ff"),
    ("Carbon", "#e5383b", "shell=#17181b lower=#0d0e10 buttons=#2a2c31 symbols=#e5383b dpad=#2a2c31 sticks=#0d0e10 triggers=#e5383b middle=#0d0e10 pattern=carbon paint=#4d5058 light=#e5383b gloss"),
    ("Midnight", "#35d0ff", "shell=#101a3a lower=#0a1126 buttons=#1c2a5c symbols=#9fc3ff dpad=#1c2a5c sticks=#0a1126 triggers=#1c2a5c middle=#0a1126 pattern=hexagons paint=#2f4fb5 light=#35d0ff"),
    ("Mint", "#ff4f8b", "shell=#b6ead6 lower=#8fd6bd buttons=#ffffff symbols=#3f8f78 dpad=#ffffff sticks=#3f8f78 triggers=#ffffff middle=#8fd6bd light=#ff4f8b gloss"),
    ("Bubblegum", "#ffffff", "shell=#ff9cc6 lower=#ffc9df buttons=#fff3f8 symbols=#e0468a dpad=#fff3f8 sticks=#e0468a triggers=#e0468a middle=#ffc9df pattern=dots paint=#ffd6e7 light=#ffffff gloss"),
    ("Gold vein", "#ffc53d", "shell=#121214 lower=#0b0b0c buttons=#d9b25f symbols=#121214 dpad=#d9b25f sticks=#121214 triggers=#d9b25f middle=#0b0b0c pattern=marble paint=#d9b25f logo=#d9b25f light=#ffc53d gloss"),
    ("Splash", "#35d0ff", "shell=#f2f3f5 lower=#1b1c20 buttons=#1b1c20 symbols=#35d0ff dpad=#1b1c20 sticks=#1b1c20 triggers=#35d0ff middle=#1b1c20 pattern=splash paint=#35b6ff light=#35d0ff"),
    ("Racer", "#ffffff", "shell=#c9202b lower=#17181b buttons=#17181b symbols=#ffffff dpad=#17181b sticks=#17181b triggers=#17181b middle=#17181b pattern=stripes paint=#f4f2ee light=#ffffff gloss"),
    ("Grape", "#c6e03a", "shell=#4a2c7d lower=#2d1a50 buttons=#c6e03a symbols=#2d1a50 dpad=#c6e03a sticks=#2d1a50 triggers=#6b43ad middle=#2d1a50 pattern=fade paint=#8a5cff light=#c6e03a"),
    ("Smoke", "#f4f2ee", "shell=#7c818c lower=#4c5059 buttons=#33363d symbols=#f4f2ee dpad=#33363d sticks=#22242a triggers=#4c5059 middle=#4c5059 light=#f4f2ee"),
];
/// What belongs to a design. The rest, like the angle, stays when another one is chosen.
const LOOKS: [&str; 13] = [
    "shell", "lower", "buttons", "sticks", "dpad", "triggers", "middle", "symbols", "logo", "light", "pattern", "paint",
    "gloss",
];
/// So many of the parts, from the first, can have a picture.
const WITH_PICTURE: usize = 7;
fn part_name(i: usize, play: bool) -> &'static str {
    match (i, play) {
        (6, true) => "Touchpad",
        (6, false) => "Top bar",
        _ => PARTS[i].1,
    }
}

/// The words that say how a controller looks, in the order they were written.
#[derive(Clone, PartialEq)]
struct Words(Vec<(String, String)>);
impl Words {
    fn read(s: &str) -> Self {
        let one = |w: &str| w.split_once('=').map_or((w.into(), String::new()), |(k, v)| (k.into(), v.into()));
        Self(s.split_whitespace().map(one).collect())
    }
    fn text(&self) -> String {
        let one = |(k, v): &(String, String)| if v.is_empty() { k.clone() } else { format!("{k}={v}") };
        self.0.iter().map(one).collect::<Vec<_>>().join(" ")
    }
    /// A word by itself.
    fn has(&self, k: &str) -> bool {
        self.0.iter().any(|w| w.0 == k && w.1.is_empty())
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|w| w.0 == k && !w.1.is_empty()).map(|w| w.1.as_str())
    }
    fn number(&self, k: &str, other: f32) -> f32 {
        self.get(k).and_then(|v| v.parse().ok()).unwrap_or(other)
    }
    fn flag(&mut self, k: &str, on: bool) {
        match (on, self.has(k)) {
            (true, false) => self.0.push((k.into(), String::new())),
            (false, true) => self.0.retain(|w| w.0 != k || !w.1.is_empty()),
            _ => (),
        }
    }
    fn set(&mut self, k: &str, v: impl ToString) {
        let v = v.to_string();
        match self.0.iter_mut().find(|w| w.0 == k && !w.1.is_empty()) {
            _ if v.is_empty() => self.0.retain(|w| w.0 != k || w.1.is_empty()),
            Some(w) => w.1 = v,
            None => self.0.push((k.into(), v)),
        }
    }
    /// One of several words, or none of them.
    fn one_of(&self, all: &[(&'static str, &str)]) -> &'static str {
        all.iter().skip(1).find(|c| self.has(c.0)).map_or("", |c| c.0)
    }
    fn only(&mut self, all: &[(&str, &str)], now: &str) {
        all.iter().skip(1).for_each(|c| self.flag(c.0, c.0 == now));
    }
    fn is_look(w: &(String, String)) -> bool {
        Self::is_picture(w) || LOOKS.contains(&w.0.as_str()) && (w.0 == "gloss") == w.1.is_empty()
    }
    fn is_picture(w: &(String, String)) -> bool {
        w.0.starts_with("pic-") || w.0.starts_with("fit-")
    }
    /// Zoom, sideways, up and turn of the picture on a part.
    fn fit(&self, part: &str) -> [f32; 4] {
        let mut n = [1.0, 0.0, 0.0, 0.0];
        let text = self.get(&format!("fit-{part}")).unwrap_or("");
        for (to, v) in n.iter_mut().zip(text.split(',')) {
            *to = v.parse().unwrap_or(*to);
        }
        n
    }
    /// Whether this is what a design looks like. One without pictures leaves them alone.
    fn wears(&self, look: &str) -> bool {
        let mut mine = Self(self.0.iter().filter(|w| Self::is_look(w)).cloned().collect());
        if !look.contains("pic-") {
            mine.0.retain(|w| !Self::is_picture(w));
        }
        mine.text() == look
    }
    fn look(&self) -> String {
        Self(self.0.iter().filter(|w| Self::is_look(w)).cloned().collect()).text()
    }
    fn wear(&mut self, look: &str) {
        let pictures = look.contains("pic-");
        self.0.retain(|w| !Self::is_look(w) || !pictures && Self::is_picture(w));
        self.0.extend(Self::read(look).0.into_iter().filter(Self::is_look));
    }
}
/// A path as one word.
fn packed(p: &std::path::Path) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b":\\/.-_".contains(&b);
    p.to_string_lossy().bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}
fn shade(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}
/// Colors that go together: one main hue, one against it, and quiet ones around them.
fn surprise(mut seed: u64) -> (String, String) {
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let color = |h: u64, s: u64, v: u64| {
        let c = egui::ecolor::Hsva::new((h % 360) as f32 / 360.0, s as f32 / 100.0, v as f32 / 100.0, 1.0);
        hex(c.to_srgb())
    };
    let hue = next(360);
    let other = hue + [30, 150, 180, 210, 330][next(5) as usize];
    let light = next(3) == 0;
    let shell = color(hue, if light { 12 + next(25) } else { 45 + next(45) }, if light { 92 } else { 22 + next(45) });
    let lower = color(hue, 30, if light { 70 } else { 10 + next(8) });
    let keys = color(other, 60 + next(35), 80 + next(18));
    let dark = color(hue, 30, 11);
    let (keys, marks) = if next(3) == 0 { (dark.clone(), keys) } else { (keys, dark.clone()) };
    let pattern = PATTERNS[next(9) as usize].0;
    let paint = if next(2) == 0 { color(other, 65, 82) } else { color(hue, 50, if light { 75 } else { 78 }) };
    let lit = color(other + 15, 85, 100);
    let triggers = if next(2) == 0 { keys.clone() } else { lower.clone() };
    let mut w = format!("shell={shell} lower={lower} buttons={keys} dpad={keys} symbols={marks} sticks={dark} triggers={triggers} middle={lower} light={lit}");
    if !pattern.is_empty() {
        w += &format!(" pattern={pattern} paint={paint}");
    }
    if next(2) == 0 {
        w += " gloss";
    }
    (lit, w)
}

type Picked = (usize, std::io::Result<Option<PathBuf>>);
pub(crate) struct PadStudio {
    view: Option<Result<pad::PadView, String>>,
    shown: Option<TextureHandle>,
    small: BTreeMap<String, TextureHandle>,
    part: usize,
    play: bool,
    files: (mpsc::Sender<Picked>, mpsc::Receiver<Picked>),
    /// What was changed but not yet handed to the scene.
    now: Option<(String, String, bool)>,
}
impl Default for PadStudio {
    fn default() -> Self {
        pad::watch(true);
        Self { view: None, shown: None, small: BTreeMap::new(), part: 0, play: false, files: mpsc::channel(), now: None }
    }
}
impl Drop for PadStudio {
    fn drop(&mut self) {
        pad::watch(false);
    }
}
fn picture(ctx: &egui::Context, old: Option<TextureHandle>, w: u32, px: Vec<u8>) -> TextureHandle {
    let px = px.chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])).collect();
    let size = [w as usize, (w * 2 / 3) as usize];
    let img = egui::ColorImage { size, source_size: vec2(size[0] as f32, size[1] as f32), pixels: px };
    match old {
        Some(mut t) => {
            t.set(img, TextureOptions::LINEAR);
            t
        }
        None => ctx.load_texture("controller", img, TextureOptions::LINEAR),
    }
}
fn swatch(ui: &mut Ui, c: [u8; 3], on: bool, size: f32, name: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, name));
    let p = ui.painter();
    p.rect_filled(rect.shrink(if r.hovered() { 1.0 } else { 2.0 }), 5.0, shade(c));
    p.rect_stroke(rect.shrink(2.0), 5.0, pen(1.0, Color32::from_white_alpha(26)), egui::StrokeKind::Inside);
    if on {
        p.rect_stroke(rect, 7.0, pen(1.5, TEXT), egui::StrokeKind::Inside);
    }
    focus_ring(ui, &r, 6.0);
    r.clicked()
}
/// Ready colors and a button for any other one.
fn colors(ui: &mut Ui, id: &str, now: [u8; 3]) -> Option<[u8; 3]> {
    let mut out = None;
    ui.push_id(id, |ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        ui.horizontal_wrapped(|ui| {
            for c in COLORS {
                let v = parse_color(c);
                if swatch(ui, v, v == now, 26.0, c) {
                    out = Some(v);
                }
            }
            let mut c = now;
            ui.spacing_mut().interact_size = vec2(56.0, 26.0);
            let other = ui.color_edit_button_srgb(&mut c).on_hover_text("Any other color");
            ui.painter().rect_stroke(other.rect, 5.0, pen(1.0, DIM), egui::StrokeKind::Inside);
            if other.changed() {
                out = Some(c);
            }
            let bright = u32::from(now[0]) * 3 + u32::from(now[1]) * 6 + u32::from(now[2]);
            let ink = if bright > 1300 { BG } else { TEXT };
            ui.painter().text(other.rect.center(), egui::Align2::CENTER_CENTER, "Other", body(13.0), ink);
        });
    });
    out
}
fn line_of(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_height(30.0);
        ui.add_sized([78.0, 20.0], egui::Label::new(name).halign(egui::Align::LEFT));
        add(ui);
    });
}
fn switch_row(ui: &mut Ui, name: &str, on: bool) -> bool {
    let mut v = on;
    ui.horizontal(|ui| {
        ui.set_height(30.0);
        ui.label(name);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| switch(ui, &mut v, name));
    });
    v
}

impl PadStudio {
    /// True when the window was closed.
    pub(crate) fn show(&mut self, ctx: &egui::Context, layer: &mut Layer, mine: &mut Vec<String>, owner: Option<usize>) -> bool {
        let held = self.now.is_some();
        if let Some((text, color, bg)) = self.now.take() {
            (layer.text, layer.color, layer.bg) = (text, color, bg);
        }
        let before = (layer.text.clone(), layer.color.clone(), layer.bg);
        while let Ok(p) = self.files.1.try_recv() {
            if let (part, Ok(Some(p))) = p {
                let mut w = Words::read(&layer.text);
                w.set(&format!("pic-{}", PARTS[part].0), packed(&p));
                w.set(&format!("fit-{}", PARTS[part].0), "");
                layer.text = w.text();
            }
        }
        let room = ctx.content_rect();
        let wide = (room.width() - 60.0).min(1060.0);
        let tall = (room.height() - 130.0).clamp(300.0, 660.0);
        let close = dialog(ctx, "pad", "Controller", wide, |ui| {
            let side = 322.0;
            let w = ui.available_width() - side - 20.0;
            ui.horizontal_top(|ui| {
                ui.allocate_ui(vec2(w, tall), |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(w);
                        self.left(ui, layer, mine, tall);
                    });
                });
                ui.add_space(20.0);
                ui.allocate_ui(vec2(side, tall), |ui| {
                    egui::ScrollArea::vertical().id_salt("options").max_height(tall).auto_shrink([false, false]).show(ui, |ui| {
                        ui.set_width(side - 14.0);
                        ui.vertical(|ui| self.right(ui, layer, owner));
                    });
                });
            });
            dialog_buttons(ui, &[("Done", true)]).is_some()
        });
        if (held || before != (layer.text.clone(), layer.color.clone(), layer.bg)) && ctx.input(|i| i.pointer.any_down()) && !close {
            self.now = Some((layer.text.clone(), layer.color.clone(), layer.bg));
        }
        ctx.request_repaint_after(Duration::from_millis(16));
        close
    }
    fn left(&mut self, ui: &mut Ui, l: &mut Layer, mine: &mut Vec<String>, tall: f32) {
        let w = ui.available_width();
        let mut words = Words::read(&l.text);
        let below = 206.0;
        let (rect, r) = ui.allocate_exact_size(vec2(w, (tall - below).min(w * 0.72)), Sense::click_and_drag());
        // A plain wall with light from above, so dark and white controllers both stand out.
        let mut wall = egui::Mesh::default();
        for (y, c) in [(rect.top(), 0x46), (rect.bottom(), 0x1e)] {
            for x in [rect.left(), rect.right()] {
                wall.colored_vertex(pos2(x, y), Color32::from_rgb(c, c + 1, c + 4));
            }
        }
        wall.add_triangle(0, 1, 2);
        wall.add_triangle(1, 2, 3);
        ui.painter().add(wall);
        let fit = (rect.width() - 24.0).min((rect.height() - 24.0) * 1.5);
        let at = Rect::from_center_size(rect.center(), vec2(fit, fit / 1.5));
        let sharp = ((fit * ui.ctx().pixels_per_point() / 96.0).ceil() as u32 * 96).clamp(192, 1440);
        let view = self.view.get_or_insert_with(pad::PadView::open);
        let drawn = match view {
            Ok(v) => v.draw(&l.text, parse_color(&l.color), l.bg, false, sharp),
            Err(e) => Err(e.clone()),
        };
        match drawn {
            Ok(px) => {
                let size = [sharp as usize, (sharp * 2 / 3) as usize];
                let t = picture(ui.ctx(), self.shown.take().filter(|t| t.size() == size), sharp, px);
                let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(t.id(), at, whole, Color32::WHITE);
                self.shown = Some(t);
            }
            Err(e) => {
                let text = format!("The controller cannot be shown here: {e}");
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, body(14.0), MUTED);
                return;
            }
        }
        let Some(Ok(view)) = &self.view else { return };
        let over = r.hover_pos().and_then(|p| view.part((p.x - at.left()) / at.width(), (p.y - at.top()) / at.height()));
        if let Some((part, play)) = over {
            self.play = play;
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let foot = rect.left_bottom() + vec2(12.0, -14.0);
            ui.painter().text(foot, egui::Align2::LEFT_CENTER, part_name(part.min(9), play), body(14.0), TEXT);
            if r.clicked() {
                self.part = part.min(9);
            }
        } else {
            let foot = rect.left_bottom() + vec2(12.0, -14.0);
            let hint = "Click a part to color it. Drag to turn it.";
            ui.painter().text(foot, egui::Align2::LEFT_CENTER, hint, body(13.0), DIM);
        }
        if r.dragged() {
            let d = r.drag_delta();
            let turn = (words.number("turn", 0.0) + d.x * 0.35).clamp(-60.0, 60.0);
            let tilt = (words.number("tilt", 18.0) + d.y * 0.35).clamp(-20.0, 70.0);
            words.set("turn", format!("{turn:.1}"));
            words.set("tilt", format!("{tilt:.1}"));
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.set_height(26.0);
            let each = (w - 120.0) / 2.0;
            for (k, name, range, home) in [("tilt", "Tilt", -20.0..=70.0, 18.0), ("turn", "Turn", -60.0..=60.0, 0.0)] {
                ui.label(name);
                let mut v = words.number(k, home);
                if slider(ui, &mut v, range, home, each, name).changed() {
                    words.set(k, format!("{v:.1}"));
                }
                ui.add_space(8.0);
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            label(ui, "Designs", bold(14.0), TEXT);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let small = Look { height: 30.0, ..Default::default() };
                let look = format!("{} {}", l.color, words.look());
                let have = mine.contains(&look);
                ui.add_enabled_ui(!have && mine.len() < 60, |ui| {
                    if button(ui, "Keep this look", small).clicked() {
                        mine.insert(0, look);
                    }
                });
                let small = Look { height: 30.0, ..Default::default() };
                if button(ui, "Surprise me", small).clicked() {
                    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                    let (lit, look) = surprise(t.map_or(7, |t| t.as_nanos() as u64));
                    l.color = lit;
                    words.wear(&look);
                }
            });
        });
        self.designs(ui, l, &mut words, mine);
        l.text = words.text();
    }
    fn designs(&mut self, ui: &mut Ui, l: &mut Layer, words: &mut Words, mine: &mut Vec<String>) {
        let all: Vec<(bool, String, String, String)> = mine
            .iter()
            .filter_map(|m| m.split_once(' ').map(|(c, t)| (true, "Your look".to_owned(), c.to_owned(), t.to_owned())))
            .chain(DESIGNS.iter().map(|d| (false, d.0.to_owned(), d.1.to_owned(), d.2.to_owned())))
            .collect();
        let model = match (words.has("playstation"), words.has("xbox"), self.play) {
            (true, ..) | (_, false, true) => "playstation",
            _ => "xbox",
        };
        // One new small picture each time keeps the window smooth.
        let mut room = true;
        let mut gone = None;
        ui.style_mut().always_scroll_the_only_direction = true;
        egui::ScrollArea::horizontal().id_salt("designs").auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.horizontal(|ui| {
                for (i, (own, name, color, look)) in all.iter().enumerate() {
                    let (rect, r) = ui.allocate_exact_size(vec2(126.0, 108.0), Sense::click());
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
                    if !ui.is_rect_visible(rect) {
                        continue;
                    }
                    let on = words.wears(look) && l.color == *color;
                    let back = if r.hovered() { HOVER } else { PANEL };
                    ui.painter().rect_filled(rect, 7.0, back);
                    if on {
                        ui.painter().rect_stroke(rect, 7.0, pen(1.5, TEXT), egui::StrokeKind::Inside);
                    }
                    let text = format!("{model} {look}");
                    if !self.small.contains_key(&text) && std::mem::take(&mut room)
                        && let Some(Ok(v)) = &self.view
                        && let Ok(px) = v.draw(&text, parse_color(color), false, true, 288)
                    {
                        if self.small.len() > 90 {
                            self.small.clear();
                        }
                        self.small.insert(text.clone(), picture(ui.ctx(), None, 288, px));
                    }
                    if let Some(t) = self.small.get(&text) {
                        let at = Rect::from_min_size(rect.min + vec2(8.0, 6.0), vec2(110.0, 73.3));
                        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                        ui.painter().image(t.id(), at, whole, Color32::WHITE);
                    }
                    let foot = pos2(rect.center().x, rect.bottom() - 14.0);
                    line(ui.painter(), foot, egui::Align2::CENTER_CENTER, name, body(13.0), if on { TEXT } else { MUTED }, 118.0);
                    focus_ring(ui, &r, 7.0);
                    if r.clicked() {
                        words.wear(look);
                        l.color = color.clone();
                    }
                    if *own {
                        right_menu(&r, |ui| {
                            if item(ui, "Remove this look", Item { icon: "bin", red: true, ..Default::default() }) {
                                gone = Some(i);
                            }
                        });
                    }
                }
            });
        });
        if let Some(i) = gone {
            mine.remove(i);
        }
    }
    fn right(&mut self, ui: &mut Ui, l: &mut Layer, owner: Option<usize>) {
        const MODEL: [(&str, &str); 3] = [("", "As connected"), ("xbox", "Xbox"), ("playstation", "PlayStation")];
        let mut words = Words::read(&l.text);
        let w = ui.available_width();
        ui.spacing_mut().item_spacing.y = 6.0;
        let head = |ui: &mut Ui, t: &str| {
            ui.add_space(8.0);
            label(ui, t, bold(14.0), TEXT);
        };
        let mut model = words.one_of(&MODEL);
        if choice(ui, "model", &mut model, &MODEL, w) {
            words.only(&MODEL, model);
        }
        let play = match model {
            "" => self.play,
            m => m == "playstation",
        };
        let normal = if play { &PLAY } else { &XBOX };
        head(ui, "Parts");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (i, (k, ..)) in PARTS.iter().enumerate().filter(|(_, p)| play || !p.2) {
                let name = part_name(i, play);
                let c = parse_color(words.get(k).unwrap_or(normal[i]));
                let (rect, r) = ui.allocate_exact_size(vec2((w - 6.0) / 2.0 - 0.5, 32.0), Sense::click());
                let on = self.part == i;
                r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, name));
                let p = ui.painter();
                p.rect_filled(rect, 6.0, if on || r.hovered() { HOVER } else { PANEL });
                let dot = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(18.0));
                p.rect_filled(dot, 4.0, shade(c));
                p.rect_stroke(dot, 4.0, pen(1.0, Color32::from_white_alpha(40)), egui::StrokeKind::Inside);
                line(p, pos2(rect.left() + 36.0, rect.center().y), egui::Align2::LEFT_CENTER, name, body(14.0), if on { TEXT } else { MUTED }, 110.0);
                focus_ring(ui, &r, 6.0);
                if r.clicked() {
                    self.part = i;
                }
            }
        });
        let part = if PARTS[self.part].2 && !play { 0 } else { self.part };
        head(ui, &format!("{} color", part_name(part, play)));
        let now = parse_color(words.get(PARTS[part].0).unwrap_or(normal[part]));
        if let Some(c) = colors(ui, "part", now) {
            words.set(PARTS[part].0, hex(c));
        }
        if part < WITH_PICTURE {
            let (k, place) = (PARTS[part].0, part_name(part, play).to_lowercase());
            let (pic, fit) = (format!("pic-{k}"), format!("fit-{k}"));
            let have = words.get(&pic).is_some();
            head(ui, &format!("Picture or GIF on the {place}"));
            ui.horizontal(|ui| {
                let small = Look { height: 30.0, ..Default::default() };
                if button(ui, if have { "Change…" } else { "Choose…" }, small).clicked() {
                    let tx = self.files.0.clone();
                    let kinds = ("Pictures and GIFs", "*.gif;*.png;*.jpg;*.jpeg;*.webp;*.bmp");
                    desktop_shell::pick_file(owner, "Choose a picture or GIF", Some(kinds), move |p| {
                        let _ = tx.send((part, p));
                        crate::wake();
                    });
                }
                let small = Look { height: 30.0, ..Default::default() };
                if have && button(ui, "Remove", small).clicked() {
                    words.set(&pic, "");
                    words.set(&fit, "");
                }
            });
            if have {
                let mut n = words.fit(k);
                let was = n;
                for (v, name, range, home) in [
                    (0, "Size", 0.2..=5.0, 1.0),
                    (1, "Left, right", -2.0..=2.0, 0.0),
                    (2, "Up, down", -2.0..=2.0, 0.0),
                    (3, "Turn", -180.0..=180.0, 0.0),
                ] {
                    line_of(ui, name, |ui| {
                        slider(ui, &mut n[v], range, home, w - 92.0, name);
                    });
                }
                if n != was {
                    words.set(&fit, format!("{:.2},{:.2},{:.2},{:.0}", n[0], n[1], n[2], n[3]));
                }
            }
        }
        head(ui, "Finish");
        let mut gloss = words.has("gloss");
        if choice(ui, "finish", &mut gloss, &[(false, "Matte"), (true, "Glossy")], w) {
            words.flag("gloss", gloss);
        }
        head(ui, "Pattern on the shell");
        let pattern = words.get("pattern").unwrap_or("").to_owned();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
            for (k, name) in PATTERNS {
                let o = Look { on: pattern == k, height: 28.0, ..Default::default() };
                if button(ui, name, o).clicked() {
                    words.set("pattern", k);
                }
            }
        });
        if !pattern.is_empty()
            && let Some(c) = colors(ui, "paint", parse_color(words.get("paint").unwrap_or("#ff5a26")))
        {
            words.set("paint", hex(c));
        }
        head(ui, "Lights");
        note(ui, "What you press lights up in this color");
        if let Some(c) = colors(ui, "lit", parse_color(&l.color)) {
            l.color = hex(c);
        }
        for (k, name) in [("wave", "Wave over the shell with every press"), ("glow", "Glow around what you press"), ("trail", "Light around moving sticks")] {
            let on = switch_row(ui, name, words.has(k));
            words.flag(k, on);
        }
        head(ui, "In your clips");
        l.bg = switch_row(ui, "Box behind it", l.bg);
        let hide = switch_row(ui, "Hide after 5 seconds without a press", words.has("hide"));
        words.flag("hide", hide);
        ui.add_space(8.0);
        l.text = words.text();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn words_survive_and_a_design_keeps_the_angle() {
        let mut w = Words::read("xbox  shell=#112233 tilt=30 hide pic-middle=C:/a%20b.gif");
        assert_eq!(w.text(), "xbox shell=#112233 tilt=30 hide pic-middle=C:/a%20b.gif");
        assert!(w.wears("shell=#112233"));
        // A design without pictures keeps the person's own; one with them brings its own.
        w.wear("lower=#000000 gloss tilt=5");
        assert_eq!(w.text(), "xbox tilt=30 hide pic-middle=C:/a%20b.gif lower=#000000 gloss");
        assert!(w.wears("lower=#000000 gloss"));
        w.wear("pic-shell=C:/c.png fit-shell=2,0.5,0,90");
        assert_eq!(w.text(), "xbox tilt=30 hide pic-shell=C:/c.png fit-shell=2,0.5,0,90");
        assert_eq!((w.fit("shell"), w.fit("middle")), ([2.0, 0.5, 0.0, 90.0], [1.0, 0.0, 0.0, 0.0]));
        w.set("pic-shell", "");
        w.only(&[("", ""), ("xbox", ""), ("playstation", "")], "playstation");
        assert_eq!(w.text(), "tilt=30 hide fit-shell=2,0.5,0,90 playstation");
        assert_eq!((w.number("tilt", 1.0), w.number("turn", 2.0)), (30.0, 2.0));
    }
    #[test]
    fn a_path_is_one_word_and_fits_the_recorder() {
        let p = packed(std::path::Path::new(r"C:\My pics\bär 100%.png"));
        assert_eq!(p, r"C:\My%20pics\b%C3%A4r%20100%25.png");
    }
    #[test]
    fn every_design_uses_known_words() {
        for s in 0..40 {
            let (lit, look) = surprise(s * 977);
            assert_ne!(hex(parse_color(&lit)), "");
            assert_eq!(Words::read(&look).look(), look);
        }
        for (name, lit, look) in DESIGNS {
            assert_eq!(Words::read(look).look(), look, "{name}");
            assert_eq!(hex(parse_color(lit)), lit, "{name}");
        }
    }
}
