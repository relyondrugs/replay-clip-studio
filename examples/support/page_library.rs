//! The Library: every clip in the folder, grouped by day.
use super::*;
use std::path::Path;

/// What the pointer shows inside a clip, and what is selected here.
#[derive(Default)]
pub(crate) struct Shelf {
    peek: Option<(PathBuf, u64, egui::TextureHandle)>,
    asked: Option<(PathBuf, u64)>,
}
impl Shelf {
    pub(crate) fn peeked(&mut self, path: &Path, at: u64, t: Option<egui::TextureHandle>) {
        if let Some(t) = t {
            self.peek = Some((path.to_owned(), at, t));
        }
    }
}
pub(crate) fn copy_of(c: &Clip) -> Clip {
    Clip {
        path: c.path.clone(),
        bytes: c.bytes,
        modified: c.modified,
    }
}
pub(crate) fn file_name(c: &Clip) -> String {
    c.path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
/// The recorder's own names ("Replay-20261225-052700-782") read as a date; the
/// file itself keeps its name.
pub(crate) fn clip_name(c: &Clip) -> String {
    let name = file_name(c);
    friendly(&name).unwrap_or(name)
}
/// The same with the game it shows: "Fortnite, Dec 25, 05:27". A name the person
/// typed stays as it is.
fn with_game(name: &str, game: Option<&str>) -> Option<String> {
    let nice = friendly(name)?;
    let (_, when) = nice.split_once(' ')?;
    Some(format!("{}, {when}", game?))
}
fn friendly(name: &str) -> Option<String> {
    // Clips made from it keep what was done: "Replay Dec 25, 05:27 (edit)".
    if let Some((base, kind)) = name.split_once(" (") {
        return Some(format!("{} ({kind}", friendly(base)?));
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut w = name.split('-');
    let kind = w.next().filter(|k| matches!(*k, "Replay" | "Recording"))?;
    let (day, time, ms) = (w.next()?, w.next()?, w.next()?);
    let digits = |s: &str, n| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(day, 8) && digits(time, 6) && digits(ms, 3)) || w.next().is_some() {
        return None;
    }
    let month = MONTHS.get(day[4..6].parse::<usize>().ok()?.checked_sub(1)?)?;
    let d: u32 = day[6..].parse().ok()?;
    Some(format!(
        "{kind} {month} {d}, {}:{}",
        &time[..2],
        &time[2..4]
    ))
}
pub(crate) fn size_text(bytes: u64) -> String {
    match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.0} MB", b as f64 / 1e6),
        b => format!("{:.0} KB", (b as f64 / 1e3).max(1.0)),
    }
}
fn time_of(c: &Clip) -> Option<String> {
    let (h, m, _) = c.modified.and_then(desktop_shell::local_time)?;
    Some(format!("{h}:{m:02}"))
}
/// How long ago, short enough to stand beside a name.
fn ago(at: Option<std::time::SystemTime>, now: std::time::SystemTime) -> String {
    let Some(t) = at else { return String::new() };
    let n = |n: u64, what: &str| format!("{n} {what}{} ago", if n == 1 { "" } else { "s" });
    match now.duration_since(t).map_or(0, |d| d.as_secs() / 60) {
        0 => "Just now".into(),
        m @ 1..60 => n(m, "minute"),
        m @ 60..1440 => n(m / 60, "hour"),
        m @ 1440..43200 => n(m / 1440, "day"),
        m @ 43200..525600 => n(m / 43200, "month"),
        m => n(m / 525600, "year"),
    }
}
pub(crate) fn saved_at(c: &Clip) -> String {
    let day = day_label(c.modified, std::time::SystemTime::now());
    time_of(c).map_or(day.clone(), |t| format!("{day}, {t}"))
}
/// Never replaces an existing file.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (a, b) = (wide(from), wide(to));
    // SAFETY: both are zero-terminated and live through the call.
    match unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

