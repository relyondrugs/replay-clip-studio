//! Everything that lies over a clip in the Editor: sources that were recorded apart, and
//! the text, pictures and music that are added here. They are chosen and dragged right on
//! the picture, and have their own rows under the tracks.
use super::*;
use replay_clip_core::clip_layers::{
    self, Added, Edge, Font, Layer, Moved, Music, Place, What, Words,
};

pub(super) const ROW: f32 = 34.0;
pub(super) const MIDDLE: Place = Place { x: 0.5, y: 0.5, size: 0.5 };
const COLORS: [(u32, &str); 10] = [
    (0xffffff, "White"),
    (0x000000, "Black"),
    (0xffd83d, "Yellow"),
    (0xff8a1f, "Orange"),
    (0xff3b3b, "Red"),
    (0xff6fb5, "Pink"),
    (0xa96bff, "Purple"),
    (0x3d8bff, "Blue"),
    (0x2fd6d0, "Teal"),
    (0x4bd964, "Green"),
];
fn rgb(n: u32) -> [u8; 3] {
    [(n >> 16) as u8, (n >> 8) as u8, n as u8]
}

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Pick {
    /// A source that was recorded, by its id.
    Source(String),
    Added(u64),
    Music,
}
/// Something held with the pointer on the picture.
pub(super) struct Grab {
    from: Pos2,
    /// Where it was, on the screen.
    rect: Rect,
    size: f32,
    /// Direction of the corner that is pulled.
    corner: Option<Vec2>,
    going: bool,
    /// Lines through the middle it sits on right now.
    snapped: [bool; 2],
}
/// A bar under the tracks being dragged: start, end or all of it.
pub(super) struct Slide {
    what: Pick,
    part: u8,
    from: u64,
    span: [u64; 2],
    skip: u64,
}
enum Art {
    Loading,
    Bad,
    Ready(Vec<egui::ColorImage>, Option<(usize, egui::TextureHandle)>),
}
enum Came {
    Picture(PathBuf, std::io::Result<f32>),
    Song(PathBuf, std::io::Result<u64>),
    Art(PathBuf, Vec<egui::ColorImage>),
    Failed(String),
}
/// Pictures for the window; only as large as the window needs.
pub(super) struct Things {
    came: (std::sync::mpsc::Sender<Came>, Receiver<Came>),
    words: HashMap<u64, (Words, [usize; 2], egui::TextureHandle)>,
    art: HashMap<PathBuf, Art>,
    /// New words that are ready to be typed over.
    fresh: Option<u64>,
    /// Where the picture was drawn last: shape, clip, and the clip's own size.
    place: Option<(Rect, Rect, [u32; 2])>,
}
impl Default for Things {
    fn default() -> Self {
        Self {
            came: std::sync::mpsc::channel(),
            words: HashMap::new(),
            art: HashMap::new(),
            fresh: None,
            place: None,
        }
    }
}
fn screen([x, y, w, h]: [f32; 4], canvas: Rect) -> Rect {
    Rect::from_min_size(canvas.min + vec2(x, y), vec2(w, h))
}
fn place_of(r: Rect, canvas: Rect, size: f32) -> Place {
    let c = (r.center() - canvas.min) / canvas.size();
    Place { x: c.x.clamp(0.0, 1.0), y: c.y.clamp(0.0, 1.0), size }
}
fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "camera" => "cam",
        "text" => "txt",
        "browser" => "web",
        "pad" => "pad",
        _ => "img",
    }
}
/// How a thing is called in its row.
fn title(a: &Added) -> String {
    let t = match &a.what {
        What::Words(w) => w.text.lines().next().unwrap_or("").trim().to_owned(),
        What::Picture(p, _) => p.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
    };
    if t.is_empty() { "Text".into() } else { t }
}

