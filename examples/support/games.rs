//! The game chosen at the top left: connecting it, keeping replay on for it, and
//! naming clips after it.
use super::*;
use app_desktop::same_program;
use replay_clip_core::{
    compositor_runtime as rt,
    game_finder::{Finder, Game, known},
};
use serde_json::{Value, json};
use std::path::Path;

const FILE: &str = ".replay-games-v1.json";
const EVERY: Duration = Duration::from_secs(2);
/// A game that restarts within this time just continues.
const CLOSED: Duration = Duration::from_secs(60);
/// Launchers and lobbies come and go faster than this.
const REOPENED: Duration = Duration::from_secs(30);
const TRIES: u32 = 5;
/// After Windows starts, screens, drivers and sound programs come up one by one.
const SOUND_WAIT: Duration = Duration::from_secs(20);
const START_WAIT: Duration = Duration::from_secs(120);

/// Replay that turns itself on: with the PC, or once a lost screen is back.
struct Start {
    since: Instant,
    next: Instant,
    told: bool,
}

#[derive(Default)]
pub(crate) struct Games {
    finder: Finder,
    due: Option<Instant>,
    /// Process of the open game that was already acted on, so stopping by hand is
    /// respected until the game is opened again.
    seen: Option<u32>,
    /// A window must still be there on the next look: start-up pictures are not.
    fresh: Option<usize>,
    /// Whole-screen sources go off once the chosen game is connected.
    swap: bool,
    /// Since when everything being filmed is closed.
    gone: Option<Instant>,
    /// What is being captured right now, for the names of the clips.
    playing: Option<String>,
    was_capturing: bool,
    /// The person, or the switch for their game, wants replay on. Only they end it.
    pub(crate) want: bool,
    /// The person turned replay off. Nothing turns it on again by itself until their game
    /// was really closed, however many windows and processes the game goes through.
    off: bool,
    off_closed: Option<Instant>,
    /// Turned on while the last capture was still being finished.
    after_stop: bool,
    /// Since when it has really been running.
    on_since: Option<Instant>,
    was_on: bool,
    tries: u32,
    retry: Option<Instant>,
    start: Option<Start>,
    /// The game that turned replay on by itself, and since when it is gone.
    auto: Option<(u32, String)>,
    auto_gone: Option<Instant>,
}
impl Games {
    pub(crate) fn carry(&self) -> Value {
        json!({"seen": self.seen, "swap": self.swap, "playing": self.playing,
            "want": self.want, "was_on": self.was_on, "off": self.off,
            "starting": self.start.is_some(), "auto": self.auto})
    }
    pub(crate) fn adopt(&mut self, v: &Value) {
        self.seen = v["seen"].as_u64().map(|n| n as u32);
        self.swap = v["swap"] == true;
        self.playing = v["playing"].as_str().map(str::to_owned);
        self.want = v["want"] == true;
        self.was_on = v["was_on"] == true;
        self.off = v["off"] == true;
        self.auto = serde_json::from_value(v["auto"].clone()).unwrap_or(None);
        self.auto_gone = None;
        self.start = None;
        if v["starting"] == true {
            self.start_with_pc();
        }
        (self.on_since, self.retry, self.gone) = (None, None, None);
    }
    pub(crate) fn start_after_stop(&mut self) {
        self.after_stop = true;
    }
    pub(crate) fn first_try(&mut self) {
        self.tries = 1;
    }
    pub(crate) fn start_with_pc(&mut self) {
        let now = Instant::now();
        self.start = Some(Start { since: now, next: now, told: false });
    }
    pub(crate) fn starting(&self) -> bool {
        self.start.is_some()
    }
    pub(crate) fn off_by_hand(&mut self) {
        self.start = None;
        self.wanted(false);
        self.off = true;
    }
    pub(crate) fn wanted(&mut self, on: bool) {
        self.want = on;
        self.off &= !on;
        (self.after_stop, self.off_closed) = (false, None);
        (self.was_on, self.tries, self.retry, self.on_since) = (false, 0, None, None);
    }
}

