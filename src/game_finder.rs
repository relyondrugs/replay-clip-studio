//! Tells whether a running program is a game, and what it is called. Uses only the
//! program's own path and small files the launchers keep on this PC. Nothing in the
//! program is opened and nothing is sent anywhere.
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub name: String,
    /// Installed by a game launcher or well known. Windows' own guesses are not
    /// sure: its list also holds tools such as mouse software.
    pub sure: bool,
}

/// Games whose program says it all, wherever they are installed.
const KNOWN: &[(&str, &str)] = &[
    ("fortniteclient-win64-shipping", "Fortnite"),
    ("robloxplayerbeta", "Roblox"),
    ("minecraft.windows", "Minecraft"),
    ("rainbowsix*", "Rainbow Six Siege"),
    ("cs2", "Counter-Strike 2"),
    ("r5apex*", "Apex Legends"),
    ("rocketleague", "Rocket League"),
    ("marvel-win64-shipping", "Marvel Rivals"),
    ("fivem*", "FiveM"),
    ("valorant-win64-shipping", "VALORANT"),
    ("league of legends", "League of Legends"),
    ("overwatch", "Overwatch"),
    ("cod", "Call of Duty"),
    ("wow", "World of Warcraft"),
    ("diablo iv", "Diablo IV"),
    ("hearthstone", "Hearthstone"),
    ("osu!", "osu!"),
    ("genshinimpact", "Genshin Impact"),
    ("escapefromtarkov", "Escape from Tarkov"),
    ("gta5", "Grand Theft Auto V"),
    ("gta5_enhanced", "Grand Theft Auto V"),
    ("rdr2", "Red Dead Redemption 2"),
];
/// The list at the top left of the window, most wanted first. Every name is in
/// `KNOWN`, or is Minecraft, which can also be a Java program.
pub const PRESETS: &[&str] = &[
    "Fortnite",
    "Rainbow Six Siege",
    "VALORANT",
    "Minecraft",
    "Roblox",
    "Counter-Strike 2",
    "Apex Legends",
    "Call of Duty",
    "Rocket League",
    "Grand Theft Auto V",
    "FiveM",
    "Overwatch",
    "League of Legends",
    "Marvel Rivals",
];
/// A well-known game, from its program and window title alone.
pub fn known(program: &Path, title: &str) -> Option<&'static str> {
    let stem = program.file_stem()?.to_string_lossy().to_lowercase();
    // Minecraft is a Java program like many others; only its window tells.
    if matches!(stem.as_str(), "java" | "javaw") {
        let mine = ["Minecraft", "Lunar Client", "Badlion"];
        return mine.iter().any(|m| title.starts_with(m)).then_some("Minecraft");
    }
    if stem == "applicationframehost" {
        return (title == "Minecraft").then_some("Minecraft");
    }
    let hit = |p: &str| match p.strip_suffix('*') {
        Some(start) => stem.starts_with(start),
        None => stem == p,
    };
    KNOWN.iter().find(|(p, _)| hit(p)).map(|(_, name)| *name)
}
/// Folders that launchers put games in: the next folder is the game.
const STORES: &[&[&str]] = &[
    &["epic games"],
    &["xboxgames"],
    &["riot games"],
    &["gog games"],
    &["gog galaxy", "games"],
    &["ea games"],
    &["origin games"],
    &["ubisoft game launcher", "games"],
    &["rockstar games"],
];
const NOT_GAME_FOLDERS: &[&str] = &[
    "launcher",
    "directxredist",
    "epic online services",
    "riot client",
    "social club",
    "steamworks shared",
    "steam controller configs",
];
const HELPERS: &[&str] = &[
    "launcher",
    "crash",
    "unins",
    "setup",
    "install",
    "redist",
    "easyanticheat",
    "battleye",
    "editor",
    "bootstrap",
    "webhelper",
    "robloxstudio",
];
/// Steam also sells programs. These are common ones that are not games.
const STEAM_TOOLS: &[&str] = &[
    "228980",  // Steamworks Common Redistributables
    "250820",  // SteamVR
    "365670",  // Blender
    "431730",  // Aseprite
    "431960",  // Wallpaper Engine
    "629520",  // Soundpad
    "993090",  // Lossless Scaling
    "1905180", // OBS Studio
    "2250040", // Crosshair V2
];

