//! Everything the app does that does not need a window: capture status, notices,
//! global shortcuts, the tray and library changes. The window can be unloaded
//! completely while this keeps running.
use super::*;
use desktop_shell::{FolderWatch, Tray, TrayEvent, TrayState};
use replay_clip_core::{
    compositor_runtime::{self as rt, Notice},
    desktop_shell,
    hotkey_set::HotkeySet,
};
use std::{
    collections::{HashSet, VecDeque},
    sync::{Condvar, Mutex},
};

pub(crate) enum Event {
    Key(String, bool),
    Tray(TrayEvent),
    Library,
    /// Videos chosen to be added from other folders.
    Videos(Vec<PathBuf>),
    Recycled(usize, Option<String>),
    Folder(PathBuf),
    Original(bool),
    /// Something finished in the background.
    Said(String),
    /// Clip changed in place: the clip, then where its original is.
    Rewritten(PathBuf, Result<PathBuf, String>),
}
struct Shared {
    window: Option<egui::Context>,
    events: VecDeque<Event>,
    woken: bool,
}
static SHARED: Mutex<Shared> = Mutex::new(Shared {
    window: None,
    events: VecDeque::new(),
    woken: false,
});
static SIGNAL: Condvar = Condvar::new();

/// Safe from any thread, with or without a window.
pub(crate) fn wake() {
    let ctx = {
        let mut s = SHARED.lock().unwrap();
        s.woken = true;
        s.window.clone()
    };
    SIGNAL.notify_all();
    if let Some(ctx) = ctx {
        ctx.request_repaint();
    }
}
pub(crate) fn push(e: Event) {
    let mut s = SHARED.lock().unwrap();
    if s.events.len() < 64 {
        s.events.push_back(e);
    }
    drop(s);
    wake();
}
pub(crate) fn wait(limit: Duration) {
    let s = SHARED.lock().unwrap();
    let (mut s, _) = SIGNAL.wait_timeout_while(s, limit, |s| !s.woken).unwrap();
    s.woken = false;
}

pub(crate) fn next_event() -> Option<Event> {
    SHARED.lock().unwrap().events.pop_front()
}

#[derive(Default)]
pub(crate) struct Desktop {
    /// Off for test folders, so tests never touch the tray or global shortcuts.
    pub(crate) enabled: bool,
    tray: Option<Tray>,
    /// This is the window of a tray copy, which shows the icon.
    pub(crate) hosted: bool,
    /// Files on their way to the Recycle Bin.
    pub(crate) moving: usize,
    keys: Option<HotkeySet>,
    pad: Option<replay_clip_core::pad::PadKey>,
    key_ids: Vec<(String, Binding)>,
    pub(crate) key_error: Option<String>,
    watch: Option<FolderWatch>,
    pub(crate) library_stale: bool,
    pub(crate) to_tray: bool,
    pub(crate) exiting: bool,
    /// Start again after closing, to install an update. True goes back to the tray.
    pub(crate) restart: Option<bool>,
    update_said: bool,
    /// Opening the window looks for an update once, whatever the tray copy did before.
    update_opened: bool,
    /// The version the update window asks about.
    pub(crate) update_ask: Option<String>,
    /// Update as soon as replay is off; the person said so.
    update_wait: bool,
    update_looked: Option<Instant>,
    show: bool,
    pub(crate) place: Option<egui::Rect>,
    /// When the window was last checked for being hidden, and since when it is.
    looked: Option<Instant>,
    pub(crate) hidden: Option<Instant>,
    tools_said: bool,
    /// Library multi-select.
    pub(crate) selecting: bool,
    pub(crate) marked: HashSet<PathBuf>,
    pub(crate) confirm: Vec<PathBuf>,
    /// Clips about to be joined, in order.
    pub(crate) join: Vec<PathBuf>,
    /// Clips being dragged out of the window.
    pub(crate) drag: Option<Vec<PathBuf>>,
    /// Said instead of the usual words when the clip being made is ready.
    pub(crate) made: Option<String>,
}

impl Desktop {
    /// Other windows have hidden this one for a moment, so the preview rests.
    pub(crate) fn covered(&self) -> bool {
        self.hidden.is_some_and(|t| t.elapsed() > Duration::from_secs(2))
    }
    pub(crate) fn release_keys(&mut self) {
        self.keys = None;
        self.pad = None;
        self.key_ids.clear();
    }
    pub(crate) fn has_tray(&self) -> bool {
        self.tray.as_ref().is_some_and(Tray::available)
    }
    pub(crate) fn show_tray(&mut self, s: TrayState) {
        if let Some(t) = &mut self.tray {
            t.update(s);
        }
    }
    pub(crate) fn tell(&self, title: &str, text: &str) {
        if let Some(t) = &self.tray {
            t.tell(title, text);
        }
    }
    pub(crate) fn set_show(&mut self, on: bool) {
        self.show = on;
    }
}

