//! Versioned visual scene SETUP FILES, deliberately not live settings or source grants.
//! Reading returns inert data. Source tokens are freshly numbered file-local slots;
//! no API converts these slots to live SourceRefs, opens a device, or arms anything.
//! Explicit Save As only: no implicit location, overwrite, startup restore or migration.
use crate::scene_plan::{Fit, Layout, MAX_LAYERS, MAX_SCENES, SceneBook, SourceKind, Transition};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    num::NonZeroU16,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const HEADER: usize = 16;
const MAX_PAYLOAD: usize = 8192;
const ORDERED_SLOTS: u16 = 1;
const STABLE_SLOTS: u16 = 2;
const CROPPED_SLOTS: u16 = 3;
// All 256 possible layers with explicit eight-byte crops and all 16 Unicode names at max.
const MAX_CROPPED_PAYLOAD: usize = 1 + MAX_SCENES * (261 + MAX_LAYERS * 20);
#[path = "scene_editor.rs"]
pub mod editor;
#[path = "scene_resolved.rs"]
pub mod resolved;
static SERIAL: AtomicU64 = AtomicU64::new(0);
fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn name_or_layout<E: std::fmt::Debug>(e: E) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid scene draft: {e:?}"),
    )
}

/// Meaningful only within this one setup. A reused number in a different file is unrelated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placeholder(NonZeroU16);
impl Placeholder {
    pub fn number(self) -> u16 {
        self.0.get()
    }
}
/// Normalized source sampling rectangle, BEFORE Contain/Cover into the destination.
/// It clips a rendered layer, not source capture or a privacy redaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop([u16; 4]);
impl Crop {
    pub const FULL: Self = Self([
        0,
        0,
        crate::scene_plan::CANVAS_UNITS,
        crate::scene_plan::CANVAS_UNITS,
    ]);
    pub fn new(
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    ) -> Result<Self, crate::scene_plan::SceneError> {
        Ok(Self(Layout::new(x, y, width, height, Fit::Contain)?.rect()))
    }
    pub fn rect(self) -> [u16; 4] {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnboundLayer {
    pub placeholder: Placeholder,
    pub kind: SourceKind,
    pub layout: Layout,
    pub crop: Crop,
    pub visible: bool,
    pub locked: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnboundScene {
    name: String,
    transition: Transition,
    layers: Vec<UnboundLayer>,
}
impl UnboundScene {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn transition(&self) -> Transition {
        self.transition
    }
    /// Includes hidden layers, in back-to-front order.
    pub fn layers(&self) -> &[UnboundLayer] {
        &self.layers
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnboundSetup {
    scenes: Vec<UnboundScene>,
}
impl UnboundSetup {
    pub fn scenes(&self) -> &[UnboundScene] {
        &self.scenes
    }
    /// Strip the registry identity, retaining only shared-layer relationships within this book.
    pub fn from_book(book: &SceneBook) -> Self {
        let mut old_ids: Vec<u64> = Vec::new();
        let mut scenes = Vec::with_capacity(book.scenes().len());
        for scene in book.scenes() {
            let mut layers = Vec::with_capacity(scene.layers().len());
            for layer in scene.layers() {
                let src = layer.source();
                let idx = old_ids
                    .iter()
                    .position(|&id| id == src.id())
                    .unwrap_or_else(|| {
                        old_ids.push(src.id());
                        old_ids.len() - 1
                    });
                // At most 16 scenes × 16 layers; slot 0 is never issued.
                let placeholder = Placeholder(NonZeroU16::new((idx + 1) as u16).unwrap());
                layers.push(UnboundLayer {
                    placeholder,
                    kind: src.kind(),
                    layout: layer.layout(),
                    crop: Crop::FULL,
                    visible: layer.visible(),
                    locked: layer.locked(),
                });
            }
            scenes.push(UnboundScene {
                name: scene.name().to_owned(),
                transition: scene.transition(),
                layers,
            });
        }
        Self { scenes }
    }
}

fn wire_kind(k: SourceKind) -> u8 {
    match k {
        SourceKind::Game => 1,
        SourceKind::Window => 2,
        SourceKind::Display => 3,
        SourceKind::Camera => 4,
        SourceKind::Browser => 5,
    }
}
fn source_kind(n: u8) -> io::Result<SourceKind> {
    match n {
        1 => Ok(SourceKind::Game),
        2 => Ok(SourceKind::Window),
        3 => Ok(SourceKind::Display),
        4 => Ok(SourceKind::Camera),
        5 => Ok(SourceKind::Browser),
        _ => Err(bad("unknown source kind")),
    }
}
// Adler-32 for accidental corruption only. A file is untrusted regardless of this check.
fn checksum(b: &[u8]) -> u32 {
    let (mut a, mut s) = (1u32, 0u32);
    for &v in b {
        a = (a + u32::from(v)) % 65521;
        s = (s + a) % 65521;
    }
    (s << 16) | a
}
fn put16(b: &mut Vec<u8>, n: u16) {
    b.extend_from_slice(&n.to_le_bytes())
}
fn encode(setup: &UnboundSetup) -> Vec<u8> {
    let mut body = vec![setup.scenes.len() as u8];
    for scene in &setup.scenes {
        put16(&mut body, scene.name.len() as u16);
        body.extend_from_slice(scene.name.as_bytes());
        put16(&mut body, scene.transition.duration_ms());
        body.push(scene.layers.len() as u8);
        for l in &scene.layers {
            put16(&mut body, l.placeholder.number());
            body.push(wire_kind(l.kind));
            body.push(
                l.visible as u8
                    | ((l.locked as u8) << 1)
                    | (u8::from(l.layout.fit() == Fit::Cover) << 2)
                    | (u8::from(l.crop != Crop::FULL) << 3),
            );
            for n in l.layout.rect() {
                put16(&mut body, n);
            }
            if l.crop != Crop::FULL {
                for n in l.crop.rect() {
                    put16(&mut body, n);
                }
            }
        }
    }
    let mut bytes = Vec::with_capacity(HEADER + body.len());
    bytes.extend_from_slice(b"RCSC");
    // Old readers accept canonical first-use numbering. Only files whose surviving
    // slots require gaps/reordering need V2; never renumber a stable placeholder.
    let mut seen = [false; MAX_SCENES * MAX_LAYERS];
    let mut n = 0;
    let mut version = ORDERED_SLOTS;
    for layer in setup.scenes.iter().flat_map(|s| &s.layers) {
        let i = usize::from(layer.placeholder.number() - 1);
        if !seen[i] {
            if i != n {
                version = STABLE_SLOTS;
            }
            seen[i] = true;
            n += 1;
        }
    }
    if setup
        .scenes
        .iter()
        .flat_map(|s| &s.layers)
        .any(|l| l.crop != Crop::FULL)
    {
        version = CROPPED_SLOTS;
    }
    put16(&mut bytes, version);
    put16(&mut bytes, 0);
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&checksum(&body).to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}
struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn eat(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (v, r) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| bad("truncated setup"))?;
        self.0 = r;
        Ok(v)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.eat(1)?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.eat(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.eat(4)?.try_into().unwrap()))
    }
}
fn decode(bytes: &[u8]) -> io::Result<UnboundSetup> {
    if bytes.len() > HEADER + MAX_CROPPED_PAYLOAD {
        return Err(bad("oversize scene setup"));
    }
    let mut c = Cursor(bytes);
    let magic = c.eat(4)?;
    let version = c.u16()?;
    if magic != b"RCSC"
        || !matches!(version, ORDERED_SLOTS | STABLE_SLOTS | CROPPED_SLOTS)
        || c.u16()? != 0
    {
        return Err(bad("unsupported scene setup format"));
    }
    let len = c.u32()? as usize;
    if len
        > if version == CROPPED_SLOTS {
            MAX_CROPPED_PAYLOAD
        } else {
            MAX_PAYLOAD
        }
    {
        return Err(bad("oversize scene setup for version"));
    }
    let stored = c.u32()?;
    if len != c.0.len() || checksum(c.0) != stored {
        return Err(bad("damaged scene setup"));
    }
    let count = c.u8()? as usize;
    if count > MAX_SCENES {
        return Err(bad("too many scenes"));
    }
    let mut scenes = Vec::with_capacity(count);
    let mut names = SceneBook::default();
    let mut slots = [None; MAX_SCENES * MAX_LAYERS];
    let mut issued = 0;
    for _ in 0..count {
        let length = c.u16()? as usize;
        if length > 256 {
            return Err(bad("oversize name"));
        }
        let name = std::str::from_utf8(c.eat(length)?).map_err(|_| bad("invalid UTF-8 name"))?;
        names.create(name).map_err(name_or_layout)?; // share exact name/duplicate policy; NO source is created
        let fade = c.u16()?;
        let transition = if fade == 0 {
            Transition::Cut
        } else {
            Transition::fade(fade).map_err(name_or_layout)?
        };
        let n = c.u8()? as usize;
        if n > MAX_LAYERS {
            return Err(bad("too many layers"));
        }
        let mut layers: Vec<UnboundLayer> = Vec::with_capacity(n);
        for _ in 0..n {
            let number = NonZeroU16::new(c.u16()?).ok_or_else(|| bad("zero source placeholder"))?;
            let placeholder = Placeholder(number);
            let kind = source_kind(c.u8()?)?;
            let idx = usize::from(number.get() - 1);
            let slot = slots
                .get_mut(idx)
                .ok_or_else(|| bad("source placeholder exceeds setup limit"))?;
            match *slot {
                Some(old) if old != kind => return Err(bad("conflicting source placeholder kind")),
                Some(_) => (),
                None if version == ORDERED_SLOTS && idx != issued => {
                    return Err(bad("noncanonical V1 source placeholder"));
                }
                None => {
                    *slot = Some(kind);
                    issued += 1;
                }
            }
            if layers.iter().any(|l| l.placeholder == placeholder) {
                return Err(bad("repeated placeholder within scene"));
            }
            let flags = c.u8()?;
            let allowed = if version == CROPPED_SLOTS { 15 } else { 7 };
            if flags & !allowed != 0 {
                return Err(bad("unknown layer flags"));
            }
            let fit = if flags & 4 != 0 {
                Fit::Cover
            } else {
                Fit::Contain
            };
            let layout =
                Layout::new(c.u16()?, c.u16()?, c.u16()?, c.u16()?, fit).map_err(name_or_layout)?;
            let crop = if flags & 8 != 0 {
                Crop::new(c.u16()?, c.u16()?, c.u16()?, c.u16()?).map_err(name_or_layout)?
            } else {
                Crop::FULL
            };
            layers.push(UnboundLayer {
                placeholder,
                kind,
                layout,
                crop,
                visible: flags & 1 != 0,
                locked: flags & 2 != 0,
            });
        }
        scenes.push(UnboundScene {
            name: name.to_owned(),
            transition,
            layers,
        });
    }
    if !c.0.is_empty() {
        return Err(bad("extra scene setup data"));
    }
    Ok(UnboundSetup { scenes })
}
/// Explicit path only. Refuse missing, non-file, oversize, ambiguous, or damaged data; never silently install defaults.
pub fn read(path: &Path) -> io::Result<UnboundSetup> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(bad("expected regular scene setup file"));
    }
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    if len > (HEADER + MAX_CROPPED_PAYLOAD) as u64 {
        return Err(bad("oversize scene setup"));
    }
    let mut b = Vec::with_capacity(len as usize);
    f.take((HEADER + MAX_CROPPED_PAYLOAD + 1) as u64)
        .read_to_end(&mut b)?;
    decode(&b)
}
fn nonce() -> String {
    format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}
struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
/// Publish a fully written version at a NEW name in an existing caller-selected directory.
/// An existing file is never replaced, including a concurrent winner. Hard-link support (e.g. NTFS)
/// is required. Failure never falls back to truncating/renaming over old settings.
pub fn save_new(path: &Path, setup: &UnboundSetup) -> io::Result<()> {
    if path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing setup file name",
        ));
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let (stage, mut f) = loop {
        let tmp = parent.join(format!(".replay-scene-{}.partial", nonce()));
        if tmp == path {
            continue;
        }
        match OpenOptions::new().create_new(true).write(true).open(&tmp) {
            Ok(f) => break (Stage(tmp), f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    f.write_all(&encode(setup))?;
    f.sync_all()?;
    drop(f);
    fs::hard_link(&stage.0, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_plan::SourceRef;
    fn plan(id: u64) -> UnboundSetup {
        let mut b = SceneBook::default();
        let a = b.create("Chill 🎧").unwrap();
        let z = b.create("Away").unwrap();
        let win = SourceRef::new(SourceKind::Window, id).unwrap();
        let cam = SourceRef::new(SourceKind::Camera, id + 1).unwrap();
        let pi = Layout::new(7500, 100, 2000, 2000, Fit::Cover).unwrap();
        b.add_layer(a, win, Layout::FULL).unwrap();
        b.add_layer(a, cam, pi).unwrap();
        b.set_locked(a, cam, true).unwrap();
        b.set_visible(a, cam, false).unwrap();
        b.add_layer(z, cam, Layout::FULL).unwrap();
        b.add_layer(z, win, pi).unwrap();
        b.set_transition(z, Transition::fade(250).unwrap()).unwrap();
        UnboundSetup::from_book(&b)
    }
    fn repack(bytes: &mut [u8]) {
        let c = checksum(&bytes[HEADER..]);
        bytes[12..16].copy_from_slice(&c.to_le_bytes());
    }
    #[test]
    fn round_trip_preserves_design_not_registry_or_authority() {
        let a = plan(0x4142434445464748);
        let bytes = encode(&a);
        assert_eq!(bytes, encode(&plan(997)));
        assert_eq!(decode(&bytes).unwrap(), a);
        let s = decode(&bytes).unwrap();
        let x = &s.scenes()[0];
        let z = &s.scenes()[1];
        assert_eq!(x.name(), "Chill 🎧");
        assert_eq!(x.transition(), Transition::Cut);
        let cam = &x.layers()[1];
        assert!(cam.locked && !cam.visible);
        assert_eq!(cam.kind, SourceKind::Camera);
        assert_eq!(cam.layout.rect(), [7500, 100, 2000, 2000]);
        assert_eq!(cam.layout.fit(), Fit::Cover);
        assert_eq!(cam.placeholder, z.layers()[0].placeholder);
        assert_eq!(cam.placeholder.number(), 2);
        assert_eq!(z.transition().duration_ms(), 250);
        assert_eq!(z.layers()[1].placeholder, x.layers()[0].placeholder);
        assert_eq!(
            decode(&encode(&UnboundSetup::from_book(&SceneBook::default())))
                .unwrap()
                .scenes()
                .len(),
            0
        );
    }
    #[test]
    fn bounded_strict_reader_rejects_corruption_and_unknown_schema() {
        let orig = encode(&plan(8));
        for i in 0..orig.len() {
            assert!(decode(&orig[..i]).is_err(), "truncation at {i}");
            let mut b = orig.clone();
            b[i] ^= 0x40;
            assert!(decode(&b).is_err(), "silent bit flip at {i}");
        }
        let mut b = orig.clone();
        b.push(0);
        assert!(decode(&b).is_err());
        assert!(decode(&vec![0; HEADER + MAX_PAYLOAD + 1]).is_err());
        let name = "Chill 🎧".len();
        let layer = HEADER + 1 + 2 + name + 2 + 1;
        for (at, val) in [
            (layer, 0u8),
            (layer, 42),
            (layer + 2, 255),
            (layer + 3, 128),
            (layer + 12, 1),
        ] {
            let mut b = orig.clone();
            b[at] = val;
            repack(&mut b);
            assert!(decode(&b).is_err());
        }
        let mut b = orig.clone();
        b[layer + 8..layer + 10].fill(0);
        repack(&mut b);
        assert!(decode(&b).is_err());
    }
    #[test]
    fn all_layer_slots_fit_and_cross_scene_type_conflicts_never_restore() {
        let mut full = SceneBook::default();
        for i in 0..MAX_SCENES {
            let name = format!("{i:02}{}", "🎧".repeat(62));
            let s = full.create(&name).unwrap();
            for j in 0..MAX_LAYERS {
                let id = (i * MAX_LAYERS + j + 1) as u64 + 1_000_000;
                full.add_layer(
                    s,
                    SourceRef::new(SourceKind::Window, id).unwrap(),
                    Layout::FULL,
                )
                .unwrap();
            }
        }
        let setup = UnboundSetup::from_book(&full);
        let b = encode(&setup);
        assert!(b.len() <= HEADER + MAX_PAYLOAD);
        let restored = decode(&b).unwrap();
        assert_eq!(restored, setup);
        assert_eq!(
            restored
                .scenes()
                .last()
                .unwrap()
                .layers()
                .last()
                .unwrap()
                .placeholder
                .number() as usize,
            MAX_SCENES * MAX_LAYERS
        );
        // A shared token cannot say Window in one scene and Camera in another, even if the checksum is valid.
        let mut malformed = plan(5);
        malformed.scenes[1].layers[1].kind = SourceKind::Camera;
        assert!(decode(&encode(&malformed)).is_err());
        malformed = plan(5);
        malformed.scenes[1].name = malformed.scenes[0].name.to_uppercase();
        assert!(decode(&encode(&malformed)).is_err());
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.join("clip.scene"));
            let _ = fs::remove_dir(&self.0);
        }
    }
    #[test]
    fn atomic_new_only_race_and_old_bytes_untouched() {
        use std::{
            sync::{Arc, Barrier},
            thread,
        };
        let d = std::env::temp_dir().join(format!("ReplaySceneStorage-{}", nonce()));
        fs::create_dir(&d).unwrap();
        let t = Scratch(d);
        let p = t.0.join("clip.scene");
        let mut b = SceneBook::default();
        b.create("Alternative").unwrap();
        let inputs = [plan(8), UnboundSetup::from_book(&b)];
        let gate = Arc::new(Barrier::new(2));
        let workers: Vec<_> = inputs
            .iter()
            .cloned()
            .map(|s| {
                let path = p.clone();
                let g = gate.clone();
                thread::spawn(move || {
                    g.wait();
                    save_new(&path, &s)
                })
            })
            .collect();
        let res: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(res.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            res.iter()
                .filter_map(|r| r.as_ref().err())
                .next()
                .unwrap()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            read(&p).unwrap(),
            inputs[res.iter().position(|r| r.is_ok()).unwrap()]
        );
        let sentinel = b"legacy settings; do not replace";
        fs::write(&p, sentinel).unwrap();
        assert!(read(&p).is_err());
        assert_eq!(
            save_new(&p, &inputs[0]).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&p).unwrap(), sentinel);
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1);
    }
}
