//! Settings: every option, saved the moment it changes.
use super::*;
use super::look::{segments as choice, switch_hot as switch};
use replay_clip_core::live_window::OutputResolution;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Tab {
    #[default]
    General,
    Replay,
    Games,
    Quality,
    Camera,
    Sound,
    Preview,
    Shortcuts,
    Help,
}
/// Every page with its icon, name and what it is about.
const TABS: [(Tab, &str, &str, &str); 9] = [
    (Tab::General, "gear", "General", "Starting, saving and how the app looks"),
    (Tab::Replay, "undo", "Replay", "Keeps your last moments ready, so you can save them after they happen"),
    (Tab::Games, "pad", "Games", "Replay that starts and ends with your games"),
    (Tab::Quality, "spark", "Quality", "Higher quality looks cleaner and makes bigger clips"),
    (Tab::Camera, "cam", "Virtual camera", "Your scene as a webcam in other programs"),
    (Tab::Sound, "vol", "Sound", "What gets recorded and how the meters look"),
    (Tab::Preview, "eye", "Preview", "The picture on the Capture screen"),
    (Tab::Shortcuts, "key", "Shortcuts", "Click Change, then press the keys you want"),
    (Tab::Help, "star", "Updates and help", "New versions, and what to do when something goes wrong"),
];
/// Other words people look for.
const ALSO: &[(&str, &str)] = &[
    ("Start with Windows", "startup boot login"),
    ("Start in the tray", "minimized hidden"),
    ("Save clips to", "folder location path"),
    ("Storage limit", "space disk delete size"),
    ("Sound when you clip", "notification noise"),
    ("Sign when you clip", "notification overlay popup message"),
    ("Length", "time seconds minutes buffer"),
    ("Keep the replay on my drive", "disk ram ssd"),
    ("Save with my controller", "gamepad"),
    ("Resolution", "1080p 1440p 720p size"),
    ("Frame rate", "fps 60"),
    ("Bitrate", "mbps"),
    ("Encoder", "gpu nvenc amd nvidia intel"),
    ("Video format", "codec"),
    ("Record with", "gpu"),
    ("Show the mouse", "cursor pointer"),
    ("Show my scene as a webcam", "obs discord zoom"),
    ("Updates", "version"),
    ("Something not working?", "bug problem help"),
];
/// What the open page has drawn so far: the boxes around its options, and while
/// something is searched, the titles that wait for their first hit.
#[derive(Default)]
struct Sheet {
    words: Vec<String>,
    title: &'static str,
    heading: String,
    title_due: bool,
    heading_due: bool,
    hits: usize,
    frame: Option<(egui::layers::ShapeIdx, Rect)>,
}
thread_local! {
    static SHEET: std::cell::RefCell<Sheet> = Default::default();
}
fn sheet<T>(f: impl FnOnce(&mut Sheet) -> T) -> T {
    SHEET.with_borrow_mut(f)
}
/// Only matching options show, without what belongs to a whole page.
fn searching() -> bool {
    sheet(|s| !s.words.is_empty())
}
#[derive(Default)]
pub(crate) struct Panel {
    tab: Tab,
    query: String,
    group: Option<&'static str>,
    top: bool,
    /// The person wants a bitrate of their own, not a preset.
    own_rate: bool,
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
        self.query.clear();
    }
}
const RATES: [(&str, u32); 3] = [("Balanced", 8), ("High", 16), ("Ultra", 35)];
/// About what 30 seconds take at this bitrate.
fn clip_size(mbps: u32, tracks: usize) -> String {
    format!("{} MB for 30 s", replay_mb(mbps, 29, tracks))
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
        let (side, main) = area.split_left_right_at_x(area.left() + page_library::side_width(ui));
        vline(ui.painter(), side.right() - 0.5, side);
        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(side.shrink2(vec2(12.0, 14.0))));
        u.spacing_mut().item_spacing.y = 2.0;
        let w = u.available_width();
        let field = search(&mut u, &mut self.settings.query, "Search settings", w);
        if field.changed() {
            self.settings.top = true;
            self.listening_keybind = None;
        }
        let find = !self.settings.query.trim().is_empty();
        if find {
            let at = Rect::from_center_size(pos2(side.right() - 30.0, side.top() + 32.0), Vec2::splat(24.0));
            if icon_at(&mut u, at, "cls", "Clear search", MUTED).clicked() {
                self.settings.query.clear();
            }
        }
        u.add_space(12.0);
        for (tab, ico, name, _) in TABS {
            let on = !find && self.settings.tab == tab;
            if nav_row(&mut u, Lead::Icon(ico), name, on, "").clicked() {
                self.settings.open(tab);
                self.listening_keybind = None;
            }
        }
        let mut u = ui.new_child(egui::UiBuilder::new().max_rect(main));
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.settings.top) {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        let words = self.settings.query.to_lowercase();
        let words = words.split_whitespace().map(str::to_owned).collect();
        sheet(|s| *s = Sheet { words, ..Default::default() });
        scroll.show(&mut u, |ui| {
            let all = ui.available_rect_before_wrap();
            let w = (all.width() - 48.0).min(760.0);
            let left = all.left() + ((all.width() - w) / 2.0).floor();
            let page = Rect::from_min_size(pos2(left, all.top()), vec2(w, all.height()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(page), |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                ui.add_space(20.0);
                if !searching() {
                    self.settings_tab(ui, self.settings.tab);
                } else {
                    label(ui, "Results", bold(25.0), TEXT);
                    for (tab, ..) in TABS {
                        self.settings_tab(ui, tab);
                    }
                    if sheet(|s| s.hits) == 0 {
                        ui.add_space(18.0);
                        note(ui, "No setting by that name.");
                    }
                }
                ui.add_space(40.0);
            });
        });
        // The virtual camera explains itself before it is added.
        if self.stage.dialog_open() {
            self.capture_dialog(ui.ctx());
        }
    }
    fn settings_tab(&mut self, ui: &mut Ui, tab: Tab) {
        let (_, _, name, about) = TABS.into_iter().find(|t| t.0 == tab).unwrap_or(TABS[0]);
        sheet(|s| {
            (s.title, s.title_due, s.frame) = (name, true, None);
            (s.heading, s.heading_due) = (String::new(), false);
        });
        if !searching() {
            label(ui, name, bold(25.0), TEXT);
            ui.add_space(3.0);
            note(ui, about);
        }
        match tab {
            Tab::General => self.general(ui),
            Tab::Replay => self.replay_settings(ui),
            Tab::Games => self.game_settings(ui),
            Tab::Quality => self.quality(ui),
            Tab::Camera => self.camera_settings(ui),
            Tab::Sound => self.sound_settings(ui),
            Tab::Preview => self.preview_settings(ui),
            Tab::Shortcuts => self.shortcuts(ui),
            Tab::Help => self.help(ui),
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
            if self.extras.limit_gb > 0 {
                let (r, _) = ui.allocate_exact_size(vec2(130.0, 5.0), Sense::hover());
                page_library::storage_bar(ui.painter(), r, used, self.extras.limit_gb);
            }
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
    }
    fn help(&mut self, ui: &mut Ui) {
        heading(ui, "This app");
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
    fn replay_settings(&mut self, ui: &mut Ui) {
        let mut changed = false;
        heading(ui, "Replay buffer");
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
        let about = "Starts hidden with Windows, and turns replay on each time the app opens. Uses your last sources and sound, which can include your microphone and camera";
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
                let mut now = secs;
                // Laid out from the right: the other lengths come last.
                const COMMON: [u64; 5] = [15, 30, 60, 120, 300];
                let usual = COMMON.contains(&secs);
                let text = if usual { "Other".into() } else { length_name(secs) };
                let b = button(ui, &text, Look { after: "down", on: !usual, height: 34.0, ..Default::default() });
                drop_menu(&b, |ui| {
                    for n in LENGTHS.into_iter().filter(|n| !COMMON.contains(n)) {
                        if tick(ui, &length_name(n), secs == n) {
                            now = n;
                        }
                    }
                });
                let names = COMMON.map(length_name);
                let all: Vec<(u64, &str)> = COMMON.iter().zip(&names).map(|(n, t)| (*n, t.as_str())).collect();
                choice(ui, "length", &mut now, &all, 268.0);
                if now != secs {
                    self.video_options.replay_ms = now * 1000;
                    changed = true;
                }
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
        heading(ui, "When you save a clip");
        option(ui, "Keep going after I press save", "The clip also gets what happens next", |ui| {
            let all = [(0, "Off"), (3, "3 s"), (5, "5 s"), (10, "10 s"), (20, "20 s")];
            changed |= choice(ui, "after", &mut self.extras.after_s, &all, 300.0);
        });
        self.flag_row(ui, "Don't repeat moments", "A second clip starts where the first one ended", "fresh");
        self.flag_row(ui, "Move sources later", "Move or take out your camera, text and pictures in the editor. Uses more of your graphics card and drive. Starts the next time you turn on replay or record", "apart");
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
        heading(ui, "How you know it is saved");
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
        heading(ui, "Recordings");
        self.flag_row(ui, "Start recordings with the replay", "A recording also gets the moments before you pressed record, if replay is on", "lead");
        if changed {
            self.save_all_preferences();
        }
    }
    fn game_settings(&mut self, ui: &mut Ui) {
        let mut changed = false;
        heading(ui, "Starting with games");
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
        if changed {
            self.save_all_preferences();
        }
    }
    /// The bitrate is not one of the presets, or the person asked for their own.
    fn own_rate(&self) -> bool {
        self.settings.own_rate || !RATES.iter().any(|r| r.1 == self.extras.bitrate_mbps)
    }
    /// The presets side by side, each with the size of a clip. True when changed.
    fn rate_cards(&mut self, ui: &mut Ui) -> bool {
        if searching() {
            return false;
        }
        heading(ui, "Clip quality");
        let tracks = self.audio_plan.enabled_selections().len();
        let own = self.own_rate();
        let gap = 10.0;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 104.0), Sense::hover());
        let w = (rect.width() - 3.0 * gap) / 4.0;
        let mut changed = false;
        for (i, (name, v)) in RATES.into_iter().chain([("Custom", 0)]).enumerate() {
            let at = rect.min + vec2(i as f32 * (w + gap), 0.0);
            let card = Rect::from_min_size(at, vec2(w, rect.height()));
            let r = ui.interact(card, ui.id().with(("rate", name)), Sense::click());
            let on = if v == 0 { own } else { !own && self.extras.bitrate_mbps == v };
            r.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, r.enabled(), on, name)
            });
            let p = ui.painter();
            p.rect_filled(card, 8.0, mix(PANEL, RAISED, warm(ui, &r)));
            let edge = if on { pen(2.0, ACCENT) } else { pen(1.0, LINE) };
            p.rect_stroke(card, 8.0, edge, StrokeKind::Inside);
            focus_ring(ui, &r, 8.0);
            let x = card.left() + 14.0;
            let room = w - 22.0;
            line(p, pos2(x, card.top() + 23.0), Align2::LEFT_CENTER, name, bold(16.5), TEXT, room - 20.0);
            if on {
                icon(p, pos2(card.right() - 20.0, card.top() + 23.0), 17.0, "ok", ACCENT);
            }
            let (rate, size) = match v {
                0 if own => (
                    format!("{} Mbps", self.extras.bitrate_mbps),
                    clip_size(self.extras.bitrate_mbps, tracks),
                ),
                0 => ("Your own".into(), "Set the bitrate".into()),
                v => (format!("{v} Mbps"), clip_size(v, tracks)),
            };
            line(p, pos2(x, card.top() + 49.0), Align2::LEFT_CENTER, &rate, body(14.0), MUTED, room);
            line(p, pos2(x, card.top() + 77.0), Align2::LEFT_CENTER, &size, body(14.0), TEXT, room);
            if r.clicked() {
                self.settings.own_rate = v == 0;
                if v > 0 && self.extras.bitrate_mbps != v {
                    self.extras.bitrate_mbps = v;
                    changed = true;
                }
            }
        }
        changed
    }
    fn quality(&mut self, ui: &mut Ui) {
        self.studio.find_encoders();
        let busy = self.active();
        let mut changed = false;
        if busy && !searching() {
            ui.add_space(12.0);
            note(ui, "Turn replay and recording off to change quality.");
        }
        ui.add_enabled_ui(!busy, |ui| {
            changed |= self.rate_cards(ui);
            let own_rate = self.own_rate() || searching();
            heading(ui, "Video");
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
            if own_rate {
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
            }
            heading(ui, "Graphics card");
            changed |= self.encoder_rows(ui);
        });
        heading(ui, "In the picture");
        self.flag_row(ui, "Show the mouse", "", "cursor");
        self.flag_row(ui, "Show the yellow Windows border", "", "border");
        if changed {
            self.save_all_preferences();
        }
    }
    fn camera_settings(&mut self, ui: &mut Ui) {
        heading(ui, "In other programs");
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
        let about = match list.is_empty() {
            true => "No sound yet. Add your microphone, your game or another program",
            false => "Your microphone, your game or another program",
        };
        option(ui, "Add sound", about, |ui| {
            let b = button(ui, "Add", Look { icon: "plus", ..Default::default() });
            drop_menu(&b, |ui| self.sound_menu(ui));
        });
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
        let groups = [
            REPLAY,
            "Sound",
            "Scenes",
            "Sources",
            EDITOR,
            "Everywhere in the app",
        ];
        if !searching() {
            ui.add_space(16.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for g in std::iter::once(None).chain(groups.map(Some)) {
                    let on = self.settings.group == g;
                    let look = Look { on, height: 32.0, ..Default::default() };
                    if button(ui, g.unwrap_or("All"), look).clicked() {
                        self.settings.group = g;
                    }
                }
                if button(ui, "Reset all", Look { icon: "undo", height: 32.0, ..Default::default() }).clicked() {
                    self.extras.reset_keybinds();
                    self.binding = Preferences::default().binding;
                    self.listening_keybind = None;
                    self.save_all_preferences();
                    self.note = Some("All shortcuts are back to the original keys".into());
                }
            });
        }
        let only = self.settings.group.filter(|_| !searching());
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
            heading(ui, g);
            for id in ids {
                let name = self.shortcut_name(&id);
                let keys = self.keys_of(&id);
                if !shows(ui, &name, &format!("shortcut {} {keys}", pretty(&keys))) {
                    continue;
                }
                let clash = self.extras.conflict_for(&id, &keys, &self.binding.text());
                let about = match (&clash, Self::global(&id) || id == "action:save") {
                    (Some(o), _) => format!("Also used by {}", self.shortcut_name(o)),
                    (None, true) => "Works in game".into(),
                    _ => String::new(),
                };
                let color = if clash.is_some() { GOLD } else { MUTED };
                option_row(ui, &name, &about, color, |ui| {
                    let on = self.listening_keybind.as_ref() == Some(&id);
                    let text = if on { "Press keys" } else { "Change" };
                    let b = button(ui, text, Look { on, height: 32.0, width: 92.0, ..Default::default() });
                    if b.clicked() {
                        b.surrender_focus();
                        self.listening_keybind = (!on).then(|| id.clone());
                    }
                    // Saving a clip always keeps a key.
                    if !keys.is_empty() && !on && id != "action:save" {
                        if icon_button(ui, "cls", &format!("Clear {name}")).clicked() {
                            self.extras.set_bind(&id, "");
                            self.save_all_preferences();
                        }
                    } else {
                        ui.add_space(36.0); // the keys stay in one column
                    }
                    key_caps(ui, &keys);
                });
            }
        }
        if let Some(e) = self.desktop.key_error.as_ref().filter(|_| !searching()) {
            ui.add_space(14.0);
            ui.label(
                egui::RichText::new(format!("Windows did not accept a shortcut: {e}"))
                    .size(13.5)
                    .color(GOLD),
            );
        }
    }
}

