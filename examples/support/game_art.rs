//! Logos next to game names. They are the icons the games themselves put on this PC;
//! nothing is downloaded. A game that is not here gets a small tile with its letters.
use super::*;
use egui::{TextureHandle, TextureId, TextureOptions};
use replay_clip_core::{
    desktop_shell::{program_icon, reg_children, reg_text},
    game_finder::{PRESETS, Places, known},
};
use std::{collections::BTreeMap, path::Path, sync::mpsc};

type Found = (String, Vec<u8>);
#[derive(Default)]
pub(crate) struct GameArt {
    seen: BTreeMap<String, Option<TextureHandle>>,
    coming: Option<mpsc::Receiver<Found>>,
    looked: bool,
}
impl GameArt {
    /// The logo of a preset, or of a program the person added.
    pub(crate) fn of(&mut self, ctx: &egui::Context, id: &str) -> Option<TextureId> {
        if !std::mem::replace(&mut self.looked, true) {
            let (to, from) = mpsc::channel();
            self.coming = Some(from);
            let ctx = ctx.clone();
            let work = move || {
                for g in on_this_pc() {
                    if to.send(g).is_err() {
                        return;
                    }
                }
                ctx.request_repaint();
            };
            let _ = std::thread::Builder::new().name("game logos".into()).spawn(work);
        }
        while let Some((name, px)) = self.coming.as_ref().and_then(|c| c.try_recv().ok()) {
            self.put(ctx, name, Some(px));
        }
        if !self.seen.contains_key(id) && Path::new(id).is_absolute() {
            self.put(ctx, id.to_owned(), program_icon(Path::new(id), 0));
        }
        self.seen.get(id)?.as_ref().map(TextureHandle::id)
    }
    /// A game that is open right now shows where it is.
    pub(crate) fn open(&mut self, ctx: &egui::Context, id: &str, program: impl FnOnce() -> Option<PathBuf>) {
        if self.looked && !self.seen.contains_key(id) {
            let px = program().and_then(|p| program_icon(&p, 0));
            self.put(ctx, id.to_owned(), px);
        }
    }
    fn put(&mut self, ctx: &egui::Context, id: String, px: Option<Vec<u8>>) {
        let tex = px.map(|p| {
            let n = p.len().div_euclid(4).isqrt();
            let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &p);
            ctx.load_texture("game logo", img, TextureOptions::LINEAR)
        });
        if tex.is_some() || !self.seen.contains_key(&id) {
            self.seen.insert(id, tex);
        }
    }
}
/// Letters and digits only, so "Tom Clancy's Rainbow Six® Siege" still matches.
fn plain(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}
fn preset_named(name: &str) -> Option<&'static str> {
    let n = plain(name);
    // Their helpers are listed by similar names and have other icons.
    if ["server", "sdk", "tools", "studio", "vanguard", "autovi"].iter().any(|w| n.contains(w)) {
        return None;
    }
    if n.starts_with("minecraft") {
        return ["minecraft", "minecraftlauncher", "minecraftforwindows"].contains(&n.as_str()).then_some("Minecraft");
    }
    PRESETS.iter().copied().find(|p| n.contains(&plain(p)))
}
/// "C:\Games\x.exe,0", with or without quotes.
fn icon_place(s: &str) -> (PathBuf, i32) {
    let (file, n) = match s.rsplit_once(',') {
        Some((f, n)) if n.trim().parse::<i32>().is_ok() => (f, n.trim().parse().unwrap()),
        _ => (s, 0),
    };
    (PathBuf::from(file.trim().trim_matches('"')), n)
}
fn on_this_pc() -> Vec<Found> {
    let mut out: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let places = Places::of_this_pc();
    for (dir, name) in &places.installed {
        let Some(game) = preset_named(name) else { continue };
        let exe = programs(dir, 4).into_iter().find(|p| known(p, "") == Some(game));
        if let Some(px) = exe.and_then(|p| program_icon(&p, 0)) {
            out.insert(game.into(), px);
        }
    }
    for p in &places.guessed {
        if let Some(game) = known(p, "")
            && !out.contains_key(game)
            && let Some(px) = program_icon(p, 0)
        {
            out.insert(game.into(), px);
        }
    }
    const APPS: &str = r"Microsoft\Windows\CurrentVersion\Uninstall";
    for (machine, root) in [(true, "SOFTWARE"), (true, r"SOFTWARE\WOW6432Node"), (false, "Software")] {
        let key = format!(r"{root}\{APPS}");
        for id in reg_children(machine, &key) {
            let app = format!(r"{key}\{id}");
            let Some(game) = reg_text(machine, &app, "DisplayName").and_then(|n| preset_named(&n)) else { continue };
            if out.contains_key(game) {
                continue;
            }
            let (file, n) = icon_place(&reg_text(machine, &app, "DisplayIcon").unwrap_or_default());
            if let Some(px) = program_icon(&file, n) {
                out.insert(game.into(), px);
            }
        }
    }
    out.into_iter().collect()
}
/// Programs a few folders deep; big games keep them below `Binaries\Win64`.
fn programs(dir: &Path, deep: u32) -> Vec<PathBuf> {
    let (mut exes, mut folders) = (vec![], vec![]);
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten().take(400) {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => folders.push(p),
            _ if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) => exes.push(p),
            _ => (),
        }
    }
    if deep > 0 {
        for f in folders.into_iter().take(60) {
            exes.extend(programs(&f, deep - 1));
        }
    }
    exes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listed_names_find_the_right_preset() {
        for (name, want) in [
            ("Tom Clancy's Rainbow Six® Siege X", Some("Rainbow Six Siege")),
            ("Rainbow Six Siege", Some("Rainbow Six Siege")),
            ("Tom Clancy's Rainbow Six® Siege", Some("Rainbow Six Siege")),
            ("Overwatch 2", Some("Overwatch")),
            ("Overwatch®", Some("Overwatch")),
            ("Apex Legends", Some("Apex Legends")),
            ("Call of Duty®: Black Ops 6", Some("Call of Duty")),
            ("Minecraft Launcher", Some("Minecraft")),
            ("Minecraft Dungeons", None),
            ("Roblox Studio for me", None),
            ("Grand Theft Auto VI", None),
            ("Riot Vanguard", None),
            ("Fortnite", Some("Fortnite")),
            ("Git", None),
        ] {
            assert_eq!(preset_named(name), want, "{name}");
        }
        assert_eq!(icon_place(r#""C:\a b\c.ico",0"#), (r"C:\a b\c.ico".into(), 0));
        assert_eq!(icon_place(r"C:\x, y\c.exe"), (r"C:\x, y\c.exe".into(), 0));
    }
}
