#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Replay Clip Studio: capture, library, editor and settings in one small window.
#[path = "support/app_desktop.rs"]
mod app_desktop;
#[path = "support/bookmarks.rs"]
mod bookmarks;
#[path = "support/clip_player.rs"]
mod clip_player;
#[path = "support/game_art.rs"]
mod game_art;
#[path = "support/games.rs"]
mod games;
#[path = "support/live_studio.rs"]
mod live_studio;
#[path = "support/look.rs"]
mod look;
#[path = "support/pad_studio.rs"]
mod pad_studio;
#[path = "support/camera_setup.rs"]
mod camera_setup;
#[path = "support/page_capture.rs"]
mod page_capture;
#[path = "support/page_editor.rs"]
mod page_editor;
#[path = "support/page_library.rs"]
mod page_library;
#[path = "support/page_settings.rs"]
mod page_settings;
#[path = "support/selected_clip_preview.rs"]
mod selected_clip_preview;
#[path = "support/studio_extras.rs"]
mod studio_extras;
#[cfg(feature = "ui-script")]
#[path = "support/ui_script.rs"]
mod ui_script;
#[path = "support/window_link.rs"]
mod window_link;
use app_desktop::wake;
use eframe::egui::{
    self, Align2, Color32, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use look::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use replay_clip_core::{
    audio_devices,
    audio_plan::{self, AudioPlan},
    clip_edit, clip_inspect, clip_provenance, desktop_shell,
    gallery::{self, Clip},
    hotkey::Binding,
    live_window::VideoOptions,
    replay_dispatch::{CaptureSave, ReplayDispatch, Part},
    shortcut::Shortcut,
    studio_preferences::Preferences,
    trouble, updater,
    window_targets::{self, WindowTarget},
};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, mpsc::Receiver},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Capture,
    Library,
    Editor,
    Settings,
}

#[derive(Clone, PartialEq, Eq)]
struct ThumbKey {
    path: PathBuf,
    bytes: u64,
    modified: Option<std::time::SystemTime>,
}
impl ThumbKey {
    fn from_clip(c: &Clip) -> Self {
        Self {
            path: c.path.clone(),
            bytes: c.bytes,
            modified: c.modified,
        }
    }
    fn matches(&self, c: &Clip) -> bool {
        self.path == c.path && self.bytes == c.bytes && self.modified == c.modified
    }
}
type ClipProbe = Receiver<std::io::Result<(clip_inspect::ClipInfo, Vec<clip_provenance::Stem>)>>;

fn inspect_selection(
    input: PathBuf,
    store: PathBuf,
    verify_stems: bool,
    known: Option<clip_inspect::ClipInfo>,
    wake: egui::Context,
) -> ClipProbe {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = known
            .map_or_else(|| clip_inspect::inspect_clip(&input), Ok)
            .map(|info| {
                let mut stems = if verify_stems && !info.audio.is_empty() {
                    clip_provenance::read_verified(&store, &input).unwrap_or_default()
                } else {
                    Vec::new()
                };
                if stems.iter().any(|s| {
                    !info
                        .audio
                        .iter()
                        .any(|a| a.index == s.index && !a.labeled_mix)
                }) {
                    stems.clear();
                }
                (info, stems)
            });
        let sent = tx.send(result).is_ok();
        if sent {
            wake.request_repaint();
        }
    });
    rx
}

fn key_text(key: egui::Key, m: egui::Modifiers) -> String {
    let mut parts = Vec::new();
    for (on, name) in [
        (m.ctrl || m.command, "Ctrl"),
        (m.alt, "Alt"),
        (m.shift, "Shift"),
    ] {
        if on {
            parts.push(name.to_owned());
        }
    }
    // egui gives the number row and the number pad one name.
    let name = format!("{key:?}");
    let digit = name.strip_prefix("Num").filter(|d| d.len() == 1);
    parts.push(match digit {
        Some(d) if !numpad_down(d.as_bytes()[0] - b'0') => d.to_owned(),
        _ => name,
    });
    parts.join("+")
}

/// "Today", "Yesterday" or the date, in local time.
fn day_label(t: Option<std::time::SystemTime>, now: std::time::SystemTime) -> String {
    let Some(d) = t.and_then(desktop_shell::local_date) else {
        return "Unknown date".into();
    };
    let today = desktop_shell::local_date(now);
    if Some(d) == today {
        return "Today".into();
    }
    if Some(d)
        == now
            .checked_sub(Duration::from_secs(86_400))
            .and_then(desktop_shell::local_date)
    {
        return "Yesterday".into();
    }
    let day = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ][usize::from(d.3) % 7];
    let month = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ][usize::from(d.1.max(1) - 1) % 12];
    if today.is_some_and(|t| t.0 == d.0) {
        format!("{day}, {} {month}", d.2)
    } else {
        format!("{day}, {} {month} {}", d.2, d.0)
    }
}

fn numpad_down(digit: u8) -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(vk: i32) -> i16;
    }
    // SAFETY: reads one key's current state.
    unsafe { GetAsyncKeyState(0x60 + i32::from(digit)) < 0 }
}

fn resize_edge(
    r: egui::Rect,
    pos: egui::Pos2,
) -> Option<(egui::ResizeDirection, egui::CursorIcon)> {
    use egui::{CursorIcon as C, ResizeDirection as D};
    if !r.contains(pos) {
        return None;
    }
    let (l, t, rt, b) = (
        pos.x - r.left() < 4.,
        pos.y - r.top() < 4.,
        r.right() - pos.x < 4.,
        r.bottom() - pos.y < 4.,
    );
    Some(match (l, t, rt, b) {
        (true, true, _, _) => (D::NorthWest, C::ResizeNwSe),
        (_, true, true, _) => (D::NorthEast, C::ResizeNeSw),
        (true, _, _, true) => (D::SouthWest, C::ResizeNeSw),
        (_, _, true, true) => (D::SouthEast, C::ResizeNwSe),
        (true, _, _, _) => (D::West, C::ResizeHorizontal),
        (_, _, true, _) => (D::East, C::ResizeHorizontal),
        (_, true, _, _) => (D::North, C::ResizeVertical),
        (_, _, _, true) => (D::South, C::ResizeVertical),
        _ => return None,
    })
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum LibraryOrder {
    #[default]
    Newest,
    Oldest,
    Longest,
    Largest,
}
impl LibraryOrder {
    fn label(self) -> &'static str {
        match self {
            Self::Newest => "Newest",
            Self::Oldest => "Oldest",
            Self::Longest => "Longest",
            Self::Largest => "Largest",
        }
    }
    fn from_saved(n: u8) -> Self {
        [Self::Newest, Self::Oldest, Self::Longest, Self::Largest][usize::from(n.min(3))]
    }
}

