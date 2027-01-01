//! Pure-local studio UI extras persisted beside `prefs_path`.
//! Zero extra crates, zero Windows registry writes, zero silent capture fallbacks.
use replay_clip_core::live_window::{EncodeTarget, OutputResolution};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const MAGIC: &str = "Replay Clip Studio extras 1\n";
const MAX_BYTES: u64 = 128 * 1024;
const MAX_BINDS: usize = 128;

/// Quality and length of one game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Own {
    pub resolution: OutputResolution,
    pub bitrate_mbps: u32,
    pub fps: u32,
    pub replay_ms: u64,
}

#[derive(Debug, Clone)]
pub struct StudioExtras {
    pub resolution: OutputResolution,
    pub bitrate_mbps: u32,
    /// Fetches new versions by itself. Off still allows checking by hand.
    pub auto_update: bool,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    /// Replay turns on by itself when the app starts, with the last sources and sound.
    pub replay_at_start: bool,
    pub close_to_tray: bool,
    pub clip_sound: bool,
    /// Which one, by its name in `desktop_shell::CLIP_SOUNDS`.
    pub clip_tone: String,
    /// Where the "Clip saved" sign shows over the game; empty is off.
    pub sign: String,
    pub clip_folder: Option<PathBuf>,
    pub mixer_vertical: bool,
    /// Recorder's own id for the hardware encoder, or empty for automatic.
    pub encoder: String,
    pub encoder_name: String,
    /// Snapping in the preview and how close, in points.
    pub snap: bool,
    pub snap_px: u32,
    pub snap_edges: bool,
    pub snap_center: bool,
    pub snap_sources: bool,
    pub crop_lines: bool,
    pub lock_preview: bool,
    pub zoom_keys: bool,
    /// The Latest clips column beside the preview.
    pub latest: bool,
    pub animations: bool,
    pub trim_together: bool,
    /// Graphics card to record with, or empty for automatic.
    pub card: String,
    pub card_name: String,
    /// How fast the meters fall: 0 fast, 1 medium, 2 slow.
    pub meter_fall: u32,
    pub safe: bool,
    /// Mouse pointer and the yellow Windows frame in captured windows.
    pub cursor: bool,
    pub border: bool,
    /// The game chosen at the top left: a name from the list, or the path of a
    /// program the person added. Empty for a screen or another window.
    pub preset: String,
    /// Replay turns on by itself when that game opens. Off until chosen.
    pub game_auto: bool,
    /// Also reconnects the last sound setup then. A separate choice, because it
    /// can open a microphone.
    pub game_sound: bool,
    /// Programs the person added to the list themselves.
    pub games: Vec<PathBuf>,
    /// Oldest clips go to the Recycle Bin above this many GB; 0 is off.
    pub limit_gb: u32,
    /// The replay waits in a temporary file, which takes very little memory.
    pub drive: bool,
    /// A recording also has what the replay already held.
    pub lead: bool,
    /// Cameras, texts and other sources are also kept apart, so they can be moved later.
    pub apart: bool,
    /// A clip never repeats what an earlier one already has.
    pub fresh: bool,
    /// Seconds after the press that still belong to the clip.
    pub after_s: u32,
    /// Replay turns on by itself with every recognised game, except these.
    pub any_game: bool,
    pub skip: Vec<String>,
    /// Controller looks the person made and kept: the light color, a space, the words.
    pub pads: Vec<String>,
    /// Button combination on a controller that saves a clip; empty is off.
    pub pad: String,
    /// Games with their own quality and length. "" keeps what all others use while
    /// the settings of `own_now` are the ones in use.
    pub own: BTreeMap<String, Own>,
    pub own_now: String,
    pub keybinds: BTreeMap<String, String>,
}

