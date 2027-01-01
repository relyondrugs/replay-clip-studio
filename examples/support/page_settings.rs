//! Settings: every option, saved the moment it changes.
use super::*;
use replay_clip_core::live_window::OutputResolution;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Tab {
    #[default]
    General,
    Recording,
    Sound,
    Preview,
    Shortcuts,
}
#[derive(Default)]
pub(crate) struct Panel {
    tab: Tab,
    query: String,
    group: Option<&'static str>,
    top: bool,
    news: bool,
    waiting: Option<String>,
    looked: Option<Instant>,
    /// The text of a problem report while its window is open.
    report: Option<String>,
}
impl Panel {
    pub(crate) fn open(&mut self, tab: Tab) {
        self.tab = tab;
        self.top = true;
    }
}
const ISSUES: &str = "https://github.com/relyondrugs/replay-clip-studio/issues/new";
pub(crate) fn size_name(r: OutputResolution) -> &'static str {
    match r {
        OutputResolution::Native => "Native",
        OutputResolution::P720 => "720p",
        OutputResolution::P1080 => "1080p",
        OutputResolution::P1440 => "1440p",
        OutputResolution::P2160 => "4K",
    }
}
/// The replay kept in memory: video at this bitrate plus one second of room, and
/// about 0.2 Mbps for every sound track and the mix.
fn replay_mb(mbps: u32, seconds: u32, tracks: usize) -> u32 {
    let sound = if tracks == 0 {
        0.0
    } else {
        0.2 * (tracks + 1) as f64
    };
    ((f64::from(mbps) + sound) * f64::from(seconds + 1) / 8.0).round() as u32
}

/// Room on the drive that holds temporary files.
fn free_gb() -> f64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, all: *mut u64, total: *mut u64) -> i32;
    }
    use std::os::windows::ffi::OsStrExt;
    let dir: Vec<u16> = std::env::temp_dir().as_os_str().encode_wide().chain([0]).collect();
    let mut n = 0;
    let none = std::ptr::null_mut();
    // SAFETY: the path ends with a zero and the number is ours.
    unsafe { GetDiskFreeSpaceExW(dir.as_ptr(), &mut n, none, none) };
    n as f64 / 1e9
}

const REPLAY: &str = "Replay";
const EDITOR: &str = "Editor";
const SHORTCUTS: [(&str, &str, &str); 34] = [
    (REPLAY, "action:save", "Save clip"),
    (REPLAY, "save:15", "Save only the last 15 seconds"),
    (REPLAY, "save:30", "Save only the last 30 seconds"),
    (REPLAY, "save:60", "Save only the last minute"),
    (REPLAY, "save:120", "Save only the last 2 minutes"),
    (REPLAY, "save:300", "Save only the last 5 minutes"),
    (REPLAY, "action:undo_clip", "Delete the clip I just saved"),
    (REPLAY, "action:arm", "Start replay"),
    (REPLAY, "action:stop", "Stop capture"),
    (REPLAY, "action:record", "Start or stop recording"),
    (REPLAY, "action:toggle_preview", "Turn preview on or off"),
    (
        REPLAY,
        "action:bookmark",
        "Bookmark this moment in a recording",
    ),
    (REPLAY, "action:screenshot", "Take a screenshot"),
    (REPLAY, "action:camera", "Start or stop the virtual camera"),
    ("Sound", "audio:mic", "Mute or unmute microphone"),
    ("Sound", "action:mute_all", "Mute or unmute all sound"),
    ("Sound", "audio:ptt", "Push to talk (hold)"),
    ("Sources", "src:eye", "Show or hide source"),
    ("Sources", "src:lock", "Lock or unlock source"),
    ("Sources", "src:fit", "Fit source to screen"),
    ("Sources", "src:reset", "Reset position and crop"),
    ("Sources", "src:stretch", "Stretch source to screen"),
    ("Sources", "src:center", "Center source"),
    ("Sources", "src:edit", "Edit position and size"),
    (EDITOR, "ed:play", "Play or pause"),
    (EDITOR, "ed:in", "Start here"),
    (EDITOR, "ed:out", "End here"),
    (EDITOR, "ed:back", "Back one frame"),
    (EDITOR, "ed:next", "Forward one frame"),
    (EDITOR, "ed:export", "Save edited clip"),
    (EDITOR, "ed:split", "Split track"),
    (EDITOR, "ed:full", "Full screen"),
    ("Everywhere in the app", "app:undo", "Undo"),
    ("Everywhere in the app", "app:redo", "Redo"),
];