// ------------------------------------------------------- names kept beside clips
/// File name of each clip and the game in it. Empty when there is no such file.
pub(crate) fn names(folder: &Path) -> HashMap<String, String> {
    let all = bookmarks::read(folder, FILE).unwrap_or_default();
    all.into_iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?.to_owned())))
        .collect()
}
pub(crate) fn set_name(clip: &Path, game: Option<&str>) -> std::io::Result<()> {
    let (folder, file) = bookmarks::parts(clip)?;
    let mut all = bookmarks::read(&folder, FILE)?;
    match game {
        Some(g) => all.insert(file, json!(g)),
        None if all.remove(&file).is_none() => return Ok(()),
        None => None,
    };
    bookmarks::write(&folder, FILE, all)
}
pub(crate) fn name_of(clip: &Path) -> Option<String> {
    let (folder, file) = bookmarks::parts(clip).ok()?;
    let mut all = bookmarks::read(&folder, FILE).ok()?;
    all.remove(&file)?.as_str().map(str::to_owned)
}

impl App {
    /// The game behind a window, for the names of clips.
    pub(crate) fn game_of(&mut self, pid: u32, title: &str) -> Option<(PathBuf, Game)> {
        let p = window_targets::program_of(pid)?;
        let own = self.extras.games.iter().any(|g| same_program(g, &p));
        let found = self.games.finder.game(&p, title);
        if own {
            let name = found.map_or_else(|| stem(&p), |g| g.name);
            return Some((p, Game { name, sure: true }));
        }
        Some((p, found?))
    }
    pub(crate) fn preset_name(&self) -> Option<String> {
        let p = &self.extras.preset;
        (!p.is_empty()).then(|| match Path::new(p).is_absolute() {
            true => stem(Path::new(p)),
            false => p.clone(),
        })
    }
    /// What the switch shows: on until the person turns it off, off right after.
    pub(crate) fn replay_on(&self) -> bool {
        self.games.want || self.games.starting() || self.studio.replay_runs() && !self.games.off
    }
    pub(crate) fn replay_off(&mut self) {
        self.games.off_by_hand();
        self.studio.stop_replay();
    }
    /// The chosen game is not open yet and replay starts with it.
    pub(crate) fn replay_waiting(&self) -> bool {
        (self.games.want || self.games.starting()) && !self.studio.replaying()
    }
    /// True while it is worth looking for the chosen game.
    pub(crate) fn games_wanted(&self) -> bool {
        self.desktop.enabled
            && (!self.extras.preset.is_empty() || self.extras.any_game || self.active())
            // A test copy only ever looks at its own generated window.
            && (self.prefs_path.is_some() || self.qa_title.is_some())
    }
    /// A game picked at the top left. It connects now, or as soon as it opens.
    pub(crate) fn choose_preset(&mut self, id: String) {
        self.extras.preset = id;
        self.save_all_preferences();
        let Some(name) = self.preset_name() else {
            return;
        };
        self.games.act_again();
        self.use_own();
        self.games.swap = true;
        if let Some(w) = self.find_preset(&live_studio::list_windows(self.qa_title.as_deref())) {
            self.connect_game(&w, &name);
        } else if self.active() {
            self.note = Some(format!("Switches to {name} when it opens"));
        } else {
            self.studio.expect_game(&name);
            self.studio.hide_screens();
        }
        self.studio.preview = true;
    }
    /// One window that is not on the list.
    pub(crate) fn choose_window(&mut self, w: &WindowTarget) {
        match self.studio.set_game(w, &w.title) {
            Ok(()) => {
                self.leave_preset();
                self.studio.hide_screens();
            }
            Err(e) => self.note = Some(format!("That window cannot be captured: {e}")),
        }
    }
    pub(crate) fn choose_screen(&mut self, d: replay_clip_core::display_targets::DisplayTarget) {
        self.leave_preset();
        self.studio.set_screen(d);
    }
    fn leave_preset(&mut self) {
        self.games.swap = false;
        self.studio.preview = true;
        if !self.extras.preset.is_empty() {
            self.extras.preset.clear();
            self.save_all_preferences();
        }
        self.use_own();
    }
    /// Quality and length that are in use now.
    fn own(&self) -> studio_extras::Own {
        studio_extras::Own {
            resolution: self.extras.resolution,
            bitrate_mbps: self.extras.bitrate_mbps,
            fps: self.video_options.fps,
            replay_ms: self.video_options.replay_ms,
        }
    }
    fn set_live(&mut self, o: Option<studio_extras::Own>) {
        if let Some(o) = o {
            (self.extras.resolution, self.extras.bitrate_mbps) = (o.resolution, o.bitrate_mbps);
            (self.video_options.fps, self.video_options.replay_ms) = (o.fps, o.replay_ms);
            self.save_all_preferences();
        }
    }
    /// The game whose settings count.
    pub(crate) fn own_game(&self) -> Option<String> {
        self.games.auto.as_ref().map(|a| a.1.clone()).or_else(|| self.preset_name())
    }
    pub(crate) fn use_own(&mut self) {
        if !self.active() {
            let (game, now) = (self.own_game().unwrap_or_default(), self.own());
            let next = self.extras.change_own(&game, now);
            self.set_live(next);
        }
    }
    pub(crate) fn set_own(&mut self, game: &str, on: bool) {
        let now = self.own();
        let next = self.extras.set_own(game, on, now);
        self.set_live(next);
        self.save_all_preferences();
    }
    /// Any recognised game turns replay on, and the last one that closes ends it.
    fn watch_any(&mut self, list: &[WindowTarget], capturing: bool) {
        let mut open = vec![];
        for w in list.iter().filter(|w| big(w)) {
            if let Some((_, g)) = self.game_of(w.pid, &w.title).filter(|(_, g)| g.sure)
                && !self.extras.skip.contains(&g.name)
            {
                open.push((w.clone(), g.name));
            }
        }
        if self.extras.preset.is_empty() {
            self.games.closed(open.is_empty());
        }
        if let Some((_, name)) = self.games.auto.clone() {
            if let Some((w, _)) = open.iter().find(|o| o.1 == name) {
                self.games.auto_gone = None;
                // It went on in another window.
                if self.studio.game_window().is_some_and(|b| !b.2) {
                    let _ = self.studio.set_game(w, &name);
                }
                return;
            }
            if self.games.auto_gone.get_or_insert_with(Instant::now).elapsed() < CLOSED || self.dispatch.busy() {
                return;
            }
            (self.games.auto, self.games.auto_gone) = (None, None);
            if capturing && self.games.want {
                self.games.wanted(false);
                self.note = Some(format!("{name} closed. Replay is off"));
                self.studio.stop_replay();
            }
            return;
        }
        let Some((w, name)) = open.first().filter(|_| !capturing && !self.games.want && !self.games.off) else {
            return;
        };
        if self.games.fresh.replace(w.hwnd) != Some(w.hwnd) {
            return;
        }
        self.games.fresh = None;
        // A scene that films a whole screen shows the game already.
        if !self.studio.films_a_screen() && let Err(e) = self.studio.set_game(w, name) {
            self.note = Some(format!("{name} could not be captured: {e}"));
            return;
        }
        self.games.auto = Some((w.pid, name.clone()));
        self.games.seen = Some(w.pid);
        self.use_own();
        let quiet = self.audio_plan.sources().is_empty() || self.studio.sound_absent();
        if self.extras.game_sound && quiet {
            self.use_last_sound();
        }
        self.games.wanted(true);
        self.note = self.note.take().or(Some(format!("{name} is open. Replay is on")));
    }
    pub(crate) fn add_game(&mut self, w: &WindowTarget) {
        let Some(p) = window_targets::program_of(w.pid) else {
            self.note = Some("Windows does not say which program that is".into());
            return;
        };
        if !self.extras.games.iter().any(|g| same_program(g, &p)) {
            if self.extras.games.len() >= 64 {
                self.note = Some("The list is full".into());
                return;
            }
            self.extras.games.push(p.clone());
        }
        self.choose_preset(p.to_string_lossy().into_owned());
    }
    pub(crate) fn is_preset(&self, id: &str, w: &WindowTarget) -> bool {
        let Some(p) = window_targets::program_of(w.pid) else {
            return false;
        };
        if Path::new(id).is_absolute() {
            same_program(Path::new(id), &p)
        } else {
            known(&p, &w.title) == Some(id)
        }
    }
    fn find_preset(&self, list: &[WindowTarget]) -> Option<WindowTarget> {
        let id = &self.extras.preset;
        let hit = |w: &&WindowTarget| big(w) && self.is_preset(id, w);
        (!id.is_empty()).then(|| list.iter().find(hit).cloned())?
    }
    fn connect_game(&mut self, w: &WindowTarget, name: &str) {
        if let Err(e) = self.studio.set_game(w, name) {
            self.note = Some(format!("{name} could not be captured: {e}"));
            return;
        }
        if std::mem::take(&mut self.games.swap) {
            self.studio.hide_screens();
        }
        self.games.gone = None;
        if self.games.seen.replace(w.pid) == Some(w.pid) {
            return;
        }
        if (self.extras.game_auto || self.extras.any_game) && !self.games.off && !self.studio.replaying() && !self.games.want {
            if self.extras.game_sound
                && (self.audio_plan.sources().is_empty() || self.studio.sound_absent())
            {
                self.use_last_sound();
            }
            self.games.wanted(true);
            if self.note.is_none() {
                self.note = Some(format!("{name} is open. Replay is on"));
            }
        }
    }
    /// Connects the chosen game, follows it when it swaps windows, and ends a
    /// capture some time after everything in it was closed.
    pub(crate) fn watch_games(&mut self) {
        let capturing = self.active();
        let turned = std::mem::replace(&mut self.games.was_capturing, capturing) != capturing;
        if !turned && self.games.due.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        self.games.due = Some(Instant::now());
        self.note_playing(capturing);
        if !self.games_wanted() || self.studio.stopping() {
            return;
        }
        if let Some(name) = self.preset_name() {
            let list = live_studio::list_windows(self.qa_title.as_deref());
            let found = self.find_preset(&list);
            self.games.closed(found.is_none());
            let bound = self.studio.game_window().filter(|b| b.2);
            // The connected window is fine while it shows, or while nothing better does.
            let shown = |h: usize| list.iter().any(|w| w.hwnd == h && big(w));
            let better = found.filter(|w| match bound {
                Some((_, h, _)) => h != w.hwnd && !shown(h) || self.games.swap,
                // During a capture the game never appears in a scene without a place for it.
                None => !capturing || self.games.swap || self.studio.game_name().is_some(),
            });
            if let Some(w) = better {
                if self.games.fresh.replace(w.hwnd) == Some(w.hwnd) {
                    self.games.fresh = None;
                    self.connect_game(&w, &name);
                }
            } else {
                self.games.fresh = None;
            }
            if self.extras.any_game && !list.iter().any(|w| self.is_preset(&self.extras.preset, w)) {
                self.watch_any(&list, capturing);
            }
        } else if self.extras.any_game {
            let list = live_studio::list_windows(self.qa_title.as_deref());
            self.watch_any(&list, capturing);
        }
        if !capturing || self.studio.films_nothing() || !self.studio.all_closed() {
            self.games.gone = None;
            return;
        }
        let since = *self.games.gone.get_or_insert_with(Instant::now);
        if since.elapsed() < CLOSED && !self.dispatch.busy() {
            return;
        }
        self.games.gone = None;
        self.games.wanted(false);
        if self.extras.preset.is_empty() && self.studio.screen_lost() {
            self.games.start_with_pc(); // back on with exactly that screen
        }
        self.note = Some(match self.studio.recording() {
            true => "What you were recording closed. The recording is saved".into(),
            false => "What you were capturing closed. Replay is off".into(),
        });
        self.studio.stop_capture();
    }
    /// Turns replay on again when it ended without the person asking for that.
    pub(crate) fn keep_replay(&mut self) {
        let g = &mut self.games;
        let status = self.studio.status();
        if status.is_some_and(|s| s.replay == rt::ReplayPhase::Armed) {
            if g.on_since.is_none() {
                g.on_since = Some(Instant::now());
                if g.tries > 0 && g.was_on {
                    self.note = Some("Replay is back on".into());
                }
                (g.was_on, g.retry) = (true, None);
            }
            if g.on_since.is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
                g.tries = 0;
            }
            return;
        }
        if self.studio.replaying() || self.studio.stopping() {
            return;
        }
        g.on_since = None;
        if std::mem::take(&mut g.after_stop) && g.want {
            g.first_try();
            self.start_replay();
            return;
        }
        let g = &mut self.games;
        if !g.want || self.desktop.exiting || self.dispatch.busy() {
            return;
        }
        // Without a game to wait for, a start that never worked is not repeated; the
        // reason is on screen.
        let chosen = !self.extras.preset.is_empty() || self.games.auto.is_some();
        if !chosen && (!self.games.was_on || self.studio.all_closed()) {
            self.games.want = false;
            if self.games.was_on && self.studio.screen_lost() {
                self.games.start_with_pc();
            }
            return;
        }
        if self.studio.all_closed() {
            return; // starts with the game
        }
        let g = &mut self.games;
        if g.tries >= TRIES {
            g.wanted(false);
            let why = self.note.take().map_or(String::new(), |n| format!(". {n}"));
            trouble::note(&format!("Replay stopped and could not be turned on again{why}"));
            self.note = Some(format!("Replay stopped and could not be turned on again{why}"));
            // Nobody sees a note while the window is closed.
            self.desktop.tell("Replay is off", "It stopped and could not be turned on again");
            return;
        }
        let again = g.was_on || g.tries > 0;
        let wait = Duration::from_secs(if again { 1 << g.tries } else { 0 });
        if g.retry.get_or_insert_with(Instant::now).elapsed() < wait {
            return;
        }
        (g.tries, g.retry) = (g.tries + 1, None);
        self.start_replay();
    }
    /// Turns replay on by itself with what was used last. Only exactly the same screens,
    /// windows and devices are connected again; missing ones are waited for.
    pub(crate) fn replay_with_pc(&mut self) {
        let Some(s) = &mut self.games.start else { return };
        if s.next > Instant::now() || self.desktop.exiting || self.studio.stopping() {
            return;
        }
        let waited = s.since.elapsed();
        let late = waited > START_WAIT;
        s.next = Instant::now() + Duration::from_secs(if late { 10 } else { 3 });
        let on = self.studio.status().is_some_and(|s| s.replay == rt::ReplayPhase::Armed);
        let note = self.note.take();
        let none = self.audio_plan.sources().is_empty() && !self.studio.last_audio().is_empty();
        if none || self.studio.sound_absent() {
            self.use_last_sound(); // also joins a replay that already runs
        }
        let quiet = self.studio.sound_absent();
        self.note = note;
        if on {
            if !quiet || late {
                self.games.start = None;
            }
            return;
        }
        if self.studio.replaying() {
            return;
        }
        let game = self.preset_name().is_some();
        if self.studio.all_closed() && !self.studio.films_nothing() {
            self.studio.reconnect(self.qa_title.as_deref());
            self.studio.note = None;
        }
        let missing = !game && self.studio.all_closed();
        if late && !self.games.start.as_ref().is_some_and(|s| s.told) {
            let why = match missing {
                true => "The screen or window you used last is not there".to_owned(),
                false => self.note.clone().unwrap_or("Open the app to see why".into()),
            };
            trouble::note(&format!("Replay did not start by itself: {why}"));
            self.desktop.tell("Replay is not on", &why);
            if let Some(s) = &mut self.games.start {
                s.told = true;
            }
            if !missing {
                self.games.start = None;
                return;
            }
        }
        if missing || quiet && waited < SOUND_WAIT {
            return;
        }
        self.arm_studio();
        if game && self.studio.all_closed() {
            self.games.start = None; // starts with the game
        }
    }
    fn note_playing(&mut self, capturing: bool) {
        if !capturing {
            // Clips can still be on their way to disk.
            let writing = self.studio.stopping() || self.dispatch.busy();
            if !writing && !self.studio.recording() {
                self.games.playing = None;
            }
            return;
        }
        for (pid, title) in self.studio.filmed_windows() {
            if let Some((_, g)) = self.game_of(pid, &title) {
                self.games.playing = Some(g.name);
                return;
            }
        }
        if self.studio.films_a_screen() {
            for w in live_studio::list_windows(self.qa_title.as_deref()) {
                if let Some((_, g)) = self.game_of(w.pid, &w.title).filter(|(_, g)| g.sure) {
                    self.games.playing = Some(g.name);
                    return;
                }
            }
        }
    }
    /// Call before the Library is read again, so the new clip has its name.
    pub(crate) fn name_clip(&mut self, clip: &Path) {
        if let Some(g) = self.games.playing.clone()
            && let Err(e) = set_name(clip, Some(&g))
        {
            self.note = Some(format!("The game's name was not saved: {e}"));
        }
    }
}
impl Games {
    fn closed(&mut self, gone: bool) {
        if !gone || !self.off {
            self.off_closed = None;
        } else if self.off_closed.get_or_insert_with(Instant::now).elapsed() > REOPENED {
            (self.off, self.off_closed) = (false, None);
        }
    }
    /// Looks at the open game once more, after the setting changed.
    pub(crate) fn act_again(&mut self) {
        self.off = false;
        self.seen = None;
        self.due = None;
        wake();
    }
}
fn stem(p: &Path) -> String {
    p.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}