// gallery::scan supplies newest-first rows. The common unfiltered view indexes
// those rows directly; other views keep only row indices and rebuild on change.
struct LibraryLens {
    query: String,
    order: LibraryOrder,
    favorites_only: bool,
    active_folder: Option<String>,
    active_game: Option<String>,
    /// What each clip is called (`gallery::key_in`) and the game it shows.
    games: HashMap<String, String>,
    home: PathBuf,
    dirty: bool,
    indices: Option<Vec<usize>>,
    scroll_to_top: bool,
    /// Filled in before sorting by length.
    lengths: HashMap<PathBuf, u64>,
}
impl Default for LibraryLens {
    fn default() -> Self {
        Self {
            query: String::new(),
            order: LibraryOrder::Newest,
            favorites_only: false,
            active_folder: None,
            active_game: None,
            games: HashMap::new(),
            home: PathBuf::new(),
            dirty: true,
            indices: None,
            scroll_to_top: false,
            lengths: HashMap::new(),
        }
    }
}
impl LibraryLens {
    fn changed(&mut self) {
        self.dirty = true;
        self.scroll_to_top = true;
    }
    fn refresh(
        &mut self,
        clips: &[Clip],
        favorites: Option<&gallery::Favorites>,
        folders: Option<&gallery::Folders>,
    ) -> bool {
        if !std::mem::take(&mut self.dirty) {
            return false;
        }
        let query = self.query.trim();
        if query.is_empty()
            && self.order == LibraryOrder::Newest
            && !self.favorites_only
            && self.active_folder.is_none()
            && self.active_game.is_none()
        {
            self.indices = None;
            return true;
        }
        let query = query.to_lowercase();
        let terms: Vec<&str> = query.split_whitespace().collect();
        let mut rows = self.indices.take().unwrap_or_default();
        rows.clear();
        rows.extend(clips.iter().enumerate().filter_map(|(idx, c)| {
            if self.favorites_only && !favorites.is_some_and(|f| f.contains(c)) {
                return None;
            }
            if let Some(target_folder) = self.active_folder.as_deref()
                && !folders.is_some_and(|fs| fs.folder_of(c) == Some(target_folder))
            {
                return None;
            }
            let name = c.path.file_name()?.to_string_lossy();
            let game = gallery::key_in(&self.home, &c.path).and_then(|k| self.games.get(&k));
            if self.active_game.is_some() && self.active_game.as_ref() != game {
                return None;
            }
            if terms.is_empty() {
                return Some(idx);
            }
            let name = format!("{name} {}", game.map_or("", |g| g)).to_lowercase();
            terms.iter().all(|word| name.contains(word)).then_some(idx)
        }));
        if self.order != LibraryOrder::Newest {
            rows.sort_unstable_by(|i, j| {
                let a = &clips[*i];
                let b = &clips[*j];
                match self.order {
                    LibraryOrder::Largest => b
                        .bytes
                        .cmp(&a.bytes)
                        .then_with(|| b.modified.cmp(&a.modified)),
                    LibraryOrder::Longest => {
                        let ms = |c: &Clip| self.lengths.get(&c.path).copied().unwrap_or(0);
                        ms(b).cmp(&ms(a)).then_with(|| b.modified.cmp(&a.modified))
                    }
                    LibraryOrder::Oldest => match (a.modified, b.modified) {
                        (Some(x), Some(y)) => x.cmp(&y),
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => std::cmp::Ordering::Equal,
                    },
                    LibraryOrder::Newest => unreachable!(),
                }
                .then_with(|| a.path.cmp(&b.path))
            });
        }
        self.indices = Some(rows);
        true
    }
    fn len(&self, total: usize) -> usize {
        self.indices.as_ref().map_or(total, Vec::len)
    }
    fn row(&self, at: usize) -> usize {
        self.indices.as_ref().map_or(at, |rows| rows[at])
    }
}

/// Something that needs a name typed in.
#[derive(Clone, PartialEq)]
enum Ask {
    NewScene(bool),
    RenameScene(u64),
    RenameSource(u64),
    RenameSound(String),
    RenameClip(PathBuf),
    /// Also puts these clips in it.
    NewFolder(Vec<PathBuf>),
    RenameFolder(String),
}
struct Question {
    what: Ask,
    text: String,
    error: Option<String>,
    fresh: bool,
}

struct App {
    view: View,
    entered: Instant,
    folder: PathBuf,
    provenance_store: PathBuf,
    clips: Vec<Clip>,
    favorites: Option<gallery::Favorites>,
    favorites_error: Option<String>,
    folders: Option<gallery::Folders>,
    folders_error: Option<String>,
    library_lens: LibraryLens,
    library_error: Option<String>,
    /// Videos from other folders.
    added: Option<gallery::Added>,
    added_error: Option<String>,
    /// Clip lengths already read, with the file size they belong to.
    lengths: HashMap<PathBuf, (u64, Option<u64>)>,
    thumbs: VecDeque<(ThumbKey, Option<egui::TextureHandle>)>,
    /// Cards drawn in this frame, so the picture cache always holds a full page.
    cards_shown: usize,
    clip_deck: selected_clip_preview::Deck,
    extras: studio_extras::StudioExtras,
    binding: Binding,
    video_options: VideoOptions,
    prefs_path: Option<PathBuf>,
    listening_keybind: Option<String>,
    /// A message for the person; shown for a moment at the bottom.
    note: Option<String>,
    toast: Option<(String, Instant)>,
    /// Free part of the title bar, for short messages.
    toast_room: Rect,
    ask: Option<Question>,
    qa_title: Option<String>,
    studio: live_studio::Studio,
    desktop: app_desktop::Desktop,
    hwnd: Option<usize>,
    closing: bool,
    shortcut: Option<Shortcut>,
    dispatch: ReplayDispatch,
    save_session: Option<CaptureSave>,
    saving: Option<Receiver<std::io::Result<PathBuf>>>,
    /// The clip that was just saved, for the short animation.
    latest: Option<(PathBuf, Instant)>,
    audio_plan: AudioPlan,
    /// The newest clip, for taking it back.
    last_clip: Option<PathBuf>,
    /// Bookmarks of the running recording.
    marks: Vec<u64>,
    rec_clock: Option<(Instant, u64)>,
    games: games::Games,
    stage: page_capture::Stage,
    game_art: game_art::GameArt,
    library: page_library::Shelf,
    editor: Option<page_editor::Editor>,
    settings: page_settings::Panel,
}

/// Replay lengths to choose from, in seconds.
pub(crate) const LENGTHS: [u64; 11] = [15, 30, 45, 60, 120, 180, 300, 600, 900, 1200, 1800];
pub(crate) fn length_name(secs: u64) -> String {
    match secs {
        s if s < 120 => format!("{s} s"),
        s if s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{} min {} s", s / 60, s % 60),
    }
}
/// How clips are saved, where the shortcut's own thread can read it.
static AFTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static FRESH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn part(last_ms: u32) -> Part {
    let order = std::sync::atomic::Ordering::Relaxed;
    Part { last_ms, after_ms: AFTER.load(order), fresh: FRESH.load(order) }
}