impl Default for StudioExtras {
    fn default() -> Self {
        let mut keybinds = BTreeMap::new();
        for (k, v) in [
            ("action:arm", "Ctrl+Shift+F7"),
            ("action:stop", "Ctrl+Shift+F8"),
            ("action:record", "Ctrl+Shift+F10"),
            ("action:toggle_preview", "Ctrl+Alt+P"),
            ("audio:mic", "Ctrl+Shift+F6"),
            ("src:eye", "Ctrl+Alt+V"),
            ("src:lock", "Ctrl+Alt+L"),
            ("src:fit", "Ctrl+F"),
            ("src:reset", "Ctrl+Alt+R"),
            ("src:stretch", "Ctrl+S"),
            ("src:center", "Ctrl+D"),
            ("src:edit", "Ctrl+Alt+E"),
            ("app:undo", "Ctrl+Z"),
            ("app:redo", "Ctrl+Y"),
            ("ed:play", "Space"),
            ("ed:in", "I"),
            ("ed:out", "O"),
            ("ed:back", "Comma"),
            ("ed:next", "Period"),
            ("ed:export", "Ctrl+E"),
            ("ed:split", "S"),
            ("ed:full", "F"),
        ] {
            keybinds.insert(k.to_owned(), v.to_owned());
        }
        Self {
            resolution: OutputResolution::Native,
            bitrate_mbps: 8,
            start_with_windows: false,
            start_minimized: true,
            replay_at_start: false,
            close_to_tray: true,
            clip_sound: true,
            clip_tone: "original".into(),
            sign: "top-left".into(),
            clip_folder: None,
            mixer_vertical: true,
            encoder: String::new(),
            encoder_name: String::new(),
            auto_update: true,
            snap: true,
            snap_px: 10,
            snap_edges: true,
            snap_center: true,
            snap_sources: true,
            crop_lines: true,
            lock_preview: false,
            zoom_keys: true,
            latest: true,
            animations: true,
            trim_together: false,
            card: String::new(),
            card_name: String::new(),
            meter_fall: 1,
            safe: false,
            cursor: true,
            border: false,
            preset: String::new(),
            game_auto: false,
            game_sound: false,
            games: vec![],
            limit_gb: 0,
            drive: true,
            lead: false,
            apart: false,
            fresh: false,
            after_s: 0,
            any_game: false,
            skip: vec![],
            pads: vec![],
            pad: String::new(),
            own: BTreeMap::new(),
            own_now: String::new(),
            keybinds,
        }
    }
}

const FLAGS: [&str; 23] = [
    "drive",
    "apart",
    "lead",
    "fresh",
    "any_game",
    "replay_at_start",
    "auto_update",
    "safe",
    "cursor",
    "border",
    "game_auto",
    "game_sound",
    "snap",
    "snap_edges",
    "snap_center",
    "snap_sources",
    "crop_lines",
    "lock_preview",
    "zoom_keys",
    "latest",
    "animations",
    "trim_together",
    "mixer_vertical",
];
/// Raised whenever new default shortcuts are added.
const BIND_SET: u32 = 3;
const NEW_BINDS: &[(u32, &str)] = &[
    (2, "ed:split"),
    (2, "ed:full"),
    (3, "src:stretch"),
    (3, "src:center"),
    (3, "src:edit"),
    (3, "app:undo"),
    (3, "app:redo"),
];

fn own_from(line: &str) -> Option<(String, Own)> {
    let f: Vec<_> = line.split('\t').collect();
    let [name, size, mbps, fps, ms] = f[..] else { return None };
    let o = Own {
        resolution: OutputResolution::parse_key(size)?,
        bitrate_mbps: mbps.parse::<u32>().ok()?.clamp(2, 80),
        fps: fps.parse().ok().filter(|n| matches!(n, 30 | 60))?,
        replay_ms: ms.parse().ok().filter(|n| (5_000..=1_800_000).contains(n))?,
    };
    Some((name.to_owned(), o))
}

