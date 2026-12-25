//! Pure operations on saved, unbound visual setup data. Editing and selecting do
//! not resolve a registry source, preview, open devices or switch the live program.
use super::{Crop, Placeholder, UnboundLayer, UnboundScene, UnboundSetup};
use crate::scene_plan::{
    Layout, MAX_LAYERS, MAX_SCENES, SceneBook, SceneError, SourceKind, Transition,
};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicU64, Ordering};
static ISSUED: AtomicU64 = AtomicU64::new(1);

/// Ephemeral UI identity, not persisted. Never aliases a scene in a reopened document.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EditId(u64);
/// Never contains a window/device identifier or permission. A shared slot must actually
/// belong to the named scene in this open document; a reopened/foreign scene ID fails.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum SlotChoice {
    New(SourceKind),
    Shared { from: EditId, slot: Placeholder },
}
#[derive(Debug, Eq, PartialEq)]
pub enum EditError {
    Draft(SceneError),
    WouldRemoveLastScene,
}
impl From<SceneError> for EditError {
    fn from(e: SceneError) -> Self {
        Self::Draft(e)
    }
}
type Result<T> = std::result::Result<T, EditError>;
fn issue() -> Result<EditId> {
    let mut old = ISSUED.load(Ordering::Relaxed);
    loop {
        let new = old.checked_add(1).ok_or(SceneError::IdExhausted)?;
        match ISSUED.compare_exchange_weak(old, new, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(EditId(old)),
            Err(current) => old = current,
        }
    }
}