/// Start-up pictures and small tool windows are not the game itself.
fn big(w: &WindowTarget) -> bool {
    window_targets::size(w.hwnd).is_some_and(|(x, y)| x >= 640 && y >= 480)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_clip_keeps_its_game_until_it_is_deleted() {
        let d = std::env::temp_dir().join(format!("replay-game-names-{}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let (a, b) = (d.join("a.mp4"), d.join("b.mp4"));
        for p in [&a, &b] {
            std::fs::write(p, b"x").unwrap();
        }
        set_name(&a, None).unwrap();
        assert!(!d.join(FILE).exists());
        set_name(&a, Some("Fortnite")).unwrap();
        set_name(&b, Some("Roblox")).unwrap();
        assert_eq!(name_of(&a).as_deref(), Some("Fortnite"));
        assert_eq!(names(&d).len(), 2);
        std::fs::remove_file(&a).unwrap();
        set_name(&b, Some("Puck")).unwrap();
        assert_eq!(names(&d), HashMap::from([("b.mp4".into(), "Puck".into())]));
        set_name(&b, None).unwrap();
        assert!(name_of(&b).is_none());
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn a_wish_for_replay_travels_between_the_window_and_the_tray() {
        let g = Games {
            seen: Some(7),
            swap: true,
            playing: Some("Fortnite".into()),
            want: true,
            was_on: true,
            ..Default::default()
        };
        let mut h = Games::default();
        h.adopt(&g.carry());
        assert_eq!((h.seen, h.swap, &h.playing), (g.seen, true, &g.playing));
        assert!(h.want && h.was_on);
        h.wanted(false); // a stop by hand
        assert!(!h.want && !h.was_on && !h.off);
        h.off_by_hand();
        let mut other = Games::default();
        other.adopt(&h.carry());
        assert!(other.off, "the tray copy knows it was turned off by hand");
        other.closed(true);
        assert!(other.off, "a game that only swaps windows");
        other.wanted(true);
        assert!(!other.off);
        h.adopt(&json!({}));
        assert!(h.seen.is_none() && !h.want);
    }
}