impl App {
    fn go(&mut self, to: View) {
        if self.view != to {
            self.clip_deck.cancel();
            if self.view == View::Editor {
                self.editor = None;
            }
            self.listening_keybind = None;
            self.view = to;
            self.entered = Instant::now();
            if to == View::Library || to == View::Capture {
                self.load();
            }
        }
    }
    fn save_clip(&mut self) {
        let Some(session) = &self.save_session else {
            self.note = Some("Replay is off. Turn it on first.".into());
            return;
        };
        let all = part(0);
        session.hotkey_part(all); // waits its turn behind a clip that is still being saved
        self.say_after(all);
    }
    /// Only the last moments, whatever the replay length is.
    fn save_last(&mut self, secs: u32) {
        let Some(session) = &self.save_session else {
            self.note = Some("Replay is off. Turn it on first.".into());
            return;
        };
        let p = Part { fresh: false, ..part(secs * 1000) };
        session.hotkey_part(p);
        self.say_after(p);
    }
    fn say_after(&mut self, p: Part) {
        if p.after_ms > 0 {
            self.note = Some(format!("Saving, with the next {} s", p.after_ms / 1000));
        }
    }
    fn toggle_replay(&mut self) {
        if self.replay_on() {
            self.replay_off();
        } else {
            self.arm_studio();
        }
    }
    fn cache_thumbnail(&mut self, key: ThumbKey, value: Option<egui::TextureHandle>) {
        self.thumbs.push_back((key, value));
        while self.thumbs.len() > (self.cards_shown + 6).max(16) {
            self.thumbs.pop_front();
        }
    }
    /// The still of a clip, asked for when it is not there yet.
    fn poster(&mut self, c: &Clip, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        self.cards_shown += 1;
        if let Some((_, t)) = self.thumbs.iter().find(|(k, _)| k.matches(c)) {
            return t.clone();
        }
        if self.clip_deck.idle() {
            let key = ThumbKey::from_clip(c);
            if self.clip_deck.poster(key.clone(), ctx).is_err() {
                self.cache_thumbnail(key, None);
            }
        }
        None
    }
    fn tick_thumbnails(&mut self, ctx: &egui::Context) {
        use selected_clip_preview::{Purpose, texture};
        let Some((for_what, result)) = self.clip_deck.take() else {
            return;
        };
        match for_what {
            Purpose::Poster(key) if self.clips.iter().any(|c| key.matches(c)) => {
                self.cache_thumbnail(key, result.ok().map(|f| texture(ctx, f)));
            }
            Purpose::Frame { path, at } => {
                if let Some(e) = self.editor.as_mut().filter(|e| e.path == path) {
                    e.cursor.accept(ctx, at, result);
                }
            }
            Purpose::Peek { path, at } => {
                self.library
                    .peeked(&path, at, result.ok().map(|f| texture(ctx, f)));
            }
            _ => (),
        }
    }
    fn clip_length(&mut self, c: &Clip) -> Option<u64> {
        if let Some((bytes, ms)) = self.lengths.get(&c.path)
            && *bytes == c.bytes
        {
            return *ms;
        }
        let ms = gallery::clip_length_ms(&c.path);
        self.lengths.insert(c.path.clone(), (c.bytes, ms));
        ms
    }
    fn start_editor(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.clip_deck.cancel();
        self.editor = Some(page_editor::Editor::open(
            path,
            &self.provenance_store,
            ctx.clone(),
        ));
        if self.view != View::Editor {
            self.view = View::Editor;
            self.entered = Instant::now();
        }
    }
    /// Lists the sound devices used last time again. None is opened here: that takes
    /// replay, a recording or "Check sound".
    fn use_last_sound(&mut self) {
        let devices = match audio_devices::list_audio_devices() {
            Ok(d) => d,
            Err(e) => {
                self.note = Some(format!("Sound devices not listed: {e}"));
                return;
            }
        };
        let mut missing = vec![];
        for (id, name, label) in self.studio.last_audio().to_vec() {
            if (self.audio_plan.sources().iter()).any(|s| s.selection.device.id == id) {
                continue;
            }
            // The sound of a program is there as soon as the program is.
            let program = id.starts_with("app:").then(|| audio_devices::AudioDevice {
                id: id.clone(),
                name: name.clone(),
                flow: audio_devices::AudioFlow::Render,
            });
            match devices.iter().find(|d| d.id == id).or(program.as_ref()) {
                Some(d) => match self.audio_plan.add(d, label) {
                    Ok(()) if self.studio.was_muted(&id) => {
                        let _ = self.audio_plan.set_muted(&id, true);
                    }
                    Ok(()) => (),
                    Err(e) => self.note = Some(e),
                },
                None => missing.push((id, name, label)),
            }
        }
        if !missing.is_empty() {
            let names: Vec<_> = missing.iter().map(|m| m.1.as_str()).collect();
            self.note = Some(format!("Not connected: {}", names.join(", ")));
        }
        self.studio.set_absent(missing);
    }
    /// Editing a text field; single-letter shortcuts must not fire.
    fn typing(ctx: &egui::Context) -> bool {
        ctx.memory(|m| m.focused())
            .is_some_and(|f| egui::TextEdit::load_state(ctx, f).is_some())
    }
    fn is_covered(&self, ctx: &egui::Context) -> bool {
        self.ask.is_some()
            || !self.desktop.confirm.is_empty()
            || !self.desktop.join.is_empty()
            || self.stage.dialog_open()
            || self.editor.as_ref().is_some_and(|e| e.dialog_open())
            || egui::Popup::is_any_open(ctx)
    }
    fn window_shortcuts(&mut self, ctx: &egui::Context) {
        if self.is_covered(ctx) {
            return;
        }
        if self.view == View::Capture {
            self.capture_keys(ctx);
        }
        if self.view == View::Editor {
            self.editor_keys(ctx);
        }
        if self.pressed(ctx, "action:toggle_preview") {
            self.studio.preview = !self.studio.preview;
            wake();
        }
        for (id, back) in [("app:undo", true), ("app:redo", false)] {
            if self.pressed(ctx, id) {
                match (self.view, &mut self.editor) {
                    (View::Editor, Some(e)) => e.step(back),
                    (View::Capture, _) => self.studio.step(back),
                    _ => (),
                }
            }
        }
        if !Self::typing(ctx)
            && ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::Escape))
        {
            match self.view {
                View::Library if self.desktop.selecting => {
                    self.desktop.selecting = false;
                    self.desktop.marked.clear();
                }
                View::Editor if self.editor.as_mut().is_some_and(|e| e.let_go()) => (),
                View::Editor => {
                    if self.editor.as_ref().is_some_and(|e| e.full) {
                        self.set_full(ctx, false);
                    } else {
                        self.go(View::Library);
                    }
                }
                View::Capture => self.studio.selected.clear(),
                _ => (),
            }
        }
    }
    fn set_full(&mut self, ctx: &egui::Context, on: bool) {
        if let Some(e) = &mut self.editor {
            e.set_full(on);
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
    }

    // ------------------------------------------------------------- closing
    fn busy_saving(&self) -> bool {
        self.saving.is_some() || self.dispatch.busy() || self.studio.stopping()
    }
    fn close_request(&mut self, ctx: &egui::Context, system_requested: bool) {
        if self.desktop.to_tray || self.can_hide() {
            // Capture keeps running; only the window and its memory go away.
            self.desktop.to_tray = true;
            if !system_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        self.clip_deck.cancel();
        self.retire_capture();
        if self.busy_saving() {
            // Accepted saves always finish first.
            if system_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if !self.closing {
                self.note = Some("Finishing your clip, then closing".into());
            }
            self.closing = true;
        } else if !system_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    // ------------------------------------------------------------- top bar
    fn top_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let bar = ui.max_rect();
        let whole = ui.interact(bar, ui.id().with("drag"), Sense::click_and_drag());
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if whole.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if whole.double_clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        let p = ui.painter().clone();
        hline(&p, bar, bar.bottom() - 0.5);
        logo(&p, pos2(bar.left() + 32.0, bar.center().y), 22.0);

        // Window buttons.
        let bw = if bar.width() < 1010.0 { 38.0 } else { 46.0 };
        let mut x = bar.right();
        for (i, (name, label)) in [
            ("cls", "Close window"),
            (
                "max",
                if maximized {
                    "Restore window"
                } else {
                    "Maximize window"
                },
            ),
            ("minus", "Minimize window"),
        ]
        .into_iter()
        .enumerate()
        {
            x -= bw;
            let r = Rect::from_min_size(pos2(x, bar.top()), vec2(bw, bar.height()));
            let hit = ui.interact(r, ui.id().with(name), Sense::click());
            hit.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
            let t = warm(ui, &hit);
            let to = if i == 0 {
                Color32::from_rgb(0xd9, 0x2f, 0x2f)
            } else {
                HOVER
            };
            p.rect_filled(r, 0.0, to.gamma_multiply(t));
            icon(&p, r.center(), 14.0, name, mix(MUTED, TEXT, t));
            focus_ring(ui, &hit, 2.0);
            if hit.clicked() {
                match i {
                    0 => self.close_request(&ctx, false),
                    1 => ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized)),
                    _ => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                }
            }
        }
        let area = Rect::from_min_max(
            pos2(bar.left() + 64.0, bar.top()),
            pos2(x - 8.0, bar.bottom()),
        );
        let mut inner = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(area)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let ui = &mut inner;
        ui.spacing_mut().item_spacing.x = 6.0;
        let small = |icon| Look {
            icon,
            height: 30.0,
            ..Default::default()
        };

        let game = self.preset_name().unwrap_or_else(|| {
            let on = |r: &&live_studio::Row| r.source.is_some() && r.layer.visible;
            match self.studio.game_name().filter(on) {
                Some(r) => r.name.clone(),
                None if self.studio.films_a_screen() => "Whole screen".into(),
                None => "Pick a game".into(),
            }
        });
        let most = if bar.width() < 1010.0 { 15 } else { 26 };
        let game = match game.chars().count() > most {
            true => format!("{}…", game.chars().take(most - 1).collect::<String>().trim_end()),
            false => game,
        };
        let logo = (!self.extras.preset.is_empty())
            .then(|| self.game_art.of(ui.ctx(), &self.extras.preset))
            .flatten();
        let b = button(
            ui,
            &game,
            Look {
                after: "down",
                logo,
                ..small("pad")
            },
        );
        drop_menu(&b, |ui| self.game_menu(ui));

        let status = self.studio.status();
        let replaying = self.studio.replaying() && self.replay_on();
        let secs = self.video_options.replay_ms / 1000;
        let text = if replaying {
            format!("Replay {}", length_name(secs))
        } else if self.games.want {
            "Replay waiting".into()
        } else {
            "Replay off".into()
        };
        let b = button(
            ui,
            &format!("     {text}"),
            Look {
                after: "down",
                ..small("")
            },
        );
        let dot = pos2(b.rect.left() + 15.0, b.rect.center().y);
        ui.painter()
            .circle_filled(dot, 4.0, if replaying { ACCENT } else { DIM });
        let keys = (
            self.extras.bind("action:arm").to_owned(),
            self.binding.text(),
        );
        drop_menu(&b, |ui| {
            let (text, key) = if replaying || self.games.want {
                (
                    "Turn replay off",
                    // That shortcut ends a recording as well, so do not offer it here then.
                    match self.studio.recording() {
                        true => String::new(),
                        false => self.extras.bind("action:stop").to_owned(),
                    },
                )
            } else {
                ("Turn replay on", keys.0.clone())
            };
            if item(
                ui,
                text,
                Item {
                    key: &pretty(&key),
                    ..Default::default()
                },
            ) {
                self.toggle_replay();
            }
            let off = !self.can_save_now();
            if item(
                ui,
                "Save clip",
                Item {
                    key: &pretty(&keys.1),
                    off,
                    ..Default::default()
                },
            ) {
                self.save_clip();
            }
            menu_line(ui);
            submenu(
                ui,
                "Length",
                Item {
                    off: replaying,
                    ..Default::default()
                },
                |ui| {
                    for n in LENGTHS {
                        if tick(ui, &length_name(n), secs == n) {
                            self.video_options.replay_ms = n * 1000;
                            self.save_all_preferences();
                        }
                    }
                },
            );
            if pick(ui, "Quality and memory") {
                self.settings.open(page_settings::Tab::Recording);
                self.go(View::Settings);
            }
        });

        let recording = self.studio.recording();
        let text = match self.recorded_ms().filter(|_| recording) {
            Some(ms) => format!("     Recording {}", clock(ms)),
            None if recording => "     Recording".into(),
            None => "     Not recording".into(),
        };
        let b = button(ui, &text, small(""));
        let dot = pos2(b.rect.left() + 15.0, b.rect.center().y);
        let red = Color32::from_rgb(0xee, 0x4b, 0x3c);
        ui.painter()
            .circle_filled(dot, 4.0, if recording { red } else { DIM });
        let tip = if recording {
            "Stop recording"
        } else {
            "Start recording"
        };
        let pills = b.rect.right();
        if b.on_hover_text(tip).clicked() {
            self.toggle_recording();
        }
        let end = if bar.width() >= 1180.0 { x - 160.0 } else { x };
        self.toast_room = Rect::from_x_y_ranges(pills + 12.0..=end - 12.0, bar.y_range());
        if bar.width() >= 1180.0 {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let s = status.as_ref().filter(|s| s.busy() && s.stats.height > 0);
                let text = match s {
                    Some(s) => format!("{}p {} fps", s.stats.height, self.video_options.fps),
                    None => format!(
                        "{} {} fps",
                        page_settings::size_name(self.extras.resolution),
                        self.video_options.fps
                    ),
                };
                if button(ui, &text, small(""))
                    .on_hover_text("Quality settings")
                    .clicked()
                {
                    self.settings.open(page_settings::Tab::Recording);
                    self.go(View::Settings);
                }
            });
        }
    }
    fn rail(&mut self, ui: &mut Ui) {
        let area = ui.max_rect();
        let p = ui.painter().clone();
        vline(&p, area.right() - 0.5, area);
        let on = match self.view {
            View::Capture => 0,
            View::Library | View::Editor => 1,
            View::Settings => 2,
        };
        let tops = [area.top() + 6.0, area.top() + 64.0, area.bottom() - 64.0];
        let y = slide(ui, ui.id().with("marker"), tops[on] + 14.0, 0.22);
        p.rect_filled(
            Rect::from_min_size(pos2(area.left(), y), vec2(3.0, 30.0)),
            1.5,
            TEXT,
        );
        for (i, (ico, name, to)) in [
            ("cap", "Capture", View::Capture),
            ("lib", "Library", View::Library),
            ("set", "Settings", View::Settings),
        ]
        .into_iter()
        .enumerate()
        {
            let r = Rect::from_min_size(pos2(area.left(), tops[i]), vec2(area.width(), 58.0));
            let hit = ui.interact(r, ui.id().with(name), Sense::click());
            hit.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::Button, true, on == i, name)
            });
            let c = if on == i {
                TEXT
            } else {
                mix(DIM, TEXT, warm(ui, &hit))
            };
            icon(&p, r.center() - vec2(0.0, 8.0), 21.0, ico, c);
            p.text(
                r.center() + vec2(0.0, 14.0),
                Align2::CENTER_CENTER,
                name,
                body(12.0),
                c,
            );
            focus_ring(ui, &hit, 5.0);
            if hit.clicked() {
                self.go(to);
            }
        }
    }
    fn show_toast(&mut self, ctx: &egui::Context) {
        if let Some(n) = self.studio.note.take().or_else(|| self.note.take()) {
            self.toast = Some((n, Instant::now()));
        }
        let Some((text, since)) = &self.toast else {
            return;
        };
        // Long messages stay long enough to be read.
        let life = 2.4 + text.chars().count().saturating_sub(40) as f32 * 0.05;
        let t = since.elapsed().as_secs_f32();
        if t > life {
            self.toast = None;
            return;
        }
        let fade = (t / 0.16).min((life - t) / 0.2).clamp(0.0, 1.0);
        let screen = ctx.content_rect();
        // In the free part of the title bar when it fits there. Otherwise over the
        // picture or the clips, never over the sound, replay or editor controls.
        let font = bold(14.0);
        let long = ctx.fonts_mut(|f| f.layout_no_wrap(text.clone(), font, BG).size().x) + 32.0;
        let away = 10.0 * (1.0 - fade);
        let (align, at) = if long <= self.toast_room.width() {
            (Align2::CENTER_CENTER, self.toast_room.center())
        } else if matches!(self.view, View::Capture | View::Editor) {
            (Align2::CENTER_TOP, pos2(screen.center().x, self.toast_room.bottom() + 12.0 - away))
        } else {
            (Align2::CENTER_BOTTOM, pos2(screen.center().x, screen.bottom() - 26.0 + away))
        };
        let tall = if align == Align2::CENTER_CENTER { 6 } else { 10 };
        egui::Area::new("toast".into())
            .order(egui::Order::Tooltip)
            .interactable(false)
            .pivot(align)
            .fixed_pos(at)
            .show(ctx, |ui| {
                ui.set_opacity(fade);
                egui::Frame::new()
                    .fill(TEXT)
                    .corner_radius(7)
                    .inner_margin(egui::Margin::symmetric(16, tall))
                    .show(ui, |ui| {
                        ui.set_max_width((screen.width() - 80.0).min(560.0));
                        ui.label(egui::RichText::new(text).font(bold(14.0)).color(BG));
                    });
            });
        if fade < 1.0 {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_secs_f32((life - 0.2 - t).max(0.02)));
        }
    }
    fn ask(&mut self, what: Ask, text: &str) {
        self.ask = Some(Question {
            what,
            text: text.into(),
            error: None,
            fresh: true,
        });
    }
    fn question(&mut self, ctx: &egui::Context) {
        let Some(mut q) = self.ask.take() else { return };
        let (title, hint) = match &q.what {
            Ask::NewScene(false) => ("New scene", "Scene name"),
            Ask::NewScene(true) => ("Duplicate scene", "Scene name"),
            Ask::RenameScene(_) => ("Rename scene", "Scene name"),
            Ask::RenameSource(_) => ("Rename source", "Source name"),
            Ask::RenameSound(_) => ("Rename sound", "Name"),
            Ask::RenameClip(_) => ("Rename clip", "Clip name"),
            Ask::NewFolder(_) => ("New folder", "Folder name"),
            Ask::RenameFolder(_) => ("Rename folder", "Folder name"),
        };
        let mut done = false;
        let close = dialog(ctx, "ask", title, 360.0, |ui| {
            let r = field(ui, &mut q.text, hint, ui.available_width(), 100);
            if std::mem::take(&mut q.fresh) {
                r.request_focus();
                let mut state = egui::TextEdit::load_state(ctx, r.id).unwrap_or_default();
                let all = egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(q.text.chars().count()),
                );
                state.cursor.set_char_range(Some(all));
                state.store(ctx, r.id);
            }
            if let Some(e) = &q.error {
                ui.label(egui::RichText::new(e).size(13.5).color(DANGER));
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            match dialog_buttons(ui, &[("Cancel", false), ("OK", true)]) {
                Some(0) => return true,
                hit => done = enter || hit.is_some(),
            }
            false
        });
        if done {
            match self.answer(&q.what, q.text.trim(), ctx) {
                Ok(()) => return,
                Err(e) => (q.error, q.fresh) = (Some(e), true),
            }
        }
        if !close {
            self.ask = Some(q);
        }
    }
    fn answer(&mut self, what: &Ask, text: &str, ctx: &egui::Context) -> Result<(), String> {
        match what {
            Ask::NewScene(copy) => self.studio.new_scene(text, *copy)?,
            Ask::RenameScene(k) => self.studio.rename_scene(*k, text)?,
            Ask::RenameSource(k) => {
                if text.is_empty() || text.chars().any(char::is_control) {
                    return Err("Type a name.".into());
                }
                self.studio.mark();
                if let Some(r) = self.studio.row_mut(*k) {
                    r.name = text.into();
                }
                self.studio.touch();
            }
            Ask::RenameSound(id) => self.audio_plan.rename(id, text)?,
            Ask::RenameClip(p) => self.rename_clip(p, text, ctx)?,
            Ask::NewFolder(clips) => {
                let folders = self.folders.as_mut().ok_or("Folders could not be read")?;
                folders.create(text).map_err(|e| e.to_string())?;
                if !clips.is_empty() {
                    self.put_in_folder(clips, Some(text));
                }
                self.library_lens.dirty = true;
            }
            Ask::RenameFolder(old) => {
                let folders = self.folders.as_mut().ok_or("Folders could not be read")?;
                folders.rename(old, text).map_err(|e| e.to_string())?;
                if self.library_lens.active_folder.as_ref() == Some(old) {
                    self.library_lens.active_folder = Some(text.into());
                }
                self.library_lens.dirty = true;
            }
        }
        Ok(())
    }
}

