//! Device-free drafts for visual replay scenes. Creating, editing or selecting a
//! draft never captures anything. IDs refer to an application's explicit source
//! registry, NOT HWNDs, screen indices, process IDs, URLs, or permission grants.
//! A future compositor resolves valid granted IDs at Arm/explicit switch, draws
//! visible layers back-to-front on one canvas, then feeds one output encoder.
//! There is no renderer, transition animation, I/O, device lookup or persistence here.

use std::num::NonZeroU64;
pub const MAX_SCENES: usize = 16;
pub const MAX_LAYERS: usize = 16;
pub const CANVAS_UNITS: u16 = 10_000;
pub const MIN_FADE_MS: u16 = 50;
pub const MAX_FADE_MS: u16 = 1_000;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SceneError {
    InvalidName,
    DuplicateName,
    SceneLimit,
    MissingScene,
    IdExhausted,
    InvalidSourceId,
    DuplicateSource,
    SourceKindConflict,
    LayerLimit,
    MissingLayer,
    InvalidPlacement,
    InvalidIndex,
    Locked,
    InvalidFade,
}
type Result<T> = std::result::Result<T, SceneError>;
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SceneId(u64);
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SourceKind {
    Game,
    Window,
    Display,
    Camera,
    Browser,
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SourceRef {
    id: NonZeroU64,
    kind: SourceKind,
}
impl SourceRef {
    /// Registry-issued opaque ID. Its owner must never silently point an old ID
    /// at another source; a missing or unsupported ID remains unavailable.
    pub fn new(kind: SourceKind, id: u64) -> Result<Self> {
        Ok(Self {
            id: NonZeroU64::new(id).ok_or(SceneError::InvalidSourceId)?,
            kind,
        })
    }
    pub fn id(self) -> u64 {
        self.id.get()
    }
    pub fn kind(self) -> SourceKind {
        self.kind
    }
}
/// Percentages at 1/100th-percent precision, measured from top-left. The
/// destination rectangle must fit on canvas. Neither mode stretches the image.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fit {
    Contain,
    Cover,
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Layout {
    xywh: [u16; 4],
    fit: Fit,
}
impl Layout {
    pub fn new(x: u16, y: u16, width: u16, height: u16, fit: Fit) -> Result<Self> {
        if width == 0
            || height == 0
            || u32::from(x) + u32::from(width) > u32::from(CANVAS_UNITS)
            || u32::from(y) + u32::from(height) > u32::from(CANVAS_UNITS)
        {
            return Err(SceneError::InvalidPlacement);
        }
        Ok(Self {
            xywh: [x, y, width, height],
            fit,
        })
    }
    pub const FULL: Self = Self {
        xywh: [0, 0, CANVAS_UNITS, CANVAS_UNITS],
        fit: Fit::Contain,
    };
    pub fn rect(self) -> [u16; 4] {
        self.xywh
    }
    pub fn fit(self) -> Fit {
        self.fit
    }
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FadeMs(u16);
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum Transition {
    #[default]
    Cut,
    Fade(FadeMs),
}
impl Transition {
    pub fn fade(ms: u16) -> Result<Self> {
        if !(MIN_FADE_MS..=MAX_FADE_MS).contains(&ms) {
            return Err(SceneError::InvalidFade);
        }
        Ok(Self::Fade(FadeMs(ms)))
    }
    pub fn duration_ms(self) -> u16 {
        match self {
            Self::Cut => 0,
            Self::Fade(FadeMs(ms)) => ms,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Layer {
    source: SourceRef,
    layout: Layout,
    visible: bool,
    locked: bool,
}
impl Layer {
    pub fn source(&self) -> SourceRef {
        self.source
    }
    pub fn layout(&self) -> Layout {
        self.layout
    }
    pub fn visible(&self) -> bool {
        self.visible
    }
    pub fn locked(&self) -> bool {
        self.locked
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scene {
    id: SceneId,
    name: String,
    layers: Vec<Layer>,
    transition: Transition,
}
impl Scene {
    pub fn id(&self) -> SceneId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }
    /// Iterates from bottom to top without building a list or waking a renderer.
    pub fn visible_layers(&self) -> impl Iterator<Item = &Layer> {
        self.layers.iter().filter(|l| l.visible)
    }
    /// Transition metadata applies when explicitly switching *to* this scene.
    pub fn transition(&self) -> Transition {
        self.transition
    }
    pub fn set_transition(&mut self, t: Transition) {
        self.transition = t
    }
    fn index(&self, source: SourceRef) -> Result<usize> {
        self.layers
            .iter()
            .position(|l| l.source == source)
            .ok_or(SceneError::MissingLayer)
    }
    pub fn set_visible(&mut self, source: SourceRef, visible: bool) -> Result<()> {
        let i = self.index(source)?;
        self.layers[i].visible = visible;
        Ok(())
    }
    pub fn set_locked(&mut self, source: SourceRef, locked: bool) -> Result<()> {
        let i = self.index(source)?;
        self.layers[i].locked = locked;
        Ok(())
    }
    pub fn set_layout(&mut self, source: SourceRef, layout: Layout) -> Result<()> {
        let i = self.index(source)?;
        if self.layers[i].locked {
            return Err(SceneError::Locked);
        }
        self.layers[i].layout = layout;
        Ok(())
    }
    /// new_index is the final zero-based position, not an insertion gap.
    /// A lock prevents changing that layer or moving other layers across it.
    /// Hiding remains allowed; it changes visibility, not the arrangement.
    pub fn move_layer(&mut self, source: SourceRef, new_index: usize) -> Result<()> {
        let from = self.index(source)?;
        if new_index >= self.layers.len() {
            return Err(SceneError::InvalidIndex);
        }
        if new_index == from {
            return Ok(());
        }
        if self.layers[from.min(new_index)..=from.max(new_index)]
            .iter()
            .any(|l| l.locked)
        {
            return Err(SceneError::Locked);
        }
        let item = self.layers.remove(from);
        self.layers.insert(new_index, item);
        Ok(())
    }
    pub fn remove_layer(&mut self, source: SourceRef) -> Result<()> {
        let i = self.index(source)?;
        if self.layers[i].locked {
            return Err(SceneError::Locked);
        }
        self.layers.remove(i);
        Ok(())
    }
}
/// One small edit-time collection, with a stable local ID per scene. References
/// are allowed in *different* scenes for source sharing, not duplicated within
/// one scene. Hidden entries still reserve their identity and layer slot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SceneBook {
    next: u64,
    scenes: Vec<Scene>,
}
impl Default for SceneBook {
    fn default() -> Self {
        Self {
            next: 1,
            scenes: Vec::new(),
        }
    }
}
impl SceneBook {
    pub fn scenes(&self) -> &[Scene] {
        &self.scenes
    }
    pub fn get(&self, id: SceneId) -> Result<&Scene> {
        self.scenes
            .iter()
            .find(|s| s.id == id)
            .ok_or(SceneError::MissingScene)
    }
    fn get_mut(&mut self, id: SceneId) -> Result<&mut Scene> {
        self.scenes
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(SceneError::MissingScene)
    }
    pub fn set_visible(&mut self, id: SceneId, k: SourceRef, visible: bool) -> Result<()> {
        self.get_mut(id)?.set_visible(k, visible)
    }
    pub fn set_locked(&mut self, id: SceneId, k: SourceRef, locked: bool) -> Result<()> {
        self.get_mut(id)?.set_locked(k, locked)
    }
    pub fn set_layout(&mut self, id: SceneId, k: SourceRef, layout: Layout) -> Result<()> {
        self.get_mut(id)?.set_layout(k, layout)
    }
    pub fn move_layer(&mut self, id: SceneId, k: SourceRef, to: usize) -> Result<()> {
        self.get_mut(id)?.move_layer(k, to)
    }
    pub fn remove_layer(&mut self, id: SceneId, k: SourceRef) -> Result<()> {
        self.get_mut(id)?.remove_layer(k)
    }
    pub fn set_transition(&mut self, id: SceneId, t: Transition) -> Result<()> {
        self.get_mut(id)?.set_transition(t);
        Ok(())
    }
    fn name_ok(&self, name: &str, except: Option<SceneId>) -> Result<()> {
        if name.is_empty()
            || name.len() > 256
            || name != name.trim()
            || name.chars().count() > 64
            || name.chars().any(char::is_control)
        {
            return Err(SceneError::InvalidName);
        }
        let key = name.to_lowercase();
        if self
            .scenes
            .iter()
            .any(|s| Some(s.id) != except && s.name.to_lowercase() == key)
        {
            return Err(SceneError::DuplicateName);
        }
        Ok(())
    }
    pub fn create(&mut self, name: &str) -> Result<SceneId> {
        self.name_ok(name, None)?;
        if self.scenes.len() >= MAX_SCENES {
            return Err(SceneError::SceneLimit);
        }
        let id = SceneId(self.next);
        self.next = self.next.checked_add(1).ok_or(SceneError::IdExhausted)?;
        self.scenes.push(Scene {
            id,
            name: name.to_owned(),
            layers: Vec::new(),
            transition: Transition::Cut,
        });
        Ok(id)
    }
    pub fn rename(&mut self, id: SceneId, name: &str) -> Result<()> {
        self.get(id)?;
        self.name_ok(name, Some(id))?;
        self.get_mut(id)?.name = name.to_owned();
        Ok(())
    }
    pub fn remove(&mut self, id: SceneId) -> Result<()> {
        let i = self
            .scenes
            .iter()
            .position(|s| s.id == id)
            .ok_or(SceneError::MissingScene)?;
        self.scenes.remove(i);
        Ok(())
    }
    pub fn add_layer(&mut self, id: SceneId, source: SourceRef, layout: Layout) -> Result<()> {
        {
            let scene = self.get(id)?;
            if scene.layers.iter().any(|l| l.source == source) {
                return Err(SceneError::DuplicateSource);
            }
            if scene.layers.len() >= MAX_LAYERS {
                return Err(SceneError::LayerLimit);
            }
        }
        if self
            .scenes
            .iter()
            .flat_map(|s| &s.layers)
            .any(|l| l.source.id == source.id && l.source.kind != source.kind)
        {
            return Err(SceneError::SourceKindConflict);
        }
        self.get_mut(id)?.layers.push(Layer {
            source,
            layout,
            visible: true,
            locked: false,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(n: u64, k: SourceKind) -> SourceRef {
        SourceRef::new(k, n).unwrap()
    }
    #[test]
    fn limits_names_stable_ids_and_failure_atomicity() {
        let mut b = SceneBook::default();
        let a = b.create("Gaming").unwrap();
        for name in ["", " x", "x ", "x\ny", &"x".repeat(65)] {
            assert_eq!(b.create(name), Err(SceneError::InvalidName))
        }
        assert_eq!(b.create("gAmInG"), Err(SceneError::DuplicateName));
        let v = b.create("Voice").unwrap();
        assert_eq!(b.rename(v, "gaming"), Err(SceneError::DuplicateName));
        assert_eq!(b.get(v).unwrap().name(), "Voice");
        b.rename(a, "GAMING").unwrap();
        b.remove(v).unwrap();
        let v2 = b.create("Voice").unwrap();
        assert_ne!(v, v2);
        assert_eq!(b.get(v), Err(SceneError::MissingScene));
        for i in 2..MAX_SCENES {
            b.create(&format!("Scene {i}")).unwrap();
        }
        assert_eq!(b.create("extra"), Err(SceneError::SceneLimit));
    }
    #[test]
    fn layers_are_explicit_unique_and_shareable_only_under_same_kind() {
        let mut b = SceneBook::default();
        let a = b.create("Game").unwrap();
        let z = b.create("Game and cam").unwrap();
        let game = source(1, SourceKind::Game);
        b.add_layer(a, game, Layout::FULL).unwrap();
        b.set_visible(a, game, false).unwrap();
        b.add_layer(z, game, Layout::FULL).unwrap();
        assert_eq!(
            b.add_layer(a, game, Layout::FULL),
            Err(SceneError::DuplicateSource)
        );
        assert_eq!(
            b.add_layer(z, source(1, SourceKind::Camera), Layout::FULL),
            Err(SceneError::SourceKindConflict)
        );
        assert_eq!(
            SourceRef::new(SourceKind::Display, 0),
            Err(SceneError::InvalidSourceId)
        );
        for id in 2..=MAX_LAYERS as u64 {
            b.add_layer(a, source(id, SourceKind::Window), Layout::FULL)
                .unwrap();
        }
        assert_eq!(
            b.add_layer(a, source(100, SourceKind::Browser), Layout::FULL),
            Err(SceneError::LayerLimit)
        );
        assert_eq!(b.get(a).unwrap().visible_layers().count(), MAX_LAYERS - 1);
    }
    #[test]
    fn order_lock_and_visibility_remain_independent() {
        let mut b = SceneBook::default();
        let id = b.create("Meeting").unwrap();
        let (a, c, w) = (
            source(1, SourceKind::Display),
            source(2, SourceKind::Camera),
            source(3, SourceKind::Browser),
        );
        let pip = Layout::new(7600, 7600, 2200, 2200, Fit::Cover).unwrap();
        for (s, l) in [(a, Layout::FULL), (c, pip), (w, Layout::FULL)] {
            b.add_layer(id, s, l).unwrap()
        }
        let scene = b.get_mut(id).unwrap();
        scene.set_locked(c, true).unwrap();
        assert_eq!(scene.move_layer(w, 0), Err(SceneError::Locked));
        assert_eq!(scene.set_layout(c, Layout::FULL), Err(SceneError::Locked));
        assert_eq!(scene.remove_layer(c), Err(SceneError::Locked));
        scene.set_visible(c, false).unwrap();
        assert_eq!(scene.layers()[1].layout(), pip);
        assert_eq!(
            scene
                .visible_layers()
                .map(Layer::source)
                .collect::<Vec<_>>(),
            vec![a, w]
        );
        scene.set_locked(c, false).unwrap();
        scene.move_layer(w, 0).unwrap();
        assert_eq!(scene.move_layer(a, 3), Err(SceneError::InvalidIndex));
        assert_eq!(
            scene.layers().iter().map(Layer::source).collect::<Vec<_>>(),
            vec![w, a, c]
        );
    }
    #[test]
    fn scene_geometry_and_transition_bounds_are_exact() {
        assert_eq!(
            Layout::new(65535, 0, 65535, 1, Fit::Cover),
            Err(SceneError::InvalidPlacement)
        );
        assert_eq!(
            Layout::new(0, 0, 0, 1, Fit::Cover),
            Err(SceneError::InvalidPlacement)
        );
        assert_eq!(
            Layout::new(9999, 9999, 1, 1, Fit::Contain).unwrap().rect(),
            [9999, 9999, 1, 1]
        );
        let mut b = SceneBook::default();
        let id = b.create("Intermission").unwrap();
        let s = b.get_mut(id).unwrap();
        assert_eq!(s.transition(), Transition::Cut);
        assert_eq!(s.transition().duration_ms(), 0);
        for ms in [0, 1, MIN_FADE_MS - 1, MAX_FADE_MS + 1, u16::MAX] {
            assert_eq!(Transition::fade(ms), Err(SceneError::InvalidFade))
        }
        for ms in [MIN_FADE_MS, 250, MAX_FADE_MS] {
            s.set_transition(Transition::fade(ms).unwrap());
            assert_eq!(s.transition().duration_ms(), ms)
        }
        assert_eq!(s.visible_layers().count(), 0);
    }
}