impl App {
    pub(crate) fn settings_page(&mut self, ui: &mut Ui) {
        let area = ui.max_rect();
        let (side, main) = area.split_left_right_at_x(area.left() + 200.0);
        vline(ui.painter(), side.right() - 0.5, side);
        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(side.shrink2(vec2(10.0, 14.0))));
        u.spacing_mut().item_spacing.y = 2.0;
        for (tab, ico, name) in [
            (Tab::General, "gear", "General"),
            (Tab::Recording, "cap", "Recording"),
            (Tab::Sound, "vol", "Sound"),
            (Tab::Preview, "eye", "Preview"),
            (Tab::Shortcuts, "key", "Shortcuts"),
        ] {
            if row(&mut u, ico, name, self.settings.tab == tab, 38.0).clicked() {
                self.settings.open(tab);
                self.listening_keybind = None;
            }
        }
        let area = Rect::from_min_max(main.min + vec2(32.0, 0.0), main.max - vec2(8.0, 0.0));
        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(area));
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.settings.top) {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show(&mut u, |ui| {
            ui.set_max_width((ui.available_width() - 24.0).min(760.0));
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            ui.add_space(22.0);
            match self.settings.tab {
                Tab::General => self.general(ui),
                Tab::Recording => self.recording(ui),
                Tab::Sound => self.sound_settings(ui),
                Tab::Preview => self.preview_settings(ui),
                Tab::Shortcuts => self.shortcuts(ui),
            }
            ui.add_space(40.0);
        });
        // The virtual camera explains itself before it is added.
        if self.stage.dialog_open() {
            self.capture_dialog(ui.ctx());
        }
    }
    /// A row with a switch for one saved yes-or-no option. True when it changed.
    fn flag_row(&mut self, ui: &mut Ui, name: &str, about: &str, flag: &str) -> bool {
        let mut changed = false;
        option(ui, name, about, |ui| {
            if let Some(f) = self.extras.flag(flag) {
                changed = switch(ui, f, name).changed();
            }
        });
        if changed {
            self.save_all_preferences();
        }
        changed
    }
    fn general(&mut self, ui: &mut Ui) {
        title(ui, "General");
        heading(ui, "Starting and closing");
        let mut startup = false;
        option(ui, "Start with Windows", "", |ui| {
            startup = switch(
                ui,
                &mut self.extras.start_with_windows,
                "Start with Windows",
            )
            .changed();
        });
        option(
            ui,
            "Start in the tray",
            "Opens hidden, next to the clock",
            |ui| {
                startup |=
                    switch(ui, &mut self.extras.start_minimized, "Start in the tray").changed();
            },
        );
        if startup {
            self.apply_startup();
            self.save_all_preferences();
        }
        let mut changed = false;
        option(
            ui,
            "Keep recording after I close the window",
            "The window closes fully to free memory. The recorder stays in the tray",
            |ui| {
                changed = switch(
                    ui,
                    &mut self.extras.close_to_tray,
                    "Keep recording after I close the window",
                )
                .changed()
            },
        );
        heading(ui, "Clips");
        let folder = self.folder.display().to_string();
        option(ui, "Save clips to", &folder, |ui| {
            if button(ui, "Change", Look::default()).clicked() {
                if self.active() {
                    self.note = Some("Turn replay and recording off first".into());
                } else {
                    desktop_shell::pick_file(self.hwnd, "Save clips to", None, |r| {
                        app_desktop::push(match r {
                            Ok(Some(p)) => app_desktop::Event::Folder(p),
                            Ok(None) => return,
                            Err(e) => app_desktop::Event::Said(format!("Folder not opened: {e}")),
                        });
                    });
                }
            }
            if button(ui, "Open", Look::default()).clicked() {
                self.reveal(&self.folder.clone());
            }
        });
        option(ui, "Sound when you clip", "Plays as soon as the clip is saved", |ui| {
            let all = desktop_shell::CLIP_SOUNDS;
            let now = (all.iter())
                .find(|s| self.extras.clip_sound && s.0 == self.extras.clip_tone)
                .map_or("Off", |s| s.1);
            let look = Look { after: "down", ..Default::default() };
            let b = button(ui, now, look);
            drop_menu(&b, |ui| {
                if tick(ui, "Off", !self.extras.clip_sound) {
                    self.extras.clip_sound = false;
                    changed = true;
                }
                for (key, name) in all {
                    if tick(ui, name, now == name) {
                        self.extras.clip_sound = true;
                        self.extras.clip_tone = key.into();
                        desktop_shell::play_clip_sound(key);
                        changed = true;
                    }
                }
            });
            if self.extras.clip_sound && button(ui, "Play", Look::default()).clicked() {
                desktop_shell::play_clip_sound(&self.extras.clip_tone);
            }
        });
        let about = "A small sign over your game. It never shows up in your clips. Games in exclusive full screen hide it, so use borderless there";
        option(ui, "Sign when you clip", about, |ui| {
            let all = desktop_shell::sign::PLACES;
            let now = all.iter().find(|s| s.0 == self.extras.sign).map_or("Off", |s| s.1);
            let b = button(ui, now, Look { after: "down", ..Default::default() });
            drop_menu(&b, |ui| {
                if tick(ui, "Off", self.extras.sign.is_empty()) {
                    self.extras.sign.clear();
                    changed = true;
                }
                for (key, name) in all {
                    if tick(ui, name, now == name) {
                        self.extras.sign = key.into();
                        self.sign("Clip saved");
                        changed = true;
                    }
                }
            });
            if !self.extras.sign.is_empty() && button(ui, "Show", Look::default()).clicked() {
                self.sign("Clip saved");
            }
        });
        let used: u64 = self.clips.iter().map(|c| c.bytes).sum();
        let about = format!(
            "Moves the oldest clips to the Recycle Bin. Favorites are never touched. Now {}",
            page_library::size_text(used)
        );
        option(ui, "Storage limit", &about, |ui| {
            let name = |n: u32| {
                if n == 0 {
                    "Off".into()
                } else {
                    format!("{n} GB")
                }
            };
            let b = button(
                ui,
                &name(self.extras.limit_gb),
                Look {
                    after: "down",
                    ..Default::default()
                },
            );
            drop_menu(&b, |ui| {
                for n in [0, 50, 100, 250] {
                    if tick(ui, &name(n), self.extras.limit_gb == n) {
                        self.extras.limit_gb = n;
                        changed = true;
                    }
                }
            });
        });
        heading(ui, "Look");
        let mut moving = self.extras.animations;
        option(ui, "Animations", "", |ui| {
            choice(
                ui,
                "animations",
                &mut moving,
                &[(true, "On"), (false, "Reduced")],
                200.0,
            );
        });
        if moving != self.extras.animations {
            self.extras.animations = moving;
            animate(ui.ctx(), moving);
            changed = true;
        }
        self.flag_row(ui, "Latest clips beside the preview", "", "latest");
        if changed {
            self.save_all_preferences();
        }
        heading(ui, "About");
        let version = concat!("Version ", env!("CARGO_PKG_VERSION"), ". Free and open source");
        option(ui, "Replay Clip Studio", version, |ui| {
            if button(ui, "Licenses", Look::default()).clicked() {
                match replay_clip_core::tools::licenses() {
                    Ok(dir) => self.reveal(&dir),
                    Err(e) => self.note = Some(format!("Licenses not opened: {e}")),
                }
            }
            if button(ui, "What's new", Look::default()).clicked() {
                self.settings.news = true;
            }
        });
        if updater::enabled() {
            self.updates(ui);
        }
        option(
            ui,
            "Something not working?",
            "Makes a report you can read first. Nothing is sent by itself",
            |ui| {
                if button(ui, "Report a problem", Look::default()).clicked() {
                    self.settings.report = Some(self.report_text());
                }
            },
        );
        if let Some(text) = self.settings.report.clone() {
            let mut hit = None;
            let close = dialog(ui.ctx(), "report", "Report a problem", 560.0, |ui| {
                note(
                    ui,
                    "Copy this, open the page and paste it under what you were doing. The page is public, so remove anything private first. You need a free GitHub account.",
                );
                ui.add_space(8.0);
                let room = (ui.ctx().content_rect().height() - 300.0).clamp(80.0, 300.0);
                egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(egui::RichText::new(&text).size(12.5)).wrap());
                });
                hit = dialog_buttons(ui, &[("Copy", false), ("Copy and open the page", true)]);
                false
            });
            if let Some(n) = hit {
                ui.ctx().copy_text(text);
                self.note = Some("Report copied".into());
                if n == 1
                    && let Err(e) = desktop_shell::open_page(ISSUES)
                {
                    self.note = Some(format!("Page not opened: {e}"));
                }
            }
            if close || hit == Some(1) {
                self.settings.report = None;
            }
        }
        if self.settings.news {
            let close = dialog(ui.ctx(), "news", "What's new", 460.0, |ui| {
                let all = include_str!("../../CHANGELOG.md");
                let latest = all.split("\n## ").nth(1).unwrap_or_default();
                let mut lines = latest.lines().map(str::trim).filter(|l| !l.is_empty());
                note(ui, lines.next().unwrap_or_default());
                let room = (ui.ctx().content_rect().height() - 160.0).max(120.0);
                egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                    for l in lines {
                        ui.add_space(4.0);
                        ui.label(l.trim_start_matches("- "));
                    }
                });
                false
            });
            self.settings.news = !close;
        }
    }
    fn updates(&mut self, ui: &mut Ui) {
        // The waiting update is a file, so it is not looked up for every picture.
        let old = self.settings.looked.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if old {
            self.settings.looked = Some(Instant::now());
            self.settings.waiting = updater::ready();
        }
        self.flag_row(
            ui,
            "Update automatically",
            "Gets new versions from GitHub and installs them when nothing is recording",
            "auto_update",
        );
        let state = updater::state();
        let loading = (state == updater::State::Checking).then(updater::progress).flatten();
        if state == updater::State::Checking {
            self.settings.looked = None; // the answer shows as soon as it is there
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        let about = match (&self.settings.waiting, &state) {
            (Some(v), _) => format!("Version {v} is ready. The app closes and opens again"),
            (_, updater::State::Checking) => match &loading {
                Some((v, done)) => format!("Downloading version {v}, {done}%"),
                None => "Checking".into(),
            },
            (_, updater::State::Newest) => "You have the newest version".into(),
            (_, updater::State::Failed(e)) => format!("Could not check: {e}"),
            (_, updater::State::Quiet) => String::new(),
        };
        let ready = self.settings.waiting.is_some();
        option(ui, "Updates", &about, |ui| {
            let look = Look { main: ready, ..Default::default() };
            let text = if ready { "Update now" } else { "Check now" };
            ui.add_enabled_ui(ready || state != updater::State::Checking, |ui| {
                if button(ui, text, look).clicked() {
                    if ready {
                        self.update_now();
                    } else {
                        updater::check_now(wake);
                    }
                }
            });
        });
    }
    fn report_text(&self) -> String {
        let e = &self.extras;
        let or = |s: &str, none: &str| if s.is_empty() { none.to_owned() } else { s.replace('\t', " ") };
        let kinds = self.studio.kinds();
        let mut out = format!(
            "What happened:\n\n\nReplay Clip Studio {}\n{}\nGraphics card: {}\nEncoder: {}\nQuality: {}, {} fps, {} Mbps, {} s replay\nSources: {}\nSound devices: {}\n",
            env!("CARGO_PKG_VERSION"),
            trouble::windows(),
            or(&e.card, "chosen by Windows"),
            or(&e.encoder, "automatic"),
            size_name(e.resolution),
            self.video_options.fps,
            e.bitrate_mbps,
            self.video_options.replay_ms / 1000,
            or(&kinds.join(", "), "none"),
            self.audio_plan.sources().len(),
        );
        let lines = trouble::latest(25);
        out += if lines.is_empty() { "\nNo problems noted" } else { "\nLatest problems:\n" };
        out + &lines.join("\n")
    }
    fn recording(&mut self, ui: &mut Ui) {
        self.studio.find_encoders();
        let busy = self.active();
        let mut changed = false;
        title(ui, "Recording");
        if busy {
            note(ui, "Turn replay and recording off to change quality.");
        }
        heading(ui, "Replay");
        let mut on = self.replay_on();
        option(
            ui,
            "Replay buffer",
            "Keeps your last moments ready to save",
            |ui| {
                if switch(ui, &mut on, "Replay buffer").changed() {
                    self.toggle_replay();
                }
            },
        );
        let about = "Like OBS: starts hidden with Windows and turns replay on, also each time you open the app. Uses your last sources and sound, which can include your microphone and camera";
        if self.flag_row(ui, "Turn on when my PC starts", about, "replay_at_start") && self.extras.replay_at_start {
            (self.extras.start_with_windows, self.extras.start_minimized) = (true, true);
            self.apply_startup();
            self.save_all_preferences();
        }
        let tracks = self.audio_plan.enabled_selections().len();
        let mb = replay_mb(
            self.extras.bitrate_mbps,
            (self.video_options.replay_ms / 1000) as u32,
            tracks,
        );
        let size = if mb < 1000 { format!("{mb} MB") } else { format!("{:.1} GB", f64::from(mb) / 1000.0) };
        let about = match self.on_drive() {
            true => format!("Uses about {size} on your drive, which has {:.0} GB free", free_gb()),
            false => format!("Uses about {size} of memory at this quality"),
        };
        ui.add_enabled_ui(!on && !self.studio.replaying(), |ui| {
            option(ui, "Length", &about, |ui| {
                let secs = self.video_options.replay_ms / 1000;
                let b = button(ui, &length_name(secs), Look { after: "down", ..Default::default() });
                drop_menu(&b, |ui| {
                    for n in LENGTHS {
                        if tick(ui, &length_name(n), secs == n) {
                            self.video_options.replay_ms = n * 1000;
                            changed = true;
                        }
                    }
                });
            });
            let hour = f64::from(self.extras.bitrate_mbps) * 0.45;
            let about = match self.video_options.replay_ms > 60_000 {
                true => "Always on above 60 seconds".to_owned(),
                false => format!("Uses very little memory. Writes about {hour:.0} GB an hour while replay is on"),
            };
            let long = self.video_options.replay_ms > 60_000;
            option(ui, "Keep the replay on my drive", &about, |ui| {
                let mut on = self.on_drive();
                ui.add_enabled_ui(!long, |ui| {
                    if switch(ui, &mut on, "Keep the replay on my drive").changed() {
                        self.extras.drive = on;
                        changed = true;
                    }
                });
            });
        });
        option(ui, "Keep going after I press save", "The clip also gets what happens next", |ui| {
            let all = [(0, "Off"), (3, "3 s"), (5, "5 s"), (10, "10 s"), (20, "20 s")];
            changed |= choice(ui, "after", &mut self.extras.after_s, &all, 300.0);
        });
        self.flag_row(ui, "Don't repeat moments", "Two clips soon after each other share nothing: the second starts where the first ended", "fresh");
        self.flag_row(ui, "Start recordings with the replay", "A recording also gets the moments before you pressed record, if replay is on", "lead");
        self.flag_row(ui, "Move sources later", "Your camera, text, web pages and pictures can be moved or taken out in the editor. Makes a second, smaller video for each clip, so it uses more of your graphics card and drive. Starts the next time you turn on replay or record", "apart");
        option(ui, "Save with my controller", "Xbox and PlayStation controllers. The game still gets the press", |ui| {
            use replay_clip_core::pad::COMBOS;
            let now = COMBOS.iter().find(|c| c.0 == self.extras.pad).map_or("Off", |c| c.1);
            let b = button(ui, now, Look { after: "down", ..Default::default() });
            drop_menu(&b, |ui| {
                for (id, name) in std::iter::once(("", "Off")).chain(COMBOS) {
                    if tick(ui, name, self.extras.pad == id) {
                        self.extras.pad = id.into();
                        changed = true;
                    }
                }
            });
        });
        heading(ui, "Games");
        if self.flag_row(ui, "Turn on with any game", "Starts replay when a game from Steam, Epic, Riot, Xbox and others opens, and ends it when the game closes", "any_game") {
            self.games.act_again();
        }
        if self.extras.any_game {
            option(ui, "Games to leave out", "", |ui| {
                let text = match self.extras.skip.len() {
                    0 => "None".to_owned(),
                    n => n.to_string(),
                };
                let b = button(ui, &text, Look { after: "down", ..Default::default() });
                drop_menu(&b, |ui| {
                    let known = replay_clip_core::game_finder::PRESETS.iter().map(|n| n.to_string());
                    let own = self.extras.games.iter().filter_map(|g| Some(g.file_stem()?.to_str()?.to_owned()));
                    let mut all: Vec<String> = known.chain(own).chain(self.library_lens.games.values().cloned())
                        .chain(self.extras.skip.clone()).chain(self.own_game()).collect();
                    all.sort_by_key(|n| n.to_lowercase());
                    all.dedup();
                    for n in all {
                        let on = self.extras.skip.contains(&n);
                        let mark = Some(Mark(self.game_art.of(ui.ctx(), &n), &n));
                        if item(ui, &n.chars().take(40).collect::<String>(), Item { on, mark, ..Default::default() }) {
                            match on {
                                true => self.extras.skip.retain(|s| *s != n),
                                false => self.extras.skip.push(n),
                            }
                            changed = true;
                        }
                    }
                });
            });
        }
        let about = match self.preset_name() {
            Some(g) => format!("Starts replay when {g} opens and ends it when the game closes"),
            None => "Pick a game at the top left first".into(),
        };
        if self.flag_row(ui, "Turn on when my game opens", &about, "game_auto") {
            self.games.act_again();
        }
        let mut ready = self.extras.game_auto
            && self.extras.start_with_windows
            && self.extras.start_minimized;
        let mut changed_ready = false;
        option(
            ui,
            "Wait for my game when my PC starts",
            "Starts hidden next to the clock and waits for your game",
            |ui| changed_ready = switch(ui, &mut ready, "Wait for my game when my PC starts").changed(),
        );
        if changed_ready {
            self.extras.start_with_windows = ready;
            if ready {
                (self.extras.start_minimized, self.extras.game_auto) = (true, true);
                self.games.act_again();
            }
            self.apply_startup();
            self.save_all_preferences();
        }
        if self.extras.game_auto || self.extras.any_game {
            self.flag_row(
                ui,
                "Use my last sound setup then",
                "Also connects the sound you used last time, which can include your microphone",
                "game_sound",
            );
        }
        heading(ui, "Quality");
        ui.add_enabled_ui(!busy, |ui| {
            if let Some(g) = self.own_game() {
                let mut own = self.extras.own_now == g;
                option(ui, &format!("Only for {g}"), "This game keeps its own quality and replay length", |ui| {
                    if switch(ui, &mut own, "Own settings for this game").changed() {
                        self.set_own(&g, own);
                    }
                });
            }
            let about = match self.extras.resolution {
                OutputResolution::Native => "Same size as your screen",
                OutputResolution::P1440 | OutputResolution::P2160 => {
                    "Not tested with real games yet"
                }
                _ => "",
            };
            option(ui, "Resolution", about, |ui| {
                use OutputResolution::*;
                let all = [P720, P1080, P1440, P2160, Native].map(|r| (r, size_name(r)));
                changed |= choice(ui, "size", &mut self.extras.resolution, &all, 340.0);
            });
            option(ui, "Frame rate", "", |ui| {
                changed |= choice(
                    ui,
                    "fps",
                    &mut self.video_options.fps,
                    &[(30, "30"), (60, "60")],
                    140.0,
                );
            });
            option(
                ui,
                "Bitrate",
                "Higher looks cleaner and makes bigger clips",
                |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(74.0, 24.0), Sense::hover());
                    let text = format!("{} Mbps", self.extras.bitrate_mbps);
                    ui.painter().text(
                        r.right_center(),
                        Align2::RIGHT_CENTER,
                        text,
                        num(14.0),
                        TEXT,
                    );
                    let mut v = self.extras.bitrate_mbps as f32;
                    let s = slider(ui, &mut v, 2.0..=80.0, 8.0, 220.0, "Bitrate");
                    self.extras.bitrate_mbps = v.round() as u32;
                    changed |= s.drag_stopped() || s.changed() && !s.dragged();
                },
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                for (name, v) in [("Balanced", 8), ("High", 16), ("Ultra", 35)] {
                    let on = self.extras.bitrate_mbps == v;
                    if button(
                        ui,
                        name,
                        Look {
                            on,
                            height: 30.0,
                            ..Default::default()
                        },
                    )
                    .clicked()
                    {
                        self.extras.bitrate_mbps = v;
                        changed = true;
                    }
                }
            });
            heading(ui, "Graphics card");
            changed |= self.encoder_rows(ui);
        });
        heading(ui, "Capture");
        self.flag_row(ui, "Show the mouse", "", "cursor");
        self.flag_row(ui, "Show the yellow Windows border", "", "border");
        heading(ui, "Virtual camera");
        let about = self.camera_about();
        option(ui, "Show my scene as a webcam", about, |ui| {
            let mut on = self.studio.camera;
            if switch(ui, &mut on, "Show my scene as a webcam").changed() {
                self.toggle_camera();
            }
        });
        if desktop_shell::camera::installed().is_some() {
            option(ui, "Remove it from Windows", "Programs stop listing Replay Clip Studio Camera", |ui| {
                if button(ui, "Remove", Look::default()).clicked() {
                    self.studio.camera = false;
                    if let Err(e) = desktop_shell::camera::remove(&page_capture::camera_home()) {
                        self.note = Some(format!("Virtual camera not removed: {e}"));
                    }
                }
            });
        }
        if changed {
            self.save_all_preferences();
        }
    }
    /// The encoder and the format are one choice for the recorder; two for people.
    fn encoder_rows(&mut self, ui: &mut Ui) -> bool {
        let all: Vec<(String, String, String)> = self
            .studio
            .encoders
            .iter()
            .filter_map(|(id, name)| {
                let (format, chip) = name.split_once(": ")?;
                Some((id.clone(), format.to_owned(), chip.to_owned()))
            })
            .collect();
        let saved = self.extras.encoder_name.split_once(": ");
        let now = all.iter().find(|e| e.0 == self.extras.encoder);
        let format = now
            .map(|e| e.1.clone())
            .or(saved.map(|s| s.0.into()))
            .unwrap_or("H.264".into());
        let chip = now
            .map(|e| e.2.clone())
            .or(saved.map(|s| s.1.into()))
            .unwrap_or("Automatic".into());
        let mut pick_id = None;
        option(
            ui,
            "Encoder",
            "The part of your graphics card that makes the video. NVIDIA, AMD and Intel",
            |ui| {
                let short: String = chip.chars().take(32).collect();
                let b = button(
                    ui,
                    &short,
                    Look {
                        after: "down",
                        ..Default::default()
                    },
                );
                drop_menu(&b, |ui| {
                    if tick(ui, "Automatic", self.extras.encoder.is_empty()) {
                        pick_id = Some(None);
                    }
                    for e in all.iter().filter(|e| e.1 == format) {
                        if tick(ui, &e.2, e.0 == self.extras.encoder) {
                            pick_id = Some(Some(e.clone()));
                        }
                    }
                    if all.is_empty() {
                        item(
                            ui,
                            "Looking for encoders",
                            Item {
                                off: true,
                                ..Default::default()
                            },
                        );
                    }
                });
            },
        );
        option(
            ui,
            "Video format",
            "H.264 plays everywhere. HEVC and AV1 make smaller files",
            |ui| {
                let b = button(
                    ui,
                    &format,
                    Look {
                        after: "down",
                        ..Default::default()
                    },
                );
                drop_menu(&b, |ui| {
                    for f in ["H.264", "HEVC", "AV1"] {
                        let first = all.iter().find(|e| e.1 == f);
                        let o = Item {
                            on: format == f,
                            off: first.is_none() && f != "H.264",
                            ..Default::default()
                        };
                        if item(ui, f, o) {
                            pick_id = Some(if f == "H.264" { None } else { first.cloned() });
                        }
                    }
                });
            },
        );
        let mut changed = false;
        if let Some(p) = pick_id {
            let p = p
                .map(|(id, f, chip)| (id, format!("{f}: {chip}")))
                .unwrap_or_default();
            (self.extras.encoder, self.extras.encoder_name) = p;
            changed = true;
        }
        let card = match self.extras.card_name.as_str() {
            "" => "Automatic",
            n => n,
        };
        let card: String = card.chars().take(32).collect();
        option(
            ui,
            "Record with",
            "For PCs with more than one graphics card",
            |ui| {
                let b = button(
                    ui,
                    &card,
                    Look {
                        after: "down",
                        ..Default::default()
                    },
                );
                drop_menu(&b, |ui| {
                    let mut to = None;
                    if tick(ui, "Automatic", self.extras.card.is_empty()) {
                        to = Some((String::new(), String::new()));
                    }
                    for (id, name) in &self.studio.cards.clone() {
                        if tick(ui, name, *id == self.extras.card) {
                            to = Some((id.clone(), name.clone()));
                        }
                    }
                    if let Some((id, name)) = to {
                        // Encoders belong to one card, so that choice starts over.
                        self.studio.use_card(&id);
                        (self.extras.card, self.extras.card_name) = (id, name);
                        self.extras.encoder.clear();
                        self.extras.encoder_name.clear();
                        changed = true;
                    }
                });
            },
        );
        changed
    }
    fn sound_settings(&mut self, ui: &mut Ui) {
        title(ui, "Sound");
        heading(ui, "What gets recorded");
        let list = self.audio_plan.sources().to_vec();
        for s in &list {
            let id = s.selection.device.id.clone();
            let about = format!("Its own track in every clip. {}", s.selection.device.name);
            option(ui, &s.selection.label, &about, |ui| {
                let b = icon_button(ui, "down", "More");
                drop_menu(&b, |ui| self.channel_menu(ui, s));
                let (n, l) = if s.muted {
                    ("mute", "Unmute")
                } else {
                    ("vol", "Mute")
                };
                if icon_button_sized(ui, n, l, 28.0, if s.muted { DANGER } else { MUTED }, false)
                    .clicked()
                {
                    self.set_muted(&id, !s.muted);
                }
                let mut v = page_capture::fader(self.studio.gains.get(&id).copied().unwrap_or(0.0));
                let (r, _) = ui.allocate_exact_size(vec2(66.0, 24.0), Sense::hover());
                let text = page_capture::db_text(page_capture::fader_db(v));
                ui.painter().text(
                    r.right_center(),
                    Align2::RIGHT_CENTER,
                    text,
                    num(14.0),
                    MUTED,
                );
                if slider(
                    ui,
                    &mut v,
                    0.0..=1.0,
                    1.0,
                    160.0,
                    &format!("{} volume", s.selection.label),
                )
                .changed()
                {
                    self.studio
                        .gains
                        .insert(id.clone(), page_capture::fader_db(v));
                    self.studio.touch();
                    wake();
                }
            });
        }
        if list.is_empty() {
            note(ui, "No sound yet. Clips are silent until you add some.");
        }
        ui.add_space(12.0);
        let b = button(
            ui,
            "Add sound",
            Look {
                icon: "plus",
                ..Default::default()
            },
        );
        drop_menu(&b, |ui| self.sound_menu(ui));
        heading(ui, "Meters");
        let mut changed = false;
        option(ui, "Direction", "", |ui| {
            changed |= choice(
                ui,
                "direction",
                &mut self.extras.mixer_vertical,
                &[(true, "Up"), (false, "Across")],
                200.0,
            );
        });
        option(ui, "Fall speed", "Medium matches OBS", |ui| {
            changed |= choice(
                ui,
                "fall",
                &mut self.extras.meter_fall,
                &[(0, "Fast"), (1, "Medium"), (2, "Slow")],
                240.0,
            );
        });
        option(
            ui,
            "Colors",
            "Green up to -20 dB, yellow to -9 dB, red above that",
            |_| (),
        );
        if changed {
            self.save_all_preferences();
        }
    }
    fn preview_settings(&mut self, ui: &mut Ui) {
        title(ui, "Preview");
        heading(ui, "Showing it");
        option(
            ui,
            "Show the preview",
            "Always on when you open the window. Off lasts until you close it",
            |ui| {
                if switch(ui, &mut self.studio.preview, "Show the preview").changed() {
                    wake();
                }
            },
        );
        self.flag_row(
            ui,
            "Lock the preview",
            "Stops sources being moved by accident",
            "lock_preview",
        );
        self.flag_row(ui, "Safe area lines", "", "safe");
        heading(ui, "Snapping");
        self.flag_row(
            ui,
            "Snapping",
            "Hold Ctrl while dragging to skip it",
            "snap",
        );
        let on = self.extras.snap;
        ui.add_enabled_ui(on, |ui| {
            self.flag_row(ui, "Screen edges", "", "snap_edges");
            self.flag_row(ui, "Center", "", "snap_center");
            self.flag_row(ui, "Other sources", "", "snap_sources");
        });
        heading(ui, "Changing scenes");
        let fade = self.studio.fade();
        let about = if fade.is_none() {
            "Scenes cut straight over"
        } else {
            ""
        };
        option(ui, "Fade time", about, |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(66.0, 24.0), Sense::hover());
            let text = fade.map_or("Cut".into(), |n| format!("{n} ms"));
            ui.painter().text(
                r.right_center(),
                Align2::RIGHT_CENTER,
                text,
                num(14.0),
                MUTED,
            );
            let mut v = fade.unwrap_or(0) as f32;
            if slider(ui, &mut v, 0.0..=1000.0, 250.0, 220.0, "Fade time").changed() {
                let ms = (v / 50.0).round() as u32 * 50;
                self.studio.set_fade((ms > 0).then_some(ms));
            }
        });
    }

    // -------------------------------------------------------------- shortcuts
    fn shortcut_name(&self, id: &str) -> String {
        if let Some(key) = id.strip_prefix("scene:") {
            let s = self.studio.scenes.iter().find(|s| s.key.to_string() == key);
            return s.map_or("a removed scene".into(), |s| format!("Scene: {}", s.name));
        }
        SHORTCUTS
            .iter()
            .find(|s| s.1 == id)
            .map_or(id, |s| s.2)
            .to_owned()
    }
    fn keys_of(&self, id: &str) -> String {
        match id {
            "action:save" => self.binding.text(),
            _ => self.extras.bind(id).to_owned(),
        }
    }
    fn listen(&mut self, ctx: &egui::Context) {
        let Some(id) = self.listening_keybind.clone() else {
            return;
        };
        let got = ctx.input_mut(|i| {
            let at = i.events.iter().position(|e| {
                matches!(
                    e,
                    egui::Event::Key {
                        pressed: true,
                        repeat: false,
                        ..
                    }
                )
            });
            let e = at.map(|n| i.events.remove(n));
            // Letters must not also land in the search field.
            i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
            e
        });
        let Some(egui::Event::Key { key, modifiers, .. }) = got else {
            return;
        };
        if key == egui::Key::Escape {
            self.listening_keybind = None;
            return;
        }
        let combo = key_text(key, modifiers);
        match Binding::parse(&combo) {
            Ok(b) => {
                if id == "action:save" {
                    self.binding = b;
                } else {
                    self.extras.set_bind(&id, &b.text());
                }
                self.listening_keybind = None;
                self.save_all_preferences();
            }
            Err(_) => self.note = Some(format!("{} cannot be used. Try another", pretty(&combo))),
        }
    }
    fn shortcuts(&mut self, ui: &mut Ui) {
        self.listen(ui.ctx());
        title(ui, "Shortcuts");
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            search(ui, &mut self.settings.query, "Search shortcuts", 280.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Reset all", Look::default()).clicked() {
                    self.extras.reset_keybinds();
                    self.binding = Preferences::default().binding;
                    self.listening_keybind = None;
                    self.save_all_preferences();
                    self.note = Some("All shortcuts are back to the original keys".into());
                }
            });
        });
        ui.add_space(12.0);
        let groups = [
            REPLAY,
            "Sound",
            "Scenes",
            "Sources",
            EDITOR,
            "Everywhere in the app",
        ];
        ui.horizontal_wrapped(|ui| {
            for g in std::iter::once(None).chain(groups.map(Some)) {
                let on = self.settings.group == g;
                if button(
                    ui,
                    g.unwrap_or("All"),
                    Look {
                        on,
                        height: 30.0,
                        ..Default::default()
                    },
                )
                .clicked()
                {
                    self.settings.group = g;
                }
            }
        });
        let find = self.settings.query.trim().to_lowercase();
        let mut any = false;
        let only = self.settings.group;
        for g in groups.into_iter().filter(|g| only.is_none_or(|x| x == *g)) {
            let ids: Vec<String> = if g == "Scenes" {
                self.studio
                    .scenes
                    .iter()
                    .map(|s| format!("scene:{}", s.key))
                    .collect()
            } else {
                SHORTCUTS
                    .iter()
                    .filter(|s| s.0 == g)
                    .map(|s| s.1.to_owned())
                    .collect()
            };
            let mut first = true;
            for id in ids {
                let name = self.shortcut_name(&id);
                let keys = self.keys_of(&id);
                if !format!("{name} {} {keys}", pretty(&keys))
                    .to_lowercase()
                    .contains(&find)
                {
                    continue;
                }
                if std::mem::take(&mut first) {
                    heading(ui, g);
                }
                any = true;
                let clash = self.extras.conflict_for(&id, &keys, &self.binding.text());
                let about = match (&clash, Self::global(&id) || id == "action:save") {
                    (Some(o), _) => format!("Also used by {}", self.shortcut_name(o)),
                    (None, true) => "Works in game".into(),
                    _ => String::new(),
                };
                let color = if clash.is_some() { GOLD } else { MUTED };
                option_in(ui, &name, &about, color, |ui| {
                    let on = self.listening_keybind.as_ref() == Some(&id);
                    let text = match on {
                        true => "Press keys".into(),
                        false if keys.is_empty() => "Not set".into(),
                        false => pretty(&keys),
                    };
                    let b = button(
                        ui,
                        &text,
                        Look {
                            on,
                            height: 32.0,
                            width: 150.0,
                            ..Default::default()
                        },
                    );
                    if b.clicked() {
                        b.surrender_focus();
                        self.listening_keybind = (!on).then(|| id.clone());
                    }
                    // Saving a clip always keeps a key.
                    if !keys.is_empty()
                        && !on
                        && id != "action:save"
                        && icon_button(ui, "cls", &format!("Clear {name}")).clicked()
                    {
                        self.extras.set_bind(&id, "");
                        self.save_all_preferences();
                    }
                });
            }
        }
        if !any {
            ui.add_space(30.0);
            note(ui, "No shortcut by that name.");
        }
        if let Some(e) = &self.desktop.key_error {
            ui.add_space(14.0);
            ui.label(
                egui::RichText::new(format!("Windows did not accept a shortcut: {e}"))
                    .size(13.5)
                    .color(GOLD),
            );
        }
    }
}