/// What the launchers and Windows wrote down, read again now and then.
#[derive(Debug, Default, Clone)]
pub struct Places {
    /// Install folder and name.
    pub installed: Vec<(PathBuf, String)>,
    /// Programs Windows itself treats as games.
    pub guessed: Vec<PathBuf>,
}
impl Places {
    #[cfg(all(windows, feature = "desktop-ui"))]
    pub fn of_this_pc() -> Self {
        use crate::desktop_shell::{reg_children, reg_text};
        let mut p = Self::default();
        if let Some(data) = std::env::var_os("ProgramData") {
            p.epic(&Path::new(&data).join(r"Epic\EpicGamesLauncher\Data\Manifests"));
        }
        let gog = r"SOFTWARE\WOW6432Node\GOG.com\Games";
        for id in reg_children(true, gog) {
            let key = format!(r"{gog}\{id}");
            if let (Some(dir), Some(name)) =
                (reg_text(true, &key, "path"), reg_text(true, &key, "gameName"))
            {
                p.add(dir, &name);
            }
        }
        let ubi = r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs";
        for id in reg_children(true, ubi) {
            if let Some(dir) = reg_text(true, &format!(r"{ubi}\{id}"), "InstallDir") {
                let name = Path::new(&dir).file_name().map(|n| n.to_string_lossy());
                p.add(dir.clone(), &name.unwrap_or_default());
            }
        }
        let seen = r"System\GameConfigStore\Children";
        for id in reg_children(false, seen) {
            let exe = reg_text(false, &format!(r"{seen}\{id}"), "MatchedExeFullPath");
            p.guessed.extend(exe.map(PathBuf::from));
        }
        p
    }
    #[cfg(not(all(windows, feature = "desktop-ui")))]
    pub fn of_this_pc() -> Self {
        Self::default()
    }
    fn add(&mut self, dir: String, name: &str) {
        let (dir, name) = (PathBuf::from(dir), tidy(name));
        // A whole drive or a relative path would match far too much.
        if dir.is_absolute() && dir.components().count() > 2 && !name.is_empty() {
            self.installed.push((dir, name));
        }
    }
    /// One small text file per game installed through Epic.
    pub fn epic(&mut self, manifests: &Path) {
        for p in files(manifests, "item") {
            let Some(text) = small(&p) else { continue };
            let field = |k| json_text(&text, k);
            // Epic marks its engine and add-ons with other categories.
            if !text.contains("\"games\"") {
                continue;
            }
            if let (Some(dir), Some(name)) = (field("InstallLocation"), field("DisplayName")) {
                self.add(dir, &name);
            }
        }
    }
}
fn small(p: &Path) -> Option<String> {
    let ok = fs::metadata(p).ok()?.len() <= 1 << 20;
    ok.then(|| fs::read(p).ok())
        .flatten()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}
fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let list = fs::read_dir(dir).into_iter().flatten().flatten();
    list.map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext)))
        .take(2000)
        .collect()
}
/// The text after `"key":` in a JSON file, or `"key"` in a Steam file.
fn json_text(text: &str, key: &str) -> Option<String> {
    let at = text.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = text[at..].trim_start_matches([' ', '\t', ':']);
    let mut out = String::new();
    let mut it = rest.strip_prefix('"')?.chars();
    while let Some(c) = it.next() {
        match c {
            '"' => return Some(out),
            '\\' => match it.next()? {
                'u' => {
                    let hex: String = it.by_ref().take(4).collect();
                    out.extend(char::from_u32(u32::from_str_radix(&hex, 16).ok()?));
                }
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    None
}
/// "EA SPORTS FC™ 26" reads as "EA SPORTS FC 26".
fn tidy(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control() && !"™®©".contains(*c))
        .collect();
    let words: Vec<&str> = clean.split_whitespace().collect();
    words.join(" ").chars().take(60).collect()
}
fn low(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}
fn inside(program: &str, dir: &Path) -> bool {
    let d = low(dir);
    let rest = program.strip_prefix(d.trim_end_matches('\\'));
    rest.is_some_and(|r| r.starts_with('\\'))
}

fn steam(program: &Path, parts: &[String], common: usize) -> Option<Game> {
    let folder = parts.get(common + 1)?;
    // `ancestors` counts from the program upwards.
    let apps = program.ancestors().nth(parts.len() - common)?;
    for f in files(apps, "acf") {
        let Some(text) = small(&f) else { continue };
        if json_text(&text, "installdir").is_some_and(|d| d.eq_ignore_ascii_case(folder)) {
            let id = json_text(&text, "appid")?;
            if STEAM_TOOLS.contains(&id.as_str()) {
                return None;
            }
            let name = tidy(&json_text(&text, "name")?);
            return Some(Game { name, sure: true });
        }
    }
    Some(Game {
        name: tidy(folder),
        sure: false,
    })
}
fn look_up(program: &Path, places: &Places) -> Option<Game> {
    let whole = low(program);
    let stem = program.file_stem()?.to_string_lossy().to_lowercase();
    if HELPERS.iter().any(|h| stem.contains(h)) {
        return None;
    }
    let game = |name: &str, sure| {
        Some(Game {
            name: tidy(name),
            sure,
        })
    };
    if let Some(name) = known(program, "") {
        return game(name, true);
    }
    let parts: Vec<String> = program
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let lower: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
    let blocked = |f: &str| NOT_GAME_FOLDERS.contains(&f) || f.starts_with("ue_");
    let after = |store: &[&str]| {
        let at = lower.windows(store.len()).position(|w| w == store)? + store.len();
        // The program itself must be somewhere below the game's folder.
        (at + 1 < parts.len()).then_some(at)
    };
    if let Some(at) = after(&["steamapps", "common"]) {
        return match blocked(&lower[at]) {
            true => None,
            false => steam(program, &parts, at - 1),
        };
    }
    if let Some((_, name)) = places.installed.iter().find(|(d, _)| inside(&whole, d)) {
        return game(name, true);
    }
    for store in STORES {
        if let Some(at) = after(store) {
            return match blocked(&lower[at]) {
                true => None,
                false => game(&parts[at], true),
            };
        }
    }
    if !matches!(stem.as_str(), "java" | "javaw") && places.guessed.iter().any(|g| low(g) == whole)
    {
        return game(&program.file_stem()?.to_string_lossy(), false);
    }
    None
}

/// Remembers its answers, so an open program costs one look only.
#[derive(Default)]
pub struct Finder {
    answers: Vec<(PathBuf, Option<Game>)>,
    places: Option<(Places, Instant)>,
}
impl Finder {
    pub fn with(places: Places) -> Self {
        Self {
            answers: vec![],
            places: Some((places, Instant::now())),
        }
    }
    pub fn game(&mut self, program: &Path, title: &str) -> Option<Game> {
        // Asked every time, because the title decides for some programs.
        if let Some(name) = known(program, title) {
            return Some(Game {
                name: name.into(),
                sure: true,
            });
        }
        let stem = program.file_stem()?.to_string_lossy().to_lowercase();
        if matches!(stem.as_str(), "java" | "javaw" | "applicationframehost") {
            return None;
        }
        if let Some((_, g)) = self.answers.iter().find(|(p, _)| p == program) {
            return g.clone();
        }
        let old = |t: &Instant| t.elapsed() > Duration::from_secs(60);
        if self.places.as_ref().is_none_or(|(_, t)| old(t)) {
            self.places = Some((Places::of_this_pc(), Instant::now()));
        }
        let g = look_up(program, &self.places.as_ref()?.0);
        if self.answers.len() >= 200 {
            self.answers.clear();
        }
        self.answers.push((program.to_owned(), g.clone()));
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn find(p: &str, places: &Places) -> Option<(String, bool)> {
        look_up(Path::new(p), places).map(|g| (g.name, g.sure))
    }
    fn sure(n: &str) -> Option<(String, bool)> {
        Some((n.into(), true))
    }
    #[test]
    fn every_preset_can_be_recognised() {
        for p in PRESETS {
            assert!(KNOWN.iter().any(|(_, n)| n == p), "{p}");
        }
        let k = |p: &str, t: &str| known(Path::new(p), t);
        assert_eq!(k("RainbowSix_Vulkan.exe", ""), Some("Rainbow Six Siege"));
        assert_eq!(k("r5apex_dx12.exe", ""), Some("Apex Legends"));
        assert_eq!(k("FiveM_b3095_GTAProcess.exe", ""), Some("FiveM"));
        assert_eq!(k("javaw.exe", "Minecraft 1.21.4"), Some("Minecraft"));
        assert_eq!(k("javaw.exe", "My notes"), None);
        assert_eq!(k("ApplicationFrameHost.exe", "Calculator"), None);
        assert_eq!(k("codecs.exe", ""), None);
    }
    #[test]
    #[cfg(windows)]
    fn launcher_folders_name_their_games_and_helpers_are_not_games() {
        let p = Places {
            installed: vec![(r"D:\Stuff\Witcher".into(), "The Witcher 3".into())],
            guessed: vec![r"C:\Games\Skate.exe".into(), r"C:\x\javaw.exe".into()],
        };
        for (path, want) in [
            (r"C:\Program Files\Epic Games\Aimlabs\AimLab_tb.exe", sure("Aimlabs")),
            (r"C:\XboxGames\Halo Infinite\Content\Halo.exe", sure("Halo Infinite")),
            (r"C:\Riot Games\League of Legends\Game\League of Legends.exe", sure("League of Legends")),
            (r"C:\Riot Games\Riot Client\RiotClientServices.exe", None),
            (r"E:\Any\RobloxPlayerBeta.exe", sure("Roblox")),
            (r"C:\Program Files\Epic Games\Fortnite\Win64\FortniteLauncher.exe", None),
            (r"C:\Program Files\Epic Games\UE_5.4\Engine\Binaries\Tool.exe", None),
            (r"C:\Program Files\Epic Games\Loose.exe", None),
            (r"d:\stuff\witcher\bin\witcher3.exe", sure("The Witcher 3")),
            (r"D:\Stuff\Witcher 2\bin\witcher2.exe", None),
            (r"C:\games\skate.exe", Some(("skate".into(), false))),
            (r"C:\x\javaw.exe", None),
            (r"C:\Program Files\Google\Chrome\Application\chrome.exe", None),
        ] {
            assert_eq!(find(path, &p), want, "{path}");
        }
    }
    #[test]
    fn steam_and_epic_files_give_the_real_name() {
        let d = std::env::temp_dir().join(format!("replay-games-{}", std::process::id()));
        let apps = d.join("steamapps");
        let exe = |f: &str| apps.join("common").join(f).join("bin").join("play.exe");
        fs::create_dir_all(&apps).unwrap();
        let acf = |id: &str, name: &str, dir: &str| {
            let t = format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"installdir\"\t\t\"{dir}\"\n}}"
            );
            fs::write(apps.join(format!("appmanifest_{id}.acf")), t).unwrap();
        };
        acf("3405690", "EA SPORTS FC™ 26", "FC 26");
        acf("431960", "Wallpaper Engine", "wallpaper_engine");
        let none = Places::default();
        let ask = |f: &str| look_up(&exe(f), &none).map(|g| (g.name, g.sure));
        assert_eq!(ask("fc 26"), sure("EA SPORTS FC 26"));
        assert_eq!(ask("wallpaper_engine"), None);
        assert_eq!(ask("Left Over"), Some(("Left Over".into(), false)));

        let items = d.join("Manifests");
        fs::create_dir(&items).unwrap();
        let home = d.join("My Game");
        let json = |kind: &str, dir: &Path| {
            format!(
                "{{\"DisplayName\": \"Rocket \\u0041\", \"InstallLocation\": \"{}\", \"AppCategories\": [\"{kind}\"]}}",
                dir.to_string_lossy().replace('\\', "\\\\")
            )
        };
        fs::write(items.join("a.item"), json("games", &home)).unwrap();
        fs::write(items.join("b.item"), json("engines", &d.join("Engine"))).unwrap();
        fs::write(items.join("c.item"), "{broken").unwrap();
        let mut p = Places::default();
        p.epic(&items);
        assert_eq!(p.installed, [(home.clone(), "Rocket A".to_owned())]);
        let g = look_up(&home.join("x.exe"), &p).unwrap();
        assert_eq!((g.name.as_str(), g.sure), ("Rocket A", true));
        fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn minecraft_is_told_by_its_window_and_answers_are_kept() {
        let mut f = Finder::with(Places::default());
        let java = Path::new("/any/javaw.exe");
        assert!(f.game(java, "Minecraft 1.21").is_some_and(|g| g.sure));
        assert_eq!(f.game(java, "Some tool"), None);
        assert_eq!(f.game(Path::new("/any/notes.exe"), "Notes"), None);
        assert_eq!(f.answers.len(), 1);
    }
}