impl Editor {
    fn extra(&self) -> Option<&Extra> {
        self.tracks.first().map(|t| &t.extra)
    }
    fn item(&self, key: u64) -> Option<&Added> {
        self.extra()?.added.iter().find(|a| a.key == key)
    }
    pub(super) fn extra_rows(&self) -> usize {
        self.extra().map_or(0, |x| x.added.len() + usize::from(x.music.is_some()))
    }
    /// A change that may go on for a while and is one step to undo.
    fn rework(&mut self, f: impl FnOnce(&mut Extra)) {
        let before = self.tracks.clone();
        f(&mut self.tracks[0].extra);
        if self.before.is_none() && before != self.tracks {
            self.before = Some(before);
        }
    }
    fn rework_item(&mut self, key: u64, f: impl FnOnce(&mut Added)) {
        self.rework(|x| {
            if let Some(a) = x.added.iter_mut().find(|a| a.key == key) {
                f(a);
            }
        });
    }
    fn set_source(&mut self, id: &str, to: Option<Option<Place>>) {
        self.rework(|x| {
            x.moved.retain(|m| m.id != id);
            if let Some(to) = to {
                x.moved.push(Moved { id: id.to_owned(), to });
                x.moved.sort_by(|a, b| a.id.cmp(&b.id));
            }
        });
    }
    /// Removes what is chosen: an added thing for good, a source out of the picture.
    pub(super) fn take_out(&mut self) {
        match self.pick.take() {
            Some(Pick::Added(key)) => self.rework(|x| x.added.retain(|a| a.key != key)),
            Some(Pick::Music) => self.rework(|x| x.music = None),
            Some(Pick::Source(id)) => {
                self.set_source(&id, Some(None));
                self.pause();
            }
            None => (),
        }
    }
    /// Nothing is chosen any more. False when nothing was.
    pub(crate) fn let_go(&mut self) -> bool {
        self.pick.take().is_some()
    }
    fn pause(&mut self) {
        self.playing = false;
        self.player = None;
    }
    /// A place in the clip for something new that shows for a few seconds.
    fn new_span(&self) -> [u64; 2] {
        let long = 4000.min(self.duration);
        let a = self.cursor.at().min(self.duration - long);
        [a, a + long]
    }
    fn add(&mut self, what: What, size: f32) {
        let n = self.extra().map_or(0, |x| x.added.len());
        if n >= clip_layers::MAX_ADDED {
            self.note = Some(format!("A clip can have {n} texts and pictures"));
            return;
        }
        let key = self.extra().into_iter().flat_map(|x| &x.added).map(|a| a.key).max().unwrap_or(0) + 1;
        let words = matches!(what, What::Words(_));
        let y = if words { 0.8 } else { 0.5 };
        self.things.fresh = words.then_some(key);
        let item = Added {
            key,
            what,
            place: Place { x: 0.5, y, size },
            span: self.new_span(),
            fade: true,
        };
        self.change(|e| e.tracks[0].extra.added.push(item));
        self.pick = Some(Pick::Added(key));
        self.pause();
    }
    /// Files that were chosen or read since the last time.
    pub(super) fn take_files(&mut self, ctx: &egui::Context) {
        while let Ok(c) = self.things.came.1.try_recv() {
            ctx.request_repaint();
            match c {
                Came::Art(p, frames) if frames.is_empty() => {
                    self.things.art.insert(p, Art::Bad);
                }
                Came::Art(p, frames) => {
                    self.things.art.insert(p, Art::Ready(frames, None));
                }
                _ if self.tracks.is_empty() => (),
                Came::Picture(p, Ok(tall)) => {
                    // At most about a third of the picture, whichever way it is long.
                    self.add(What::Picture(p, tall), (0.3 / tall.max(0.6) * 0.6).clamp(0.05, 0.3));
                }
                Came::Song(path, Ok(len_ms)) => {
                    let (parts, speed) = self.tracks[0].joined();
                    let at = to_result(&parts, &speed, self.cursor.at());
                    let end = to_result(&parts, &speed, u64::MAX);
                    let song = Music {
                        path,
                        gain: 0.5,
                        skip_ms: 0,
                        at_ms: if at + 1000 > end { 0 } else { at },
                        fade: true,
                        len_ms,
                        begun: false,
                    };
                    self.change(|e| e.tracks[0].extra.music = Some(song));
                    self.pick = Some(Pick::Music);
                }
                Came::Picture(_, Err(e)) => self.note = Some(format!("Picture not added: {e}")),
                Came::Song(_, Err(e)) => self.note = Some(format!("Music not added: {e}")),
                Came::Failed(e) => self.note = Some(e),
            }
        }
    }
    /// Asks Windows for a file; what it is comes back through `take_files`.
    fn ask_file(&self, owner: Option<usize>, song: bool) {
        let tx = self.things.came.0.clone();
        let (title, kinds) = match song {
            true => ("Choose music", ("Music and sounds", "*.mp3;*.wav;*.flac;*.m4a;*.aac;*.ogg;*.opus;*.wma")),
            false => ("Choose a picture or GIF", ("Pictures and GIFs", live_studio::IMAGES)),
        };
        let done = move |r: std::io::Result<Option<PathBuf>>| {
            let got = match r {
                Ok(None) => return,
                Err(e) => Came::Failed(format!("No file was chosen: {e}")),
                Ok(Some(p)) if song => {
                    let len = clip_edit::song_length(&p);
                    Came::Song(p, len)
                }
                Ok(Some(p)) => {
                    let one = clip_edit::load_picture(&p, 2000);
                    Came::Picture(p, one.map(|(w, h, _)| h as f32 / w as f32))
                }
            };
            let _ = tx.send(got);
            crate::wake();
        };
        // Test builds only: no Windows dialog, which a script can not use.
        #[cfg(feature = "ui-script")]
        if let Some(f) = std::env::var_os(if song { "REPLAY_STUDIO_SONG" } else { "REPLAY_STUDIO_PICTURE" }) {
            std::thread::spawn(move || done(Ok(Some(f.into()))));
            return;
        }
        desktop_shell::pick_file(owner, title, Some(kinds), done);
    }
    /// The texture of an added thing, drawn or loaded when it is first needed.
    fn face(&mut self, ctx: &egui::Context, a: &Added, r: Rect, since: u64) -> Option<egui::TextureId> {
        match &a.what {
            What::Words(t) => {
                let size = (r.size() * ctx.pixels_per_point()).round();
                let size = [size.x, size.y].map(|n| (n as usize).clamp(2, 4096));
                let known = self.things.words.get(&a.key);
                if known.is_none_or(|k| k.0 != *t || k.1 != size) {
                    let img = egui::ColorImage::from_rgba_unmultiplied(size, &clip_layers::draw(t, size));
                    let tex = ctx.load_texture("added-text", img, egui::TextureOptions::LINEAR);
                    self.things.words.insert(a.key, (t.clone(), size, tex));
                }
                self.things.words.get(&a.key).map(|k| k.2.id())
            }
            What::Picture(p, _) => {
                let Some(art) = self.things.art.get_mut(p) else {
                    self.things.art.insert(p.clone(), Art::Loading);
                    let (p, tx, ctx) = (p.clone(), self.things.came.0.clone(), ctx.clone());
                    std::thread::spawn(move || {
                        // GIFs keep every picture, so they are kept small.
                        let moving = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"));
                        let got = clip_edit::load_picture(&p, if moving { 240 } else { 1280 });
                        let frames = got.map_or(vec![], |(w, h, f)| {
                            let one = |f: &Vec<u8>| egui::ColorImage::from_rgba_unmultiplied([w, h], f);
                            f.iter().map(one).collect()
                        });
                        let _ = tx.send(Came::Art(p, frames));
                        ctx.request_repaint();
                    });
                    return None;
                };
                let Art::Ready(frames, tex) = art else { return None };
                let n = (since * 15 / 1000) as usize % frames.len();
                match &mut *tex {
                    Some((at, _)) if *at == n => (),
                    Some((at, t)) => {
                        t.set(frames[n].clone(), egui::TextureOptions::LINEAR);
                        *at = n;
                    }
                    t => {
                        let new = ctx.load_texture("added-picture", frames[n].clone(), egui::TextureOptions::LINEAR);
                        *t = Some((n, new));
                    }
                }
                tex.as_ref().map(|t| t.1.id())
            }
        }
    }
    fn layers_here(&self) -> &[Layer] {
        self.parts.as_ref().map_or(&[], |p| p.at_us(self.cursor.at() * 1000 + 8_000))
    }
    /// Position in the result and how strong each added thing is there.
    fn strengths(&self) -> (u64, Vec<(Added, f32, u64)>) {
        let Some(x) = self.extra().filter(|x| !x.added.is_empty()) else {
            return (0, vec![]);
        };
        let (parts, speed) = self.tracks[0].joined();
        let at = to_result(&parts, &speed, self.cursor.at());
        let all = x.added.iter().map(|a| {
            let when = a.span.map(|t| to_result(&parts, &speed, t));
            (a.clone(), a.strength(when, at), at.saturating_sub(when[0]))
        });
        (at, all.collect())
    }
    /// What can be chosen on the picture, the lowest first.
    fn on_picture(&self) -> Vec<(Pick, Rect)> {
        let Some((canvas, clip, size)) = self.things.place else { return vec![] };
        let Some(x) = self.extra() else { return vec![] };
        let (mut low, mut high) = (vec![], vec![]);
        for l in self.layers_here() {
            let pick = Pick::Source(l.id.clone());
            match x.moved.iter().find(|m| m.id == l.id) {
                Some(m) => {
                    if let Some(to) = m.to {
                        high.push((pick, screen(clip_layers::moved_rect(l, to, canvas.size().into()), canvas)));
                    }
                }
                None => {
                    let k = clip.size() / vec2(size[0] as f32, size[1] as f32);
                    let [x, y, w, h] = l.pic.map(|n| n as f32);
                    let r = Rect::from_min_size(clip.min + vec2(x, y) * k, vec2(w, h) * k);
                    // One that fills the picture would be in the way of everything else;
                    // it can be chosen in the list.
                    if r.area() < canvas.area() * 0.6 || self.pick.as_ref() == Some(&pick) {
                        low.push((pick, r));
                    }
                }
            }
        }
        low.append(&mut high);
        for (a, strong, _) in self.strengths().1 {
            let pick = Pick::Added(a.key);
            if strong > 0.0 || self.pick.as_ref() == Some(&pick) {
                low.push((pick, screen(a.rect(canvas.size().into()), canvas)));
            }
        }
        low
    }
    fn size_of(&self, pick: &Pick, r: Rect, canvas: Rect) -> f32 {
        match pick {
            Pick::Added(key) => self.item(*key).map_or(0.1, |a| a.place.size),
            _ => r.width() / canvas.width(),
        }
    }
    /// The pointer on the picture. True when it was about something lying there.
    pub(super) fn over_input(&mut self, ui: &Ui, hit: &Response) -> bool {
        let Some((canvas, ..)) = self.things.place else { return false };
        let (primary, pressed) = ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_pressed()));
        let down = hit.is_pointer_button_down_on() && primary;
        let pointer = hit.interact_pointer_pos().or(hit.hover_pos());
        if let Some(mut g) = self.grab.take() {
            if down && let Some(q) = pointer {
                g.going |= (q - g.from).length() > 3.0;
                if g.going {
                    self.pull(&mut g, q, canvas);
                }
                ui.ctx().set_cursor_icon(match g.corner {
                    Some(c) if c.x * c.y > 0.0 => egui::CursorIcon::ResizeNwSe,
                    Some(_) => egui::CursorIcon::ResizeNeSw,
                    None => egui::CursorIcon::Grabbing,
                });
                self.grab = Some(g);
            }
            return true;
        }
        let Some(q) = pointer else { return false };
        let all = self.on_picture();
        let corner = all.iter().find(|a| Some(&a.0) == self.pick.as_ref()).and_then(|(p, r)| {
            let c = [vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(-1.0, 1.0), vec2(1.0, 1.0)]
                .into_iter()
                .find(|c| (r.center() + r.size() / 2.0 * *c).distance(q) < 11.0)?;
            Some((p.clone(), *r, Some(c)))
        });
        // What is chosen already stays chosen where two things overlap.
        let held = all.iter().filter(|a| Some(&a.0) == self.pick.as_ref());
        let under = corner.or_else(|| {
            let (p, r) = all.iter().chain(held).rev().find(|a| a.1.contains(q))?;
            Some((p.clone(), *r, None))
        });
        let Some((pick, rect, corner)) = under else {
            // A click beside everything lets go of what was chosen.
            if hit.clicked() && self.pick.is_some() {
                self.pick = None;
                return true;
            }
            return false;
        };
        ui.ctx().set_cursor_icon(match corner {
            Some(c) if c.x * c.y > 0.0 => egui::CursorIcon::ResizeNwSe,
            Some(_) => egui::CursorIcon::ResizeNeSw,
            None => egui::CursorIcon::Grab,
        });
        if down && pressed {
            self.pause();
            self.grab = Some(Grab {
                from: q,
                rect,
                size: self.size_of(&pick, rect, canvas),
                corner,
                going: false,
                snapped: [false; 2],
            });
        }
        if (down && pressed) || hit.secondary_clicked() {
            self.pick = Some(pick);
        }
        down
    }
    fn pull(&mut self, g: &mut Grab, q: Pos2, canvas: Rect) {
        g.snapped = [false; 2];
        let (rect, size) = match g.corner {
            Some(c) => {
                let fixed = g.rect.center() - g.rect.size() / 2.0 * c;
                let want = (q - fixed) * c / g.rect.size();
                let least = (18.0 / g.rect.size().max_elem()).max(0.006 / g.size);
                let k = want.max_elem().clamp(least, (3.5 / g.size).max(least));
                let s = g.rect.size() * k;
                (Rect::from_center_size(fixed + s / 2.0 * c, s), g.size * k)
            }
            None => {
                let mut r = g.rect.translate(q - g.from);
                let off = canvas.center() - r.center();
                g.snapped = [off.x.abs() < 7.0, off.y.abs() < 7.0];
                r = r.translate(vec2(
                    if g.snapped[0] { off.x } else { 0.0 },
                    if g.snapped[1] { off.y } else { 0.0 },
                ));
                (r, g.size)
            }
        };
        let to = place_of(rect, canvas, size);
        match self.pick.clone() {
            Some(Pick::Added(key)) => self.rework_item(key, |a| a.place = to),
            Some(Pick::Source(id)) => self.set_source(&id, Some(Some(to))),
            _ => (),
        }
    }
    /// Draws what lies over the clip, and a frame around what is chosen.
    pub(super) fn draw_over(
        &mut self,
        ui: &Ui,
        p: &egui::Painter,
        canvas: Rect,
        clip: Rect,
        size: [u32; 2],
        cut_out: bool,
    ) {
        self.things.place = Some((canvas, clip, size)).filter(|_| !cut_out);
        if cut_out {
            return;
        }
        if let (Some(tex), Some(parts)) = (self.cursor.sheet(), &self.parts) {
            let whole = parts.size.map(|n| n as f32);
            for l in self.layers_here() {
                let to = self.extra().and_then(|x| x.moved.iter().find(|m| m.id == l.id));
                let Some(to) = to.and_then(|m| m.to) else { continue };
                let [x, y, w, h] = clip_layers::shown(l).1.map(|n| n as f32);
                let uv = Rect::from_min_max(
                    pos2(x / whole[0], y / whole[1]),
                    pos2((x + w) / whole[0], (y + h) / whole[1]),
                );
                let r = screen(clip_layers::moved_rect(l, to, canvas.size().into()), canvas);
                p.image(tex.id(), r, uv, Color32::WHITE);
            }
        }
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        let (_, all) = self.strengths();
        for (a, strong, since) in &all {
            // What is chosen can be seen while it is being changed, and faintly outside its time.
            let chosen = self.pick == Some(Pick::Added(a.key)) && !self.playing;
            let strong = match chosen {
                true if (a.span[0]..a.span[1]).contains(&self.cursor.at()) => 1.0,
                true => 0.35,
                false => *strong,
            };
            if strong <= 0.0 {
                continue;
            }
            let r = screen(a.rect(canvas.size().into()), canvas);
            if let Some(tex) = self.face(ui.ctx(), a, r, *since) {
                p.image(tex, r, uv, Color32::WHITE.gamma_multiply(strong));
            }
        }
        // A GIF also moves while the clip stands still? No: it follows the line, as saved.
        self.things.words.retain(|k, _| all.iter().any(|a| a.0.key == *k));
        if self.playing {
            return;
        }
        let on = self.on_picture();
        let by = ui.input(|i| i.pointer.latest_pos()).filter(|q| canvas.contains(*q));
        let free = self.grab.is_none() && !egui::Popup::is_any_open(ui.ctx());
        let under = by.filter(|_| free).and_then(|q| on.iter().rev().find(|a| a.1.contains(q)));
        for (pick, r) in &on {
            if Some(pick) == self.pick.as_ref() {
                p.rect_stroke(*r, 0.0, pen(1.5, ACCENT), StrokeKind::Outside);
                for c in [r.left_top(), r.right_top(), r.left_bottom(), r.right_bottom()] {
                    p.circle(c, 5.0, TEXT, pen(1.5, ACCENT));
                }
            } else if under.is_some_and(|u| u.0 == *pick) {
                p.rect_stroke(*r, 0.0, pen(1.0, Color32::from_white_alpha(170)), StrokeKind::Outside);
            }
        }
        if let Some(g) = &self.grab {
            if g.snapped[0] {
                p.vline(canvas.center().x, canvas.y_range(), pen(1.0, ACCENT));
            }
            if g.snapped[1] {
                p.hline(canvas.x_range(), canvas.center().y, pen(1.0, ACCENT));
            }
        }
    }
}