impl StudioExtras {
    /// Goes over to a game's own settings, or back to the common ones. `now` is what
    /// is in use; the answer is what to use instead.
    pub fn change_own(&mut self, game: &str, now: Own) -> Option<Own> {
        let to = if self.own.contains_key(game) { game } else { "" };
        if to == self.own_now || self.own.is_empty() {
            return None;
        }
        let next = *self.own.get(to)?;
        self.own.insert(std::mem::replace(&mut self.own_now, to.into()), now);
        Some(next)
    }
    /// Gives a game its own settings, which start as what is in use, or takes them away.
    pub fn set_own(&mut self, game: &str, on: bool, now: Own) -> Option<Own> {
        if on {
            self.own.entry(String::new()).or_insert(now);
            self.own.insert(game.into(), now);
            return self.change_own(game, now);
        }
        let back = (self.own_now == game).then(|| self.change_own("", now)).flatten();
        self.own.remove(game);
        if self.own.len() < 2 {
            (self.own, self.own_now) = Default::default();
        }
        back
    }
    pub fn flag(&mut self, key: &str) -> Option<&mut bool> {
        Some(match key {
            "drive" => &mut self.drive,
            "lead" => &mut self.lead,
            "apart" => &mut self.apart,
            "fresh" => &mut self.fresh,
            "any_game" => &mut self.any_game,
            "replay_at_start" => &mut self.replay_at_start,
            "auto_update" => &mut self.auto_update,
            "safe" => &mut self.safe,
            "cursor" => &mut self.cursor,
            "border" => &mut self.border,
            "game_auto" => &mut self.game_auto,
            "game_sound" => &mut self.game_sound,
            "snap" => &mut self.snap,
            "snap_edges" => &mut self.snap_edges,
            "snap_center" => &mut self.snap_center,
            "snap_sources" => &mut self.snap_sources,
            "crop_lines" => &mut self.crop_lines,
            "lock_preview" => &mut self.lock_preview,
            "zoom_keys" => &mut self.zoom_keys,
            "latest" => &mut self.latest,
            "animations" => &mut self.animations,
            "trim_together" => &mut self.trim_together,
            "mixer_vertical" => &mut self.mixer_vertical,
            _ => return None,
        })
    }
    pub fn sidecar_path(prefs_path: &Path) -> PathBuf {
        prefs_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(".replay-studio-extras-v1.txt")
    }

    pub fn encode_target(&self) -> EncodeTarget {
        EncodeTarget {
            resolution: self.resolution,
            bitrate_mbps: self.bitrate_mbps.clamp(2, 80),
        }
    }

    pub fn reset_keybinds(&mut self) {
        self.keybinds = Self::default().keybinds;
    }

    pub fn bind(&self, id: &str) -> &str {
        self.keybinds.get(id).map(String::as_str).unwrap_or("")
    }

    pub fn set_bind(&mut self, id: &str, combo: &str) {
        let clean = combo.trim();
        if clean.is_empty() {
            self.keybinds.remove(id);
        } else if self.keybinds.len() < MAX_BINDS || self.keybinds.contains_key(id) {
            self.keybinds.insert(id.to_owned(), clean.to_owned());
        }
    }

