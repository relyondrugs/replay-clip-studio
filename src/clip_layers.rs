//! Things that lie over a clip: cameras, texts and so on that were recorded apart and can
//! still be moved or taken out, and the text, pictures and music added in the Editor.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::clip_style::Tone;

/// Middle and size as parts of the picture that gets saved, so a place means the same in
/// the Editor and in the file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    /// Width as a part of the picture's width; for text the height of a line as a part of
    /// its short side.
    pub size: f32,
}
impl Place {
    fn valid(&self) -> bool {
        [self.x, self.y].iter().all(|v| (-1.0..=2.0).contains(v)) && (0.005..=4.0).contains(&self.size)
    }
}
/// A source that no longer is where it was recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct Moved {
    pub id: String,
    /// `None` takes it out of the picture.
    pub to: Option<Place>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Font {
    #[default]
    Bold,
    Heavy,
    Fun,
    Typed,
    Book,
}
impl Font {
    pub const ALL: [(Font, &'static str); 5] = [
        (Font::Bold, "Bold"),
        (Font::Heavy, "Heavy"),
        (Font::Fun, "Comic"),
        (Font::Typed, "Typewriter"),
        (Font::Book, "Serif"),
    ];
    fn file(self) -> &'static str {
        match self {
            Font::Bold => "segoeuib.ttf",
            Font::Heavy => "impact.ttf",
            Font::Fun => "comicbd.ttf",
            Font::Typed => "consolab.ttf",
            Font::Book => "georgiab.ttf",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Edge {
    #[default]
    Outline,
    Shadow,
    Box,
    None,
}
impl Edge {
    pub const ALL: [(Edge, &'static str); 4] = [
        (Edge::Outline, "Outline"),
        (Edge::Shadow, "Shadow"),
        (Edge::Box, "Box"),
        (Edge::None, "Plain"),
    ];
}
#[derive(Clone, Debug, PartialEq)]
pub struct Words {
    pub text: String,
    pub font: Font,
    pub color: [u8; 3],
    pub edge: Edge,
}
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Words(Words),
    /// A picture or GIF, and its height divided by its width.
    Picture(PathBuf, f32),
}
#[derive(Clone, Debug, PartialEq)]
pub struct Added {
    /// Stays the same while it is edited.
    pub key: u64,
    pub what: What,
    pub place: Place,
    /// When it shows, in clip milliseconds.
    pub span: [u64; 2],
    pub fade: bool,
}
pub const FADE_MS: u64 = 300;
impl Added {
    /// Where it lies on a picture of this size: x, y, width, height.
    pub fn rect(&self, canvas: [f32; 2]) -> [f32; 4] {
        let p = self.place;
        let [w, h] = match &self.what {
            What::Words(t) => {
                let em = p.size * canvas[0].min(canvas[1]);
                extent(t).map(|n| n * em)
            }
            What::Picture(_, tall) => [p.size * canvas[0], p.size * canvas[0] * tall],
        };
        [p.x * canvas[0] - w / 2.0, p.y * canvas[1] - h / 2.0, w, h]
    }
    /// How visible it is at a moment of the result when it shows from `a` to `b`.
    pub fn strength(&self, [a, b]: [u64; 2], at: u64) -> f32 {
        if at < a || at >= b {
            return 0.0;
        }
        if !self.fade {
            return 1.0;
        }
        let f = fade_ms([a, b]) as f32;
        ((at - a) as f32 / f).min((b - at) as f32 / f).min(1.0)
    }
}
pub(crate) fn fade_ms([a, b]: [u64; 2]) -> u64 {
    FADE_MS.min(b.saturating_sub(a) / 2).max(1)
}
#[derive(Clone, Debug, PartialEq)]
pub struct Music {
    pub path: PathBuf,
    pub gain: f32,
    /// Where in the song it begins.
    pub skip_ms: u64,
    /// When it begins in the result.
    pub at_ms: u64,
    /// Softly in at its start and out at the end of the clip.
    pub fade: bool,
    /// How long the song is.
    pub len_ms: u64,
    /// Playback started in the middle of it, so there is no start to soften.
    pub begun: bool,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Extra {
    pub moved: Vec<Moved>,
    pub added: Vec<Added>,
    pub music: Option<Music>,
}
pub const MAX_ADDED: usize = 24;
impl Extra {
    pub fn is_empty(&self) -> bool {
        self.moved.is_empty() && self.added.is_empty() && self.music.is_none()
    }
    pub(crate) fn valid(&self) -> bool {
        self.moved.iter().all(|m| m.to.is_none_or(|p| p.valid()))
            && self.added.len() <= MAX_ADDED
            && self.added.iter().all(|a| {
                a.place.valid()
                    && a.span[0] < a.span[1]
                    && match &a.what {
                        What::Words(t) => t.text.chars().count() <= 500,
                        What::Picture(_, tall) => (0.01..=100.0).contains(tall),
                    }
            })
            && self.music.as_ref().is_none_or(|m| (0.0..=2.0).contains(&m.gain))
    }
}

// --------------------------------------------------------- sources recorded apart
pub type Area = [i32; 4];
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: String,
    pub kind: String,
    pub name: String,
    /// x, y, width, height in the clip.
    pub area: Area,
    /// The same without the empty edge around it.
    pub pic: Area,
    /// Its picture, what was behind it and how much it covers, in the second video.
    pub look: Area,
    pub back: Area,
    pub cover: Option<Area>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub at_us: u64,
    pub layers: Vec<Layer>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Parts {
    pub file: PathBuf,
    pub size: [u32; 2],
    /// How much later than the clip the second video begins.
    pub offset_us: i64,
    pub layouts: Vec<Layout>,
}
const END: &[u8; 8] = b"RCSPART1";
/// Where the second video of a clip is, if it has one.
pub fn parts_file(clip: &Path) -> Option<PathBuf> {
    let mut name = clip.file_name()?.to_owned();
    name.push(".parts");
    Some(clip.parent()?.join(".replay-parts").join(name))
}
/// Keeps the second video with a clip that got another name.
pub fn rename_parts(from: &Path, to: &Path) -> io::Result<()> {
    match (parts_file(from), parts_file(to)) {
        (Some(a), Some(b)) if a.is_file() => fs::rename(a, b),
        _ => Ok(()),
    }
}
/// Second videos whose clip is gone or was replaced, for cleaning up. Only files this app
/// itself names, and none that it can not read.
#[cfg(feature = "desktop-ui")]
pub fn left_over(folder: &Path) -> Vec<PathBuf> {
    let Ok(list) = fs::read_dir(folder.join(".replay-parts")) else {
        return vec![];
    };
    let over = |e: &fs::DirEntry| -> Option<bool> {
        let name = e.file_name();
        let clip = folder.join(name.to_str()?.strip_suffix(".parts")?);
        // One that was written just now may still be on its way.
        if e.metadata().ok()?.modified().ok()?.elapsed().ok()?.as_secs() < 30 {
            return None;
        }
        let bytes = manifest(&e.path())?["clip"].as_u64()?;
        match fs::metadata(clip) {
            Ok(m) => Some(m.len() != bytes),
            Err(e) => Some(e.kind() == io::ErrorKind::NotFound),
        }
    };
    list.flatten().filter(|e| over(e) == Some(true)).map(|e| e.path()).collect()
}
/// How much room the second video of a clip takes.
pub fn parts_bytes(clip: &Path) -> u64 {
    parts_file(clip).and_then(|p| fs::metadata(p).ok()).map_or(0, |m| m.len())
}
/// The list at the end of a second video.
#[cfg(feature = "desktop-ui")]
fn manifest(file: &Path) -> Option<serde_json::Value> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(file).ok()?;
    let mut end = [0; 12];
    f.seek(SeekFrom::End(-12)).ok()?;
    f.read_exact(&mut end).ok()?;
    let n = u32::from_le_bytes(end[..4].try_into().unwrap());
    if &end[4..] != END || n > 8 << 20 {
        return None;
    }
    f.seek(SeekFrom::End(-12 - i64::from(n))).ok()?;
    let mut text = vec![0; n as usize];
    f.read_exact(&mut text).ok()?;
    serde_json::from_slice(&text).ok()
}
impl Parts {
    /// `None` when the clip has none, or was changed since.
    #[cfg(feature = "desktop-ui")]
    pub fn of(clip: &Path) -> Option<Arc<Parts>> {
        let file = parts_file(clip)?;
        let list = manifest(&file)?;
        let parts = Self::read(file, &list, fs::metadata(clip).ok()?.len())?;
        Some(Arc::new(parts))
    }
    #[cfg(feature = "desktop-ui")]
    fn read(file: PathBuf, v: &serde_json::Value, clip_bytes: u64) -> Option<Parts> {
        if v["v"] != 1 || v["clip"] != clip_bytes {
            return None;
        }
        let side = |k: &str| v[k].as_u64().filter(|n| (64..=3840).contains(n)).map(|n| n as u32);
        let size = [side("w")?, side("h")?];
        let area = |v: &serde_json::Value, inside: bool| -> Option<Area> {
            let n: Vec<i32> = v.as_array()?.iter().filter_map(|n| n.as_i64()?.try_into().ok()).collect();
            let a: Area = n.try_into().ok()?;
            let fits = |i: usize| a[i] >= 0 && a[i + 2] <= size[i] as i32 - a[i];
            let sane = a[2] > 0 && a[3] > 0 && a.iter().all(|n| n.abs() <= 32_768);
            (sane && (!inside || fits(0) && fits(1))).then_some(a)
        };
        let mut layouts = vec![];
        for l in v["layouts"].as_array()? {
            let mut layers = vec![];
            for s in l["layers"].as_array()?.iter().take(16) {
                let text = |k: &str| s[k].as_str().unwrap_or_default().chars().take(128).collect::<String>();
                layers.push(Layer {
                    id: text("id"),
                    kind: text("kind"),
                    name: text("name"),
                    area: area(&s["box"], false)?,
                    pic: area(&s["pic"], false)?,
                    look: area(&s["look"], true)?,
                    back: area(&s["back"], true)?,
                    cover: match &s["cover"] {
                        serde_json::Value::Null => None,
                        c => Some(area(c, true)?),
                    },
                });
            }
            layouts.push(Layout { at_us: l["atUs"].as_u64()?, layers });
        }
        if layouts.len() > 1000 || !layouts.iter().any(|l| !l.layers.is_empty()) || !layouts.is_sorted_by_key(|l| l.at_us) {
            return None;
        }
        Some(Parts { file, size, offset_us: v["offsetUs"].as_i64()?, layouts })
    }
    /// The same for a picture of this size. Some encoders round the rows up to 16.
    pub fn sized(mut self: Arc<Self>, size: [u32; 2]) -> Option<Arc<Self>> {
        let [w, h] = self.size;
        if size[0] != w || !(h..h + 16).contains(&size[1]) {
            return None;
        }
        Arc::make_mut(&mut self).size = size;
        Some(self)
    }
    pub fn at_us(&self, us: u64) -> &[Layer] {
        let n = self.layouts.partition_point(|l| l.at_us <= us);
        n.checked_sub(1).map_or(&[], |n| &self.layouts[n].layers)
    }
    /// Every source once, with a name for a list.
    pub fn sources(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String, String)> = vec![];
        for l in self.layouts.iter().flat_map(|l| &l.layers) {
            if out.iter().any(|o| o.0 == l.id) {
                continue;
            }
            let base = match l.kind.as_str() {
                _ if !l.name.is_empty() => l.name.clone(),
                "camera" => "Camera".into(),
                "text" => "Text".into(),
                "browser" => "Web page".into(),
                "image" => "Picture".into(),
                "media" => "Video".into(),
                "pad" => "Controller".into(),
                _ => "Source".into(),
            };
            let n = out.iter().filter(|o| o.1 == base).count();
            let name = if n == 0 { base.clone() } else { format!("{base} {}", n + 1) };
            out.push((l.id.clone(), base, name));
        }
        out.into_iter().map(|(id, _, name)| (id, name)).collect()
    }
}
/// Which sources are taken off the picture, and which of those go back where they were
/// because they only overlap one that was moved.
pub fn affected(layers: &[Layer], moved: &[Moved]) -> (Vec<usize>, Vec<usize>) {
    let own = |l: &Layer| moved.iter().any(|m| m.id == l.id);
    let mut off: Vec<bool> = layers.iter().map(own).collect();
    let touch = |a: Area, b: Area| {
        a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
    };
    loop {
        let more = (0..layers.len()).find(|i| {
            !off[*i] && (0..layers.len()).any(|j| off[j] && touch(layers[*i].area, layers[j].area))
        });
        match more {
            Some(i) => off[i] = true,
            None => break,
        }
    }
    let off: Vec<usize> = (0..layers.len()).filter(|i| off[*i]).collect();
    let back = off.iter().copied().filter(|i| !own(&layers[*i])).collect();
    (off, back)
}
/// How much a thing covers, without the small faults of a compressed video.
fn soft(v: u8) -> u32 {
    ((u32::from(v).saturating_sub(6)) * 255 / 243).min(255)
}
/// The same as the saved file gets, on two small pictures of the same size. What was moved
/// is taken out of `main`; the answer is a picture with only the moved sources, each where
/// it lies in the second video, ready to be drawn anywhere. `colored` says that `main`
/// has its look already, which the spots that change then get here.
#[allow(clippy::too_many_arguments)]
pub fn compose(
    main: &mut [u8],
    second: &[u8],
    [w, h]: [usize; 2],
    parts: &Parts,
    layers: &[Layer],
    moved: &[Moved],
    tone: Option<&Tone>,
    colored: bool,
) -> Vec<u8> {
    let mut sheet = vec![0; main.len()];
    if main.len() != w * h * 4 || second.len() != main.len() {
        return sheet;
    }
    let (kx, ky) = (w as f32 / parts.size[0] as f32, h as f32 / parts.size[1] as f32);
    // Every place of `area` inside the picture, with the matching ones in the second video.
    let each = |area: Area, from: [Area; 2], f: &mut dyn FnMut(usize, [usize; 2])| {
        let (x0, x1) = (area[0] as f32 * kx, (area[0] + area[2]) as f32 * kx);
        let (y0, y1) = (area[1] as f32 * ky, (area[1] + area[3]) as f32 * ky);
        let (gx, gy) = (from.map(|t| t[2] as f32 / area[2] as f32), from.map(|t| t[3] as f32 / area[3] as f32));
        for y in (y0.round().max(0.0) as usize)..(y1.round().clamp(0.0, h as f32) as usize) {
            for x in (x0.round().max(0.0) as usize)..(x1.round().clamp(0.0, w as f32) as usize) {
                let at = [0, 1].map(|i| {
                    let sx = from[i][0] as f32 * kx + (x as f32 + 0.5 - x0) * gx[i];
                    let sy = from[i][1] as f32 * ky + (y as f32 + 0.5 - y0) * gy[i];
                    (sy.max(0.0) as usize).min(h - 1) * w + (sx.max(0.0) as usize).min(w - 1)
                });
                f(y * w + x, at);
            }
        }
    };
    let (off, back) = affected(layers, moved);
    let mut spots = vec![false; if colored && tone.is_some() { w * h } else { 0 }];
    for l in off.iter().map(|i| &layers[*i]) {
        each(l.area, [l.back, l.cover.unwrap_or(l.back)], &mut |to, [b, c]| {
            if l.cover.is_none() || second[c * 4 + 1] > 8 {
                main[to * 4..to * 4 + 3].copy_from_slice(&second[b * 4..b * 4 + 3]);
                if let Some(s) = spots.get_mut(to) {
                    *s = true;
                }
            }
        });
    }
    for l in back.iter().map(|i| &layers[*i]) {
        let area = if l.cover.is_some() { l.area } else { l.pic };
        let look = if l.cover.is_some() { l.look } else { inner(l) };
        each(area, [look, l.cover.unwrap_or(look)], &mut |to, [s, c]| {
            let a = if l.cover.is_some() { soft(second[c * 4 + 1]) } else { 255 };
            if spots.get(to) == Some(&false) {
                return;
            }
            for i in 0..3 {
                let v = u32::from(main[to * 4 + i]) * (255 - a) / 255 + u32::from(second[s * 4 + i]).min(a);
                main[to * 4 + i] = v.min(255) as u8;
            }
        });
    }
    match tone {
        Some(t) if colored => paint_spots(t, main, &spots),
        Some(t) => t.paint(main),
        None => (),
    }
    let mut spots = vec![false; if tone.is_some() { w * h } else { 0 }];
    for l in layers.iter().filter(|l| moved.iter().any(|m| m.id == l.id && m.to.is_some())) {
        let (look, cover) = (l.look, l.cover.unwrap_or(l.look));
        let (x0, y0) = ((look[0] as f32 * kx) as usize, (look[1] as f32 * ky) as usize);
        let x1 = (((look[0] + look[2]) as f32 * kx).ceil() as usize).min(w);
        let y1 = (((look[1] + look[3]) as f32 * ky).ceil() as usize).min(h);
        let (dx, dy) = ((cover[0] - look[0]) as f32 * kx, (cover[1] - look[1]) as f32 * ky);
        for y in y0..y1 {
            for x in x0..x1 {
                let c = ((y as f32 + dy) as usize).min(h - 1) * w + ((x as f32 + dx) as usize).min(w - 1);
                let a = if l.cover.is_some() { soft(second[c * 4 + 1]) } else { 255 };
                if a == 0 {
                    continue;
                }
                let at = (y * w + x) * 4;
                for i in 0..3 {
                    sheet[at + i] = (u32::from(second[at + i]) * 255 / a).min(255) as u8;
                }
                sheet[at + 3] = a as u8;
                if let Some(s) = spots.get_mut(at / 4) {
                    *s = true;
                }
            }
        }
    }
    if let Some(t) = tone {
        paint_spots(t, &mut sheet, &spots);
    }
    for px in sheet.chunks_exact_mut(4).filter(|p| p[3] > 0 && p[3] < 255) {
        let a = u32::from(px[3]);
        px[..3].iter_mut().for_each(|v| *v = (u32::from(*v) * a / 255) as u8);
    }
    sheet
}
/// Gives only some pixels their look, on a few cores when there are many.
fn paint_spots(t: &Tone, px: &mut [u8], spots: &[bool]) {
    let at: Vec<usize> = (0..spots.len()).filter(|i| spots[*i]).collect();
    let mut some: Vec<u8> = at.iter().flat_map(|i| px[i * 4..i * 4 + 4].iter().copied()).collect();
    let part = (some.len() / 4).div_ceil(6).max(4096) * 4;
    std::thread::scope(|s| {
        for c in some.chunks_mut(part) {
            s.spawn(move || t.paint(c));
        }
    });
    for (i, c) in at.iter().zip(some.chunks_exact(4)) {
        px[i * 4..i * 4 + 3].copy_from_slice(&c[..3]);
    }
}
/// The picture of a source without the empty edge around it.
pub fn inner(l: &Layer) -> Area {
    let (kx, ky) = (l.look[2] as f32 / l.area[2] as f32, l.look[3] as f32 / l.area[3] as f32);
    let even = |v: f32| (v / 2.0).round() as i32 * 2;
    let x = l.look[0] + even((l.pic[0] - l.area[0]) as f32 * kx);
    let y = l.look[1] + even((l.pic[1] - l.area[1]) as f32 * ky);
    [x, y, even(l.pic[2] as f32 * kx).max(2), even(l.pic[3] as f32 * ky).max(2)]
}
/// The part of the clip a source is shown in, and the matching parts of the second video:
/// its picture and how much it covers.
pub fn shown(l: &Layer) -> (Area, Area, Option<Area>) {
    let look = inner(l);
    let cover = l.cover.map(|c| [look[0] - l.look[0] + c[0], look[1] - l.look[1] + c[1], look[2], look[3]]);
    (l.pic, look, cover)
}
/// Where a moved source lies on a picture of this size.
pub fn moved_rect(l: &Layer, to: Place, canvas: [f32; 2]) -> [f32; 4] {
    let area = l.pic;
    let w = to.size * canvas[0];
    let h = w * area[3] as f32 / area[2] as f32;
    [to.x * canvas[0] - w / 2.0, to.y * canvas[1] - h / 2.0, w, h]
}

// ------------------------------------------------------------------------ text
#[cfg(windows)]
mod words {
    use super::*;
    use ab_glyph::{Font as _, FontRef, Glyph, PxScale, ScaleFont as _, point};
    use std::{collections::HashMap, sync::Mutex};

    type Face = Option<&'static FontRef<'static>>;
    /// A font of Windows, read once and only as far as it is used.
    fn face(file: &'static str) -> Face {
        static KNOWN: Mutex<Option<HashMap<&str, Face>>> = Mutex::new(None);
        let mut known = KNOWN.lock().unwrap_or_else(|p| p.into_inner());
        *known.get_or_insert_default().entry(file).or_insert_with(|| {
            let dir = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
            let bytes = crate::tools::map_font(&Path::new(&dir).join("Fonts").join(file))?;
            let f = FontRef::try_from_slice_and_index(bytes, 0).ok()?;
            Some(Box::leak(Box::new(f)))
        })
    }
    /// Letters that the chosen font does not have come from these.
    const MORE: [&str; 7] = ["segoeuib.ttf", "YuGothB.ttc", "malgunbd.ttf", "msyhbd.ttc", "seguisym.ttf", "seguiemj.ttf", "arial.ttf"];
    fn font_for(c: char, first: &'static str) -> Face {
        std::iter::once(first).chain(MORE).filter_map(face).find(|f| f.glyph_id(c).0 != 0).or_else(|| face(first))
    }
    /// Glyphs at 1 em, their lines one below the other, and the size of it all.
    fn lay(t: &Words) -> (Vec<(Glyph, &'static FontRef<'static>)>, [f32; 2]) {
        const LINE: f32 = 1.15;
        let (mut out, mut widths, mut from) = (vec![], vec![], vec![]);
        for (n, line) in t.text.lines().take(20).enumerate() {
            let (mut x, mut last) = (0.0, None);
            from.push(out.len());
            for c in line.chars().filter(|c| !c.is_control() && !('\u{fe00}'..='\u{fe0f}').contains(c)) {
                let Some(f) = font_for(c, t.font.file()) else { continue };
                // An em is the size of the letters, not of the whole line.
                let px = f.units_per_em().map_or(1.0, |u| f.height_unscaled() / u);
                let s = f.as_scaled(PxScale::from(px));
                let id = f.glyph_id(c);
                if let Some((g, p)) = last
                    && std::ptr::eq(f, g)
                {
                    x += s.kern(p, id);
                }
                out.push((id.with_scale_and_position(PxScale::from(px), point(x, 0.9 + n as f32 * LINE)), f));
                x += s.h_advance(id);
                last = Some((f, id));
            }
            widths.push(x);
        }
        let w = widths.iter().copied().fold(0.3, f32::max);
        from.push(out.len());
        for (n, wide) in widths.iter().enumerate() {
            for (g, _) in &mut out[from[n]..from[n + 1]] {
                g.position.x += (w - wide) / 2.0;
            }
        }
        (out, [w, widths.len().max(1) as f32 * LINE])
    }
    /// Room around the letters for an outline, a shadow or a box.
    const ROOM: [f32; 2] = [0.28, 0.14];
    /// Width and height when a letter is 1 high.
    pub fn extent(t: &Words) -> [f32; 2] {
        let [w, h] = lay(t).1;
        [w + 2.0 * ROOM[0], h + 2.0 * ROOM[1]]
    }
    /// The text as a picture of this size, not premultiplied.
    pub fn draw(t: &Words, [w, h]: [usize; 2]) -> Vec<u8> {
        let (glyphs, [_, tall]) = lay(t);
        let em = h as f32 / (tall + 2.0 * ROOM[1]);
        let mut ink = vec![0f32; w * h];
        for (mut g, f) in glyphs {
            g.scale = PxScale { x: g.scale.x * em, y: g.scale.y * em };
            g.position = point((g.position.x + ROOM[0]) * em, (g.position.y + ROOM[1]) * em);
            let Some(o) = f.outline_glyph(g) else { continue };
            let b = o.px_bounds();
            o.draw(|x, y, v| {
                let (x, y) = (x as i32 + b.min.x as i32, y as i32 + b.min.y as i32);
                if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                    let p = &mut ink[y as usize * w + x as usize];
                    *p = p.max(v.min(1.0));
                }
            });
        }
        let under = match t.edge {
            Edge::None => vec![0.0; w * h],
            Edge::Outline => grow(&ink, [w, h], em * 0.07),
            Edge::Shadow => {
                let (d, mut s) = ((em * 0.05).max(1.0) as usize, vec![0.0; w * h]);
                for y in d..h {
                    for x in d..w {
                        s[y * w + x] = ink[(y - d) * w + x - d];
                    }
                }
                let mut s = blur(&s, [w, h], (em * 0.05).ceil() as usize);
                s.iter_mut().for_each(|v| *v = (*v * 1.5).min(0.85));
                s
            }
            Edge::Box => rounded([w, h], em * 0.18).into_iter().map(|v| v * 0.72).collect(),
        };
        let mut out = vec![0; w * h * 4];
        for ((px, i), u) in out.chunks_exact_mut(4).zip(ink).zip(under) {
            let a = i + u * (1.0 - i);
            if a > 0.0 {
                for (to, c) in px.iter_mut().zip(t.color) {
                    *to = (f32::from(c) * i / a + 0.5) as u8;
                }
                px[3] = (a * 255.0 + 0.5) as u8;
            }
        }
        out
    }
    /// Everything that is at most `r` away from the letters.
    fn grow(ink: &[f32], [w, h]: [usize; 2], r: f32) -> Vec<f32> {
        let n = r.ceil() as i32;
        // A ring of places is enough; the letters themselves fill the middle.
        let steps = (r * 7.0).clamp(12.0, 64.0) as i32;
        let mut at: Vec<(i32, i32)> = (0..steps)
            .flat_map(|i| {
                let a = i as f32 / steps as f32 * std::f32::consts::TAU;
                [1.0, 0.55].map(|k| ((a.cos() * r * k).round() as i32, (a.sin() * r * k).round() as i32))
            })
            .collect();
        at.sort_unstable();
        at.dedup();
        let mut out = vec![0f32; w * h];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let v = ink[y as usize * w + x as usize];
                if v <= 0.0 {
                    continue;
                }
                // Only the rim of a letter reaches further than the letter.
                let solid = x > 0 && y > 0 && x + 1 < w as i32 && y + 1 < h as i32 && n > 0 && {
                    let p = |dx: i32, dy: i32| ink[(y + dy) as usize * w + (x + dx) as usize];
                    v >= 1.0 && p(-1, 0) >= 1.0 && p(1, 0) >= 1.0 && p(0, -1) >= 1.0 && p(0, 1) >= 1.0
                };
                if solid {
                    let o = &mut out[y as usize * w + x as usize];
                    *o = 1.0;
                    continue;
                }
                for (dx, dy) in &at {
                    let (x, y) = (x + dx, y + dy);
                    if x >= 0 && y >= 0 && x < w as i32 && y < h as i32 {
                        let o = &mut out[y as usize * w + x as usize];
                        *o = o.max(v);
                    }
                }
            }
        }
        out
    }
    fn blur(from: &[f32], [w, h]: [usize; 2], r: usize) -> Vec<f32> {
        let pass = |from: &[f32], across: bool| {
            let mut out = vec![0.0; w * h];
            let (lines, long) = if across { (h, w) } else { (w, h) };
            let at = |l: usize, i: usize| if across { l * w + i } else { i * w + l };
            for l in 0..lines {
                let mut sum: f32 = (0..r.min(long)).map(|i| from[at(l, i)]).sum();
                for i in 0..long {
                    if i + r < long {
                        sum += from[at(l, i + r)];
                    }
                    if i > r {
                        sum -= from[at(l, i - r - 1)];
                    }
                    out[at(l, i)] = (sum / (2 * r + 1) as f32).max(0.0);
                }
            }
            out
        };
        pass(&pass(from, true), false)
    }
    fn rounded([w, h]: [usize; 2], r: f32) -> Vec<f32> {
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32 + 0.5 - cx, (i / w) as f32 + 0.5 - cy);
                let (dx, dy) = ((x.abs() - cx + r).max(0.0), (y.abs() - cy + r).max(0.0));
                (r + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0)
            })
            .collect()
    }
}
#[cfg(windows)]
pub use words::{draw, extent};