impl App {
    pub(super) fn over_menu(&mut self, ui: &mut Ui, e: &mut Editor, look: Look) {
        let owner = self.hwnd;
        let b = button(ui, "Add", look);
        drop_menu(&b, |ui| {
            let of = |icon| Item { icon, ..Default::default() };
            if item(ui, "Text", of("txt")) {
                let text = "Your text".into();
                let words = Words { text, font: Font::Bold, color: [255; 3], edge: Edge::Outline };
                e.add(What::Words(words), 0.09);
            }
            if item(ui, "Picture or GIF…", of("img")) {
                e.ask_file(owner, false);
            }
            let have = e.extra().is_some_and(|x| x.music.is_some());
            if item(ui, if have { "Other music…" } else { "Music…" }, of("music")) {
                e.ask_file(owner, true);
            }
        });
    }
    /// The sources of the clip: what is ticked is in the picture.
    pub(super) fn apart_menu(&mut self, ui: &mut Ui, e: &mut Editor, look: Look) {
        let b = button(ui, "Sources", look);
        drop_menu(&b, |ui| {
            let Some(parts) = e.parts.clone() else {
                ui.set_max_width(280.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                        note(ui, "You can move or take out cameras, text and other sources in clips made with this on.");
                    });
                });
                let on = self.extras.apart;
                if item(ui, "Keep them movable in new clips", Item { on, ..Default::default() }) {
                    self.extras.apart = !on;
                    self.save_all_preferences();
                    self.note = Some(match on {
                        true => "New clips keep their sources in the picture".into(),
                        false => "Starts the next time you turn on replay or record".into(),
                    });
                }
                return;
            };
            menu_title(ui, "In the picture");
            for (id, name) in parts.sources() {
                let to = e.extra().and_then(|x| x.moved.iter().find(|m| m.id == id)).map(|m| m.to);
                let shown = to != Some(None);
                if tick(ui, &name, shown) {
                    match shown {
                        true => e.set_source(&id, Some(None)),
                        false => e.set_source(&id, None),
                    }
                    e.pick = (!shown).then_some(Pick::Source(id));
                    e.pause();
                }
            }
            menu_line(ui);
            let off = e.extra().is_none_or(|x| x.moved.is_empty());
            if item(ui, "Put everything back", Item { off, ..Default::default() }) {
                e.rework(|x| x.moved.clear());
            }
        });
    }
    /// What can be changed about the chosen thing, at the bottom of the picture.
    pub(super) fn pick_bar(&mut self, ui: &mut Ui, e: &mut Editor, area: Rect) {
        if e.playing || e.grab.as_ref().is_some_and(|g| g.going) {
            return;
        }
        let (kind, name, added) = match &e.pick {
            Some(Pick::Added(key)) => match e.item(*key).cloned() {
                Some(a) => ("", String::new(), Some(a)),
                None => return,
            },
            Some(Pick::Source(id)) => {
                let Some(l) = e.layers_here().iter().find(|l| l.id == *id) else { return };
                let all = e.parts.as_ref().map_or(vec![], |p| p.sources());
                let name = all.into_iter().find(|s| s.0 == *id).map_or(String::new(), |s| s.1);
                (kind_icon(&l.kind), name, None)
            }
            _ => return,
        };
        let words = added.as_ref().is_some_and(|a| matches!(a.what, What::Words(_)));
        let want = vec2(if words { 590.0 } else { 300.0 }, if words { 60.0 } else { 44.0 });
        let size = want.min(area.size() - Vec2::splat(16.0));
        // Never over the thing it changes.
        let low = added.as_ref().is_some_and(|a| a.place.y > 0.55);
        let off = 10.0 + size.y / 2.0;
        let y = if low { area.top() + off } else { area.bottom() - off };
        let r = Rect::from_center_size(pos2(area.center().x, y), size);
        ui.interact(r, ui.id().with("pickbar"), Sense::click_and_drag()); // nothing below it is hit
        ui.painter().rect_filled(r, 8.0, Color32::from_black_alpha(215));
        let mut u = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("pickbar")
                .max_rect(r.shrink2(vec2(8.0, 6.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        u.set_clip_rect(r.intersect(ui.clip_rect()));
        let ui = &mut u;
        ui.spacing_mut().item_spacing.x = 6.0;
        let small = Look { height: 32.0, ..Default::default() };
        let down = Look { after: "down", ..small };
        let Some(a) = added else {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 32.0), Sense::hover());
            icon(ui.painter(), r.center(), 16.0, kind, TEXT);
            label(ui, &name.chars().take(16).collect::<String>(), body(14.0), TEXT);
            let Some(Pick::Source(id)) = e.pick.clone() else { return };
            let moved = e.extra().is_some_and(|x| x.moved.iter().any(|m| m.id == id));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Take out", Look { icon: "trash", ..small }).clicked() {
                    e.take_out();
                }
                if moved && button(ui, "Put back", small).clicked() {
                    e.set_source(&id, None);
                }
            });
            return;
        };
        let key = a.key;
        if let What::Words(t) = &a.what {
            let mut text = t.text.clone();
            let set = |e: &mut Editor, f: &dyn Fn(&mut Words)| {
                e.rework_item(key, |a| {
                    if let What::Words(w) = &mut a.what {
                        f(w);
                    }
                })
            };
            egui::ScrollArea::vertical().id_salt(key).max_height(48.0).max_width(190.0).show(ui, |ui| {
                let edit = egui::TextEdit::multiline(&mut text)
                    .id_salt(("words", key))
                    .hint_text("Your text")
                    .char_limit(300)
                    .desired_rows(2)
                    .desired_width(180.0);
                let mut out = edit.show(ui);
                ui.painter().rect_stroke(out.response.rect, 6.0, pen(1.0, EDGE), StrokeKind::Inside);
                if e.things.fresh == Some(key) {
                    use egui::text::{CCursor, CCursorRange};
                    e.things.fresh = None;
                    out.response.request_focus();
                    let all = CCursorRange::two(CCursor::new(0), CCursor::new(text.chars().count()));
                    out.state.cursor.set_char_range(Some(all));
                    out.state.store(ui.ctx(), out.response.id);
                }
                if out.response.changed() {
                    set(e, &|w| w.text = text.clone());
                }
            });
            let font = Font::ALL.iter().find(|f| f.0 == t.font).unwrap().1;
            let b = button(ui, font, down);
            drop_menu(&b, |ui| {
                for (f, name) in Font::ALL {
                    if tick(ui, name, t.font == f) {
                        set(e, &|w| w.font = f);
                    }
                }
            });
            let edge = Edge::ALL.iter().find(|f| f.0 == t.edge).unwrap().1;
            let b = button(ui, edge, down);
            drop_menu(&b, |ui| {
                for (f, name) in Edge::ALL {
                    if tick(ui, name, t.edge == f) {
                        set(e, &|w| w.edge = f);
                    }
                }
            });
            let b = button(ui, "", Look { icon: "txt", ..down }).on_hover_text("Color");
            let [r, g, bl] = t.color;
            let mark = Rect::from_min_size(b.rect.left_bottom() + vec2(8.0, -7.0), vec2(20.0, 3.0));
            ui.painter().rect_filled(mark, 1.5, Color32::from_rgb(r, g, bl));
            drop_menu(&b, |ui| {
                egui::Grid::new("colors").spacing([6.0, 6.0]).show(ui, |ui| {
                    for (n, (c, name)) in COLORS.iter().enumerate() {
                        let (r, hit) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                        let [x, y, z] = rgb(*c);
                        ui.painter().circle(r.center(), 11.0, Color32::from_rgb(x, y, z), pen(1.0, EDGE));
                        if rgb(*c) == t.color || hit.hovered() {
                            ui.painter().circle_stroke(r.center(), 14.0, pen(1.5, TEXT));
                        }
                        if hit.on_hover_text(*name).clicked() {
                            set(e, &|w| w.color = rgb(*c));
                            ui.close();
                        }
                        if n % 5 == 4 {
                            ui.end_row();
                        }
                    }
                });
            });
        } else {
            label(ui, &title(&a).chars().take(18).collect::<String>(), body(14.0), TEXT);
        }
        let b = button(ui, "Fade", Look { on: a.fade, ..small });
        if b.on_hover_text("Comes and goes softly").clicked() {
            e.rework_item(key, |a| a.fade = !a.fade);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon_button(ui, "trash", "Remove").clicked() {
                e.take_out();
            }
        });
    }
    /// One row for each added thing, and one for the music.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn over_rows(
        &mut self,
        ui: &mut Ui,
        e: &mut Editor,
        area: Rect,
        view: Rect,
        head_w: f32,
        x_of: &impl Fn(u64) -> f32,
        ms_of: &impl Fn(f32) -> u64,
    ) {
        let Some(x) = e.extra().cloned() else { return };
        let (parts, speed) = e.tracks[0].joined();
        let end = to_result(&parts, &speed, u64::MAX);
        let mut rows: Vec<_> = (x.added.iter())
            .map(|a| {
                let n = if matches!(a.what, What::Words(_)) { "txt" } else { "img" };
                (Pick::Added(a.key), n, title(a), a.span)
            })
            .collect();
        if let Some(m) = &x.music {
            let name = m.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let stop = (m.at_ms + m.len_ms.saturating_sub(m.skip_ms)).min(end);
            let span = [m.at_ms, stop].map(|t| to_source(&parts, &speed, t));
            rows.push((Pick::Music, "music", name, span));
        }
        for (what, sign, name, span) in rows {
            let (row, _) = ui.allocate_exact_size(vec2(area.width() - 12.0, ROW), Sense::hover());
            let head = Rect::from_min_size(row.min, vec2(head_w - 8.0, row.height()));
            let on = e.pick.as_ref() == Some(&what);
            let hit = ui.interact(head, ui.id().with(("over", sign, &name, span)), Sense::click());
            if hit.clicked() {
                e.pick = Some(what.clone());
            }
            let p = ui.painter().clone();
            if on {
                p.rect_filled(head.shrink2(vec2(6.0, 0.0)), 5.0, RAISED);
            }
            icon(&p, pos2(head.left() + 22.0, head.center().y), 16.0, sign, MUTED);
            let music = x.music.as_ref().filter(|_| what == Pick::Music);
            let volume = music.filter(|_| head.width() >= 170.0);
            let room = if volume.is_some() { 146.0 } else { 76.0 };
            line(&p, pos2(head.left() + 38.0, head.center().y), Align2::LEFT_CENTER, &name, body(14.0), TEXT, head.width() - room);
            if let Some(m) = volume {
                let rail = Rect::from_min_size(pos2(head.right() - 108.0, head.center().y - 9.0), vec2(68.0, 18.0));
                let s = ui.interact(rail, ui.id().with("song volume"), Sense::click_and_drag());
                let mut v = m.gain * 100.0;
                let s = track(ui, s, rail, &mut v, 0.0..=200.0, 50.0, false, "Music volume");
                if s.changed() {
                    e.rework(|x| {
                        if let Some(m) = &mut x.music {
                            m.gain = v.round() / 100.0;
                        }
                    });
                }
                s.on_hover_text(format!("{v:.0}%"));
            }
            let b = Rect::from_center_size(pos2(head.right() - 22.0, head.center().y), Vec2::splat(28.0));
            if icon_at(ui, b, "trash", &format!("Remove {name}"), MUTED).clicked() {
                e.pick = Some(what.clone());
                e.take_out();
                continue;
            }
            let lane = Rect::from_min_max(pos2(view.left(), row.top()), pos2(view.right(), row.bottom()));
            let id = match &what {
                Pick::Added(k) => *k,
                _ => 0,
            };
            let r = ui.interact(lane, ui.id().with(("over lane", id)), Sense::click_and_drag());
            let p = ui.painter_at(lane);
            p.rect_filled(lane, 4.0, LANE);
            let bar = Rect::from_min_max(pos2(x_of(span[0]), lane.top()), pos2(x_of(span[1]), lane.bottom()));
            let hue = if music.is_some() { WAVES[3] } else { TEXT };
            p.rect_filled(bar, 4.0, PART.lerp_to_gamma(hue, 0.18));
            p.rect_stroke(bar, 4.0, pen(if on { 2.0 } else { 1.0 }, if on { ACCENT } else { EDGE }), StrokeKind::Inside);
            line(&p.with_clip_rect(bar.intersect(lane)), pos2(bar.left().max(lane.left()) + 12.0, bar.center().y), Align2::LEFT_CENTER, &name, body(13.0), TEXT, (bar.width() - 20.0).max(0.0));
            self.over_drag(ui, e, &what, span, &r, bar, x_of, ms_of);
            right_menu(&r, |ui| {
                menu_title(ui, &name);
                let fade = match music {
                    Some(m) => m.fade,
                    None => x.added.iter().any(|a| a.key == id && a.fade),
                };
                if item(ui, "Fade in and out", Item { on: fade, ..Default::default() }) {
                    e.rework(|x| match &what {
                        Pick::Music => x.music.iter_mut().for_each(|m| m.fade = !fade),
                        _ => x.added.iter_mut().filter(|a| a.key == id).for_each(|a| a.fade = !fade),
                    });
                }
                let whole = if music.is_some() { "Start with the clip" } else { "Show for the whole clip" };
                if pick(ui, whole) {
                    let d = e.duration;
                    e.rework(|x| match &what {
                        Pick::Music => x.music.iter_mut().for_each(|m| m.at_ms = 0),
                        _ => x.added.iter_mut().filter(|a| a.key == id).for_each(|a| a.span = [0, d]),
                    });
                }
                menu_line(ui);
                if item(ui, "Remove", Item { red: true, ..Default::default() }) {
                    e.pick = Some(what.clone());
                    e.take_out();
                }
            });
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn over_drag(
        &mut self,
        ui: &Ui,
        e: &mut Editor,
        what: &Pick,
        span: [u64; 2],
        r: &Response,
        bar: Rect,
        x_of: &impl Fn(u64) -> f32,
        ms_of: &impl Fn(f32) -> u64,
    ) {
        let Some(q) = r.interact_pointer_pos().or(r.hover_pos()) else { return };
        let song = *what == Pick::Music;
        let w = 11f32.min(bar.width() / 3.0);
        let part = match q.x {
            x if x < bar.left() - 2.0 || x > bar.right() + 2.0 => None,
            x if x < bar.left() + w => Some(0),
            x if x > bar.right() - w && !song => Some(1),
            _ => Some(2),
        };
        let held = e.slide.as_ref().filter(|s| s.what == *what).map(|s| s.part);
        match held.or(part) {
            Some(2) => ui.ctx().set_cursor_icon(egui::CursorIcon::Grab),
            Some(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
            None => (),
        }
        let (down, pressed) = ui.input(|i| (i.pointer.primary_down(), i.pointer.any_pressed()));
        if r.is_pointer_button_down_on() && pressed {
            e.pick = Some(what.clone());
            let skip = e.extra().and_then(|x| x.music.as_ref()).map_or(0, |m| m.skip_ms);
            e.slide = part.filter(|_| down).map(|part| Slide { what: what.clone(), part, from: ms_of(q.x), span, skip });
        }
        if !down || !r.is_pointer_button_down_on() {
            if held.is_some() {
                e.slide = None;
            }
            return;
        }
        if held.is_none() && e.slide.is_none() {
            e.cursor.move_to(ms_of(q.x));
            e.scrubbing = true;
            return;
        }
        if !r.dragged() {
            return;
        }
        let Some(s) = e.slide.take() else { return };
        let by = ms_of(q.x) as i64 - s.from as i64;
        let d = e.duration;
        // Starts and ends catch on the line, like the tracks do.
        let line = e.cursor.at();
        let near = |t: u64| if (x_of(t) - x_of(line)).abs() < 7.0 { line } else { t };
        let go = |t: u64, lo: u64, hi: u64| near((t as i64 + by).clamp(lo as i64, hi.max(lo) as i64) as u64).clamp(lo, hi.max(lo));
        let long = s.span[1] - s.span[0];
        if song {
            let (parts, speed) = e.tracks[0].joined();
            let to = |t: u64| to_result(&parts, &speed, t);
            let last = to(u64::MAX).saturating_sub(200);
            let at = to(go(s.span[0], 0, d)).min(last);
            e.rework(|x| {
                let Some(m) = &mut x.music else { return };
                if s.part == 0 {
                    // The song stays where it is; more or less of its start is heard.
                    let skip = (s.skip as i64 + at as i64 - to(s.span[0]) as i64).max(0) as u64;
                    m.skip_ms = skip.min(m.len_ms.saturating_sub(500));
                    m.at_ms = (to(s.span[0]) + m.skip_ms).saturating_sub(s.skip);
                } else {
                    m.at_ms = at;
                }
            });
        } else if let Pick::Added(key) = s.what {
            let to = match s.part {
                0 => [go(s.span[0], 0, s.span[1].saturating_sub(200)), s.span[1]],
                1 => [s.span[0], go(s.span[1], s.span[0] + 200, d)],
                _ => {
                    let a = go(s.span[0], 0, d.saturating_sub(long));
                    [a, a + long]
                }
            };
            e.rework_item(key, |a| a.span = to);
        }
        e.slide = Some(s);
    }
}