impl App {
    pub(crate) fn clip_game(&self, c: &Clip) -> Option<&str> {
        let file = gallery::key_in(&self.folder, &c.path)?;
        self.library_lens.games.get(&file).map(String::as_str)
    }
    pub(crate) fn clip_title(&self, c: &Clip) -> String {
        with_game(&file_name(c), self.clip_game(c)).unwrap_or_else(|| clip_name(c))
    }
    /// Every game in the Library with its number of clips, by name.
    fn games_here(&self) -> Vec<(String, usize)> {
        let mut n = std::collections::BTreeMap::new();
        for g in self.clips.iter().filter_map(|c| self.clip_game(c)) {
            *n.entry(g.to_owned()).or_insert(0) += 1;
        }
        n.into_iter().collect()
    }
    fn set_clip_game(&mut self, path: &Path, game: Option<&str>) {
        if let Err(e) = games::set_name(path, game) {
            self.note = Some(format!("The game's name was not saved: {e}"));
        }
        self.load();
    }
    pub(crate) fn star(&mut self, paths: &[PathBuf], on: bool) {
        let Some(fav) = self.favorites.as_mut() else {
            self.note = Some("Favorites could not be read".into());
            return;
        };
        for c in self.clips.iter().filter(|c| paths.contains(&c.path)) {
            if let Err(e) = fav.set(c, on) {
                self.note = Some(format!("Favorites not saved: {e}"));
                break;
            }
        }
        self.library_lens.dirty = true;
    }
    pub(crate) fn put_in_folder(&mut self, paths: &[PathBuf], folder: Option<&str>) {
        let Some(fs) = self.folders.as_mut() else {
            self.note = Some("Folders could not be read".into());
            return;
        };
        let mut n = 0;
        for c in self.clips.iter().filter(|c| paths.contains(&c.path)) {
            if let Err(e) = fs.assign(c, folder) {
                self.note = Some(format!("Folder not saved: {e}"));
                return;
            }
            n += 1;
        }
        self.note = Some(match folder {
            Some(f) if n > 1 => format!("{n} clips put in {f}"),
            Some(f) => format!("Put in {f}"),
            None => "Taken out of the folder".into(),
        });
        self.library_lens.dirty = true;
    }
    pub(crate) fn reveal(&mut self, path: &Path) {
        if let Err(e) = desktop_shell::reveal(path) {
            self.note = Some(format!("Folder not opened: {e}"));
        }
    }
    pub(crate) fn rename_clip(
        &mut self,
        path: &Path,
        name: &str,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        let bad = name.is_empty()
            || name.ends_with('.')
            || name
                .chars()
                .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c));
        let first = name.split('.').next().unwrap_or("").trim().to_uppercase();
        let device = ["CON", "PRN", "AUX", "NUL"].contains(&first.as_str())
            || (first.starts_with("COM") || first.starts_with("LPT")) && first.chars().count() == 4;
        if bad || device {
            return Err("Windows does not allow that name.".into());
        }
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        let to = path.with_file_name(format!("{name}.{ext}"));
        if to == path {
            return Ok(());
        }
        // Only a change of capitals may land on the same file.
        let same = to.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
        if !same && to.exists() {
            return Err("A clip with that name is already there.".into());
        }
        let old = self.clips.iter().find(|c| c.path == path).map(copy_of);
        let starred = old
            .as_ref()
            .is_some_and(|c| self.favorites.as_ref().is_some_and(|f| f.contains(c)));
        let folder = old
            .as_ref()
            .and_then(|c| self.folders.as_ref()?.folder_of(c).map(str::to_owned));
        let marks = bookmarks::of(path);
        let game = games::name_of(path);
        let editing = self.editor.as_ref().is_some_and(|e| e.path == path);
        self.clip_deck.cancel();
        if editing {
            self.editor = None; // lets go of the file
        }
        let moved = move_file(path, &to).map_err(|e| match e.raw_os_error() {
            Some(32) => "This clip is in use right now. Try again in a moment.".into(),
            _ => format!("Not renamed: {e}"),
        });
        if moved.is_ok() {
            if let Err(e) = replay_clip_core::clip_layers::rename_parts(path, &to) {
                self.note = Some(format!("Its sources can not be moved any more: {e}"));
            }
            if self.is_added(path)
                && let Some(Err(e)) = self.added.as_mut().map(|a| a.rename(path, &to))
            {
                self.note = Some(format!("The renamed video was not kept in the Library: {e}"));
            }
            if game.is_some()
                && let Err(e) = games::set_name(&to, game.as_deref())
            {
                self.note = Some(format!("The game's name was not moved: {e}"));
            }
            self.load();
            // Stars and folders belong to the exact file name.
            if starred {
                self.star(&[to.clone()], true);
            }
            if folder.is_some() {
                self.put_in_folder(&[to.clone()], folder.as_deref());
            }
            if let Err(e) = bookmarks::set(&to, &marks) {
                self.note = Some(format!("Bookmarks not moved: {e}"));
            }
            self.note.get_or_insert("Clip renamed".into());
        }
        if editing {
            let open = if moved.is_ok() { to } else { path.to_owned() };
            self.start_editor(open, ctx);
        }
        moved
    }

    // ------------------------------------------------------------------ cards
    /// One clip beside the preview. Click opens it in the editor.
    pub(crate) fn card(&mut self, ui: &mut Ui, c: &Clip, w: f32, big: bool) {
        if big {
            return self.big_card(ui, c, w);
        }
        let ph = (w * 9.0 / 16.0).round();
        let (rect, r) = ui.allocate_exact_size(vec2(w, ph + 32.0), Sense::click_and_drag());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let name = self.clip_title(c);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
        let pic = Rect::from_min_size(rect.min, vec2(w, ph));
        let p = ui.painter().clone();
        p.rect_filled(pic, 8.0, PANEL);
        let ctx = ui.ctx().clone();
        let length = self.clip_length(c);
        let shown = self.poster(c, &ctx);
        match &shown {
            Some(t) => cover(&p, t, pic, 8.0),
            None => icon(&p, pic.center(), 26.0, "lib", HOVER),
        }
        let t = warm(ui, &r);
        if t > 0.0 {
            p.rect_stroke(
                pic,
                8.0,
                pen(2.0, TEXT.gamma_multiply(t)),
                StrokeKind::Inside,
            );
        }
        if r.has_focus() {
            p.rect_stroke(pic.expand(2.0), 10.0, pen(2.0, TEXT), StrokeKind::Outside);
        }
        if let Some(ms) = length {
            let text = clock(ms);
            let tw = width(&p, &text, num(12.5));
            let b = Rect::from_min_size(pic.max - vec2(tw + 18.0, 28.0), vec2(tw + 10.0, 20.0));
            p.rect_filled(b, 4.0, Color32::from_black_alpha(200));
            p.text(b.center(), Align2::CENTER_CENTER, text, num(12.5), TEXT);
        }
        let fav = self.favorites.as_ref().is_some_and(|f| f.contains(c));
        if fav {
            icon(&p, pic.min + vec2(17.0, 17.0), 17.0, "star", GOLD);
        }
        let y = pic.bottom() + 18.0;
        let ago = ago(c.modified, std::time::SystemTime::now());
        let aw = width(&p, &ago, body(13.5));
        p.text(pos2(rect.right(), y), Align2::RIGHT_CENTER, ago, body(13.5), MUTED);
        line(&p, pos2(rect.left(), y), Align2::LEFT_CENTER, &name, bold(14.5), TEXT, w - aw - 10.0);
        let mut more = format!("{}, {}", saved_at(c), size_text(c.bytes));
        // A clip with its own name tells the game here.
        if let Some(g) = self.clip_game(c).filter(|g| !name.starts_with(*g)) {
            more = format!("{more}, {g}");
        }
        let r = r.on_hover_text(more.trim_start_matches(", "));
        if r.clicked() {
            self.start_editor(c.path.clone(), &ctx);
        }
        // Out of the window, into a chat or a folder.
        if r.drag_started_by(egui::PointerButton::Primary) {
            self.desktop.drag = Some(vec![c.path.clone()]);
        }
        right_menu(&r, |ui| self.card_menu(ui, c, fav));
    }
    /// One clip in the Library: picture, length, star, name. Click opens it in the editor.
    fn big_card(&mut self, ui: &mut Ui, c: &Clip, w: f32) {
        let ph = (w * 9.0 / 16.0).round();
        let (rect, r) = ui.allocate_exact_size(vec2(w, ph + 50.0), Sense::click_and_drag());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let name = self.clip_title(c);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
        let selecting = self.desktop.selecting;
        let marked = selecting && self.desktop.marked.contains(&c.path);
        let shade = if selecting && !marked { 0.5 } else { 1.0 };
        let pic = Rect::from_min_size(rect.min, vec2(w, ph));
        let p = ui.painter().clone();
        p.rect_filled(pic, 8.0, PANEL);
        let ctx = ui.ctx().clone();
        let length = self.clip_length(c);
        // Moving across the picture looks through the clip.
        let mut look_at = None;
        let over = ui.rect_contains_pointer(pic) && !egui::Popup::is_any_open(&ctx);
        if !selecting
            && over
            && let (Some(q), Some(ms)) = (ui.input(|i| i.pointer.hover_pos()), length)
            && pic.contains(q)
            && ms > 1500
        {
            let step = ((q.x - pic.left()) / pic.width() * 12.0)
                .floor()
                .clamp(0.0, 11.0) as u64;
            look_at = Some((step, ms * (2 * step + 1) / 24));
        }
        let still = self.poster(c, &ctx);
        let mut shown = still;
        if let Some((_, at)) = look_at {
            let want = (c.path.clone(), at);
            if self.library.asked.as_ref() != Some(&want) && self.clip_deck.idle() {
                self.clip_deck.peek(&c.path, at, length.unwrap_or(0), &ctx);
                self.library.asked = Some(want);
            }
            if let Some((path, _, t)) = &self.library.peek
                && *path == c.path
            {
                shown = Some(t.clone());
            }
        } else if self.library.peek.as_ref().is_some_and(|k| k.0 == c.path) {
            self.library.peek = None;
            self.library.asked = None;
        }
        match &shown {
            Some(t) => cover(&p, t, pic, 8.0),
            None => icon(&p, pic.center(), 26.0, "lib", HOVER),
        }
        if shade < 1.0 {
            p.rect_filled(pic, 8.0, BG.gamma_multiply(0.5));
        }
        // How far into the clip the picture is.
        if let Some((step, _)) = look_at {
            let bar = Rect::from_min_max(pos2(pic.left(), pic.bottom() - 4.0), pic.max);
            p.rect_filled(bar, 0.0, Color32::from_black_alpha(150));
            let done = vec2((step as f32 + 1.0) / 12.0 * pic.width(), 4.0);
            p.rect_filled(Rect::from_min_size(bar.min, done), 0.0, ACCENT);
        }
        let more = r.id.with("more");
        let menu = egui::Popup::is_id_open(&ctx, more.with("popup"));
        let hot = !selecting && (over || menu);
        let t = ctx.animate_bool_responsive(r.id.with("hot"), hot);
        if marked {
            p.rect_stroke(pic, 8.0, pen(2.5, ACCENT), StrokeKind::Inside);
        } else if t > 0.0 {
            p.rect_stroke(pic.expand(1.0), 9.0, pen(2.0, ACCENT.gamma_multiply(t)), StrokeKind::Outside);
        }
        if r.has_focus() {
            p.rect_stroke(pic.expand(2.0), 10.0, pen(2.0, TEXT), StrokeKind::Outside);
        }
        if let Some(ms) = length {
            let text = clock(ms);
            let tw = width(&p, &text, num(12.5));
            let b = Rect::from_min_size(pic.max - vec2(tw + 18.0, 28.0), vec2(tw + 10.0, 20.0));
            p.rect_filled(b, 4.0, Color32::from_black_alpha(200));
            p.text(b.center(), Align2::CENTER_CENTER, text, num(12.5), TEXT);
        }
        let fav = self.favorites.as_ref().is_some_and(|f| f.contains(c));
        if fav {
            icon(&p, pic.min + vec2(17.0, 17.0), 17.0, "star", GOLD);
        }
        if selecting {
            let q = pic.right_top() + vec2(-18.0, 18.0);
            p.circle(
                q,
                10.0,
                if marked {
                    ACCENT
                } else {
                    Color32::from_black_alpha(150)
                },
                pen(1.5, TEXT),
            );
            if marked {
                icon(&p, q, 14.0, "ok", TEXT);
            }
        }
        let color = if shade < 1.0 { DIM } else { TEXT };
        let game = self.clip_game(c).map(str::to_owned);
        let mut x = rect.left() + 1.0;
        if let Some(g) = &game {
            let logo = self.game_art.of(&ctx, g);
            mark_at(&p, pos2(x + 13.0, pic.bottom() + 28.0), 26.0, Mark(logo, g));
            x += 36.0;
        }
        let room = rect.right() - x - 2.0;
        line(&p, pos2(x, pic.bottom() + 19.0), Align2::LEFT_CENTER, &name, bold(14.5), color, room);
        let when = time_of(c).unwrap_or_default();
        let mut sub = format!("{when}, {}", size_text(c.bytes));
        // A clip with its own name shows the game below it.
        if let Some(g) = game.as_ref().filter(|g| !name.starts_with(g.as_str())) {
            sub = format!("{g}, {sub}");
        }
        let at = pos2(x, pic.bottom() + 38.0);
        line(&p, at, Align2::LEFT_CENTER, sub.trim_start_matches(", "), body(13.0), MUTED, room);
        if r.clicked() {
            if selecting {
                if !self.desktop.marked.remove(&c.path) {
                    self.desktop.marked.insert(c.path.clone());
                }
            } else {
                self.start_editor(c.path.clone(), &ctx);
            }
        }
        // Out of the window, into a chat or a folder.
        if r.drag_started_by(egui::PointerButton::Primary) {
            self.desktop.drag = Some(match marked {
                true => self.desktop.marked.iter().cloned().collect(),
                false => vec![c.path.clone()],
            });
        }
        right_menu(&r, |ui| self.card_menu(ui, c, fav));
        if hot {
            let b = Rect::from_center_size(pic.center(), Vec2::splat(48.0));
            if over_button(ui, b, r.id.with("play"), "play", "Play", TEXT).clicked() {
                self.start_editor(c.path.clone(), &ctx);
                if let Some(e) = &mut self.editor {
                    e.play();
                }
                return;
            }
            let b = Rect::from_min_size(pic.right_top() + vec2(-40.0, 8.0), Vec2::splat(32.0));
            let m = over_button(ui, b, more, "more", "More", TEXT);
            drop_menu(&m, |ui| self.card_menu(ui, c, fav));
            let b = b.translate(vec2(-38.0, 0.0));
            if over_button(ui, b, r.id.with("cut"), "cut", "Edit", TEXT).clicked() {
                self.start_editor(c.path.clone(), &ctx);
            }
        }
    }
    fn card_menu(&mut self, ui: &mut Ui, c: &Clip, fav: bool) {
        let one = [c.path.clone()];
        menu_title(ui, &self.clip_title(c));
        if pick(ui, "Open in editor") {
            self.start_editor(c.path.clone(), ui.ctx());
        }
        if pick(ui, "Rename…") {
            self.ask(Ask::RenameClip(c.path.clone()), &file_name(c));
        }
        if pick(
            ui,
            if fav {
                "Remove from Favorites"
            } else {
                "Add to Favorites"
            },
        ) {
            self.star(&one, !fav);
        }
        submenu(ui, "Put in folder", Item::default(), |ui| {
            self.folder_items(ui, &one)
        });
        let now = self.clip_game(c).map(str::to_owned);
        let games = self.games_here();
        if !games.is_empty() {
            submenu(ui, "Game", Item::default(), |ui| {
                for (g, _) in &games {
                    let on = now.as_ref() == Some(g);
                    if tick(ui, g, on) && !on {
                        self.set_clip_game(&c.path, Some(g));
                    }
                }
                menu_line(ui);
                if tick(ui, "No game", now.is_none()) && now.is_some() {
                    self.set_clip_game(&c.path, None);
                }
            });
        }
        menu_line(ui);
        if pick(ui, "Open in video player") {
            self.open_clip(&c.path);
        }
        if pick(ui, "Show in folder") {
            self.reveal(&c.path);
        }
        if pick(ui, "Copy file") {
            self.copy_clip(&c.path);
        }
        submenu(ui, "Copy a small version", Item::default(), |ui| {
            for mb in [10, 25, 50, 100] {
                if pick(ui, &format!("Under {mb} MB")) {
                    self.small_copy(&c.path, mb);
                }
            }
        });
        menu_line(ui);
        if self.is_added(&c.path) && pick(ui, "Take out of the Library") {
            self.take_out(&c.path);
        }
        if item(
            ui,
            "Delete",
            Item {
                red: true,
                ..Default::default()
            },
        ) {
            self.desktop.confirm = one.to_vec();
        }
    }
    fn folder_items(&mut self, ui: &mut Ui, paths: &[PathBuf]) {
        let names = self
            .folders
            .as_ref()
            .map(|f| f.names().to_vec())
            .unwrap_or_default();
        let now = match paths {
            [p] => {
                let c = self.clips.iter().find(|c| c.path == *p);
                c.and_then(|c| self.folders.as_ref()?.folder_of(c).map(str::to_owned))
            }
            _ => None,
        };
        for n in &names {
            let on = now.as_deref() == Some(n.as_str());
            if tick(ui, n, on) {
                self.put_in_folder(paths, (!on).then_some(n));
                self.stop_selecting();
            }
        }
        if !names.is_empty() {
            menu_line(ui);
        }
        if pick(ui, "New folder…") {
            self.ask(Ask::NewFolder(paths.to_vec()), "");
            self.stop_selecting();
        }
    }
    /// Only forgets the video; the file is not touched.
    fn take_out(&mut self, path: &Path) {
        let done = self.added.as_mut().map(|a| a.remove(path));
        self.note = Some(match done {
            Some(Err(e)) => format!("Not taken out: {e}"),
            _ => "Taken out of the Library. The video is still in its folder".into(),
        });
        self.load();
    }
    fn ask_videos(&mut self) {
        let kinds = ("Videos", "*.mp4;*.mov;*.mkv;*.webm;*.m4v");
        desktop_shell::pick_files(self.hwnd, "Add videos to your Library", kinds, |r| {
            app_desktop::push(match r {
                Ok(all) if all.is_empty() => return,
                Ok(all) => app_desktop::Event::Videos(all),
                Err(e) => app_desktop::Event::Said(format!("Videos not opened: {e}")),
            });
        });
    }
    /// The order of the clips that become one.
    pub(crate) fn join_dialog(&mut self, ctx: &egui::Context) {
        let mut all = std::mem::take(&mut self.desktop.join);
        if all.is_empty() {
            return;
        }
        let mut hit = None;
        let close = dialog(ctx, "join", "Join clips", 460.0, |ui| {
            let mut total = 0;
            let mut swap = None;
            for (i, path) in all.iter().enumerate() {
                let Some(c) = self.clips.iter().find(|c| c.path == *path).map(copy_of) else {
                    continue;
                };
                let (name, ms) = (self.clip_title(&c), self.clip_length(&c).unwrap_or(0));
                total += ms;
                ui.horizontal(|ui| {
                    ui.set_height(34.0);
                    let w = ui.available_width() - 150.0;
                    let (r, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
                    line(
                        ui.painter(),
                        r.left_center(),
                        Align2::LEFT_CENTER,
                        &format!("{}.  {name}", i + 1),
                        body(14.0),
                        TEXT,
                        w - 8.0,
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let small = Look {
                            height: 28.0,
                            ..Default::default()
                        };
                        for (text, can, to) in [
                            ("Later", i + 1 < all.len(), i + 1),
                            ("Earlier", i > 0, i.wrapping_sub(1)),
                        ] {
                            let b = ui.add_enabled_ui(can, |ui| button(ui, text, small));
                            if b.inner.clicked() {
                                swap = Some((i, to));
                            }
                        }
                    });
                });
            }
            if let Some((a, b)) = swap {
                all.swap(a, b);
            }
            note(
                ui,
                &format!(
                    "{} in all. The new clip has the shape of the first one and its mixed sound; your clips stay as they are.",
                    clock(total)
                ),
            );
            hit = dialog_buttons(ui, &[("Cancel", false), ("Join clips", true)]);
            hit.is_some()
        });
        match hit {
            Some(1) => {
                self.stop_selecting();
                self.join_clips(all);
            }
            _ if close => (),
            _ => self.desktop.join = all,
        }
    }
    fn stop_selecting(&mut self) {
        self.desktop.selecting = false;
        self.desktop.marked.clear();
    }

    // ------------------------------------------------------------------- page
    pub(crate) fn library(&mut self, ui: &mut Ui) {
        if self.library_lens.dirty && self.library_lens.order == LibraryOrder::Longest {
            let all: Vec<Clip> = self.clips.iter().map(copy_of).collect();
            let lens = all
                .iter()
                .filter_map(|c| Some((c.path.clone(), self.clip_length(c)?)));
            self.library_lens.lengths = lens.collect();
        }
        self.library_lens
            .refresh(&self.clips, self.favorites.as_ref(), self.folders.as_ref());
        let (side, main) = ui
            .max_rect()
            .split_left_right_at_x(ui.max_rect().left() + side_width(ui));
        vline(ui.painter(), side.right() - 0.5, side);
        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(side.shrink2(vec2(12.0, 14.0))));
        self.library_side(&mut u);
        let (bar, grid) = main.split_top_bottom_at_y(main.top() + 66.0);
        let mut u = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar.shrink2(vec2(24.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        self.library_bar(&mut u);
        let area = Rect::from_min_max(grid.min + vec2(24.0, 0.0), grid.max - vec2(8.0, 0.0));
        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(area));
        self.library_grid(&mut u);
    }
    fn library_side(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 2.0;
        let stars = self
            .favorites
            .as_ref()
            .map_or(0, |f| self.clips.iter().filter(|c| f.contains(c)).count());
        let l = &self.library_lens;
        let (all, fav) = (
            l.active_folder.is_none() && l.active_game.is_none() && !l.favorites_only,
            l.favorites_only,
        );
        for (name, ico, on, n, star) in [
            ("All clips", "lib", all, self.clips.len(), false),
            ("Favorites", "star", fav, stars, true),
        ] {
            if nav_row(ui, Lead::Icon(ico), name, on, &n.to_string()).clicked() {
                self.library_lens.favorites_only = star;
                self.library_lens.active_folder = None;
                self.library_lens.active_game = None;
                self.library_lens.changed();
            }
        }
        let games = self.games_here();
        if !games.is_empty() {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(9.0);
                label(ui, "Games", bold(13.5), MUTED);
            });
            ui.add_space(4.0);
            let room = (ui.available_height() * 0.5).max(110.0);
            egui::ScrollArea::vertical()
                .id_salt("games")
                .max_height(room)
                .show(ui, |ui| {
                    for (name, n) in &games {
                        let on = self.library_lens.active_game.as_ref() == Some(name);
                        let mark = Mark(self.game_art.of(ui.ctx(), name), name);
                        let r = nav_row(ui, Lead::Game(mark), name, on, &n.to_string());
                        if r.clicked() {
                            self.library_lens.active_game = Some(name.clone());
                            self.library_lens.active_folder = None;
                            self.library_lens.favorites_only = false;
                            self.library_lens.changed();
                        }
                    }
                });
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(9.0);
            label(ui, "Folders", bold(13.5), MUTED);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, "plus", "New folder").clicked() {
                    self.ask(Ask::NewFolder(vec![]), "");
                }
            });
        });
        let list: Vec<(String, usize)> = self
            .folders
            .as_ref()
            .map(|f| {
                f.names()
                    .iter()
                    .map(|n| (n.clone(), f.count_in(n, &self.clips)))
                    .collect()
            })
            .unwrap_or_default();
        let room = (ui.available_height() - 64.0).max(60.0); // the storage bar below
        egui::ScrollArea::vertical().id_salt("folders").max_height(room).show(ui, |ui| {
            for (name, n) in &list {
                let on = self.library_lens.active_folder.as_ref() == Some(name);
                let r = nav_row(ui, Lead::Icon("fold"), name, on, &n.to_string());
                if r.clicked() {
                    self.library_lens.active_folder = Some(name.clone());
                    self.library_lens.active_game = None;
                    self.library_lens.favorites_only = false;
                    self.library_lens.changed();
                }
                right_menu(&r, |ui| {
                    menu_title(ui, name);
                    if pick(ui, "Rename…") {
                        self.ask(Ask::RenameFolder(name.clone()), name);
                    }
                    if item(
                        ui,
                        "Delete folder",
                        Item {
                            red: true,
                            ..Default::default()
                        },
                    ) && let Some(fs) = self.folders.as_mut()
                    {
                        self.note = Some(match fs.delete(name) {
                            Ok(()) => "Folder removed. Your clips are still here".into(),
                            Err(e) => format!("Folder not removed: {e}"),
                        });
                        if on {
                            self.library_lens.active_folder = None;
                        }
                        self.library_lens.changed();
                    }
                });
            }
        });
        for e in [&self.favorites_error, &self.folders_error, &self.added_error]
            .into_iter()
            .flatten()
        {
            note(ui, &format!("Not read: {e}"));
        }
        self.storage(ui);
    }
    /// What the clips take, against the limit if there is one.
    fn storage(&self, ui: &Ui) {
        let used: u64 = self.clips.iter().map(|c| c.bytes).sum();
        let limit = self.extras.limit_gb;
        let r = ui.max_rect().shrink2(vec2(10.0, 0.0));
        let y = r.bottom() - if limit > 0 { 24.0 } else { 12.0 };
        if y < ui.cursor().top() + 10.0 {
            return; // a low window keeps its folders
        }
        let p = ui.painter();
        line(p, pos2(r.left(), y), Align2::LEFT_CENTER, "Storage", bold(13.5), TEXT, 80.0);
        let text = match limit {
            0 => size_text(used),
            n => format!("{} of {n} GB", size_text(used)),
        };
        p.text(pos2(r.right(), y), Align2::RIGHT_CENTER, text, num(13.5), MUTED);
        if limit > 0 {
            storage_bar(p, Rect::from_min_size(pos2(r.left(), y + 15.0), vec2(r.width(), 5.0)), used, limit);
        }
    }
    fn library_bar(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = 8.0;
        let selecting = self.desktop.selecting;
        let n = self.desktop.marked.len();
        let title = if selecting {
            format!("{n} selected")
        } else if self.library_lens.favorites_only {
            "Favorites".into()
        } else {
            let l = &self.library_lens;
            let one = l.active_folder.clone().or(l.active_game.clone());
            one.unwrap_or("All clips".into())
        };
        let tight = ui.available_width() < 640.0; // icons alone fit beside the title
        let wide = ui.available_width() > 860.0;
        let room = if selecting {
            if tight { 110.0 } else { 160.0 }
        } else {
            (ui.available_width() - if wide { 590.0 } else { 484.0 }).max(120.0)
        };
        let (r, _) = ui.allocate_exact_size(vec2(room, 36.0), Sense::hover());
        line(
            ui.painter(),
            r.left_center(),
            Align2::LEFT_CENTER,
            &title,
            bold(22.0),
            TEXT,
            room,
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if selecting {
                if button(
                    ui,
                    "Done",
                    Look {
                        main: true,
                        ..Default::default()
                    },
                )
                .clicked()
                {
                    self.stop_selecting();
                }
                ui.add_enabled_ui(n > 0, |ui| {
                    let mut paths: Vec<PathBuf> = self.desktop.marked.iter().cloned().collect();
                    paths.sort();
                    if button(
                        ui,
                        if tight { "" } else { "Delete" },
                        Look {
                            icon: "trash",
                            ..Default::default()
                        },
                    )
                    .on_hover_text("Delete")
                    .clicked()
                    {
                        self.desktop.confirm = paths.clone();
                    }
                    let b = button(
                        ui,
                        if tight { "" } else { "Put in folder" },
                        Look {
                            icon: "fold",
                            after: "down",
                            ..Default::default()
                        },
                    );
                    let b = b.on_hover_text("Put in folder");
                    drop_menu(&b, |ui| self.folder_items(ui, &paths));
                    let can = (2..=clip_edit::MAX_JOIN).contains(&n);
                    let b = ui.add_enabled_ui(can, |ui| {
                        button(
                            ui,
                            if tight { "" } else { "Join" },
                            Look {
                                icon: "link",
                                ..Default::default()
                            },
                        )
                    });
                    let b = b.inner.on_hover_text("Join into one clip");
                    if b.on_disabled_hover_text("Choose 2 to 8 clips").clicked() {
                        // Oldest first, as it happened.
                        let of = |p: &PathBuf| {
                            let c = self.clips.iter().find(|c| c.path == *p);
                            c.and_then(|c| c.modified)
                        };
                        let mut all = paths.clone();
                        all.sort_by_key(of);
                        self.desktop.join = all;
                    }
                    if button(
                        ui,
                        if tight { "" } else { "Favorite" },
                        Look {
                            icon: "star",
                            ..Default::default()
                        },
                    )
                    .on_hover_text("Favorite")
                    .clicked()
                    {
                        self.star(&paths, true);
                        self.note = Some(format!("{n} added to Favorites"));
                        self.stop_selecting();
                    }
                });
                return;
            }
            if button(ui, "Select", Look::default()).clicked() {
                self.desktop.selecting = true;
            }
            let tip = "Add videos from other folders. You can also drop them here";
            let add = match wide {
                true => button(ui, "Add videos", Look { icon: "plus", ..Default::default() }).on_hover_text(tip),
                false => icon_button_sized(ui, "plus", tip, 36.0, TEXT, true),
            };
            if add.clicked() {
                self.ask_videos();
            }
            let b = button(
                ui,
                self.library_lens.order.label(),
                Look {
                    after: "down",
                    ..Default::default()
                },
            );
            drop_menu(&b, |ui| {
                for o in [
                    LibraryOrder::Newest,
                    LibraryOrder::Oldest,
                    LibraryOrder::Longest,
                    LibraryOrder::Largest,
                ] {
                    if tick(ui, o.label(), self.library_lens.order == o) {
                        self.library_lens.order = o;
                        self.library_lens.changed();
                    }
                }
            });
            let w = (ui.available_width() - 8.0).clamp(100.0, 240.0);
            let hint = if w < 150.0 { "Search" } else { "Search clips" };
            if search(ui, &mut self.library_lens.query, hint, w).changed() {
                self.library_lens.changed();
            }
        });
    }
    fn library_grid(&mut self, ui: &mut Ui) {
        let total = self.library_lens.len(self.clips.len());
        if total == 0 {
            let text = match &self.library_error {
                Some(e) => format!("Your clips folder could not be read: {e}"),
                None if self.clips.is_empty() => "No clips here yet.".into(),
                None if !self.library_lens.query.trim().is_empty() => {
                    "No clip by that name.".into()
                }
                None => "No clips here yet.".into(),
            };
            ui.add_space(ui.available_height() * 0.35);
            ui.vertical_centered(|ui| {
                label(ui, &text, body(15.0), MUTED);
                if self.clips.is_empty() && self.library_error.is_none() {
                    ui.add_space(10.0);
                    if button(
                        ui,
                        "Go to Capture",
                        Look {
                            main: true,
                            ..Default::default()
                        },
                    )
                    .clicked()
                    {
                        self.go(View::Capture);
                    }
                }
            });
            return;
        }
        let w = ui.available_width() - 16.0;
        let (gap_x, gap_y) = (16.0, 18.0);
        let cols = (((w + gap_x) / (280.0 + gap_x)).floor() as usize).max(1);
        let cw = (w - gap_x * (cols - 1) as f32) / cols as f32;
        let ch = (cw * 9.0 / 16.0).round() + 50.0 + gap_y;
        // Day headings only make sense when the list is in time order.
        let by_day = matches!(
            self.library_lens.order,
            LibraryOrder::Newest | LibraryOrder::Oldest
        );
        let now = std::time::SystemTime::now();
        let mut lines: Vec<(f32, Option<(String, usize)>, std::ops::Range<usize>)> = vec![];
        let (mut y, mut i, mut day) = (0.0, 0, None);
        while i < total {
            let mut end = (i + cols).min(total);
            if by_day {
                let of = |k: usize| {
                    let m = self.clips[self.library_lens.row(k)].modified;
                    m.and_then(desktop_shell::local_date)
                };
                let d = of(i);
                if day != Some(d) {
                    let m = self.clips[self.library_lens.row(i)].modified;
                    let n = (i..total).take_while(|k| of(*k) == d).count();
                    lines.push((y, Some((day_label(m, now), n)), i..i));
                    y += 38.0;
                    day = Some(d);
                }
                end = (i..end).find(|k| of(*k) != d).unwrap_or(end);
            }
            lines.push((y, None, i..end));
            y += ch;
            i = end;
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("grid")
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.library_lens.scroll_to_top) {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show_viewport(ui, |ui, view| {
            ui.set_height(y + 10.0);
            let o = ui.max_rect().min;
            for (at, title, cards) in &lines {
                if at + ch < view.top() || *at > view.bottom() {
                    continue;
                }
                if let Some((t, n)) = title {
                    let p = pos2(o.x, o.y + at + 14.0);
                    let r = line(ui.painter(), p, Align2::LEFT_CENTER, t, bold(16.0), TEXT, w);
                    let n = if *n == 1 { "1 clip".into() } else { format!("{n} clips") };
                    let p = pos2(r.right() + 10.0, p.y);
                    line(ui.painter(), p, Align2::LEFT_CENTER, &n, body(14.0), MUTED, w - r.width());
                }
                for (n, k) in cards.clone().enumerate() {
                    let c = copy_of(&self.clips[self.library_lens.row(k)]);
                    let r = Rect::from_min_size(
                        o + vec2(n as f32 * (cw + gap_x), *at),
                        vec2(cw, ch - gap_y),
                    );
                    let mut u = ui.new_child(egui::UiBuilder::new().id_salt(&c.path).max_rect(r));
                    self.card(&mut u, &c, cw, true);
                }
            }
        });
    }
}
/// The side list of the Library and Settings; narrower in a small window.
pub(crate) fn side_width(ui: &Ui) -> f32 {
    if ui.max_rect().width() < 900.0 { 200.0 } else { 224.0 }
}
pub(crate) fn storage_bar(p: &egui::Painter, r: Rect, used: u64, limit_gb: u32) {
    let part = (used as f64 / (f64::from(limit_gb) * 1e9)).clamp(0.0, 1.0) as f32;
    p.rect_filled(r, 2.5, HOVER);
    let done = vec2((r.width() * part).max(if used > 0 { 5.0 } else { 0.0 }), r.height());
    p.rect_filled(Rect::from_min_size(r.min, done), 2.5, if part > 0.95 { GOLD } else { TEXT });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn how_long_ago_stays_short() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(2_000_000_000);
        let at = |secs| ago(Some(now - std::time::Duration::from_secs(secs)), now);
        for (secs, text) in [
            (20, "Just now"),
            (60, "1 minute ago"),
            (3 * 3600, "3 hours ago"),
            (23 * 3600, "23 hours ago"),
            (86_400, "1 day ago"),
            (12 * 86_400, "12 days ago"),
            (40 * 86_400, "1 month ago"),
            (800 * 86_400, "2 years ago"),
        ] {
            assert_eq!(at(secs), text);
        }
    }
    #[test]
    fn recorder_names_read_as_dates() {
        assert_eq!(
            friendly("Replay-20261225-052700-782").as_deref(),
            Some("Replay Dec 25, 05:27")
        );
        for other in [
            "Replay-test-3",
            "Replay-20261325-052700-782",
            "Clip",
            "Replay-20261225-052700-782-2",
        ] {
            assert_eq!(friendly(other), None);
            assert_eq!(with_game(other, Some("Fortnite")), None);
        }
        let name = "Recording-20261225-060917-878";
        assert_eq!(
            with_game(name, Some("Fortnite")).as_deref(),
            Some("Fortnite, Dec 25, 06:09")
        );
        assert_eq!(with_game(name, None), None);
    }
    #[test]
    fn renaming_never_replaces_another_clip() {
        let d = std::env::temp_dir().join(format!("replay-rename-{}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let (a, b) = (d.join("a.mp4"), d.join("b.mp4"));
        std::fs::write(&a, b"one").unwrap();
        std::fs::write(&b, b"two").unwrap();
        assert!(move_file(&a, &b).is_err());
        assert_eq!(std::fs::read(&b).unwrap(), b"two");
        move_file(&a, &d.join("c.mp4")).unwrap();
        assert!(!a.exists());
        std::fs::remove_dir_all(d).unwrap();
        assert_eq!(
            [999, 2_600_000, 3_200_000_000].map(size_text),
            ["1 KB", "3 MB", "3.2 GB"]
        );
    }
}