/// The size a text or picture is drawn at on a picture of this size.
pub(crate) fn pixels(a: &Added, canvas: [u32; 2]) -> [usize; 2] {
    let [_, _, w, h] = a.rect(canvas.map(|n| n as f32));
    [w, h].map(|n| (n.round() as usize).clamp(2, 7680))
}

#[cfg(all(test, feature = "desktop-ui"))]
mod tests {
    use super::*;
    use serde_json::json;
    fn manifest() -> serde_json::Value {
        json!({"v": 1, "clip": 9, "w": 320, "h": 192, "offsetUs": 0, "layouts": [
            {"atUs": 0, "layers": [
                {"id": "c", "kind": "camera", "name": "", "box": [10, 10, 60, 40], "pic": [16, 16, 48, 28],
                 "look": [0, 0, 60, 40], "back": [80, 0, 60, 40]},
                {"id": "t", "kind": "text", "name": "", "box": [60, 30, 40, 20], "pic": [66, 36, 28, 8],
                 "look": [160, 0, 40, 20], "back": [224, 0, 40, 20], "cover": [272, 0, 40, 20]}]},
            {"atUs": 2_000_000, "layers": []}]})
    }
    #[test]
    fn a_list_of_sources_is_read_and_checked() {
        let read = |v: &serde_json::Value, n| Parts::read("x".into(), v, n);
        let p = read(&manifest(), 9).unwrap();
        assert_eq!((p.at_us(0).len(), p.at_us(1_999_999).len(), p.at_us(2_000_000).len()), (2, 2, 0));
        assert_eq!(p.sources()[0].1, "Camera");
        assert!(read(&manifest(), 10).is_none()); // another clip has this name now
        let mut bad = manifest();
        bad["layouts"][0]["layers"][0]["look"] = json!([300, 0, 60, 40]);
        assert!(read(&bad, 9).is_none());
    }
    #[test]
    fn moving_one_source_cleans_its_place_and_keeps_what_overlaps() {
        let p = Parts::read("x".into(), &manifest(), 9).unwrap();
        let n = 320 * 192;
        let (mut main, mut second) = (vec![50u8; n * 4], vec![0u8; n * 4]);
        let fill = |px: &mut [u8], a: Area, v: u8| {
            for y in a[1]..a[1] + a[3] {
                for x in a[0]..a[0] + a[2] {
                    px[((y * 320 + x) * 4) as usize..][..3].fill(v);
                }
            }
        };
        fill(&mut main, [16, 16, 48, 28], 200);
        fill(&mut main, [60, 30, 40, 20], 90);
        fill(&mut second, [6, 6, 48, 28], 200);
        fill(&mut second, [80, 0, 60, 40], 50);
        fill(&mut second, [160, 0, 40, 20], 90);
        fill(&mut second, [224, 0, 40, 20], 50);
        fill(&mut second, [272, 0, 40, 20], 255);
        let moved = [Moved { id: "c".into(), to: Some(Place { x: 0.5, y: 0.5, size: 0.1 }) }];
        assert_eq!(affected(p.at_us(0), &moved), (vec![0, 1], vec![1]));
        let sheet = compose(&mut main, &second, [320, 192], &p, p.at_us(0), &moved, None, false);
        let at = |px: &[u8], x: usize, y: usize| px[(y * 320 + x) * 4];
        assert_eq!((at(&main, 20, 20), at(&main, 70, 35), at(&main, 5, 5)), (50, 90, 50));
        assert_eq!(at(&sheet, 20, 20), 200);
        assert_eq!(at(&sheet, 165, 5), 0); // the text was not moved
        let [x, y, w, h] = moved_rect(&p.at_us(0)[0], moved[0].to.unwrap(), [1000.0, 1000.0]);
        assert!((x - 450.0).abs() < 0.1 && (w - 100.0).abs() < 0.1 && (h - 100.0 * 28.0 / 48.0).abs() < 0.1 && y < 500.0);
    }
    #[test]
    fn a_full_hd_picture_is_put_together_in_time_for_playback() {
        let p = Parts::read("x".into(), &manifest(), 9).unwrap();
        let moved = [Moved { id: "c".into(), to: Some(Place { x: 0.5, y: 0.5, size: 0.1 }) }];
        let (mut main, second) = (vec![50u8; 1920 * 1080 * 4], vec![90u8; 1920 * 1080 * 4]);
        let tone = Tone::new(crate::clip_style::Look::Warm, 1.0);
        let t = std::time::Instant::now();
        for _ in 0..10 {
            compose(&mut main, &second, [1920, 1080], &p, p.at_us(0), &moved, None, true);
        }
        let plain = t.elapsed().as_secs_f64() * 100.0;
        let t = std::time::Instant::now();
        for _ in 0..10 {
            compose(&mut main, &second, [1920, 1080], &p, p.at_us(0), &moved, tone.as_ref(), true);
        }
        println!("{plain:.1} ms, with a look {:.1} ms", t.elapsed().as_secs_f64() * 100.0);
        assert!(cfg!(debug_assertions) || plain < 16.0);
    }
    #[test]
    fn text_fits_its_picture_in_every_style() {
        let mut t = Words { text: "GG easy\nこんにちは 😀".into(), font: Font::Bold, color: [255, 200, 0], edge: Edge::Outline };
        let [w, h] = extent(&t);
        assert!(w > 3.0 && (2.4..2.8).contains(&h), "{w} {h}");
        for (font, _) in Font::ALL {
            for (edge, _) in Edge::ALL {
                (t.font, t.edge) = (font, edge);
                let [w, h] = extent(&t).map(|n| (n * 40.0) as usize);
                let px = draw(&t, [w, h]);
                let solid = px.chunks_exact(4).filter(|p| p[3] > 200 && p[0] > 200).count();
                assert!(solid > 300, "{font:?} {edge:?} {solid}");
                // Nothing is cut off at the sides.
                let rim = (0..h).any(|y| edge != Edge::Box && (px[y * w * 4 + 3] > 0 || px[(y * w + w - 1) * 4 + 3] > 0));
                assert!(!rim, "{font:?} {edge:?}");
            }
        }
    }
    #[test]
    fn things_fade_in_and_out() {
        let mut a = Added { key: 1, what: What::Picture("x".into(), 0.5), place: Place { x: 0.5, y: 0.5, size: 0.5 }, span: [0, 2000], fade: true };
        assert_eq!([0, 150, 1000, 1850, 2000].map(|t| a.strength([0, 2000], t)), [0.0, 0.5, 1.0, 0.5, 0.0]);
        assert_eq!(a.rect([200.0, 100.0]), [50.0, 25.0, 100.0, 50.0]);
        a.fade = false;
        assert_eq!(a.strength([0, 2000], 0), 1.0);
    }
}
