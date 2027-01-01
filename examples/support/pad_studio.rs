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

fn plain(play: bool) -> &'static [&'static str; 10] {
    if play { &PLAY } else { &XBOX }
}
/// The single pieces a click can land on, in the recorder's order: word, part, and what
/// they are called on both controllers.
const PIECES: [(&str, usize, &str, &str); 16] = [
    ("a", 2, "A", "Cross"),
    ("b", 2, "B", "Circle"),
    ("x", 2, "X", "Square"),
    ("y", 2, "Y", "Triangle"),
    ("up", 4, "up", "up"),
    ("down", 4, "down", "down"),
    ("left", 4, "left", "left"),
    ("right", 4, "right", "right"),
    ("lb", 5, "LB", "L1"),
    ("rb", 5, "RB", "R1"),
    ("lt", 5, "LT", "L2"),
    ("rt", 5, "RT", "R2"),
    ("ls", 3, "the left stick", "the left stick"),
    ("rs", 3, "the right stick", "the right stick"),
    ("view", 2, "View", "Create"),
    ("menu", 2, "Menu", "Options"),
];
fn piece_word(part: Option<usize>, piece: usize) -> Option<&'static str> {
    PIECES.get(piece.checked_sub(1)?).filter(|p| Some(p.1) == part).map(|p| p.0)
}
fn piece_name(piece: usize, play: bool) -> Option<&'static str> {
    PIECES.get(piece.checked_sub(1)?).map(|p| if play { p.3 } else { p.2 })
}
const FINISHES: [(&str, &str); 5] =
    [("matte", "Matte"), ("satin", "Satin"), ("glossy", "Glossy"), ("metal", "Metal"), ("chrome", "Chrome")];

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
        let more = ["fin-", "neon-", "lit-", "pat-", "one-"].iter().any(|p| w.0.starts_with(p));
        Self::is_picture(w) || more && !w.1.is_empty() || LOOKS.contains(&w.0.as_str()) && (w.0 == "gloss") == w.1.is_empty()
    }
    fn is_picture(w: &(String, String)) -> bool {
        w.0.starts_with("pic-") || w.0.starts_with("fit-")
    }
    fn finish(&self, part: usize) -> &'static str {
        let all = if self.has("gloss") && part != 3 { "glossy" } else { "matte" };
        let own = self.get(&format!("fin-{}", PARTS[part].0)).unwrap_or(all);
        FINISHES.iter().find(|f| f.0 == own).map_or("matte", |f| f.0)
    }
    /// Kind, color and size. The shell's had words of their own before every part could have one.
    fn pattern(&self, part: usize) -> (String, String, f32) {
        let own = self.get(&format!("pat-{}", PARTS[part].0));
        let mut n = own.unwrap_or("").split(',');
        let old = |k: &str| self.get(k).filter(|_| part == 0 && own.is_none());
        let kind = n.next().filter(|k| !k.is_empty()).or(old("pattern")).unwrap_or("");
        let color = n.next().or(old("paint")).unwrap_or("#ff5a26");
        (kind.to_owned(), color.to_owned(), n.next().and_then(|v| v.parse().ok()).unwrap_or(1.0))
    }
    fn set_pattern(&mut self, part: usize, n: &(String, String, f32)) {
        if part == 0 {
            self.set("pattern", "");
            self.set("paint", "");
        }
        let v = if n.0.is_empty() { String::new() } else { format!("{},{},{:.2}", n.0, n.1, n.2) };
        self.set(&format!("pat-{}", PARTS[part].0), v);
    }
    /// Everything about one part goes back to how the controller was made.
    fn plain_part(&mut self, part: usize) {
        let k = PARTS[part].0;
        self.set(k, "");
        for p in ["fin", "neon", "lit", "pat", "pic", "fit"] {
            self.set(&format!("{p}-{k}"), "");
        }
        for p in PIECES.iter().filter(|p| p.1 == part) {
            self.set(&format!("one-{}", p.0), "");
        }
        if part == 0 {
            self.set("pattern", "");
            self.set("paint", "");
        }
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
type State = (String, String, bool);
pub(crate) struct PadStudio {
    view: Option<Result<pad::PadView, String>>,
    shown: Option<TextureHandle>,
    small: BTreeMap<String, TextureHandle>,
    /// What is being edited, and the single piece that was clicked last.
    part: Option<usize>,
    piece: usize,
    only_piece: bool,
    over: Option<(usize, usize)>,
    picked_at: f64,
    /// How near, then the middle; only for looking at it here.
    near: [f32; 3],
    tab: usize,
    play: bool,
    past: Vec<State>,
    last: Option<State>,
    files: (mpsc::Sender<Picked>, mpsc::Receiver<Picked>),
    /// What was changed but not yet handed to the scene.
    now: Option<State>,
}
impl Default for PadStudio {
    fn default() -> Self {
        pad::watch(true);
        Self {
            view: None,
            shown: None,
            small: BTreeMap::new(),
            part: None,
            piece: 0,
            only_piece: false,
            over: None,
            picked_at: -9.0,
            near: [1.0, 0.0, 0.0],
            tab: 0,
            play: false,
            past: Vec::new(),
            last: None,
            files: mpsc::channel(),
            now: None,
        }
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
/// Ready colors, a field for a color's code and a button for any other one.
fn colors(ui: &mut Ui, id: &str, now: [u8; 3]) -> Option<[u8; 3]> {
    let mut out = None;
    ui.push_id(id, |ui| {
        let w = ui.available_width();
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        let size = ((w - 8.0 * 6.0) / 9.0).clamp(24.0, 38.0).floor();
        ui.horizontal_wrapped(|ui| {
            for c in COLORS {
                let v = parse_color(c);
                if swatch(ui, v, v == now, size, c) {
                    out = Some(v);
                }
            }
        });
        ui.horizontal(|ui| {
            let mut c = now;
            ui.spacing_mut().interact_size = vec2(104.0, 34.0);
            let other = ui.color_edit_button_srgb(&mut c).on_hover_text("Any other color");
            ui.painter().rect_stroke(other.rect, 5.0, pen(1.0, DIM), egui::StrokeKind::Inside);
            if other.changed() {
                out = Some(c);
            }
            let bright = u32::from(now[0]) * 3 + u32::from(now[1]) * 6 + u32::from(now[2]);
            let ink = if bright > 1300 { BG } else { TEXT };
            ui.painter().text(other.rect.center(), egui::Align2::CENTER_CENTER, "Any color", body(14.0), ink);
            // What is being typed is kept until it is a color.
            let key = ui.id().with("code");
            let typed: Option<String> = ui.data(|d| d.get_temp(key));
            let mut text = typed.unwrap_or_else(|| hex(now));
            let r = field(ui, &mut text, "#rrggbb", 110.0, 7).on_hover_text("The color's code");
            if r.changed()
                && let Some(c) = code(&text)
            {
                out = Some(c);
            }
            let typing = r.has_focus();
            ui.data_mut(|d| if typing { d.insert_temp(key, text) } else { d.remove::<String>(key) });
        });
    });
    out
}
/// A color written as #rrggbb, with or without the sign.
fn code(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    let one = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
    (s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| Some([one(0)?, one(2)?, one(4)?]))?
}
fn line_of(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui, f32)) {
    ui.horizontal(|ui| {
        ui.set_height(32.0);
        ui.add_sized([92.0, 20.0], egui::Label::new(name).halign(egui::Align::LEFT));
        let w = ui.available_width() - 6.0;
        add(ui, w);
    });
}
fn switch_row(ui: &mut Ui, name: &str, on: bool) -> bool {
    let mut v = on;
    ui.horizontal(|ui| {
        ui.set_height(36.0);
        ui.label(name);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| switch(ui, &mut v, name));
    });
    v
}
fn head(ui: &mut Ui, t: &str) {
    ui.add_space(14.0);
    label(ui, t, bold(15.0), TEXT);
    ui.add_space(2.0);
}
const SMALL: Look = Look { icon: "", logo: None, key: "", main: false, on: false, height: 32.0, width: 0.0, after: "", dark: false };

impl PadStudio {
    /// True when the window was closed.
    pub(crate) fn show(&mut self, ctx: &egui::Context, layer: &mut Layer, mine: &mut Vec<String>, owner: Option<usize>) -> bool {
        let held = self.now.is_some();
        if let Some(s) = self.now.take() {
            (layer.text, layer.color, layer.bg) = s;
        }
        let state = |l: &Layer| -> State { (l.text.clone(), l.color.clone(), l.bg) };
        let before = state(layer);
        while let Ok(p) = self.files.1.try_recv() {
            if let (part, Ok(Some(p))) = p {
                let mut w = Words::read(&layer.text);
                w.set(&format!("pic-{}", PARTS[part].0), packed(&p));
                w.set(&format!("fit-{}", PARTS[part].0), "");
                layer.text = w.text();
            }
        }
        let typing = ctx.wants_keyboard_input();
        if !typing && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z)) {
            self.undo(layer);
        }
        let room = ctx.content_rect();
        let wide = (room.width() - 48.0).min(1680.0);
        let tall = (room.height() - 132.0).clamp(300.0, 1040.0);
        let close = dialog(ctx, "pad", "Customize controller", wide, |ui| {
            let side = (wide * 0.33).clamp(330.0, 440.0);
            let w = ui.available_width() - side - 24.0;
            ui.horizontal_top(|ui| {
                ui.allocate_ui(vec2(w, tall), |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(w);
                        self.left(ui, layer, tall);
                    });
                });
                ui.add_space(16.0);
                ui.allocate_ui(vec2(side, tall), |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(side);
                        let tabs = [(0, "Parts"), (1, "Designs"), (2, "Lights"), (3, "View")];
                        choice(ui, "pad tab", &mut self.tab, &tabs, side);
                        ui.add_space(6.0);
                        let h = tall - 48.0;
                        let id = ("options", self.tab, self.part);
                        egui::ScrollArea::vertical().id_salt(id).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                            ui.set_width(side - 16.0);
                            ui.spacing_mut().item_spacing.y = 6.0;
                            ui.vertical(|ui| self.options(ui, layer, mine, owner));
                        });
                    });
                });
            });
            dialog_buttons(ui, &[("Done", true)]).is_some()
        });
        let down = ctx.input(|i| i.pointer.any_down());
        let after = state(layer);
        if (held || before != after) && down && !close {
            self.now = Some(after.clone());
        }
        // One step back for every change, however long the mouse was held for it.
        if !down && self.last.as_ref() != Some(&after) {
            if let Some(l) = self.last.replace(after) {
                self.past.push(l);
                if self.past.len() > 100 {
                    self.past.remove(0);
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(16));
        close
    }
    fn undo(&mut self, l: &mut Layer) {
        if let Some(s) = self.past.pop() {
            (l.text, l.color, l.bg) = s.clone();
            self.last = Some(s);
        }
    }
    fn choose(&mut self, part: Option<usize>, piece: usize, at: f64) {
        if (self.part, self.piece) != (part, piece) {
            self.picked_at = at;
        }
        // A second click on the same button means that button alone.
        self.only_piece = part.is_some() && part == self.part && piece_word(part, piece).is_some() && (self.piece == piece || self.only_piece);
        (self.part, self.piece, self.tab) = (part, piece, 0);
    }
    /// What only this window adds to the picture: lines around parts, and how near it is.
    fn marks(&self, now: f64) -> String {
        let mut s = String::new();
        let one = |piece: usize| if self.only_piece { piece as i32 } else { -1 };
        if let Some(p) = self.part.filter(|_| self.tab == 0) {
            let dim = (0.75 * (1.0 - (now - self.picked_at - 0.25) / 0.6)).clamp(0.0, 0.75);
            s += &format!(" chosen={p},{},1,{dim:.2}", one(self.piece));
        }
        if let Some((p, piece)) = self.over.filter(|o| self.part != Some(o.0) || self.only_piece && o.1 != self.piece || self.tab != 0) {
            let piece = if self.part == Some(p) { one(piece) } else { -1 };
            s += &format!(" over={p},{piece},0.5,0");
        }
        if self.near[0] > 1.0 {
            s += &format!(" zoom={:.3},{:.4},{:.4}", self.near[0], self.near[1], self.near[2]);
        }
        s
    }
    fn left(&mut self, ui: &mut Ui, l: &mut Layer, tall: f32) {
        let w = ui.available_width();
        let mut words = Words::read(&l.text);
        let (rect, r) = ui.allocate_exact_size(vec2(w, tall - 46.0), Sense::click_and_drag());
        let clip = ui.painter().with_clip_rect(rect);
        // A plain wall with light from above, so dark and white controllers both stand out.
        let mut wall = egui::Mesh::default();
        for (y, c) in [(rect.top(), 0x46), (rect.bottom(), 0x1e)] {
            for x in [rect.left(), rect.right()] {
                wall.colored_vertex(pos2(x, y), Color32::from_rgb(c, c + 1, c + 4));
            }
        }
        wall.add_triangle(0, 1, 2);
        wall.add_triangle(1, 2, 3);
        clip.add(wall);
        // Near by, it fills the wall from edge to edge.
        let (all, full) = (rect.width().min(rect.height() * 1.5), rect.width().max(rect.height() * 1.5));
        let fit = egui::lerp(all..=full, ((self.near[0] - 1.0) * 2.0).clamp(0.0, 1.0));
        let at = Rect::from_center_size(rect.center(), vec2(fit, fit / 1.5));
        let sharp = ((fit * ui.ctx().pixels_per_point() / 96.0).ceil() as u32 * 96).clamp(192, 1440);
        let text = format!("{}{}", l.text, self.marks(ui.input(|i| i.time)));
        let view = self.view.get_or_insert_with(pad::PadView::open);
        let drawn = match view {
            Ok(v) => v.draw(&text, parse_color(&l.color), l.bg, false, sharp),
            Err(e) => Err(e.clone()),
        };
        match drawn {
            Ok(px) => {
                let size = [sharp as usize, (sharp * 2 / 3) as usize];
                let t = picture(ui.ctx(), self.shown.take().filter(|t| t.size() == size), sharp, px);
                let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                clip.image(t.id(), at, whole, Color32::WHITE);
                self.shown = Some(t);
            }
            Err(e) => {
                let text = format!("The controller cannot be shown here: {e}");
                clip.text(rect.center(), egui::Align2::CENTER_CENTER, text, body(14.0), MUTED);
                return;
            }
        }
        let place = |p: Pos2| ((p.x - at.left()) / at.width(), (p.y - at.top()) / at.height());
        let Some(Ok(view)) = &self.view else { return };
        let over = r.hover_pos().filter(|_| !r.dragged()).and_then(|p| view.part(place(p).0, place(p).1));
        self.over = over.map(|(part, piece, _)| (part.min(9), piece));
        if let Some((part, piece, play)) = over {
            self.play = play;
            let part = part.min(9);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if let Some(p) = r.hover_pos() {
                let name = match piece_name(piece, play).filter(|_| self.part == Some(part) && piece_word(self.part, piece).is_some()) {
                    Some(one) => one,
                    None => part_name(part, play),
                };
                let g = clip.layout_no_wrap(name.to_owned(), body(14.0), TEXT);
                let size = g.size() + vec2(18.0, 10.0);
                let x = (p.x + 16.0).min(rect.right() - size.x - 4.0);
                let back = Rect::from_min_size(pos2(x, (p.y + 18.0).min(rect.bottom() - size.y - 4.0)), size);
                clip.rect_filled(back, 5.0, BG);
                clip.galley(back.min + vec2(9.0, 5.0), g, TEXT);
            }
            if r.clicked() {
                let now = ui.input(|i| i.time);
                self.choose(Some(part), piece, now);
            }
        } else if r.clicked() {
            self.choose(None, 0, -9.0);
        }
        if r.dragged() {
            let d = r.drag_delta() / self.near[0].sqrt();
            let turn = (words.number("turn", 0.0) + d.x * 0.3).clamp(-60.0, 60.0);
            let tilt = (words.number("tilt", 18.0) + d.y * 0.3).clamp(-20.0, 70.0);
            words.set("turn", format!("{turn:.1}"));
            words.set("tilt", format!("{tilt:.1}"));
        }
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if let Some(p) = r.hover_pos().filter(|_| wheel != 0.0) {
            self.zoom((wheel * 0.004).exp(), (place(p).0 * 2.0 - 1.0, 1.0 - place(p).1 * 2.0));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.set_height(32.0);
            ui.add_enabled_ui(!self.past.is_empty(), |ui| {
                if button(ui, "Undo", SMALL).clicked() {
                    self.undo(l);
                    words = Words::read(&l.text);
                }
            });
            if button(ui, "Closer", SMALL).clicked() {
                self.zoom(1.35, (0.0, 0.0));
            }
            ui.add_enabled_ui(self.near[0] > 1.0, |ui| {
                if button(ui, "Farther", SMALL).clicked() {
                    self.zoom(1.0 / 1.35, (0.0, 0.0));
                }
            });
            let hint = "Click a part to edit it. Drag to turn, scroll to zoom.";
            if ui.available_width() > 360.0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| label(ui, hint, body(14.0), DIM));
            }
        });
        l.text = words.text();
    }
    /// Nearer or farther, while the place under the pointer stays where it is.
    fn zoom(&mut self, by: f32, at: (f32, f32)) {
        let [old, x, y] = self.near;
        let z = (old * by).clamp(1.0, 6.0);
        let z = if z < 1.02 { 1.0 } else { z };
        let edge = 1.0 - 1.0 / z;
        self.near = [z, (x + at.0 / old - at.0 / z).clamp(-edge, edge), (y + at.1 / old - at.1 / z).clamp(-edge, edge)];
    }
    fn options(&mut self, ui: &mut Ui, l: &mut Layer, mine: &mut Vec<String>, owner: Option<usize>) {
        let mut words = Words::read(&l.text);
        match (self.tab, self.part) {
            (0, None) => self.parts(ui, &words),
            (0, Some(part)) => self.edit(ui, l, &mut words, part, owner),
            (1, _) => self.designs(ui, l, &mut words, mine),
            (2, _) => {
                head(ui, "Light color");
                note(ui, "What you press lights up in this color. A part can have its own.");
                if let Some(c) = colors(ui, "lit", parse_color(&l.color)) {
                    l.color = hex(c);
                }
                head(ui, "Effects");
                for (k, name) in [("glow", "Glow around what you press"), ("wave", "Wave over the shell with every press"), ("trail", "Light around moving sticks")] {
                    let on = switch_row(ui, name, words.has(k));
                    words.flag(k, on);
                }
            }
            _ => {
                const MODEL: [(&str, &str); 3] = [("", "As connected"), ("xbox", "Xbox"), ("playstation", "PlayStation")];
                let w = ui.available_width();
                head(ui, "Controller");
                let mut model = words.one_of(&MODEL);
                if choice(ui, "model", &mut model, &MODEL, w) {
                    words.only(&MODEL, model);
                }
                head(ui, "Angle");
                for (k, name, range, home) in [("tilt", "Tilt", -20.0..=70.0, 18.0), ("turn", "Turn", -60.0..=60.0, 0.0)] {
                    let mut v = words.number(k, home);
                    line_of(ui, name, |ui, w| {
                        if slider(ui, &mut v, range, home, w, name).changed() {
                            words.set(k, format!("{v:.1}"));
                        }
                    });
                }
                ui.horizontal(|ui| {
                    for (name, tilt, turn) in [("Standard", 18, 0), ("Flat", 0, 0), ("From above", 45, 0), ("From the side", 12, 32)] {
                        if button(ui, name, SMALL).clicked() {
                            words.set("tilt", tilt);
                            words.set("turn", turn);
                        }
                    }
                });
                head(ui, "In your clips");
                l.bg = switch_row(ui, "Box behind it", l.bg);
                let hide = switch_row(ui, "Hide after 5 seconds without a press", words.has("hide"));
                words.flag("hide", hide);
            }
        }
        ui.add_space(12.0);
        l.text = words.text();
    }
    fn is_play(&self, words: &Words) -> bool {
        words.has("playstation") || !words.has("xbox") && self.play
    }
    fn parts(&mut self, ui: &mut Ui, words: &Words) {
        let play = self.is_play(words);
        head(ui, "What do you want to change?");
        note(ui, "Click it on the controller, or pick it here.");
        ui.add_space(4.0);
        let w = ui.available_width();
        for (i, (k, ..)) in PARTS.iter().enumerate().filter(|(_, p)| play || !p.2) {
            let name = part_name(i, play);
            let c = parse_color(words.get(k).unwrap_or(plain(play)[i]));
            let (rect, r) = ui.allocate_exact_size(vec2(w, 42.0), Sense::click());
            r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
            row_back(ui, &r, false);
            let p = ui.painter();
            let dot = Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), Vec2::splat(24.0));
            p.rect_filled(dot, 5.0, shade(c));
            p.rect_stroke(dot, 5.0, pen(1.0, Color32::from_white_alpha(40)), egui::StrokeKind::Inside);
            line(p, pos2(rect.left() + 46.0, rect.center().y), egui::Align2::LEFT_CENTER, name, body(15.0), TEXT, w - 60.0);
            if r.hovered() {
                self.over = Some((i, 0));
            }
            if r.clicked() {
                let now = ui.input(|i| i.time);
                self.choose(Some(i), 0, now);
            }
        }
    }
    fn edit(&mut self, ui: &mut Ui, l: &Layer, words: &mut Words, part: usize, owner: Option<usize>) {
        let play = self.is_play(words);
        let part = if PARTS[part].2 && !play { 0 } else { part };
        let (k, name) = (PARTS[part].0, part_name(part, play));
        let w = ui.available_width();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.set_height(36.0);
            if button(ui, "All parts", SMALL).clicked() {
                self.choose(None, 0, -9.0);
            }
            ui.add_space(4.0);
            label(ui, name, bold(18.0), TEXT);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Reset", SMALL).on_hover_text("Put this part back to how it was made").clicked() {
                    words.plain_part(part);
                }
            });
        });
        if let Some((word, one)) = piece_word(Some(part), self.piece).zip(piece_name(self.piece, play)) {
            ui.add_space(4.0);
            let (all, only) = (format!("All {}", name.to_lowercase()), format!("Only {one}"));
            choice(ui, "piece", &mut self.only_piece, &[(false, all.as_str()), (true, only.as_str())], w);
            if self.only_piece {
                let key = format!("one-{word}");
                head(ui, "Color");
                let now = parse_color(words.get(&key).or(words.get(k)).unwrap_or(plain(play)[part]));
                if let Some(c) = colors(ui, "one", now) {
                    words.set(&key, hex(c));
                }
                if words.get(&key).is_some() && button(ui, "Same color as the others", SMALL).clicked() {
                    words.set(&key, "");
                }
                return;
            }
        } else {
            self.only_piece = false;
        }
        head(ui, "Color");
        let now = parse_color(words.get(k).unwrap_or(plain(play)[part]));
        if let Some(c) = colors(ui, "part", now) {
            words.set(k, hex(c));
        }
        if part < WITH_PICTURE {
            head(ui, "Finish");
            let mut f = words.finish(part);
            if choice(ui, "finish", &mut f, &FINISHES, w) {
                words.set(&format!("fin-{k}"), f);
            }
            if button(ui, "Use this finish everywhere", SMALL).clicked() {
                words.flag("gloss", false);
                for p in &PARTS[..WITH_PICTURE] {
                    words.set(&format!("fin-{}", p.0), f);
                }
            }
            self.picture_on(ui, words, part, owner);
            head(ui, "Pattern");
            let was = words.pattern(part);
            let mut n = was.clone();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (kind, name) in PATTERNS {
                    if button(ui, name, Look { on: n.0 == kind, ..SMALL }).clicked() {
                        n.0 = kind.to_owned();
                    }
                }
            });
            if !n.0.is_empty() {
                ui.add_space(4.0);
                if let Some(c) = colors(ui, "paint", parse_color(&n.1)) {
                    n.1 = hex(c);
                }
                line_of(ui, "Size", |ui, w| {
                    slider(ui, &mut n.2, 0.3..=3.0, 1.0, w, "Pattern size");
                });
            }
            if n != was {
                words.set_pattern(part, &n);
            }
        }
        if (2..7).contains(&part) {
            head(ui, "When pressed");
            let key = format!("lit-{k}");
            let mut own = words.get(&key).is_some();
            if choice(ui, "lit own", &mut own, &[(false, "Same light"), (true, "Its own color")], w) {
                words.set(&key, if own { l.color.as_str() } else { "" });
            }
            if own
                && let Some(c) = colors(ui, "lit part", parse_color(words.get(&key).unwrap_or(&l.color)))
            {
                words.set(&key, hex(c));
            }
        }
        if part != 9 {
            head(ui, "Shine by itself");
            let key = format!("neon-{k}");
            let mut v = words.number(&key, 0.0);
            line_of(ui, "Brightness", |ui, w| {
                if slider(ui, &mut v, 0.0..=1.0, 0.0, w, "Brightness").changed() {
                    words.set(&key, if v > 0.01 { format!("{v:.2}") } else { String::new() });
                }
            });
        }
    }
    fn picture_on(&mut self, ui: &mut Ui, words: &mut Words, part: usize, owner: Option<usize>) {
        let k = PARTS[part].0;
        let (pic, fit) = (format!("pic-{k}"), format!("fit-{k}"));
        let have = words.get(&pic).is_some();
        head(ui, "Picture or GIF");
        ui.horizontal(|ui| {
            if button(ui, if have { "Change…" } else { "Choose…" }, SMALL).clicked() {
                let tx = self.files.0.clone();
                let kinds = ("Pictures and GIFs", "*.gif;*.png;*.jpg;*.jpeg;*.webp;*.bmp");
                desktop_shell::pick_file(owner, "Choose a picture or GIF", Some(kinds), move |p| {
                    let _ = tx.send((part, p));
                    crate::wake();
                });
            }
            if have && button(ui, "Remove", SMALL).clicked() {
                words.set(&pic, "");
                words.set(&fit, "");
            }
        });
        if !have {
            return;
        }
        let mut n = words.fit(k);
        let was = n;
        for (v, name, range, home) in [
            (0, "Size", 0.2..=5.0, 1.0),
            (1, "Left, right", -2.0..=2.0, 0.0),
            (2, "Up, down", -2.0..=2.0, 0.0),
            (3, "Turn", -180.0..=180.0, 0.0),
        ] {
            line_of(ui, name, |ui, w| {
                slider(ui, &mut n[v], range, home, w, name);
            });
        }
        if n != was {
            words.set(&fit, format!("{:.2},{:.2},{:.2},{:.0}", n[0], n[1], n[2], n[3]));
        }
    }
    fn designs(&mut self, ui: &mut Ui, l: &mut Layer, words: &mut Words, mine: &mut Vec<String>) {
        let all: Vec<(bool, String, String, String)> = mine
            .iter()
            .filter_map(|m| m.split_once(' ').map(|(c, t)| (true, "Your look".to_owned(), c.to_owned(), t.to_owned())))
            .chain(DESIGNS.iter().map(|d| (false, d.0.to_owned(), d.1.to_owned(), d.2.to_owned())))
            .collect();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if button(ui, "Surprise me", SMALL).clicked() {
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                let (lit, look) = surprise(t.map_or(7, |t| t.as_nanos() as u64));
                l.color = lit;
                words.wear(&look);
            }
            let look = format!("{} {}", l.color, words.look());
            let have = mine.contains(&look);
            ui.add_enabled_ui(!have && mine.len() < 60, |ui| {
                if button(ui, "Keep this look", SMALL).clicked() {
                    mine.insert(0, look);
                }
            });
        });
        ui.add_space(6.0);
        let model = if self.is_play(words) { "playstation" } else { "xbox" };
        // One new small picture each time keeps the window smooth.
        let mut room = true;
        let mut gone = None;
        let w = ((ui.available_width() - 10.0) / 2.0).floor();
        ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
        ui.horizontal_wrapped(|ui| {
            for (i, (own, name, color, look)) in all.iter().enumerate() {
                let (rect, r) = ui.allocate_exact_size(vec2(w, w * 0.667 + 30.0), Sense::click());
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
                if !self.small.contains_key(&text)
                    && std::mem::take(&mut room)
                    && let Some(Ok(v)) = &self.view
                    && let Ok(px) = v.draw(&text, parse_color(color), false, true, 384)
                {
                    if self.small.len() > 90 {
                        self.small.clear();
                    }
                    self.small.insert(text.clone(), picture(ui.ctx(), None, 384, px));
                }
                if let Some(t) = self.small.get(&text) {
                    let pw = w - 24.0;
                    let at = Rect::from_min_size(rect.min + vec2(12.0, 8.0), vec2(pw, pw / 1.5));
                    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                    ui.painter().image(t.id(), at, whole, Color32::WHITE);
                }
                let foot = pos2(rect.center().x, rect.bottom() - 15.0);
                line(ui.painter(), foot, egui::Align2::CENTER_CENTER, name, body(14.0), if on { TEXT } else { MUTED }, w - 12.0);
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
        if let Some(i) = gone {
            mine.remove(i);
        }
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
    fn a_part_keeps_its_own_words_and_old_looks_still_read() {
        let mut w = Words::read("xbox pattern=camo paint=#112233 gloss sticks=#000000");
        assert_eq!(w.pattern(0), ("camo".into(), "#112233".into(), 1.0));
        assert_eq!((w.finish(0), w.finish(3)), ("glossy", "matte"));
        w.set_pattern(0, &("dots".into(), "#445566".into(), 1.5));
        w.set("fin-shell", "chrome");
        w.set("one-a", "#ff0000");
        assert_eq!(w.text(), "xbox gloss sticks=#000000 pat-shell=dots,#445566,1.50 fin-shell=chrome one-a=#ff0000");
        assert_eq!((w.pattern(0).2, w.finish(0)), (1.5, "chrome"));
        assert_eq!(w.look(), "gloss sticks=#000000 pat-shell=dots,#445566,1.50 fin-shell=chrome one-a=#ff0000");
        w.plain_part(0);
        w.plain_part(2);
        assert_eq!(w.text(), "xbox gloss sticks=#000000");
        w.set_pattern(0, &(String::new(), "#445566".into(), 1.0));
        assert_eq!(w.pattern(0).0, "");
        assert_eq!((piece_word(Some(2), 1), piece_word(Some(3), 1), piece_word(Some(2), 0)), (Some("a"), None, None));
        assert_eq!((code("#0aFF10"), code("0aff10"), code("#0aff1"), code("ää11")), (Some([10, 255, 16]), Some([10, 255, 16]), None, None));
    }
    #[test]
    fn zooming_keeps_the_place_under_the_pointer() {
        let mut s = PadStudio::default();
        s.zoom(2.0, (0.4, -0.2));
        let [z, x, y] = s.near;
        assert!((x + 0.4 / z - 0.4).abs() < 1e-5 && (y - 0.2 / z + 0.2).abs() < 1e-5);
        s.zoom(0.1, (0.9, 0.9));
        assert_eq!(s.near, [1.0, 0.0, 0.0]);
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