/// "Ctrl+Shift+F7" as it is shown: "Ctrl Shift F7".
fn pretty(keys: &str) -> String {
    keys.replace("Comma", ",")
        .replace("Period", ".")
        .replace('+', " ")
}
/// Puts one file on the clipboard, ready to paste into a chat or folder.
fn copy_file(path: &std::path::Path) -> std::io::Result<()> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr::null_mut};
    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    }
    let path = std::path::absolute(path)?;
    // DROPFILES: offset of the list, a point, two flags; the last one says UTF-16.
    let mut data: Vec<u8> = [20u32, 0, 0, 0, 1]
        .iter()
        .flat_map(|n| n.to_le_bytes())
        .collect();
    let name = path.as_os_str().encode_wide().chain([0, 0]);
    data.extend(name.flat_map(u16::to_le_bytes));
    // SAFETY: the block is moveable, exactly as long as the copied data, and owned
    // by the clipboard once SetClipboardData accepts it.
    unsafe {
        let mem = GlobalAlloc(2, data.len());
        let to = GlobalLock(mem);
        if to.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast(), data.len());
        GlobalUnlock(mem);
        if OpenClipboard(null_mut()) == 0 {
            let e = std::io::Error::last_os_error();
            GlobalFree(mem);
            return Err(e);
        }
        EmptyClipboard();
        let given = !SetClipboardData(15, mem).is_null();
        let e = std::io::Error::last_os_error();
        CloseClipboard();
        if !given {
            GlobalFree(mem);
            return Err(e);
        }
    }
    Ok(())
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if (self.studio.cursor, self.studio.border) != (self.extras.cursor, self.extras.border) {
            (self.studio.cursor, self.studio.border) = (self.extras.cursor, self.extras.border);
            self.studio.changed();
        }
        self.service(!minimized);
        self.studio.remember_audio(&self.audio_plan);
        if self.studio.order != self.library_lens.order as u8 {
            self.studio.order = self.library_lens.order as u8;
            self.studio.touch();
        }
        if !ctx.input(|i| i.pointer.any_down()) {
            self.studio.save_if_needed();
        }
        if self.take_show() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if let Some(r) = ctx
            .input(|i| i.viewport().outer_rect)
            .filter(|_| !minimized && !full && !maximized)
        {
            self.desktop.place = Some(r);
        }
        if self.desktop.exiting && !self.closing {
            self.close_request(ctx, false);
        }
        if self.closing {
            if self.busy_saving() {
                ctx.request_repaint_after(Duration::from_millis(100));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.close_request(ctx, true);
        }
        if minimized {
            self.clip_deck.cancel();
            return;
        }
        if self.games_wanted() {
            ctx.request_repaint_after(Duration::from_secs(2));
        }
        if self.replay_waiting() || self.desktop.hidden.is_some() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if self.studio.recording() {
            // The running time, once a second.
            let part = self.recorded_ms().unwrap_or(0) % 1000;
            ctx.request_repaint_after(Duration::from_millis(1005 - part));
        }
        self.tick_thumbnails(ctx);
        self.window_shortcuts(ctx);
        self.cards_shown = 0;
        let cinema = self.view == View::Editor && self.editor.as_ref().is_some_and(|e| e.full);
        if !cinema {
            egui::TopBottomPanel::top("top")
                .exact_height(44.0)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(BG))
                .show(ctx, |ui| self.top_bar(ui));
            egui::SidePanel::left("rail")
                .exact_width(64.0)
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(BG))
                .show(ctx, |ui| self.rail(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG))
            .show(ctx, |ui| {
                let t = self.entered.elapsed().as_secs_f32() / 0.15;
                if t < 1.0 && self.extras.animations {
                    ui.set_opacity(0.25 + 0.75 * ease(t));
                    ctx.request_repaint();
                }
                match self.view {
                    View::Capture => self.capture(ui),
                    View::Library => self.library(ui),
                    View::Editor => self.edit_page(ui),
                    View::Settings => self.settings_page(ui),
                }
            });
        self.question(ctx);
        self.join_dialog(ctx);
        self.confirm_recycle(ctx);
        self.update_dialog(ctx);
        self.show_toast(ctx);
        #[cfg(feature = "ui-script")]
        ui_script::check_layout(ctx);
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            let files = i.raw.dropped_files.iter();
            files.filter_map(|f| f.path.clone()).collect()
        });
        if !dropped.is_empty() {
            self.add_videos(&dropped);
        }
        if let Some(files) = self.desktop.drag.take() {
            self.drag_out(&files);
        }
        // Last, so the narrow edge wins over anything drawn next to it.
        if !maximized
            && !full
            && !egui::Popup::is_any_open(ctx)
            && let Some((dir, cursor)) = ctx
                .pointer_hover_pos()
                .and_then(|p| resize_edge(ctx.content_rect(), p))
        {
            ctx.set_cursor_icon(cursor);
            if ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
            }
        }
    }
}

