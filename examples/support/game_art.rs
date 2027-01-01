//! Logos next to game names. A game on this PC shows its own icon, one that is not here
//! a tile that comes with the app; nothing is downloaded. Other programs without an icon
//! get a small tile with their letters.
use super::*;
use egui::{TextureHandle, TextureId, TextureOptions};
use replay_clip_core::{
    desktop_shell::{program_icon, reg_children, reg_text},
    game_finder::{PRESETS, Places, known},
};
use std::{collections::BTreeMap, path::Path, sync::mpsc};

type Found = (String, Vec<u8>);
/// White shapes of the presets in their order; see assets/games/README.txt.
static SHAPES: &[u8] = include_bytes!("../../assets/games/logos.bin");
const SIDE: usize = 64;
/// The tile behind each shape, in the same order.
const TILES: [[u8; 3]; 14] = [
    [0x6f, 0x42, 0xe5],
    [0x3d, 0x43, 0x4d],
    [0xe8, 0x40, 0x4f],
    [0x4f, 0x8a, 0x35],
    [0x2f, 0x62, 0xe8],
    [0xd9, 0x8a, 0x1f],
    [0xc0, 0x28, 0x2c],
    [0x3c, 0x40, 0x38],
    [0x0b, 0x74, 0xd6],
    [0x2f, 0x8a, 0x46],
    [0xe3, 0x24, 0x5c],
    [0xe8, 0x8a, 0x16],
    [0x0d, 0x5c, 0x7d],
    [0xd9, 0xa8, 0x0c],
];
/// The tile of a preset: 64 by 64 pixels, red green blue alpha.
fn tile(id: &str) -> Option<Vec<u8>> {
    let n = PRESETS.iter().position(|p| *p == id)?;
    let shape = SHAPES.get(n * SIDE * SIDE..(n + 1) * SIDE * SIDE)?;
    let (half, round) = (SIDE as f32 / 2.0, 14.0);
    let far = |v: usize| ((v as f32 + 0.5 - half).abs() - (half - round)).max(0.0);
    let pixel = |(i, white): (usize, &u8)| {
        let c = TILES[n].map(|c| c + ((255 - c) as u32 * u32::from(*white) / 255) as u8);
        let edge = round - far(i % SIDE).hypot(far(i / SIDE)) + 0.5;
        [c[0], c[1], c[2], (edge.clamp(0.0, 1.0) * 255.0) as u8]
    };
    Some(shape.iter().enumerate().flat_map(pixel).collect())
}
#[derive(Default)]
pub(crate) struct GameArt {
    tiles: BTreeMap<String, TextureHandle>,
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
        if let Some(Some(own)) = self.seen.get(id) {
            return Some(own.id());
        }
        if !self.tiles.contains_key(id) {
            self.tiles.insert(id.to_owned(), texture(ctx, &tile(id)?));
        }
        self.tiles.get(id).map(TextureHandle::id)
    }
    /// A game that is open right now shows where it is.
    pub(crate) fn open(&mut self, ctx: &egui::Context, id: &str, program: impl FnOnce() -> Option<PathBuf>) {
        if self.looked && !self.seen.contains_key(id) {
            let px = program().and_then(|p| program_icon(&p, 0));
            self.put(ctx, id.to_owned(), px);
        }
    }
    fn put(&mut self, ctx: &egui::Context, id: String, px: Option<Vec<u8>>) {
        let tex = px.map(|p| texture(ctx, &p));
        if tex.is_some() || !self.seen.contains_key(&id) {
            self.seen.insert(id, tex);
        }
    }
}
fn texture(ctx: &egui::Context, px: &[u8]) -> TextureHandle {
    let n = px.len().div_euclid(4).isqrt();
    let img = egui::ColorImage::from_rgba_unmultiplied([n, n], px);
    let smooth = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
    ctx.load_texture("game logo", img, smooth)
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
    fn every_preset_has_a_logo() {
        assert_eq!(SHAPES.len(), PRESETS.len() * SIDE * SIDE);
        assert_eq!(TILES.len(), PRESETS.len());
        for p in PRESETS {
            let px = tile(p).unwrap();
            let white = px.chunks_exact(4).filter(|c| c[..3].iter().all(|v| *v > 240)).count();
            assert!((150..2200).contains(&white), "{p}: {white}");
            assert_eq!((px[3], px[(SIDE * SIDE / 2 + SIDE / 2) * 4 + 3]), (0, 255), "{p}");
        }
        assert!(tile("Another game").is_none());
    }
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