fn title(ui: &mut Ui, text: &str) {
    label(ui, text, bold(24.0), TEXT);
}
fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(26.0);
    label(ui, text, bold(15.0), TEXT);
    ui.add_space(4.0);
}
/// One setting: its name and meaning at the left, its control at the right.
fn option(ui: &mut Ui, name: &str, about: &str, add: impl FnOnce(&mut Ui)) {
    option_in(ui, name, about, MUTED, add);
}
fn option_in(ui: &mut Ui, name: &str, about: &str, color: Color32, add: impl FnOnce(&mut Ui)) {
    let w = ui.available_width();
    // A wide control goes under its text when both do not fit side by side.
    let known = ui.id().with(("option", name));
    let wide = ui.data(|d| d.get_temp::<f32>(known)).unwrap_or(0.0);
    let least = width(ui.painter(), name, bold(14.5)).max(if about.is_empty() { 0.0 } else { 170.0 });
    let under = w - wide - 24.0 < least;
    if under {
        let text = ui
            .painter()
            .layout(about.to_owned(), body(13.5), color, w);
        let h = if about.is_empty() { 34.0 } else { text.size().y + 32.0 };
        let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let p = ui.painter();
        let at = r.min + vec2(0.0, 18.0);
        line(p, at, Align2::LEFT_CENTER, name, bold(14.5), TEXT, w);
        p.galley(r.min + vec2(0.0, 29.0), text, color);
    }
    let top = ui.cursor().min;
    // The control first, so the text knows how much room is left.
    let mut right = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(name)
            .max_rect(Rect::from_min_size(top, vec2(w, if under { 44.0 } else { 56.0 })))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    add(&mut right);
    let needs = right.min_rect().width();
    if (needs - wide).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(known, needs));
        ui.ctx().request_discard("a setting changed its width");
    }
    if under {
        let (r, _) = ui.allocate_exact_size(vec2(w, 50.0), Sense::hover());
        hline(ui.painter(), r, r.bottom());
        return;
    }
    let room = (w - needs - 24.0).max(120.0);
    let text = ui
        .painter()
        .layout(about.to_owned(), body(13.5), color, room);
    let h = if about.is_empty() {
        56.0
    } else {
        (text.size().y + 38.0).max(56.0)
    };
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let p = ui.painter();
    if about.is_empty() {
        line(
            p,
            r.left_center(),
            Align2::LEFT_CENTER,
            name,
            bold(14.5),
            TEXT,
            room,
        );
    } else {
        line(
            p,
            r.min + vec2(0.0, 18.0),
            Align2::LEFT_CENTER,
            name,
            bold(14.5),
            TEXT,
            room,
        );
        p.galley(r.min + vec2(0.0, 29.0), text, color);
    }
    hline(p, r, r.bottom());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_shortcut_has_a_name_and_every_default_is_listed() {
        for id in studio_extras::StudioExtras::default().keybinds.keys() {
            assert!(SHORTCUTS.iter().any(|s| s.1 == id), "{id}");
        }
        assert_eq!(replay_mb(8, 30, 0), 31);
        assert!(replay_mb(8, 30, 3) > replay_mb(8, 30, 0));
    }
}