impl App {
    /// Waits here until the files are dropped somewhere.
    fn drag_out(&mut self, files: &[PathBuf]) {
        // A test copy gets made-up clicks; a real drag would use the real mouse.
        #[cfg(feature = "ui-script")]
        {
            self.note = Some(format!("Dragging {}", files.len()));
        }
        #[cfg(not(feature = "ui-script"))]
        if let Some(h) = self.hwnd
            && let Err(e) = desktop_shell::drag_files(h, files)
        {
            self.note = Some(format!("Not dragged: {e}"));
        }
    }
    fn open_clip(&mut self, path: &std::path::Path) {
        let result = (|| -> std::io::Result<()> {
            use std::ffi::c_void;
            use std::os::windows::ffi::OsStrExt;
            use std::ptr::null;
            #[link(name = "shell32")]
            unsafe extern "system" {
                fn ShellExecuteW(
                    hwnd: *const c_void,
                    verb: *const u16,
                    file: *const u16,
                    params: *const u16,
                    dir: *const u16,
                    show: i32,
                ) -> isize;
            }
            let folder = self.folder.canonicalize()?;
            if !std::fs::symlink_metadata(path)?.file_type().is_file() {
                return Err(std::io::Error::other(
                    "Clip is missing or not an ordinary file.",
                ));
            }
            let clip = path.canonicalize()?;
            let ours = clip.parent() == Some(folder.as_path())
                && (clip.extension()).is_some_and(|x| x.eq_ignore_ascii_case("mp4"));
            if !ours && !self.is_added(path) {
                return Err(std::io::Error::other("Clip is outside the Library."));
            }
            let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
            let filename: Vec<u16> = clip.as_os_str().encode_wide().chain([0]).collect();
            let code = unsafe {
                ShellExecuteW(null(), verb.as_ptr(), filename.as_ptr(), null(), null(), 1)
            };
            if code <= 32 {
                return Err(std::io::Error::other(format!(
                    "Could not open video: Windows error {code}"
                )));
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.note = Some(e.to_string())
        }
    }
    fn read_added(&mut self) {
        let file = self
            .prefs_path
            .as_ref()
            .map(|p| p.with_file_name("added-videos.txt"));
        (self.added, self.added_error) = match file.map(|f| gallery::Added::load(&f)) {
            None => (None, None),
            Some(Ok(a)) => (Some(a), None),
            Some(Err(e)) => (None, Some(e.to_string())),
        };
    }
    /// True for a video that lives in another folder.
    fn is_added(&self, path: &std::path::Path) -> bool {
        self.added.as_ref().is_some_and(|a| a.has(path))
    }
    fn add_videos(&mut self, paths: &[PathBuf]) {
        let Some(a) = self.added.as_mut() else {
            self.note = Some("Videos could not be added here".into());
            return;
        };
        self.note = Some(match a.add(paths, &self.folder) {
            Ok(0) => "Nothing new to add. MP4, MOV, MKV, WebM and M4V videos work".into(),
            Ok(1) => "Video added. It stays in its own folder".into(),
            Ok(n) => format!("{n} videos added. They stay in their own folders"),
            Err(e) => format!("Videos not added: {e}"),
        });
        self.load();
    }
    fn load(&mut self) {
        // Never sort or search on a hidden Capture frame; only mark cache stale.
        self.library_lens.dirty = true;
        self.desktop.library_stale = false;
        match gallery::scan(&self.folder) {
            Ok(mut list) => {
                bookmarks::home(&self.folder);
                self.library_lens.home = self.folder.clone();
                self.read_added();
                if let Some(a) = &self.added {
                    list.extend(a.clips());
                    list.sort_by(|a, b| b.modified.cmp(&a.modified));
                }
                self.thumbs
                    .retain(|(key, tex)| tex.is_some() && list.iter().any(|c| key.matches(c)));
                self.clips = list;
                self.library_lens.games = games::names(&self.folder);
                let gone = |g: &String| !self.library_lens.games.values().any(|x| x == g);
                if self.library_lens.active_game.as_ref().is_some_and(gone) {
                    self.library_lens.active_game = None;
                    self.library_lens.changed();
                }
                self.library_error = None;
                match gallery::Favorites::load(&self.folder) {
                    Ok(fav) => {
                        self.favorites = Some(fav);
                        self.favorites_error = None;
                    }
                    Err(e) => {
                        self.favorites = None;
                        self.favorites_error = Some(e.to_string());
                        if self.library_lens.favorites_only {
                            self.library_lens.favorites_only = false;
                            self.library_lens.changed();
                        }
                    }
                }
                match gallery::Folders::load(&self.folder) {
                    Ok(fs) => {
                        if self
                            .library_lens
                            .active_folder
                            .as_deref()
                            .is_some_and(|name| !fs.names().iter().any(|x| x == name))
                        {
                            self.library_lens.active_folder = None;
                            self.library_lens.changed();
                        }
                        self.folders = Some(fs);
                        self.folders_error = None;
                    }
                    Err(e) => {
                        self.folders = None;
                        self.folders_error = Some(e.to_string());
                        if self.library_lens.active_folder.take().is_some() {
                            self.library_lens.changed();
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.clips.clear();
                self.thumbs.clear();
                self.favorites = None;
                self.favorites_error = None;
                self.folders = None;
                self.folders_error = None;
                self.library_error = None;
            }
            Err(e) => {
                self.clips.clear();
                self.thumbs.clear();
                self.favorites = None;
                self.favorites_error = None;
                self.folders = None;
                self.folders_error = None;
                self.library_error = Some(e.to_string());
            }
        }
    }
    fn install_save(&mut self, session: CaptureSave) {
        let handler = session.clone();
        self.save_session = Some(session);
        self.shortcut = None; // two at once would switch each other off
        let others = self.extras.keybinds.iter().filter(|(id, _)| Self::global(id));
        let others = others.filter_map(|(_, t)| Binding::parse(t).ok()).collect();
        self.note = match Shortcut::start_with_handler(self.binding, others, move || handler.hotkey_part(part(0))) {
            Ok(h) => {
                self.shortcut = Some(h);
                None
            }
            Err(e) => Some(format!(
                "Shortcut unavailable: {e}. The Save clip button still works."
            )),
        };
    }
    fn pressed(&self, ctx: &egui::Context, id: &str) -> bool {
        let Ok(want) = Binding::parse(self.extras.bind(id)) else {
            return false;
        };
        if self.listening_keybind.is_some()
            || ctx.wants_keyboard_input()
                && ctx
                    .memory(|m| m.focused())
                    .is_some_and(|f| egui::TextEdit::load_state(ctx, f).is_some())
        {
            return false;
        }
        ctx.input_mut(|i| {
            let hit = i.events.iter().position(|e| {
                matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. }
                    if Binding::parse(&key_text(*key, *modifiers)).is_ok_and(|b| b == want))
            });
            hit.map(|n| i.events.remove(n)).is_some()
        })
    }
    fn apply_startup(&mut self) {
        let command = std::env::current_exe().ok().map(|p| {
            let tray = if self.extras.start_minimized {
                " --tray"
            } else {
                ""
            };
            format!("\"{}\"{tray}", p.display())
        });
        let wanted = command.filter(|_| self.extras.start_with_windows);
        match desktop_shell::set_start_with_windows("ReplayClipStudioNative", wanted.as_deref()) {
            Ok(()) => self.save_all_preferences(),
            Err(e) => {
                self.extras.start_with_windows = false;
                self.note = Some(format!("Windows did not accept the startup setting: {e}"));
            }
        }
    }
    fn save_all_preferences(&mut self) {
        let Some(path) = self.prefs_path.clone() else {
            return;
        };
        let prefs_res = (Preferences {
            binding: self.binding,
            video: self.video_options,
        })
        .save(&path);
        let extras_path = studio_extras::StudioExtras::sidecar_path(&path);
        let extras_res = self.extras.save(&extras_path);
        if let Err(e) = prefs_res.and(extras_res) {
            self.note = Some(format!("Settings could not be saved: {e}"));
        }
    }
}

/// Where settings live, and where clips go until a folder is chosen.
#[cfg(not(feature = "package"))]
fn homes() -> (PathBuf, PathBuf) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".native-dev");
    #[cfg(feature = "ui-script")]
    let root = std::env::var_os("REPLAY_STUDIO_HOME").map_or(root, PathBuf::from);
    let clips = root.join("Library");
    (root, clips)
}
#[cfg(feature = "package")]
fn homes() -> (PathBuf, PathBuf) {
    let home = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let beside = || {
        let exe = std::env::current_exe().unwrap_or_default();
        exe.parent().map(PathBuf::from).unwrap_or_default()
    };
    let root = home("LOCALAPPDATA").unwrap_or_else(beside);
    let root = root.join("Replay Clip Studio Native");
    let clips = home("USERPROFILE").map_or_else(|| root.join("Clips"), |p| p.join("Videos"));
    let clips = clips.join("Replay Clip Studio");
    // A failure shows up as "could not be saved" in the window.
    let _ = std::fs::create_dir_all(&root);
    let _ = std::fs::create_dir_all(&clips);
    (root, clips)
}

/// The installer runs the new program for this before it takes the place of the old one.
fn setup_helper() -> Option<i32> {
    use desktop_shell::setup::{Scope, open_copies, take_over};
    let mut args = std::env::args_os().skip(1);
    let what = args.next()?;
    let scope = || {
        if cfg!(feature = "ui-script") {
            Scope::test(std::env::var_os("REPLAY_SETUP_ONLY").expect("a test folder").into())
        } else {
            Scope::person()
        }
    };
    if what == "--setup-running" {
        return Some(open_copies(&scope()).map_or(0, |n| n.min(100) as i32));
    }
    if what == "--setup-replace" {
        let home = PathBuf::from(args.next()?);
        return Some(i32::from(take_over(&home, &scope()).is_err()));
    }
    None
}

fn main() -> eframe::Result {
    // The tray copy starts this program again with --window to show the window.
    if let Some(code) = setup_helper() {
        std::process::exit(code);
    }
    let updated = updater::arrive();
    let is_window = std::env::args_os().nth(1).is_some_and(|a| a == "--window");
    if is_window {
        window_link::join_host();
    }
    let mut args = std::env::args_os().skip(1 + usize::from(is_window));
    let mut first = args.next();
    let start_in_tray = first.as_deref() == Some(std::ffi::OsStr::new("--tray"));
    if start_in_tray {
        first = args.next();
    }
    let library_mode = first.as_deref() == Some(std::ffi::OsStr::new("--library"));
    let capture_mode = first.as_deref() == Some(std::ffi::OsStr::new("--capture"));
    let arg = if library_mode || capture_mode {
        args.next()
    } else {
        first
    };
    let (root, clips) = homes();
    replay_clip_core::trouble::start(
        root.join("problems.txt"),
        if is_window { "window" } else { "tray" },
    );
    if cfg!(feature = "package") && arg.is_none() {
        updater::set_home(root.join("update"));
    }
    let prefs_path = if arg.is_none() {
        Some(root.join("studio-preferences.txt"))
    } else {
        None
    };
    // The person's own files. One that cannot be read is put aside, never overwritten.
    let scenes_path = prefs_path.as_ref().map(|p| p.with_file_name(".replay-studio-scenes-v1.json"));
    let (prefs, mut prefs_note) = match &prefs_path {
        Some(p) => updater::rescue(p, Preferences::read),
        None => (None, None),
    };
    let (extras, extras_note) = match &prefs_path {
        Some(p) => {
            let p = studio_extras::StudioExtras::sidecar_path(p);
            updater::rescue(&p, studio_extras::StudioExtras::load)
        }
        None => (None, None),
    };
    let (prefs, extras) = (prefs.unwrap_or_default(), extras.unwrap_or_default());
    prefs_note = prefs_note.or(extras_note);
    if let Some(p) = scenes_path.as_ref().filter(|_| !is_window) {
        prefs_note = prefs_note.or(updater::rescue(p, live_studio::readable).1);
    }
    let mut prefs = prefs;
    let mut extras = extras;
    if capture_mode {
        if let Ok(output) = std::env::var("REPLAY_STUDIO_OUTPUT") {
            let fields: Vec<_> = output.split(',').collect();
            if let [res, fps, bitrate, seconds] = fields.as_slice()
                && let Some(resolution) =
                    replay_clip_core::live_window::OutputResolution::parse_key(res)
                && let Ok(fps @ (30 | 60)) = fps.parse()
                && let Ok(mbps @ 2..=80) = bitrate.parse()
                && let Ok(duration @ 5..=1800) = seconds.parse()
            {
                extras.resolution = resolution;
                extras.bitrate_mbps = mbps;
                prefs.video.fps = fps;
                prefs.video.replay_ms = duration * 1000;
            }
        }
    }
    let fixture = arg.is_some();
    if fixture {
        extras.clip_sound = false; // tests stay silent
    }
    let folder = arg.map(PathBuf::from).unwrap_or_else(|| {
        extras
            .clip_folder
            .clone()
            .unwrap_or_else(|| clips.clone())
    });
    let provenance_store = if fixture {
        folder.join(".clip-stems")
    } else {
        root.join(".clip-stems")
    };
    // Test launcher may restrict the picker to a unique, known synthetic window.
    let qa_title = args
        .next()
        .and_then(|s| s.into_string().ok())
        .filter(|s| s.starts_with("ReplayGuiFixture-"));
    // A second launch brings the first one forward instead of competing for devices.
    let desktop = !fixture || std::env::var_os("REPLAY_STUDIO_TRAY_TEST").is_some();
    if desktop && !is_window {
        let own_home = cfg!(feature = "ui-script") && std::env::var_os("REPLAY_STUDIO_HOME").is_some();
        let name = if fixture || own_home {
            format!("ReplayClipStudioTest-{}", std::process::id())
        } else {
            "ReplayClipStudioNative".into()
        };
        match desktop_shell::SingleInstance::open(&name) {
            Ok(i) if !i.is_owner() => {
                let _ = i.signal_owner();
                return Ok(());
            }
            Ok(i) => {
                let mut claim = Some(i);
                if updater::prove(updated, || drop(claim.take())) {
                    return Ok(());
                }
                if updater::ready().is_some() {
                    if updater::install(|| drop(claim.take())) {
                        return Ok(());
                    }
                }
                // The installer of a later version ends this copy the proper way.
                let quit = desktop_shell::setup::quit_name(std::process::id());
                let _ = desktop_shell::SingleInstance::open(&quit).and_then(|q| {
                    q.watch(|| {
                        app_desktop::push(app_desktop::Event::Tray(desktop_shell::TrayEvent::Exit))
                    })
                });
                // Another start reaches this copy from here on.
                let _ = claim.unwrap().watch(|| {
                    app_desktop::push(app_desktop::Event::Tray(desktop_shell::TrayEvent::Open))
                });
            }
            Err(e) => trouble::note(&format!("Single instance check failed: {e}")),
        }
    }
    replay_clip_core::tools::prepare();
    let mut studio = live_studio::Studio::new(scenes_path);
    (studio.cursor, studio.border) = (extras.cursor, extras.border);
    studio.use_card(&extras.card);
    let mut app = App {
        view: match capture_mode || (fixture && !library_mode) {
            true => View::Capture,
            false => View::Library,
        },
        entered: Instant::now(),
        folder,
        provenance_store,
        clips: vec![],
        favorites: None,
        favorites_error: None,
        folders: None,
        folders_error: None,
        library_lens: Default::default(),
        library_error: None,
        added: None,
        added_error: None,
        lengths: Default::default(),
        thumbs: Default::default(),
        cards_shown: 0,
        clip_deck: Default::default(),
        extras,
        binding: prefs.binding,
        video_options: prefs.video,
        prefs_path,
        listening_keybind: None,
        note: prefs_note,
        toast: None,
        toast_room: Rect::ZERO,
        ask: None,
        qa_title,
        studio,
        desktop: Default::default(),
        hwnd: None,
        closing: false,
        shortcut: None,
        dispatch: ReplayDispatch::new(wake),
        save_session: None,
        saving: None,
        latest: None,
        audio_plan: AudioPlan::default(),
        last_clip: None,
        marks: vec![],
        rec_clock: None,
        games: Default::default(),
        stage: Default::default(),
        game_art: Default::default(),
        library: Default::default(),
        editor: None,
        settings: Default::default(),
    };
    // The one file may have been moved since it was set to start with Windows.
    if cfg!(feature = "package") && !fixture && !is_window && app.extras.start_with_windows {
        app.apply_startup();
    }
    if !fixture && !is_window {
        // With automatic replay, last time's sound (perhaps a microphone) comes back
        // only when that was switched on as well.
        let own_choice = !app.extras.game_auto || app.extras.game_sound || app.extras.replay_at_start;
        if own_choice && !app.studio.last_audio().is_empty() {
            app.use_last_sound();
        }
        app.desktop.place = (app.studio.window)
            .map(|[x, y, w, h]| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h)));
    }
    #[cfg(feature = "ui-script")]
    if let Ok(n) = std::env::var("REPLAY_STUDIO_FAKE_SOUND") {
        let list = replay_clip_core::audio_devices::list_audio_devices().unwrap_or_default();
        let names = ["Game", "Chat", "Mic", "Music and Discord calls", "Aux", "Stream"];
        for (i, name) in [0, 1, 4, 2, 3, 5].iter().zip(names).take(n.parse().unwrap_or(0)) {
            let _ = app.audio_plan.add(&list[*i], name);
        }
    }
    if !fixture && !app.folder.exists() {
        if let Err(err) = std::fs::create_dir(&app.folder) {
            app.note = Some(format!("Could not create the clip folder: {err}"));
        }
    }
    if let Ok(place) = std::env::var("REPLAY_STUDIO_PLACE") {
        let n: Vec<f32> = place.split(',').filter_map(|v| v.parse().ok()).collect();
        if let [x, y, w, h] = n[..] {
            app.desktop.place = Some(egui::Rect::from_min_size(
                egui::pos2(x, y),
                egui::vec2(w, h),
            ));
        }
    }
    if desktop && !is_window {
        // This copy never opens a window itself, so no graphics driver or font
        // memory stays behind while a game is running.
        app.start_desktop();
        // Not after an update that came by itself: replay was off then.
        if app.extras.replay_at_start && !(updated && start_in_tray) {
            app.games.start_with_pc();
        }
        updater::arrived();
        updater::tidy();
        if updater::enabled() {
            if updated {
                app.note = Some(format!("Updated to {}. See What's new in Settings", updater::version()));
            }
            if let Some(dir) = std::env::current_exe().ok().as_deref().and_then(|p| p.parent()) {
                desktop_shell::set_installed_version(dir, &updater::version());
            }
            if let Some(p) = app.prefs_path.clone() {
                // Read again each time: the window may have changed the setting.
                updater::watch(move || {
                    let p = studio_extras::StudioExtras::sidecar_path(&p);
                    studio_extras::StudioExtras::load(&p).is_ok_and(|e| e.auto_update)
                });
            }
        }
        if !start_in_tray {
            app.run_window();
        }
        while app.wait_in_tray() {
            app.run_window();
        }
        updater::settled(); // closed in the normal way
        if let Some(tray) = app.desktop.restart
            && let Err(e) = updater::relaunch(tray)
        {
            trouble::note(&format!("The app could not start again: {e}"));
        }
        return Ok(());
    }
    app.load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_icon(look::app_icon())
        .with_decorations(false)
        .with_resizable(true)
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([720.0, 550.0]);
    if cfg!(feature = "ui-script") {
        viewport = viewport.with_active(false);
    }
    if let Some(r) = app.desktop.place {
        viewport = viewport.with_position(r.min).with_inner_size(r.size());
    }
    let home = std::rc::Rc::new(std::cell::RefCell::new(None));
    let back = home.clone();
    let opened = Instant::now();
    let ended = eframe::run_native(
        "Replay Clip Studio",
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(move |cc| {
            app.attach(cc);
            Ok(Box::new(app_desktop::Window {
                app: Some(app),
                home: back,
            }))
        }),
    );
    #[cfg(feature = "ui-script")]
    let ended = match std::env::var_os("REPLAY_STUDIO_WINDOW_FAILS") {
        Some(_) => Err(eframe::Error::AppCreation("test".into())),
        None => ended,
    };
    let app = home.borrow_mut().take();
    if let Err(e) = &ended {
        trouble::note(&format!("The window ended after a graphics problem: {e}"));
    }
    if let Some(mut app) = app {
        if ended.is_err() {
            // Replay goes on in the tray copy, which opens a new window, but not over and over.
            let long = Duration::from_secs(if cfg!(feature = "ui-script") { 5 } else { 60 });
            app.desktop.to_tray = true;
            app.desktop.set_show(opened.elapsed() > long);
            app.note = Some("The window had a graphics problem and was opened again".into());
        }
        app.hand_back();
        return Ok(());
    }
    Ok(ended?)
}