/// Keys drawn as keys, or that there are none.
fn key_caps(ui: &mut Ui, keys: &str) {
    if keys.is_empty() {
        label(ui, "Not set", body(14.0), DIM);
        return;
    }
    // The layout runs from the right, so the last key comes first.
    let text = pretty(keys);
    for k in text.split(' ').rev() {
        let w = (width(ui.painter(), k, bold(13.5)) + 18.0).max(32.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(r, 6.0, BG);
        p.rect_filled(r.with_max_y(r.bottom() - 2.5), 6.0, HOVER);
        p.text(r.center() - vec2(0.0, 1.0), Align2::CENTER_CENTER, k, bold(13.5), TEXT);
    }
}
fn heading(ui: &mut Ui, text: &str) {
    sheet(|s| (s.heading, s.heading_due, s.frame) = (text.to_owned(), true, None));
    if !searching() {
        draw_heading(ui);
    }
}
fn draw_heading(ui: &mut Ui) {
    let Some(text) = sheet(|s| std::mem::take(&mut s.heading_due).then(|| s.heading.clone())) else {
        return;
    };
    ui.add_space(22.0);
    label(ui, &text, bold(15.5), TEXT);
    ui.add_space(9.0);
}
fn found(words: &[String], all: &str) -> bool {
    let all = all.to_lowercase();
    words.iter().all(|w| all.contains(w.as_str()))
}
/// Whether an option belongs on the page now. The first hit of a page and of a
/// heading also draws those.
fn shows(ui: &mut Ui, name: &str, about: &str) -> bool {
    if !searching() {
        return true;
    }
    let also = ALSO.iter().find(|a| a.0 == name).map_or("", |a| a.1);
    // The folder is shown there, and its name is not what the option is about.
    let about = if name == "Save clips to" { "" } else { about };
    let title = sheet(|s| {
        let all = format!("{name} {about} {also} {} {}", s.heading, s.title);
        if !found(&s.words, &all) {
            return None;
        }
        s.hits += 1;
        Some(std::mem::take(&mut s.title_due).then_some(s.title))
    });
    let Some(title) = title else {
        return false;
    };
    if let Some(t) = title {
        ui.add_space(24.0);
        label(ui, t, bold(19.0), TEXT);
    }
    draw_heading(ui);
    true
}
/// Puts the option into the box that began at the last heading. True when it is
/// the first one there.
fn box_around(ui: &Ui, idx: egui::layers::ShapeIdx, r: Rect) -> bool {
    let (idx, all, first) = sheet(|s| match &mut s.frame {
        Some((i, all)) => {
            *all = all.union(r);
            (*i, *all, false)
        }
        None => {
            s.frame = Some((idx, r));
            (idx, r, true)
        }
    });
    let shape = egui::epaint::RectShape::new(all, 9.0, PANEL, pen(1.0, LINE), StrokeKind::Inside);
    let (layer, clip) = (ui.layer_id(), ui.clip_rect());
    ui.ctx().graphics_mut(|g| g.entry(layer).set(idx, clip, shape.into()));
    first
}
/// One setting: its name and meaning at the left, its control at the right.
fn option(ui: &mut Ui, name: &str, about: &str, add: impl FnOnce(&mut Ui)) {
    option_in(ui, name, about, MUTED, add);
}
fn option_in(ui: &mut Ui, name: &str, about: &str, color: Color32, add: impl FnOnce(&mut Ui)) {
    if shows(ui, name, about) {
        option_row(ui, name, about, color, add);
    }
}
fn option_row(ui: &mut Ui, name: &str, about: &str, color: Color32, add: impl FnOnce(&mut Ui)) {
    const PAD: f32 = 16.0;
    let place = ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).add(ui.clip_rect(), egui::Shape::Noop));
    let full = ui.available_width();
    let w = full - 2.0 * PAD;
    // The same name can be on two pages while searching.
    let salt = (sheet(|s| s.title), name);
    let known = ui.id().with(("option", salt));
    // A wide control goes under its text when both do not fit side by side.
    let wide = ui.data(|d| d.get_temp::<f32>(known)).unwrap_or(0.0);
    let least = width(ui.painter(), name, bold(14.5)).max(if about.is_empty() { 0.0 } else { 170.0 });
    let under = w - wide - 24.0 < least;
    let top = ui.cursor().min;
    let room = if under { w } else { (w - wide - 24.0).max(120.0) };
    let text = ui.painter().layout(about.to_owned(), body(13.5), color, room);
    let words = if about.is_empty() { 20.0 } else { 22.0 + text.size().y };
    let (h, control) = if under {
        let y = 14.0 + words;
        (y + 50.0, Rect::from_min_size(top + vec2(PAD, y), vec2(w, 46.0)))
    } else {
        let h = (words + 26.0).max(58.0).ceil();
        (h, Rect::from_min_size(top + vec2(PAD, 0.0), vec2(w, h)))
    };
    let (r, _) = ui.allocate_exact_size(vec2(full, h), Sense::hover());
    let first = box_around(ui, place, r);
    let p = ui.painter();
    if !first {
        hline(p, r.shrink2(vec2(1.0, 0.0)), r.top());
    }
    let y = if under { r.top() + 13.0 } else { r.center().y - words / 2.0 };
    let at = pos2(r.left() + PAD, y + 9.0);
    line(p, at, Align2::LEFT_CENTER, name, bold(14.5), TEXT, room);
    if !about.is_empty() {
        p.galley(pos2(r.left() + PAD, y + 21.0), text, color);
    }
    let mut right = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(salt)
            .max_rect(control)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    add(&mut right);
    let needs = right.min_rect().width();
    if (needs - wide).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(known, needs));
        ui.ctx().request_discard("a setting changed its width");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_shortcut_has_a_name_and_every_default_is_listed() {
        for id in studio_extras::StudioExtras::default().keybinds.keys() {
            assert!(SHORTCUTS.iter().any(|s| s.1 == id), "{id}");
        }
        for (name, _) in ALSO {
            assert!(include_str!("page_settings.rs").matches(&format!("\"{name}\"")).count() > 1, "{name}");
        }
        assert!(found(&["mic".into(), "mute".into()], "Mute or unmute Microphone"));
        assert!(!found(&["mic".into(), "fps".into()], "Microphone"));
        assert_eq!(clip_size(16, 0), "60 MB for 30 s");
        assert_eq!(replay_mb(8, 30, 0), 31);
        assert!(replay_mb(8, 30, 3) > replay_mb(8, 30, 0));
    }
}