#[derive(Debug)]
pub struct SceneEditor {
    entries: Vec<(EditId, UnboundScene)>,
    selected: Option<EditId>,
    // Do not recycle removed tokens while any UI callback for this editor could be pending.
    issued_slots: [bool; MAX_SCENES * MAX_LAYERS],
}
impl SceneEditor {
    /// Open as an inert draft. An older empty document stays empty, with no selection.
    pub fn open(doc: UnboundSetup) -> Result<Self> {
        let mut entries = Vec::with_capacity(doc.scenes.len());
        for s in doc.scenes {
            entries.push((issue()?, s));
        }
        let selected = entries.first().map(|x| x.0);
        let mut issued_slots = [false; MAX_SCENES * MAX_LAYERS];
        for (_, s) in &entries {
            for l in &s.layers {
                issued_slots[usize::from(l.placeholder.number() - 1)] = true;
            }
        }
        Ok(Self {
            entries,
            selected,
            issued_slots,
        })
    }
    pub fn scenes(&self) -> impl ExactSizeIterator<Item = (EditId, &UnboundScene)> {
        self.entries.iter().map(|(id, s)| (*id, s))
    }
    pub fn selected(&self) -> Option<EditId> {
        self.selected
    }
    fn index(&self, id: EditId) -> Result<usize> {
        self.entries
            .iter()
            .position(|p| p.0 == id)
            .ok_or(SceneError::MissingScene.into())
    }
    pub fn select(&mut self, id: EditId) -> Result<()> {
        self.index(id)?;
        self.selected = Some(id);
        Ok(())
    }
    fn name_ok(&self, name: &str, except: Option<EditId>) -> Result<()> {
        // All validation is through the plan's name/count policy. At most 16 entries,
        // manual editing only; never attach the temporary validation book to runtime.
        let mut names = SceneBook::default();
        for (id, s) in &self.entries {
            if Some(*id) != except {
                names.create(&s.name)?;
            }
        }
        names.create(name)?;
        Ok(())
    }
    pub fn create(&mut self, name: &str) -> Result<EditId> {
        self.name_ok(name, None)?;
        let id = issue()?;
        self.entries.push((
            id,
            UnboundScene {
                name: name.into(),
                transition: Transition::Cut,
                layers: vec![],
            },
        ));
        self.selected = Some(id);
        Ok(id)
    }
    pub fn rename(&mut self, id: EditId, name: &str) -> Result<()> {
        let i = self.index(id)?;
        self.name_ok(name, Some(id))?;
        self.entries[i].1.name = name.into();
        Ok(())
    }
    /// Insert immediately after the original and select the copy. Layers are independent
    /// draft records but keep exactly the same file-local source placeholders.
    pub fn duplicate(&mut self, id: EditId, name: &str) -> Result<EditId> {
        let i = self.index(id)?;
        if self.entries.len() >= MAX_SCENES {
            return Err(SceneError::SceneLimit.into());
        }
        self.name_ok(name, None)?;
        let fresh = issue()?;
        let mut scene = self.entries[i].1.clone();
        scene.name = name.into();
        self.entries.insert(i + 1, (fresh, scene));
        self.selected = Some(fresh);
        Ok(fresh)
    }
    /// Index is the final position in scene order, not an insertion gap.
    pub fn move_to(&mut self, id: EditId, to: usize) -> Result<()> {
        let from = self.index(id)?;
        if to >= self.entries.len() {
            return Err(SceneError::InvalidIndex.into());
        }
        if from != to {
            let row = self.entries.remove(from);
            self.entries.insert(to, row);
        }
        Ok(())
    }
    /// Keep selection unless deleting it, when the next (or previous last) neighbor wins.
    pub fn remove(&mut self, id: EditId) -> Result<()> {
        let i = self.index(id)?;
        if self.entries.len() == 1 {
            return Err(EditError::WouldRemoveLastScene);
        }
        self.entries.remove(i);
        if self.selected == Some(id) {
            self.selected = Some(self.entries[i.min(self.entries.len() - 1)].0);
        }
        Ok(())
    }
    fn layer_index(&self, scene: EditId, slot: Placeholder) -> Result<(usize, usize)> {
        let i = self.index(scene)?;
        let j = self.entries[i]
            .1
            .layers
            .iter()
            .position(|l| l.placeholder == slot)
            .ok_or(SceneError::MissingLayer)?;
        Ok((i, j))
    }
    fn slot_choice(&self, choice: SlotChoice) -> Result<(Placeholder, SourceKind)> {
        match choice {
            SlotChoice::New(kind) => {
                let i = self
                    .issued_slots
                    .iter()
                    .position(|&used| !used)
                    .ok_or(SceneError::IdExhausted)?;
                Ok((Placeholder(NonZeroU16::new((i + 1) as u16).unwrap()), kind))
            }
            SlotChoice::Shared { from, slot } => {
                let (i, j) = self.layer_index(from, slot)?;
                Ok((slot, self.entries[i].1.layers[j].kind))
            }
        }
    }
    /// Append at the top; fresh slots are file-local names, never a source binding.
    pub fn add_layer(
        &mut self,
        scene: EditId,
        choice: SlotChoice,
        layout: Layout,
    ) -> Result<Placeholder> {
        let i = self.index(scene)?;
        let layers = &self.entries[i].1.layers;
        if layers.len() >= MAX_LAYERS {
            return Err(SceneError::LayerLimit.into());
        }
        let (slot, kind) = self.slot_choice(choice)?;
        if layers.iter().any(|l| l.placeholder == slot) {
            return Err(SceneError::DuplicateSource.into());
        }
        self.issued_slots[usize::from(slot.number() - 1)] = true;
        self.entries[i].1.layers.push(UnboundLayer {
            placeholder: slot,
            kind,
            layout,
            crop: Crop::FULL,
            visible: true,
            locked: false,
        });
        Ok(slot)
    }
    /// Explicitly change ONLY this layer's placeholder, without disturbing layout or other scenes.
    /// Never accept a differently typed slot as a substitute for the expected source kind.
    pub fn remap_layer(
        &mut self,
        scene: EditId,
        old: Placeholder,
        choice: SlotChoice,
    ) -> Result<Placeholder> {
        let (i, j) = self.layer_index(scene, old)?;
        let rows = &self.entries[i].1.layers;
        if rows[j].locked {
            return Err(SceneError::Locked.into());
        }
        let (slot, kind) = self.slot_choice(choice)?;
        if kind != rows[j].kind {
            return Err(SceneError::SourceKindConflict.into());
        }
        if slot == old {
            return Ok(slot);
        }
        if rows.iter().any(|l| l.placeholder == slot) {
            return Err(SceneError::DuplicateSource.into());
        }
        self.issued_slots[usize::from(slot.number() - 1)] = true;
        self.entries[i].1.layers[j].placeholder = slot;
        Ok(slot)
    }
    pub fn remove_layer(&mut self, scene: EditId, slot: Placeholder) -> Result<()> {
        let (i, j) = self.layer_index(scene, slot)?;
        let rows = &mut self.entries[i].1.layers;
        if rows[j].locked {
            return Err(SceneError::Locked.into());
        }
        rows.remove(j);
        Ok(())
    }
    pub fn move_layer(&mut self, scene: EditId, slot: Placeholder, to: usize) -> Result<()> {
        let (i, from) = self.layer_index(scene, slot)?;
        let rows = &mut self.entries[i].1.layers;
        if to >= rows.len() {
            return Err(SceneError::InvalidIndex.into());
        }
        if from == to {
            return Ok(());
        }
        if rows[from.min(to)..=from.max(to)].iter().any(|l| l.locked) {
            return Err(SceneError::Locked.into());
        }
        let l = rows.remove(from);
        rows.insert(to, l);
        Ok(())
    }
    pub fn set_visible(&mut self, scene: EditId, slot: Placeholder, visible: bool) -> Result<()> {
        let (i, j) = self.layer_index(scene, slot)?;
        self.entries[i].1.layers[j].visible = visible;
        Ok(())
    }
    pub fn set_locked(&mut self, scene: EditId, slot: Placeholder, locked: bool) -> Result<()> {
        let (i, j) = self.layer_index(scene, slot)?;
        self.entries[i].1.layers[j].locked = locked;
        Ok(())
    }
    fn transformable(&mut self, scene: EditId, slot: Placeholder) -> Result<&mut UnboundLayer> {
        let (i, j) = self.layer_index(scene, slot)?;
        let l = &mut self.entries[i].1.layers[j];
        if l.locked {
            return Err(SceneError::Locked.into());
        }
        Ok(l)
    }
    pub fn set_layout(&mut self, scene: EditId, slot: Placeholder, layout: Layout) -> Result<()> {
        self.transformable(scene, slot)?.layout = layout;
        Ok(())
    }
    pub fn set_crop(&mut self, scene: EditId, slot: Placeholder, crop: Crop) -> Result<()> {
        self.transformable(scene, slot)?.crop = crop;
        Ok(())
    }
    pub fn set_transition(&mut self, scene: EditId, t: Transition) -> Result<()> {
        let i = self.index(scene)?;
        self.entries[i].1.transition = t;
        Ok(())
    }
    /// Snapshot for explicit Save As. Selection and editor IDs deliberately stay in memory.
    pub fn setup(&self) -> UnboundSetup {
        UnboundSetup {
            scenes: self.entries.iter().map(|x| x.1.clone()).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_plan::{Fit, Layout, SourceKind, SourceRef};
    fn fixture() -> UnboundSetup {
        let mut b = SceneBook::default();
        let a = b.create("A").unwrap();
        let z = b.create("Z").unwrap();
        let win = SourceRef::new(SourceKind::Window, 90).unwrap();
        let cam = SourceRef::new(SourceKind::Camera, 50).unwrap();
        b.add_layer(a, win, Layout::FULL).unwrap();
        b.add_layer(z, cam, Layout::new(10, 20, 400, 300, Fit::Cover).unwrap())
            .unwrap();
        b.set_locked(z, cam, true).unwrap();
        b.set_visible(z, cam, false).unwrap();
        b.set_transition(z, Transition::fade(300).unwrap()).unwrap();
        UnboundSetup::from_book(&b)
    }
    #[test]
    fn copy_rename_reorder_delete_select_and_stale_ids() {
        let mut e = SceneEditor::open(fixture()).unwrap();
        let ids: Vec<_> = e.scenes().map(|(id, _)| id).collect();
        let (a, z) = (ids[0], ids[1]);
        assert_eq!(e.selected(), Some(a));
        e.select(z).unwrap();
        let copy = e.duplicate(z, "Copied").unwrap();
        assert_ne!(copy, z);
        assert_eq!(e.selected(), Some(copy));
        assert_eq!(
            e.scenes().nth(2).unwrap().1.layers(),
            e.scenes().nth(1).unwrap().1.layers()
        );
        e.rename(copy, "Spare").unwrap();
        e.move_to(copy, 0).unwrap();
        assert_eq!(e.selected(), Some(copy));
        let s = e.setup();
        assert_eq!(s.scenes()[0].name(), "Spare");
        assert_eq!(s.scenes()[2].name(), "Z");
        assert_eq!(s.scenes()[0].transition().duration_ms(), 300);
        let l = &s.scenes()[0].layers()[0];
        assert!(l.locked && !l.visible);
        assert_eq!(l.placeholder.number(), 2);
        e.remove(a).unwrap();
        assert_eq!(e.selected(), Some(copy));
        e.remove(copy).unwrap();
        assert_eq!(e.selected(), Some(z));
        assert_eq!(e.remove(z), Err(EditError::WouldRemoveLastScene));
        assert_eq!(e.select(copy), Err(SceneError::MissingScene.into()));
        let mut new = SceneEditor::open(e.setup()).unwrap();
        assert_eq!(new.select(z), Err(SceneError::MissingScene.into()));
    }
    #[test]
    fn rejected_edits_are_atomic_and_empty_setup_is_explicit() {
        let mut e = SceneEditor::open(UnboundSetup::from_book(&SceneBook::default())).unwrap();
        assert_eq!(e.selected(), None);
        let a = e.create("Base").unwrap();
        let z = e.create("Top").unwrap();
        e.select(a).unwrap();
        let original = e.setup();
        assert_eq!(e.rename(z, "bASE"), Err(SceneError::DuplicateName.into()));
        assert_eq!(e.duplicate(a, " x"), Err(SceneError::InvalidName.into()));
        assert_eq!(e.move_to(z, 2), Err(SceneError::InvalidIndex.into()));
        assert_eq!(original, e.setup());
        assert_eq!(e.selected(), Some(a));
        e.select(z).unwrap();
        e.remove(z).unwrap();
        assert_eq!(e.selected(), Some(a));
        for n in 1..MAX_SCENES {
            e.create(&format!("s{n}")).unwrap();
        }
        let full = e.setup();
        let selected = e.selected();
        assert_eq!(e.duplicate(a, "more"), Err(SceneError::SceneLimit.into()));
        assert_eq!(e.setup(), full);
        assert_eq!(e.selected(), selected);
    }
    #[test]
    fn legacy_roundtrip_and_sparse_out_of_order_tokens_after_edits() {
        use crate::scene_storage::{decode, encode};
        let first = fixture();
        let old = encode(&first);
        assert_eq!(&old[4..6], &1u16.to_le_bytes());
        let mut e = SceneEditor::open(decode(&old).unwrap()).unwrap();
        let ids: Vec<_> = e.scenes().map(|p| p.0).collect();
        e.move_to(ids[1], 0).unwrap();
        let setup = e.setup();
        let reordered = encode(&setup);
        assert_eq!(&reordered[4..6], &2u16.to_le_bytes());
        let round = decode(&reordered).unwrap();
        assert_eq!(round, setup);
        assert_eq!(round.scenes()[0].layers()[0].placeholder.number(), 2);
        e.remove(ids[0]).unwrap();
        let only_second = e.setup();
        let mut sparse = encode(&only_second);
        assert_eq!(decode(&sparse).unwrap(), only_second);
        assert_eq!(only_second.scenes()[0].layers()[0].placeholder.number(), 2);
        sparse[4..6].copy_from_slice(&1u16.to_le_bytes());
        assert!(
            decode(&sparse).is_err(),
            "old version still enforces contiguous first appearance"
        );
    }
    #[test]
    fn explicit_new_share_remap_and_detach_are_local_and_atomic() {
        let mut e = SceneEditor::open(fixture()).unwrap();
        let list: Vec<_> = e
            .scenes()
            .map(|(id, s)| (id, s.layers()[0].placeholder))
            .collect();
        let ((a, win), (z, cam)) = (list[0], list[1]);
        let copy = e.duplicate(a, "Copy A").unwrap();
        let shared = |from, slot| SlotChoice::Shared { from, slot };
        let camera = e.add_layer(copy, shared(z, cam), Layout::FULL).unwrap();
        assert_eq!(camera, cam);
        let before = e.setup();
        assert_eq!(
            e.add_layer(copy, shared(a, win), Layout::FULL),
            Err(SceneError::DuplicateSource.into())
        );
        assert_eq!(
            e.remap_layer(copy, win, shared(z, cam)),
            Err(SceneError::SourceKindConflict.into())
        );
        assert_eq!(
            e.remap_layer(copy, win, SlotChoice::New(SourceKind::Display)),
            Err(SceneError::SourceKindConflict.into())
        );
        let foreign = SceneEditor::open(fixture()).unwrap().selected().unwrap();
        assert_eq!(
            e.add_layer(copy, shared(foreign, win), Layout::FULL),
            Err(SceneError::MissingScene.into())
        );
        assert_eq!(
            e.add_layer(copy, shared(a, cam), Layout::FULL),
            Err(SceneError::MissingLayer.into())
        );
        assert_eq!(before, e.setup());
        let extra = e
            .add_layer(copy, SlotChoice::New(SourceKind::Window), Layout::FULL)
            .unwrap();
        assert_eq!(extra.number(), 3, "rejected edits must not consume new IDs");
        assert_eq!(
            e.remap_layer(copy, win, shared(copy, extra)),
            Err(SceneError::DuplicateSource.into())
        );
        let c = Crop::new(1200, 300, 5600, 7000).unwrap();
        e.set_crop(copy, win, c).unwrap();
        let newslot = e
            .remap_layer(copy, win, SlotChoice::New(SourceKind::Window))
            .unwrap();
        assert_eq!(newslot.number(), 4);
        assert_eq!(
            e.scenes().find(|p| p.0 == copy).unwrap().1.layers()[0].crop,
            c
        );
        assert_eq!(
            e.scenes().find(|p| p.0 == a).unwrap().1.layers()[0].placeholder,
            win
        );
        e.remove_layer(copy, newslot).unwrap();
        let next = e
            .add_layer(copy, SlotChoice::New(SourceKind::Game), Layout::FULL)
            .unwrap();
        assert_ne!(next, newslot);
        assert_eq!(
            e.set_visible(copy, newslot, false),
            Err(SceneError::MissingLayer.into())
        );
        let draft = e.setup();
        assert_eq!(
            crate::scene_storage::decode(&crate::scene_storage::encode(&draft)).unwrap(),
            draft
        );
    }
    #[test]
    fn lock_and_slot_limits_block_failed_moves_without_changing_existing_edits() {
        let mut e = SceneEditor::open(fixture()).unwrap();
        let z = e.selected().unwrap();
        let first = e.scenes().next().unwrap().1.layers()[0].placeholder;
        let middle = e
            .add_layer(z, SlotChoice::New(SourceKind::Camera), Layout::FULL)
            .unwrap();
        let top = e
            .add_layer(z, SlotChoice::New(SourceKind::Browser), Layout::FULL)
            .unwrap();
        e.set_locked(z, middle, true).unwrap();
        e.set_visible(z, middle, false).unwrap();
        e.move_layer(z, middle, 1).unwrap(); // same index is not a move
        let held = e.setup();
        for r in [
            e.set_crop(z, middle, Crop::FULL),
            e.set_layout(z, middle, Layout::FULL),
            e.move_layer(z, first, 2),
            e.move_layer(z, top, 0),
            e.move_layer(z, middle, 2),
            e.remove_layer(z, middle),
            e.remap_layer(z, middle, SlotChoice::New(SourceKind::Camera))
                .map(|_| ()),
        ] {
            assert_eq!(r, Err(SceneError::Locked.into()));
        }
        assert_eq!(
            e.move_layer(z, first, 3),
            Err(SceneError::InvalidIndex.into())
        );
        assert_eq!(e.setup(), held);
        e.set_locked(z, middle, false).unwrap();
        e.move_layer(z, top, 0).unwrap();
        e.set_layout(z, top, Layout::new(1, 1, 8000, 5000, Fit::Cover).unwrap())
            .unwrap();
        e.set_transition(z, Transition::fade(120).unwrap()).unwrap();
        for _ in 3..MAX_LAYERS {
            e.add_layer(z, SlotChoice::New(SourceKind::Window), Layout::FULL)
                .unwrap();
        }
        let held = e.setup();
        assert_eq!(
            e.add_layer(z, SlotChoice::New(SourceKind::Game), Layout::FULL),
            Err(SceneError::LayerLimit.into())
        );
        assert_eq!(e.setup(), held);
        let mut one = SceneEditor::open(UnboundSetup::from_book(&SceneBook::default())).unwrap();
        let id = one.create("One").unwrap();
        for n in 1..=MAX_LAYERS * MAX_SCENES {
            let slot = one
                .add_layer(id, SlotChoice::New(SourceKind::Camera), Layout::FULL)
                .unwrap();
            assert_eq!(slot.number() as usize, n);
            one.remove_layer(id, slot).unwrap();
        }
        assert_eq!(
            one.add_layer(id, SlotChoice::New(SourceKind::Camera), Layout::FULL),
            Err(SceneError::IdExhausted.into())
        );
    }
    #[test]
    fn stored_crop_fits_bounds_and_never_turns_an_old_format_into_partial_crop() {
        use crate::scene_storage::{HEADER, MAX_CROPPED_PAYLOAD, decode, encode};
        assert_eq!(Crop::new(0, 0, 0, 1), Err(SceneError::InvalidPlacement));
        assert_eq!(Crop::new(65535, 0, 1, 1), Err(SceneError::InvalidPlacement));
        assert_eq!(
            Crop::new(0, 5000, 1, 5001),
            Err(SceneError::InvalidPlacement)
        );
        let small = Crop::new(9999, 9999, 1, 1).unwrap();
        let mut e = SceneEditor::open(UnboundSetup::from_book(&SceneBook::default())).unwrap();
        for n in 0..MAX_SCENES {
            let name = char::from_u32(0x1f600 + n as u32)
                .unwrap()
                .to_string()
                .repeat(64);
            let id = e.create(&name).unwrap();
            for _ in 0..MAX_LAYERS {
                let slot = e
                    .add_layer(id, SlotChoice::New(SourceKind::Window), Layout::FULL)
                    .unwrap();
                e.set_crop(id, slot, small).unwrap();
            }
        }
        let doc = e.setup();
        let raw = encode(&doc);
        assert_eq!(raw.len(), HEADER + MAX_CROPPED_PAYLOAD);
        assert_eq!(&raw[4..6], &3u16.to_le_bytes());
        assert_eq!(decode(&raw).unwrap(), doc);
        let mut old = raw.clone();
        old[4..6].copy_from_slice(&2u16.to_le_bytes());
        assert!(decode(&old).is_err());
        // A smaller saved file must ALSO reject crop flags in an older schema, and
        // a structurally invalid rect even when the checksum was recomputed.
        let mut e = SceneEditor::open(fixture()).unwrap();
        let (id, s) = e.scenes().next().unwrap();
        let slot = s.layers()[0].placeholder;
        e.set_crop(id, slot, small).unwrap();
        let raw = encode(&e.setup());
        let mut old = raw.clone();
        old[4..6].copy_from_slice(&1u16.to_le_bytes());
        assert!(decode(&old).is_err());
        let offset = HEADER + 1 + 2 + 1 + 2 + 1 + 12;
        let mut invalid = raw;
        invalid[offset + 4..offset + 6].fill(0);
        let sum = super::super::checksum(&invalid[HEADER..]);
        invalid[12..16].copy_from_slice(&sum.to_le_bytes());
        assert!(decode(&invalid).is_err());
        e.set_crop(id, slot, Crop::FULL).unwrap();
        let restored = e.setup();
        let legacy = encode(&restored);
        assert_eq!(&legacy[4..6], &1u16.to_le_bytes());
        assert_eq!(decode(&legacy).unwrap(), restored);
    }
}