#[cfg(test)]
mod library_lens_tests {
    use super::*;
    use std::time::{Duration, SystemTime};
    fn c(name: &str, bytes: u64, time: Option<u64>) -> Clip {
        Clip {
            path: PathBuf::from("not-a-real-library").join(name),
            bytes,
            modified: time.map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
        }
    }
    #[test]
    fn default_is_zero_index_and_edits_reuse_cache_without_probe_or_timer() {
        let clips = (0..10000)
            .map(|i| c(&format!("clip-{i}.mp4"), 200, Some(10000 - i)))
            .collect::<Vec<_>>();
        let mut m = LibraryLens::default();
        assert!(m.refresh(&clips, None, None));
        assert!(m.indices.is_none());
        assert_eq!(m.row(9999), 9999);
        m.query = "999 ".into();
        m.changed();
        assert!(m.refresh(&clips, None, None));
        let count = m.len(clips.len());
        assert_eq!(count, 19);
        for _ in 0..100 {
            assert!(!m.refresh(&clips, None, None));
            assert_eq!(m.len(clips.len()), count);
        }
        m.query = "  ".into();
        m.changed();
        m.refresh(&clips, None, None);
        assert!(m.indices.is_none());
    }
    #[test]
    fn filename_tokens_ignore_parent_and_keep_action_attached_to_sorted_file() {
        let mut clips = vec![
            c("Café Final-2.MP4", 11, Some(40)),
            c("Café Final-1.mp4", 55, Some(30)),
            c("Other.mp4", 55, None),
        ];
        let mut m = LibraryLens::default();
        m.query = " FINAL    café ".into();
        m.order = LibraryOrder::Largest;
        m.changed();
        m.refresh(&clips, None, None);
        assert_eq!(m.len(clips.len()), 2);
        assert_eq!(
            clips[m.row(0)].path.file_name().unwrap(),
            "Café Final-1.mp4"
        );
        m.query = "not-a-real-library".into();
        m.changed();
        m.refresh(&clips, None, None);
        assert_eq!(m.len(clips.len()), 0);
        m.query.clear();
        m.order = LibraryOrder::Oldest;
        m.changed();
        m.refresh(&clips, None, None);
        assert_eq!([m.row(0), m.row(1), m.row(2)], [1, 0, 2]);
        clips.clear();
        m.dirty = true;
        m.refresh(&clips, None, None);
        assert_eq!(m.len(clips.len()), 0);
    }
    #[test]
    fn favorites_filter_only_keeps_starred_clips_and_handles_absent_store() {
        let root = std::env::temp_dir().join(format!(
            "replay-lens-fav-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("alpha.mp4"), b"a").unwrap();
        std::fs::write(root.join("beta.mp4"), b"bb").unwrap();
        let clips = gallery::scan(&root).unwrap();
        let mut fav = gallery::Favorites::load(&root).unwrap();
        fav.set(&clips[1], true).unwrap();

        let mut lens = LibraryLens::default();
        lens.favorites_only = true;
        lens.changed();
        assert!(lens.refresh(&clips, Some(&fav), None));
        assert_eq!(lens.len(clips.len()), 1);
        assert_eq!(clips[lens.row(0)].path, clips[1].path);

        lens.dirty = true;
        lens.refresh(&clips, None, None);
        assert_eq!(lens.len(clips.len()), 0);

        for name in [
            "alpha.mp4",
            "beta.mp4",
            ".replay-stars-v1.txt",
            ".replay-stars-v1.lock",
        ] {
            let _ = std::fs::remove_file(root.join(name));
        }
        let _ = std::fs::remove_dir(&root);
    }
}