    /// Another action that would react to the same keys, ignoring `self_id`.
    /// Editor keys and source keys never clash: they work on different pages.
    pub fn conflict_for(&self, self_id: &str, combo: &str, save_combo: &str) -> Option<String> {
        if combo.is_empty() {
            return None;
        }
        if self_id != "action:save" && combo.eq_ignore_ascii_case(save_combo) {
            return Some("action:save".to_owned());
        }
        let page = |id: &str| match id.split(':').next() {
            Some("ed") => 1,
            Some("src") => 2,
            _ => 0,
        };
        for (id, existing) in &self.keybinds {
            let apart = page(id) != page(self_id) && page(id) != 0 && page(self_id) != 0;
            if id != self_id && !apart && existing.eq_ignore_ascii_case(combo) {
                return Some(id.clone());
            }
        }
        None
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let file = match OpenOptions::new().read(true).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() > MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Extras settings file is too large.",
            ));
        }
        let mut text = String::new();
        file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
        Self::from_text(&text)
    }
    pub fn from_text(text: &str) -> io::Result<Self> {
        let mut out = Self::default();
        let body = text.strip_prefix(MAGIC).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid extras settings file.")
        })?;
        // Made before this choice existed: replay stays in memory as it was.
        out.drive = false;
        out.sign.clear();
        let mut custom_binds = BTreeMap::new();
        let mut known = 1;
        for line in body.lines() {
            if let Some(v) = line.strip_prefix("resolution=") {
                if let Some(r) = OutputResolution::parse_key(v) {
                    out.resolution = r;
                }
            } else if let Some(v) = line.strip_prefix("bitrate_mbps=") {
                if let Ok(n) = v.parse::<u32>() {
                    out.bitrate_mbps = n.clamp(2, 80);
                }
            } else if let Some(v) = line.strip_prefix("start_with_windows=") {
                out.start_with_windows = v == "1";
            } else if let Some(v) = line.strip_prefix("start_minimized=") {
                out.start_minimized = v == "1";
            } else if let Some(v) = line.strip_prefix("close_to_tray=") {
                out.close_to_tray = v == "1";
            } else if let Some(v) = line.strip_prefix("clip_sound=") {
                out.clip_sound = v == "1";
            } else if let Some(v) = line.strip_prefix("clip_tone=") {
                // A name from a newer version keeps the default.
                if replay_clip_core::desktop_shell::CLIP_SOUNDS.iter().any(|s| s.0 == v) {
                    out.clip_tone = v.to_owned();
                }
            } else if let Some(v) = line.strip_prefix("sign=") {
                if replay_clip_core::desktop_shell::sign::PLACES.iter().any(|s| s.0 == v) {
                    out.sign = v.to_owned();
                }
            } else if let Some(v) = line.strip_prefix("clip_folder=") {
                out.clip_folder = Some(PathBuf::from(v)).filter(|p| p.is_absolute());
            } else if let Some(v) = line.strip_prefix("encoder=") {
                let (id, name) = v.split_once('\t').unwrap_or((v, ""));
                if id.len() <= 512 && !id.chars().any(char::is_control) {
                    out.encoder = id.to_owned();
                    out.encoder_name = name.chars().filter(|c| !c.is_control()).take(80).collect();
                }
            } else if let Some(v) = line.strip_prefix("card=") {
                let (id, name) = v.split_once('\t').unwrap_or((v, ""));
                if id.len() <= 32 && id.chars().all(|c| c.is_ascii_hexdigit() || c == ':') {
                    out.card = id.to_owned();
                    out.card_name = name.chars().filter(|c| !c.is_control()).take(80).collect();
                }
            } else if let Some(v) = line.strip_prefix("meter_fall=") {
                out.meter_fall = v.parse().unwrap_or(1).min(2);
            } else if let Some(v) = line.strip_prefix("limit_gb=") {
                out.limit_gb = v.parse().unwrap_or(0).min(10_000);
            } else if let Some(v) = line.strip_prefix("game=") {
                let p = PathBuf::from(v);
                if p.is_absolute() && out.games.len() < 64 && !out.games.contains(&p) {
                    out.games.push(p);
                }
            } else if let Some(v) = line.strip_prefix("after_s=") {
                out.after_s = v.parse().unwrap_or(0).min(30);
            } else if let Some(v) = line.strip_prefix("pad=") {
                if replay_clip_core::pad::COMBOS.iter().any(|c| c.0 == v) {
                    out.pad = v.to_owned();
                }
            } else if let Some(v) = line.strip_prefix("pad_look=") {
                if !v.is_empty() && v.len() < 8000 && out.pads.len() < 60 {
                    out.pads.push(v.to_owned());
                }
            } else if let Some(v) = line.strip_prefix("skip=") {
                if !v.is_empty() && out.skip.len() < 200 {
                    out.skip.push(v.to_owned());
                }
            } else if let Some(v) = line.strip_prefix("own_now=") {
                out.own_now = v.to_owned();
            } else if let Some(v) = line.strip_prefix("own=") {
                if let Some((name, o)) = own_from(v).filter(|_| out.own.len() < 200) {
                    out.own.insert(name, o);
                }
            } else if let Some(v) = line.strip_prefix("preset=") {
                out.preset = v.to_owned();
            } else if let Some(v) = line.strip_prefix("snap_px=") {
                out.snap_px = v.parse().unwrap_or(10).clamp(2, 40);
            } else if let Some((flag, v)) = line
                .split_once('=')
                .and_then(|(k, v)| Some((out.flag(k)?, v)))
            {
                *flag = v == "1";
            } else if let Some(v) = line.strip_prefix("binds=") {
                known = v.parse().unwrap_or(1);
            } else if let Some(rest) = line.strip_prefix("bind=") {
                if let Some((k, v)) = rest.split_once('\t') {
                    if !k.is_empty()
                        && !v.is_empty()
                        && custom_binds.len() < MAX_BINDS
                        && !k.chars().any(char::is_control)
                        && !v.chars().any(char::is_control)
                    {
                        custom_binds.insert(k.to_owned(), v.to_owned());
                    }
                }
            }
        }
        if !out.own.contains_key("") {
            (out.own, out.own_now) = Default::default();
        }
        // These became real global shortcuts; the old defaults would have taken
        // common keys such as Save As away from every other program.
        for (id, old, new) in [
            ("action:arm", "Ctrl+Shift+A", "Ctrl+Shift+F7"),
            ("action:stop", "Ctrl+Shift+S", "Ctrl+Shift+F8"),
            ("audio:mic", "Ctrl+Shift+M", "Ctrl+Shift+F6"),
            ("action:mute_all", "Ctrl+Shift+X", ""),
        ] {
            if custom_binds.get(id).is_some_and(|v| v == old) {
                if new.is_empty() {
                    custom_binds.remove(id);
                } else {
                    custom_binds.insert(id.into(), new.into());
                }
            }
        }
        if known < BIND_SET {
            // A saved list replaces the defaults, so shortcuts added since then
            // are filled in once, unless their keys are already taken.
            for (_, id) in NEW_BINDS.iter().filter(|(set, _)| *set > known) {
                let combo = out.bind(id).to_owned();
                if !custom_binds.is_empty() && !custom_binds.values().any(|v| *v == combo) {
                    custom_binds.entry((*id).to_owned()).or_insert(combo);
                }
            }
        }
        if !custom_binds.is_empty() {
            out.keybinds = custom_binds;
        }
        Ok(out)
    }

    pub fn to_text(&self) -> io::Result<String> {
        let mut w = Vec::new();
        w.write_all(MAGIC.as_bytes())?;
        writeln!(w, "resolution={}", self.resolution.key())?;
        writeln!(w, "bitrate_mbps={}", self.bitrate_mbps.clamp(2, 80))?;
        writeln!(
            w,
            "start_with_windows={}",
            if self.start_with_windows { 1 } else { 0 }
        )?;
        writeln!(
            w,
            "start_minimized={}",
            if self.start_minimized { 1 } else { 0 }
        )?;
        writeln!(
            w,
            "close_to_tray={}",
            if self.close_to_tray { 1 } else { 0 }
        )?;
        writeln!(w, "clip_sound={}", if self.clip_sound { 1 } else { 0 })?;
        writeln!(w, "sign={}", self.sign)?;
        writeln!(w, "clip_tone={}", self.clip_tone)?;
        if let Some(p) = self.clip_folder.as_ref().and_then(|p| p.to_str()) {
            writeln!(w, "clip_folder={p}")?;
        }
        if !self.encoder.is_empty() {
            writeln!(w, "encoder={}\t{}", self.encoder, self.encoder_name)?;
        }
        if !self.card.is_empty() {
            writeln!(w, "card={}\t{}", self.card, self.card_name)?;
        }
        writeln!(w, "meter_fall={}", self.meter_fall)?;
        writeln!(w, "limit_gb={}", self.limit_gb)?;
        for g in self.games.iter().filter_map(|g| g.to_str()) {
            writeln!(w, "game={g}")?;
        }
        if !self.preset.is_empty() {
            writeln!(w, "preset={}", self.preset)?;
        }
        writeln!(w, "snap_px={}", self.snap_px)?;
        writeln!(w, "after_s={}", self.after_s)?;
        writeln!(w, "pad={}", self.pad)?;
        for p in self.pads.iter().filter(|p| !p.contains(['\n', '\r'])) {
            writeln!(w, "pad_look={p}")?;
        }
        for g in self.skip.iter().filter(|g| !g.contains(['\n', '\r'])) {
            writeln!(w, "skip={g}")?;
        }
        if !self.own.is_empty() {
            writeln!(w, "own_now={}", self.own_now)?;
        }
        for (g, o) in self.own.iter().filter(|(g, _)| !g.contains(['\n', '\r', '\t'])) {
            let (r, b) = (o.resolution.key(), o.bitrate_mbps);
            writeln!(w, "own={g}\t{r}\t{b}\t{}\t{}", o.fps, o.replay_ms)?;
        }
        let mut all = self.clone();
        for k in FLAGS {
            let on = all.flag(k).is_some_and(|v| *v);
            writeln!(w, "{k}={}", u8::from(on))?;
        }
        writeln!(w, "binds={BIND_SET}")?;
        for (k, v) in &self.keybinds {
            writeln!(w, "bind={k}\t{v}")?;
        }
        String::from_utf8(w).map_err(io::Error::other)
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        static ID: AtomicU64 = AtomicU64::new(0);
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir)?;
        for _ in 0..32 {
            let tmp = dir.join(format!(
                ".replay-extras-{}-{}.tmp",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            let f = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            let res = (|| -> io::Result<()> {
                let mut w = io::BufWriter::new(f);
                w.write_all(self.to_text()?.as_bytes())?;
                w.flush()?;
                w.get_ref().sync_all()?;
                drop(w);
                fs::rename(&tmp, path)
            })();
            if res.is_err() {
                let _ = fs::remove_file(tmp);
            }
            return res;
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Could not reserve extras settings file.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn round_trips_output_flags_and_keybinds() {
        let dir = std::env::temp_dir().join(format!(
            "replay-extras-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join(".replay-studio-extras-v1.txt");
        let mut ex = StudioExtras::default();
        ex.resolution = OutputResolution::P1440;
        ex.bitrate_mbps = 35;
        ex.mixer_vertical = false;
        ex.card = "1002:164e".into();
        ex.limit_gb = 50;
        ex.games = vec!["C:\\Games\\one.exe".into()];
        ex.preset = "Fortnite".into();
        ex.set_bind("scene:Gameplay", "Ctrl+Alt+1");
        ex.save(&path).unwrap();

        let loaded = StudioExtras::load(&path).unwrap();
        assert_eq!(loaded.resolution, OutputResolution::P1440);
        assert_eq!(loaded.bitrate_mbps, 35);
        assert!(!loaded.mixer_vertical);
        assert_eq!((loaded.card.as_str(), loaded.limit_gb), ("1002:164e", 50));
        assert_eq!((&loaded.games, &loaded.preset), (&ex.games, &ex.preset));
        assert!(!loaded.game_auto);
        assert!(!loaded.replay_at_start);
        assert_eq!(loaded.bind("scene:Gameplay"), "Ctrl+Alt+1");
        assert!(
            loaded
                .conflict_for("audio:mic", "Ctrl+Alt+1", "Ctrl+Shift+F9")
                .is_some()
        );
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn new_choices_are_kept_and_an_update_changes_nothing() {
        let old = StudioExtras::from_text(&format!("{MAGIC}limit_gb=5\n")).unwrap();
        assert!(!old.drive && !old.apart && !old.lead && !old.fresh && !old.any_game);
        assert!(old.pad.is_empty() && old.after_s == 0 && old.own.is_empty());
        assert!(StudioExtras::default().drive);
        let all = Own { resolution: OutputResolution::P1080, bitrate_mbps: 16, fps: 60, replay_ms: 30_000 };
        let mut e = StudioExtras { apart: true, pad: "sticks".into(), after_s: 5, any_game: true, skip: vec!["Puck".into()], pads: vec!["#ff5a26 shell=#112233".into()], ..Default::default() };
        assert_eq!(e.set_own("Fortnite", true, all), Some(all));
        let long = Own { replay_ms: 600_000, ..all };
        assert_eq!(e.change_own("Roblox", long), Some(all));
        let mut e = StudioExtras::from_text(&e.to_text().unwrap()).unwrap();
        assert!(e.drive && e.any_game && e.apart);
        assert_eq!((e.pad.as_str(), e.after_s, e.skip.len()), ("sticks", 5, 1));
        assert_eq!(e.pads, ["#ff5a26 shell=#112233"]);
        assert_eq!(e.change_own("Roblox", all), None);
        assert_eq!(e.change_own("Fortnite", all), Some(long));
        assert_eq!(e.set_own("Fortnite", false, long), Some(all));
        assert!(e.own.is_empty() && e.own_now.is_empty());
        let odd = format!("{MAGIC}drive=1\nown=A\tnope\t8\t60\t30000\nown=B\t1080p\t8\t61\t30000\npad=laser\n");
        let odd = StudioExtras::from_text(&odd).unwrap();
        assert!(odd.own.is_empty() && odd.pad.is_empty() && odd.drive);
    }
    #[test]
    fn clip_sound_is_kept_and_an_unknown_one_plays_the_default() {
        // The sign is new: people who already use the app turn it on themselves.
        let old = StudioExtras::from_text(MAGIC).unwrap();
        assert!(old.sign.is_empty() && !StudioExtras::default().sign.is_empty());
        let got = |s: &str| StudioExtras::from_text(&format!("{MAGIC}sign={s}\n")).unwrap().sign;
        assert_eq!((got("bottom").as_str(), got("moon").as_str(), got("").as_str()), ("bottom", "", ""));
        let old = StudioExtras::from_text(&format!("{MAGIC}clip_sound=0\n")).unwrap();
        assert_eq!((old.clip_sound, old.clip_tone.as_str()), (false, "original"));
        for (key, _) in replay_clip_core::desktop_shell::CLIP_SOUNDS {
            let e = StudioExtras { clip_tone: key.into(), ..Default::default() };
            let again = StudioExtras::from_text(&e.to_text().unwrap()).unwrap();
            assert_eq!((again.clip_sound, again.clip_tone.as_str()), (true, key));
        }
        let odd = StudioExtras::from_text(&format!("{MAGIC}clip_tone=laser\n")).unwrap();
        assert_eq!(odd.clip_tone, "original");
    }
    #[test]
    fn new_shortcuts_arrive_once_and_never_take_used_keys() {
        let old = format!("{MAGIC}binds=2\nbind=action:arm\tCtrl+S\n");
        let e = StudioExtras::from_text(&old).unwrap();
        assert_eq!(e.bind("src:stretch"), ""); // Ctrl+S was already used
        assert_eq!(e.bind("src:center"), "Ctrl+D");
        assert_eq!(e.bind("ed:split"), ""); // removed on purpose earlier
        let mut again = StudioExtras::from_text(&e.to_text().unwrap()).unwrap();
        again.set_bind("src:center", "");
        let last = StudioExtras::from_text(&again.to_text().unwrap()).unwrap();
        assert_eq!(last.bind("src:center"), "");
    }
}