/// The app icon at the size of the tray.
fn tray_picture() -> [u8; 4096] {
    let big = look::app_icon(); // 64 by 64; every 2 by 2 pixels become one
    let mut px = [0; 4096];
    for (i, v) in px.iter_mut().enumerate() {
        let (x, y, c) = (i / 4 % 32 * 2, i / 128 * 2, i % 4);
        let at = |dx, dy| u32::from(big.rgba[((y + dy) * 64 + x + dx) * 4 + c]);
        *v = ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1)) / 4) as u8;
    }
    px
}

impl App {
    /// Tray, folder watch and shortcuts; called once for a normal launch.
    pub(crate) fn start_desktop(&mut self) {
        self.desktop.enabled = true;
        match Tray::start(tray_picture(), |e| push(Event::Tray(e))) {
            Ok(t) => self.desktop.tray = Some(t),
            Err(e) => self.note = Some(format!("Tray icon unavailable: {e}")),
        }
    }
    pub(crate) fn watch_library(&mut self) {
        self.desktop.watch = FolderWatch::start(&self.folder, || push(Event::Library)).ok();
    }
    /// A new window is ready.
    pub(crate) fn attach(&mut self, cc: &eframe::CreationContext<'_>) {
        look::install(&cc.egui_ctx, self.extras.animations);
        #[cfg(feature = "ui-script")]
        ui_script::start(&cc.egui_ctx);
        SHARED.lock().unwrap().window = Some(cc.egui_ctx.clone());
        self.hwnd = cc.window_handle().ok().and_then(|h| match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get() as usize),
            _ => None,
        });
        self.desktop.to_tray = false;
        self.desktop.show = false;
        self.take_over();
        self.library_lens.order = LibraryOrder::from_saved(self.studio.order);
        if self.studio.sound_absent() {
            self.use_last_sound(); // it may have been plugged in since
        }
        if let Some(h) = self.hwnd {
            desktop_shell::bring_on_screen(h); // its monitor may be gone
        }
        self.watch_library();
        if self.view == View::Library {
            self.load();
        }
    }
    /// The window is gone: free pictures, lists and anything tied to it.
    pub(crate) fn detach(&mut self) {
        SHARED.lock().unwrap().window = None;
        self.hwnd = None;
        self.clip_deck.cancel();
        self.editor = None;
        if self.view == View::Editor {
            self.view = View::Library;
        }
        self.thumbs = Default::default();
        self.clips = vec![];
        self.library_lens.dirty = true;
        self.desktop.library_stale = true;
        self.desktop.selecting = false;
        self.desktop.marked.clear();
        self.desktop.confirm.clear();
        self.listening_keybind = None;
        self.ask = None;
        self.stage.popout = None;
        self.latest = None;
        self.studio.drop_texture();
    }
    pub(crate) fn can_hide(&self) -> bool {
        self.extras.close_to_tray
            && !self.desktop.exiting
            && (self.desktop.hosted || self.desktop.has_tray())
    }
    /// Runs without a window. True means open one again, false means exit.
    pub(crate) fn wait_in_tray(&mut self) -> bool {
        let since = Instant::now();
        loop {
            let busy = self.active() || self.dispatch.busy() || self.studio.stopping();
            wait(if self.desktop.exiting {
                Duration::from_millis(100)
            } else if busy {
                Duration::from_secs(1)
            } else if self.games.want || self.games.starting() {
                Duration::from_secs(1)
            } else if self.games_wanted() && (self.extras.game_auto || self.extras.any_game) {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(30)
            });
            self.service(false);
            if !self.desktop.exiting && !self.desktop.show && self.may_update(since) {
                self.desktop.restart = Some(true);
                self.desktop.exiting = true;
                self.retire_capture();
            }
            if self.desktop.exiting {
                if !self.studio.stopping() && !self.dispatch.busy() && self.saving.is_none() {
                    return false;
                }
            } else if std::mem::take(&mut self.desktop.show) {
                return true;
            }
        }
    }
    /// An update waits and nobody would notice a restart: no window for a minute,
    /// nothing recorded or saved, and no replay that waits for its game.
    fn may_update(&self, since: Instant) -> bool {
        let quiet = since.elapsed() > Duration::from_secs(if cfg!(feature = "update-test") { 3 } else { 60 })
            && !self.active()
            && !self.studio.stopping()
            && !self.studio.camera
            && !self.dispatch.busy()
            && self.saving.is_none()
            && self.desktop.moving == 0
            && !self.games.want
            && !self.games.starting(); // an update would forget that replay is wanted
        quiet && self.extras.auto_update && updater::ready().is_some()
    }
    /// Asks once each time the window opens. In the tray it says so once, and only when
    /// replay keeps the update from installing itself.
    fn mention_update(&mut self, visible: bool) {
        if visible && !std::mem::replace(&mut self.desktop.update_opened, true)
            && self.extras.auto_update
            && !self.active()
        {
            updater::check_now(wake);
        }
        let fresh = updater::FRESH.swap(false, std::sync::atomic::Ordering::Relaxed);
        if self.desktop.update_said
            || self.studio.recording()
            || !visible && (!self.active() || SHARED.lock().unwrap().window.is_some())
            || !fresh && (self.desktop.update_looked).is_some_and(|t| t.elapsed() < Duration::from_secs(30))
        {
            return;
        }
        self.desktop.update_looked = Some(Instant::now());
        if let Some(v) = updater::ready() {
            self.desktop.update_said = true;
            if visible {
                self.desktop.update_ask = Some(v);
            } else {
                let title = format!("Version {v} is ready");
                self.desktop.tell(&title, "Open Replay Clip Studio to update. Your settings stay as they are.");
            }
        }
    }
    pub(crate) fn update_dialog(&mut self, ctx: &egui::Context) {
        let Some(v) = self.desktop.update_ask.take() else { return };
        // Never on top of something the person is in the middle of.
        if self.is_covered(ctx) || App::typing(ctx) || self.studio.recording() {
            self.desktop.update_ask = Some(v);
            return;
        }
        let on = self.active() || self.games.want;
        let mut hit = None;
        let close = dialog(ctx, "update", "Update ready", 400.0, |ui| {
            let mut text = format!("Version {v} is downloaded. The app closes and opens again. Your scenes, sources and settings stay as they are.");
            if on {
                text += "\n\nThis turns replay off. Save your clip first if you want to keep the last moments.";
            }
            ui.add(egui::Label::new(egui::RichText::new(text).size(14.0).color(MUTED)).wrap());
            hit = dialog_buttons(ui, &[("Later", false), ("Update now", true)]);
            hit.is_some()
        });
        if hit == Some(1) {
            if on {
                self.stop_capture();
                self.desktop.update_wait = true;
            } else {
                self.update_now();
            }
        } else if !close {
            self.desktop.update_ask = Some(v);
        }
    }
    pub(crate) fn update_now(&mut self) {
        if self.active() || self.games.want {
            self.note = Some("Turn replay and recording off first".into());
        } else if self.saving.is_some() || self.dispatch.busy() || self.desktop.moving > 0 {
            self.note = Some("Wait until your clip is saved, then try again".into());
        } else {
            self.desktop.restart = Some(false);
            self.desktop.exiting = true;
        }
    }
    pub(crate) fn take_show(&mut self) -> bool {
        std::mem::take(&mut self.desktop.show)
    }

    pub(crate) fn service(&mut self, visible: bool) {
        let on_stage = visible && self.view == View::Capture && !self.window_covered();
        self.studio.preview_fps = self.video_options.fps;
        for n in self.studio.service(
            on_stage,
            &self.audio_plan,
            &self.folder,
            &self.provenance_store,
        ) {
            match n {
                Notice::Recorded(p) => {
                    self.note = Some("Recording saved".into());
                    self.desktop.library_stale = true;
                    let marks = std::mem::take(&mut self.marks);
                    if let Err(e) = bookmarks::set(&p, &marks) {
                        self.note = Some(format!("Bookmarks not saved: {e}"));
                    }
                    self.name_clip(&p);
                    self.saved(&p);
                    self.sign("Recording saved");
                }
                Notice::Picture(_) => {
                    self.note = Some("Screenshot saved in your clips folder".into())
                }
                Notice::Problem(e) => {
                    trouble::note(&e);
                    self.note = Some(e);
                }
            }
        }
        if self.save_session.is_some() && !self.studio.replaying() {
            self.disarm_save();
        }
        self.track_recording();
        if let Some(e) = replay_clip_core::tools::problem()
            && !std::mem::replace(&mut self.desktop.tools_said, true)
        {
            trouble::note(&e);
            self.note = Some(e);
        }
        self.watch_games();
        self.keep_replay();
        self.replay_with_pc();
        self.finish_saves();
        loop {
            let Some(e) = next_event() else {
                break;
            };
            self.event(e);
        }
        let listed = match self.view {
            View::Library => true,
            // Latest clips; not while the growing recording keeps changing the folder.
            View::Capture => !self.studio.recording(),
            _ => false,
        };
        // The open clip was deleted or moved outside this app.
        if visible
            && self.desktop.library_stale
            && self.view == View::Editor
            && self.saving.is_none()
            && self.editor.as_ref().is_some_and(|e| !e.path.exists())
        {
            self.leave_editor();
            self.note = Some("That clip is not in its folder any more".into());
        }
        if visible && self.desktop.library_stale && listed {
            self.load();
        }
        if updater::enabled() {
            self.mention_update(visible);
        }
        if self.desktop.update_wait
            && !self.active()
            && !self.studio.stopping()
            && self.saving.is_none()
            && !self.dispatch.busy()
        {
            self.desktop.update_wait = false;
            self.update_now();
        }
        self.sync_shortcuts();
        self.sync_pad();
        AFTER.store(self.extras.after_s * 1000, std::sync::atomic::Ordering::Relaxed);
        FRESH.store(self.extras.fresh, std::sync::atomic::Ordering::Relaxed);
        updater::BUSY.store(self.active(), std::sync::atomic::Ordering::Relaxed);
        let state = TrayState {
            ready: self.save_session.is_some() && self.can_save_now(),
            capturing: self.active() && !self.studio.stopping(),
            recording: self.studio.recording(),
        };
        self.report(state);
        self.desktop.show_tray(state);
        if !visible {
            self.studio.save_if_needed();
        }
    }
    pub(crate) fn disarm_save(&mut self) {
        if let Some(s) = self.save_session.take() {
            s.disarm();
        }
        self.shortcut.take();
    }
    fn saved(&mut self, clip: &std::path::Path) {
        self.desktop.library_stale = true;
        if self.extras.clip_sound && self.desktop.enabled {
            desktop_shell::play_clip_sound(&self.extras.clip_tone);
        }
        self.keep_to_limit(clip);
    }
    /// A short sign over the game, when the person wants one.
    pub(crate) fn sign(&self, text: &str) {
        if self.extras.sign.is_empty() || !self.desktop.enabled {
            return;
        }
        #[cfg(feature = "ui-script")]
        if std::env::var_os("REPLAY_STUDIO_SIGN_SEEN").is_some() {
            desktop_shell::sign::IN_RECORDINGS.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let on = self.studio.filmed_place();
        let logo = look::app_icon().rgba.clone();
        desktop_shell::sign::show(text, &self.extras.sign, on, logo, self.extras.animations);
    }
    /// Oldest clips go to the Recycle Bin once the folder is over its limit.
    fn keep_to_limit(&mut self, newest: &std::path::Path) {
        let max = u64::from(self.extras.limit_gb) * 1_000_000_000;
        if max == 0 || !self.desktop.enabled || self.desktop.moving > 0 {
            return;
        }
        // Without a readable list of favorites nothing may be removed.
        let (Ok(list), Ok(fav)) = (
            gallery::scan(&self.folder),
            gallery::Favorites::load(&self.folder),
        ) else {
            return;
        };
        let open = self.editor.as_ref().map(|e| e.path.clone());
        let gone = over_limit(&list, max, |c| {
            fav.contains(c) || c.path == newest || Some(&c.path) == open.as_ref()
        });
        let items: Vec<_> = gone
            .iter()
            .filter_map(|p| desktop_shell::RecycleItem::new(p).ok())
            .collect();
        if !items.is_empty() {
            self.desktop.moving += 1;
            desktop_shell::recycle(items, |n, e| push(Event::Recycled(n, e)));
        }
    }
    /// What was kept to move the sources of a clip follows the clip to the Recycle Bin.
    fn sweep_parts(&self) {
        let folder = self.folder.clone();
        std::thread::spawn(move || {
            let gone = replay_clip_core::clip_layers::left_over(&folder);
            let items: Vec<_> =
                gone.iter().filter_map(|p| desktop_shell::RecycleItem::new(p).ok()).collect();
            if !items.is_empty() {
                desktop_shell::recycle(items, |_, _| ());
            }
        });
    }
    /// How far a running recording is, exact between the once-a-second reports.
    fn track_recording(&mut self) {
        let now = self
            .studio
            .status()
            .filter(|s| s.recording != rt::RecordingPhase::Idle);
        let ms = now.map(|s| s.stats.recorded_ms);
        match (ms, self.rec_clock) {
            (None, _) => self.rec_clock = None,
            (Some(ms), Some((_, was))) if ms == was => (),
            (Some(ms), _) => self.rec_clock = Some((Instant::now(), ms)),
        }
    }
    pub(crate) fn recorded_ms(&self) -> Option<u64> {
        let (t, ms) = self.rec_clock?;
        let since = if ms == 0 {
            0
        } else {
            t.elapsed().as_millis().min(1500) as u64
        };
        Some(ms + since)
    }
    pub(crate) fn bookmark(&mut self) {
        match self.recorded_ms().filter(|_| self.studio.recording()) {
            Some(ms) if self.marks.len() < 200 => {
                self.marks.push(ms);
                self.note = Some(format!("Bookmark at {}", look::clock(ms)));
            }
            Some(_) => self.note = Some("This recording has 200 bookmarks already".into()),
            None => self.note = Some("Bookmarks work while you are recording".into()),
        }
    }
    pub(crate) fn screenshot(&mut self, source: Option<u64>) {
        let now = std::time::SystemTime::now();
        let (d, t) = (
            desktop_shell::local_date(now),
            desktop_shell::local_time(now),
        );
        let (Some(d), Some(t)) = (d, t) else { return };
        let name = format!(
            "Screenshot {:04}-{:02}-{:02} {:02}-{:02}-{:02}",
            d.0, d.1, d.2, t.0, t.1, t.2
        );
        let mut file = format!("{name}.png");
        let mut n = 2;
        while self.folder.join(&file).exists() {
            file = format!("{name} {n}.png");
            n += 1;
        }
        self.studio.screenshot(file, source);
    }
    fn finish_saves(&mut self) {
        for result in self.dispatch.drain() {
            self.note = Some(match result {
                Ok(report) => {
                    self.name_clip(&report.path);
                    self.last_clip = Some(report.path.clone());
                    if SHARED.lock().unwrap().window.is_some() {
                        self.load();
                        self.latest = Some((report.path.clone(), Instant::now()));
                    }
                    self.saved(&report.path);
                    self.sign("Clip saved");
                    match report.warnings.is_empty() {
                        true => "Clip saved".into(),
                        false => format!("Clip saved. {}", report.warnings.join(". ")),
                    }
                }
                Err(e) => {
                    trouble::note(&format!("Clip not saved: {e}"));
                    self.sign("Clip not saved");
                    // Nobody sees a note while the window is closed.
                    self.desktop.tell("Clip not saved", &e.to_string());
                    format!("Clip not saved: {e}")
                }
            });
        }
        if let Some(rx) = &self.saving {
            match rx.try_recv() {
                Ok(result) => {
                    self.saving = None;
                    let made = self.desktop.made.take();
                    self.note = Some(match result {
                        Ok(_) => {
                            self.desktop.library_stale = true;
                            made.unwrap_or("Saved to your Library".into())
                        }
                        Err(e) => {
                            trouble::note(&format!("Save failed: {e}"));
                            format!("Save failed: {e}")
                        }
                    });
                }
                // An in-place change reports through its own event instead.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.saving = None;
                    let done = |e: &Event| matches!(e, Event::Rewritten(..));
                    if !SHARED.lock().unwrap().events.iter().any(done) {
                        self.note = Some("Save worker stopped.".into());
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => (),
            }
        }
    }
    pub(crate) fn event(&mut self, e: Event) {
        match e {
            Event::Library => self.desktop.library_stale = true,
            Event::Videos(all) => self.add_videos(&all),
            Event::Recycled(n, problem) => {
                self.desktop.moving = self.desktop.moving.saturating_sub(1);
                self.sweep_parts();
                self.desktop.library_stale = true;
                self.note = Some(match problem {
                    Some(e) => format!("{n} moved to the Recycle Bin. {e}"),
                    None if n == 1 => "Clip moved to the Recycle Bin.".into(),
                    None => format!("{n} clips moved to the Recycle Bin."),
                });
            }
            Event::Said(text) => self.note = Some(text),
            Event::Original(moved) => {
                self.desktop.moving = self.desktop.moving.saturating_sub(1);
                self.sweep_parts();
                self.desktop.library_stale = true;
                self.note = Some(
                    if moved {
                        "Clip changed. The original is in the Recycle Bin."
                    } else {
                        "Clip changed. The original is still next to it in the Library."
                    }
                    .into(),
                );
            }
            Event::Folder(p) => {
                if self.active() || self.saving.is_some() || self.dispatch.busy() {
                    self.note = Some("Stop capture before changing the clip folder.".into());
                    return;
                }
                self.studio.shut_down(); // a preview holds the old folder
                self.folder = p.clone();
                self.extras.clip_folder = Some(p);
                self.desktop.marked.clear();
                self.watch_library();
                self.load();
                self.save_all_preferences();
            }
            Event::Rewritten(clip, result) => {
                self.saving = None;
                self.finish_rewrite(clip, result);
            }
            Event::Tray(TrayEvent::Open) => self.desktop.show = true,
            Event::Tray(TrayEvent::Save) => self.save_clip(),
            Event::Tray(TrayEvent::Stop) => self.stop_capture(),
            Event::Tray(TrayEvent::Exit) => {
                self.desktop.exiting = true;
                if SHARED.lock().unwrap().window.is_none() {
                    self.retire_capture();
                }
            }
            Event::Key(id, down) => self.action(&id, down),
        }
    }
    /// True once another window, such as a full-screen game, has hidden this one for
    /// a moment. The preview then costs nothing.
    fn window_covered(&mut self) -> bool {
        let Some(h) = self.hwnd.filter(|_| {
            !cfg!(feature = "ui-script") || std::env::var_os("REPLAY_STUDIO_COVER").is_some()
        }) else {
            return false;
        };
        if self.desktop.looked.is_none_or(|t| t.elapsed() > Duration::from_millis(400)) {
            self.desktop.looked = Some(Instant::now());
            match window_targets::covered(h) {
                true => _ = self.desktop.hidden.get_or_insert_with(Instant::now),
                false => self.desktop.hidden = None,
            }
        }
        self.desktop.covered()
    }
    pub(crate) fn stop_capture(&mut self) {
        self.games.off_by_hand();
        self.studio.stop_capture();
    }
    /// Ends capture and lets go of every source and device.
    pub(crate) fn retire_capture(&mut self) {
        self.disarm_save();
        self.games.wanted(false);
        self.studio.preview = false;
        self.studio.shut_down();
    }
    pub(crate) fn active(&self) -> bool {
        self.studio.capturing()
    }
    fn action(&mut self, id: &str, down: bool) {
        use audio_devices::AudioFlow::Capture;
        if id == "audio:ptt" {
            self.mute(|s| s.selection.device.flow == Capture, !down);
            return;
        }
        if !down {
            return;
        }
        match id {
            "action:arm" if !self.replay_on() => self.arm_studio(),
            "action:save" => self.save_clip(),
            "action:undo_clip" => self.take_back(),
            "action:stop" => self.stop_capture(),
            "action:record" => self.toggle_recording(),
            "action:bookmark" => self.bookmark(),
            "action:screenshot" => self.screenshot(None),
            // The first time it is added in the window, where it is explained.
            "action:camera" if desktop_shell::camera::installed().is_some() => self.toggle_camera(),
            "audio:mic" => {
                let on = self
                    .audio_plan
                    .sources()
                    .iter()
                    .any(|s| s.selection.device.flow == Capture && !s.muted);
                self.mute(|s| s.selection.device.flow == Capture, on);
            }
            "action:mute_all" => {
                let on = self.audio_plan.sources().iter().any(|s| !s.muted);
                self.mute(|_| true, on);
            }
            _ => {
                if let Some(n) = id.strip_prefix("save:").and_then(|n| n.parse().ok()) {
                    self.save_last(n);
                }
                if let Some(k) = id.strip_prefix("scene:").and_then(|k| k.parse().ok()) {
                    self.studio.switch_to(k);
                }
            }
        }
    }
    fn mute(&mut self, which: impl Fn(&audio_plan::PlannedSource) -> bool, muted: bool) {
        for s in self.audio_plan.sources().to_vec() {
            if which(&s) {
                let _ = self.audio_plan.set_muted(&s.selection.device.id, muted);
            }
        }
    }
    fn profile(&self) -> std::io::Result<rt::Profile> {
        let mut p = rt::profile(
            self.video_options,
            self.extras.encode_target(),
            &self.extras.encoder,
        )?;
        p.on_drive = self.on_drive();
        p.parts = self.extras.apart;
        Ok(p)
    }
    /// Longer replays always wait on the drive; nobody has that much memory to spare.
    pub(crate) fn on_drive(&self) -> bool {
        self.extras.drive || self.video_options.replay_ms > 60_000
    }
    /// The person asked for replay. With their game closed it starts with the game.
    pub(crate) fn arm_studio(&mut self) {
        self.games.wanted(true);
        self.use_own();
        if let Some(name) = self.preset_name() {
            self.games.act_again();
            if self.studio.all_closed() {
                self.note = Some(format!("Replay starts when {name} opens"));
                return;
            }
        }
        self.connect_saved();
        self.games.first_try();
        self.start_replay();
    }
    /// Turning capture on by hand also connects what this scene had last time, but only
    /// exactly the same screen, window or camera.
    fn connect_saved(&mut self) {
        if self.extras.preset.is_empty() && self.studio.all_closed() && !self.studio.films_nothing() {
            self.studio.reconnect(self.qa_title.as_deref());
        }
    }
    pub(crate) fn start_replay(&mut self) {
        if self.studio.stopping() {
            self.games.start_after_stop(); // as soon as the last capture is finished
            return;
        }
        let made = self.profile().and_then(|p| {
            self.studio.arm(
                p,
                &self.audio_plan,
                &self.folder,
                &self.provenance_store,
                &self.dispatch,
            )
        });
        match made {
            Ok(s) => self.install_save(s),
            Err(e) => {
                if self.extras.preset.is_empty() {
                    self.games.want = false;
                }
                trouble::note(&format!("Replay not started: {e}"));
                self.note = Some(format!("Replay not started: {e}"));
            }
        }
    }
    pub(crate) fn toggle_recording(&mut self) {
        if self.studio.recording() {
            self.studio.stop_recording();
            return;
        }
        self.connect_saved();
        self.use_own();
        let made = self.profile().and_then(|mut p| {
            p.with_replay = self.extras.lead;
            self.studio
                .record(p, &self.audio_plan, &self.folder, &self.provenance_store)
        });
        self.note = made.err().map(|e| format!("Recording not started: {e}"));
    }
    pub(crate) fn can_save_now(&self) -> bool {
        self.studio.status().is_some_and(|s| s.can_save)
    }

    /// Actions that also work while another program is in front.
    pub(crate) fn global(id: &str) -> bool {
        matches!(
            id,
            "action:arm"
                | "action:stop"
                | "action:record"
                | "action:bookmark"
                | "action:screenshot"
                | "action:camera"
                | "audio:mic"
                | "action:mute_all"
                | "audio:ptt"
                | "action:undo_clip"
        ) || id.starts_with("scene:")
            || id.starts_with("save:")
    }
    /// Controllers are only looked at while there is something to save.
    fn sync_pad(&mut self) {
        let want = match self.desktop.enabled && self.save_session.is_some() {
            true => self.extras.pad.as_str(),
            false => "",
        };
        if self.desktop.pad.as_ref().map_or("", |p| p.combo()) == want {
            return;
        }
        self.desktop.pad = None;
        if !want.is_empty() {
            let press = || push(Event::Key("action:save".into(), true));
            match replay_clip_core::pad::PadKey::start(want, press) {
                Ok(p) => self.desktop.pad = Some(p),
                Err(e) => self.note = Some(format!("The controller cannot be used: {e}")),
            }
        }
    }
    /// The clip that was just saved goes to the Recycle Bin.
    fn take_back(&mut self) {
        let clip = self.last_clip.take().filter(|p| p.exists() && p.parent() == Some(&self.folder));
        let Some(item) = clip.as_ref().and_then(|p| desktop_shell::RecycleItem::new(p).ok()) else {
            self.note = Some("There is no new clip to delete".into());
            return;
        };
        self.clip_deck.cancel();
        if self.editor.as_ref().is_some_and(|e| Some(&e.path) == clip.as_ref()) {
            self.leave_editor();
        }
        self.desktop.moving += 1;
        desktop_shell::recycle(vec![item], |n, e| push(Event::Recycled(n, e)));
    }
    fn sync_shortcuts(&mut self) {
        if !self.desktop.enabled {
            return;
        }
        let mut want = vec![];
        // Release every key while a new one is being chosen.
        if self.listening_keybind.is_none() {
            for (id, text) in &self.extras.keybinds {
                let live = id
                    .strip_prefix("scene:")
                    .is_none_or(|k| self.studio.scenes.iter().any(|s| s.key.to_string() == k));
                if Self::global(id)
                    && live
                    && let Ok(b) = Binding::parse(text)
                    && b != self.binding
                {
                    want.push((id.clone(), b));
                }
            }
        }
        if want == self.desktop.key_ids {
            return;
        }
        self.desktop.keys = None;
        self.desktop.key_error = None;
        self.desktop.key_ids = want.clone();
        if want.is_empty() {
            return;
        }
        let ids: Vec<_> = want.iter().map(|(id, _)| id.clone()).collect();
        let keys = want.iter().map(|(id, b)| (*b, id == "audio:ptt")).collect();
        match HotkeySet::start(keys, move |i, down| push(Event::Key(ids[i].clone(), down))) {
            Ok((set, errors)) => {
                self.desktop.keys = Some(set);
                if !errors.is_empty() {
                    let list: Vec<_> = errors
                        .iter()
                        .map(|(i, e)| format!("{}: {e}", want[*i].1.text()))
                        .collect();
                    self.desktop.key_error = Some(list.join("; "));
                }
            }
            Err(e) => self.desktop.key_error = Some(e.to_string()),
        }
    }

    // ----------------------------------------------------- Library actions
    /// Replaces the clip with the edited one, in the background.
    pub(crate) fn rewrite(&mut self, clip: PathBuf, what: clip_edit::Rewrite) {
        let Some(permit) = self.dispatch.reserve_external() else {
            self.note = Some("Another clip save is in progress.".into());
            return;
        };
        // Blocks a second edit and closing until the result arrives.
        let (hold, wait) = std::sync::mpsc::channel();
        self.saving = Some(wait);
        self.note = Some("Changing this clip.".into());
        let store = self.provenance_store.clone();
        std::thread::spawn(move || {
            let _permit = permit;
            let r = clip_edit::rewrite_clip(&clip, &store, &what).map_err(|e| e.to_string());
            push(Event::Rewritten(clip, r));
            // The event is queued before this channel closes.
            drop(hold);
        });
    }
    fn finish_rewrite(&mut self, clip: PathBuf, result: Result<PathBuf, String>) {
        let original = match result {
            Ok(p) => p,
            Err(e) => {
                self.note = Some(format!("Clip not changed: {e}"));
                return;
            }
        };
        // Stars and folders belong to the exact file, so carry them over.
        let old = self.clips.iter().find(|c| c.path == clip);
        let starred = old.is_some_and(|c| self.favorites.as_ref().is_some_and(|f| f.contains(c)));
        let folder = old.and_then(|c| self.folders.as_ref()?.folder_of(c).map(str::to_owned));
        self.load();
        if let Some(new) = self.clips.iter().find(|c| c.path == clip) {
            if starred && let Some(f) = &mut self.favorites {
                let _ = f.set(new, true);
            }
            if let (Some(name), Some(f)) = (folder, &mut self.folders) {
                let _ = f.assign(new, Some(&name));
            }
            self.library_lens.dirty = true;
        }
        let open = SHARED.lock().unwrap().window.clone();
        if let (Some(ctx), true) = (open, self.editor.as_ref().is_some_and(|e| e.path == clip)) {
            self.start_editor(clip, &ctx);
        }
        self.note = Some("Clip changed.".into());
        if self.desktop.enabled
            && let Ok(item) = desktop_shell::RecycleItem::new(&original)
        {
            self.desktop.moving += 1;
            desktop_shell::recycle(vec![item], |n, e| {
                push(Event::Original(n == 1 && e.is_none()))
            });
        }
    }
    /// Back to the Library because the clip is going away.
    fn leave_editor(&mut self) {
        let window = SHARED.lock().unwrap().window.clone();
        if let (Some(ctx), true) = (window, self.editor.as_ref().is_some_and(|e| e.full)) {
            self.set_full(&ctx, false);
        }
        self.go(View::Library);
    }
    pub(crate) fn recycle_marked(&mut self) {
        let mut items = vec![];
        for p in std::mem::take(&mut self.desktop.confirm) {
            // Only clips the Library itself lists, never an arbitrary path.
            if !self.clips.iter().any(|c| c.path == p) {
                continue;
            }
            match desktop_shell::RecycleItem::new(&p) {
                Ok(i) => items.push(i),
                Err(e) => {
                    self.note = Some(format!("Nothing was moved: {e}"));
                    return;
                }
            }
        }
        self.clip_deck.cancel();
        self.desktop.marked.clear();
        self.desktop.selecting = false;
        // Its editor closes first, which also lets go of the file.
        if self.editor.as_ref().is_some_and(|e| items.iter().any(|i| i.path() == e.path)) {
            self.leave_editor();
        }
        if !items.is_empty() {
            self.note = Some("Moving to the Recycle Bin.".into());
            self.desktop.moving += 1;
            desktop_shell::recycle(items, |n, e| push(Event::Recycled(n, e)));
        }
    }
    pub(crate) fn confirm_recycle(&mut self, ctx: &egui::Context) {
        if self.desktop.confirm.is_empty() {
            return;
        }
        let n = self.desktop.confirm.len();
        let title = match n {
            1 => "Delete this clip?".to_owned(),
            _ => format!("Delete {n} clips?"),
        };
        let mut yes = false;
        let close = look::dialog(ctx, "recycle_confirmation", &title, 380.0, |ui| {
            for p in self.desktop.confirm.iter().take(5) {
                let name = p.file_stem().unwrap_or_default().to_string_lossy();
                look::note(ui, &name);
            }
            if n > 5 {
                look::note(ui, &format!("and {} more", n - 5));
            }
            if self.desktop.confirm.iter().any(|p| self.is_added(p)) {
                look::note(
                    ui,
                    "This removes the video itself from its own folder. To keep it there, right-click it and choose Take out of the Library.",
                );
            }
            let them = if n == 1 { "it" } else { "them" };
            ui.label(format!("You can get {them} back from the Recycle Bin."));
            match look::dialog_buttons(ui, &[("Cancel", false), ("Delete", true)]) {
                Some(1) => {
                    yes = true;
                    true
                }
                hit => hit.is_some(),
            }
        });
        if yes {
            self.recycle_marked();
        } else if close {
            self.desktop.confirm.clear();
        }
    }
}

/// Which clips to remove, oldest first, so the rest fit in `max` bytes.
fn over_limit(newest_first: &[Clip], max: u64, keep: impl Fn(&Clip) -> bool) -> Vec<PathBuf> {
    // With what is kept to move its sources, which goes when the clip goes.
    let size = |c: &Clip| c.bytes + replay_clip_core::clip_layers::parts_bytes(&c.path);
    let mut total: u64 = newest_first.iter().map(size).sum();
    let mut gone = vec![];
    for c in newest_first.iter().rev() {
        if total <= max {
            break;
        }
        if !keep(c) {
            total = total.saturating_sub(size(c));
            gone.push(c.path.clone());
        }
    }
    gone
}
pub(crate) fn same_program(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_storage_limit_takes_the_oldest_and_never_a_favorite() {
        let c = |n: &str| Clip {
            path: n.into(),
            bytes: 40,
            modified: None,
        };
        let list = [c("new"), c("mid"), c("star"), c("old")];
        let star = |c: &Clip| c.path.as_os_str() == "star";
        assert!(over_limit(&list, 160, star).is_empty());
        assert_eq!(over_limit(&list, 159, star), [PathBuf::from("old")]);
        assert_eq!(
            over_limit(&list, 100, star),
            ["old", "mid"].map(PathBuf::from)
        );
        assert_eq!(over_limit(&list, 0, star).len(), 3);
    }
}

/// Keeps `App` alive when the window closes.
pub(crate) struct Window {
    pub(crate) app: Option<App>,
    pub(crate) home: std::rc::Rc<std::cell::RefCell<Option<App>>>,
}
impl eframe::App for Window {
    #[cfg(feature = "ui-script")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        ui_script::feed(ctx, raw);
    }
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(app) = &mut self.app {
            app.update(ctx, frame);
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        if let Some(mut app) = self.app.take() {
            app.detach();
            *self.home.borrow_mut() = Some(app);
        }
    }
}
