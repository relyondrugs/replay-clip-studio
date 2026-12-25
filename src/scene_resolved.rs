//! Admission contract for the experimental two-input compositor; NOT a capture backend.
//! No persisted value grants capture. The platform owner serializes its retained OS leases,
//! Stop and GPU submissions via `Authority::locked`. Never supply a metadata-only registry.
//! A snapshot freezes only an explicitly proposed cut/fade. It cannot authorize audio, Arm,
//! re-use a saved selection, launch a source or discover additional inputs.
//! The compositor owns QPC, texture readiness and the end of a fade. It must stop the
//! outgoing plan at the boundary and explicitly commit a target-only plan; never retain
//! outgoing leases after the fade. A switch that grows the authorized set uses a new
//! capture epoch and replay boundary. This module has no live authority implementation.
use super::{
    Crop, Placeholder, UnboundScene,
    editor::{EditId, SceneEditor},
};
use crate::scene_plan::{Fit, Layout, SourceKind, Transition};

/// Session-local comparison stamp, not a grant. I identifies an exact retained target (e.g.
/// selected window/process creation and broker identity), never a path, name or screen index.
/// device is an opaque ID of the *same D3D device*, not just the same adapter. Epochs must
/// never be reused; stop/re-arm or a source replacement must distinguish the new authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp<I> {
    /// Host-issued intrinsic target key shared by aliases, separately from per-lease exact proof.
    pub target_key: u64,
    pub session: u64,
    pub source: u64,
    pub lease_epoch: u64,
    pub identity: I,
    pub device: u64,
    pub kind: SourceKind,
    pub size: [u32; 2],
}
pub trait Current<I> {
    fn epoch(&self) -> u64;
    /// Only an actually retained, explicitly authorized, present, SDR BGRA8 source may be
    /// returned. Never resolve by kind, title or file slot. Return None for lost/protected
    /// content or changed source admission. Mere metadata equality is not a platform grant.
    fn retained(&self, source: u64) -> Option<&Stamp<I>>;
}
pub trait Authority {
    type Identity: Clone + Eq;
    /// Lock the SAME boundary used to revoke and submit; callbacks must not re-enter this lock.
    fn locked<R>(&self, f: impl FnOnce(&dyn Current<Self::Identity>) -> R) -> R;
}
/// A concrete choice made by the caller for THIS editor session, not a setup-file field.
pub struct Assignment<I> {
    pub from: EditId,
    pub slot: Placeholder,
    pub expected: Stamp<I>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MissingScene,
    EmptyScene,
    Capacity,
    InvalidGeometry,
    Ineligible,
    MissingAssignment,
    DuplicateAssignment,
    UnusedAssignment,
    DuplicateTarget,
    MissingMaster,
    Revoked,
    DrawFailed,
    PublishFailed,
}
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LayerCommand {
    pub source_index: usize,
    pub layout: Layout,
    pub crop: Crop,
    pub placement: Placement,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Program<I> {
    /// The master of the requested destination occupies index 0. Shared source = one shelf.
    pub sources: Vec<Stamp<I>>,
    pub outgoing: Vec<LayerCommand>,
    pub incoming: Vec<LayerCommand>,
    pub transition: Transition,
    pub canvas: [u32; 2],
    pub shelf_bytes: u64,
}
/// Never serializable; borrows the same admission authority for its entire lifetime.
pub struct Resolved<'a, A: Authority> {
    owner: &'a A,
    program: Program<A::Identity>,
    stopped: bool,
}

fn sane([w, h]: [u32; 2]) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192
}
/// Source and destination are half-open pixel edges. UV is offset + extent on the entire
/// input texture; the final sample must be clamped to texel_centers to avoid bleeding
/// neighboring pixels into a magnified crop. These uniforms do not redact the capture.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Placement {
    pub source_edges: [u32; 4],
    pub canvas_edges: [u32; 4],
    pub uv: [f32; 4],
    pub texel_centers: [f32; 4],
}
fn raster(rect: [u16; 4], size: [u32; 2]) -> Result<[u32; 4], Error> {
    let [x, y, w, h] = rect.map(u32::from);
    let edge = |n: u32, d: u32| (n * d + 5000) / 10000;
    let [l, t, r, b] = [
        edge(x, size[0]),
        edge(y, size[1]),
        edge(x + w, size[0]),
        edge(y + h, size[1]),
    ];
    if l >= r || t >= b {
        return Err(Error::InvalidGeometry);
    }
    Ok([l, t, r, b])
}
fn place(layout: Layout, crop: Crop, canvas: [u32; 2], size: [u32; 2]) -> Result<Placement, Error> {
    if !sane(canvas) || !sane(size) {
        return Err(Error::InvalidGeometry);
    }
    let source_edges = raster(crop.rect(), size)?;
    let [x, y, r, b] = source_edges;
    let (cw, ch) = (r - x, b - y);
    let mut dest = raster(layout.rect(), canvas)?;
    let [l, t, right, bottom] = dest;
    let (dw, dh) = (right - l, bottom - t);
    let wider = cw * dh > dw * ch; // validated at most 8192^2
    let (mut vw, mut vh) = (f64::from(cw), f64::from(ch));
    match layout.fit() {
        Fit::Contain => {
            let rounded = |num: u32, den: u32| (num + den / 2) / den;
            let (w, h) = if wider {
                (dw, rounded(dw * ch, cw))
            } else {
                (rounded(dh * cw, ch), dh)
            };
            if w == 0 || h == 0 {
                return Err(Error::InvalidGeometry);
            }
            let (ox, oy) = (l + (dw - w) / 2, t + (dh - h) / 2);
            dest = [ox, oy, ox + w, oy + h];
        }
        Fit::Cover => {
            if wider {
                vw = f64::from(ch * dw) / f64::from(dh);
            } else {
                vh = f64::from(cw * dh) / f64::from(dw);
            }
        }
    }
    let [sw, sh] = size.map(f64::from);
    let u = (f64::from(x) + (f64::from(cw) - vw) * 0.5) / sw;
    let v = (f64::from(y) + (f64::from(ch) - vh) * 0.5) / sh;
    Ok(Placement {
        source_edges,
        canvas_edges: dest,
        uv: [u, v, vw / sw, vh / sh].map(|v| v as f32),
        texel_centers: [
            (f64::from(x) + 0.5) / sw,
            (f64::from(y) + 0.5) / sh,
            (f64::from(r) - 0.5) / sw,
            (f64::from(b) - 0.5) / sh,
        ]
        .map(|v| v as f32),
    })
}
fn current<I: Clone + Eq>(l: &dyn Current<I>, p: &Program<I>) -> bool {
    p.sources
        .iter()
        .all(|s| l.epoch() == s.session && l.retained(s.source) == Some(s))
}
fn scene(editor: &SceneEditor, id: EditId) -> Result<&UnboundScene, Error> {
    editor
        .scenes()
        .find(|(i, _)| *i == id)
        .map(|(_, s)| s)
        .ok_or(Error::MissingScene)
}
pub struct Switch {
    pub from: Option<EditId>,
    pub to: EditId,
    pub master: Placeholder,
    pub canvas: [u32; 2],
    pub device: u64,
}
impl<'a, A: Authority> Resolved<'a, A> {
    /// Compile only the visible grant union, no side effects even on failure. A cut or
    /// initial scene has no outgoing inputs. Any explicit fade must fit without downgrading.
    pub fn compile(
        owner: &'a A,
        editor: &SceneEditor,
        switch: Switch,
        picks: &[Assignment<A::Identity>],
    ) -> Result<Self, Error> {
        let Switch {
            from,
            to,
            master,
            canvas,
            device,
        } = switch;
        if !sane(canvas) || device == 0 {
            return Err(Error::InvalidGeometry);
        }
        let dst = scene(editor, to)?;
        let origin = from.map(|id| scene(editor, id)).transpose()?;
        let fading = from.is_some() && from != Some(to) && dst.transition() != Transition::Cut;
        let src = origin.filter(|_| fading);
        if !dst
            .layers()
            .iter()
            .any(|l| l.visible && l.placeholder == master)
        {
            return Err(Error::MissingMaster);
        }
        let mut slots: Vec<(Placeholder, SourceKind)> = Vec::new();
        let mut visit = |s: &UnboundScene| -> Result<(), Error> {
            let n = s.layers().iter().filter(|l| l.visible).count();
            if n == 0 {
                return Err(Error::EmptyScene);
            }
            if n > 2 {
                return Err(Error::Capacity);
            }
            for l in s.layers().iter().filter(|l| l.visible) {
                if !slots.iter().any(|v| v.0 == l.placeholder) {
                    if slots.len() == 2 {
                        return Err(Error::Capacity);
                    }
                    slots.push((l.placeholder, l.kind));
                }
            }
            Ok(())
        };
        visit(dst)?;
        if let Some(s) = src {
            visit(s)?;
        }
        let idx = slots
            .iter()
            .position(|v| v.0 == master)
            .ok_or(Error::MissingMaster)?;
        slots.swap(idx, 0);
        if picks.len() > 2 {
            return Err(Error::Capacity);
        }
        for pick in picks {
            if !slots.iter().any(|v| v.0 == pick.slot) {
                return Err(Error::UnusedAssignment);
            }
            if !scene(editor, pick.from)?
                .layers()
                .iter()
                .any(|l| l.placeholder == pick.slot && l.kind == pick.expected.kind)
            {
                return Err(Error::Ineligible);
            }
        }
        let mut sources: Vec<Stamp<A::Identity>> = vec![];
        let mut bytes = 0;
        for (slot, k) in &slots {
            let mut candidates = picks.iter().filter(|p| p.slot == *slot);
            let a = &candidates.next().ok_or(Error::MissingAssignment)?.expected;
            if candidates.next().is_some() {
                return Err(Error::DuplicateAssignment);
            }
            if a.target_key == 0
                || a.session == 0
                || a.source == 0
                || a.lease_epoch == 0
                || a.kind != *k
                || a.device != device
                || !sane(a.size)
            {
                return Err(Error::Ineligible);
            }
            if sources.iter().any(|s| {
                s.source == a.source || s.target_key == a.target_key || s.identity == a.identity
            }) {
                return Err(Error::DuplicateTarget);
            }
            bytes += u64::from(a.size[0]) * u64::from(a.size[1]) * 8;
            if bytes > 64 * 1024 * 1024 {
                return Err(Error::Capacity);
            }
            sources.push(a.clone());
        }
        let commands = |s: &UnboundScene| -> Result<Vec<_>, Error> {
            s.layers()
                .iter()
                .filter(|l| l.visible)
                .map(|l| {
                    let i = slots
                        .iter()
                        .position(|p| p.0 == l.placeholder)
                        .ok_or(Error::MissingAssignment)?;
                    let placement = place(l.layout, l.crop, canvas, sources[i].size)?;
                    Ok(LayerCommand {
                        source_index: i,
                        layout: l.layout,
                        crop: l.crop,
                        placement,
                    })
                })
                .collect()
        };
        let outgoing = src.map(commands).transpose()?.unwrap_or_default();
        let incoming = commands(dst)?;
        let transition = if fading {
            dst.transition()
        } else {
            Transition::Cut
        };
        let program = Program {
            outgoing,
            incoming,
            transition,
            canvas,
            shelf_bytes: bytes,
            sources,
        };
        if !owner.locked(|live| current(live, &program)) {
            return Err(Error::Revoked);
        }
        Ok(Self {
            owner,
            program,
            stopped: false,
        })
    }
    pub fn stop(&mut self) {
        self.stopped = true;
    }
    pub fn stopped(&self) -> bool {
        self.stopped
    }
    /// Draw into private owned scratch; admission is checked again under the host lock at
    /// publication. Keep callbacks short. Do not encode/publish inside draw, schedule a later
    /// unguarded submit, or hold the GPU lock while waiting for a callback. Any failure or
    /// panic leaves the snapshot stopped. Pending scratch drops on refusal. Native scheduler
    /// remains responsible for sample freshness, QPC, fences and source loss notifications.
    pub fn frame<P, R>(
        &mut self,
        draw: impl FnOnce(&Program<A::Identity>) -> Result<P, Error>,
        publish: impl FnOnce(P) -> Result<R, Error>,
    ) -> Result<R, Error> {
        if self.stopped {
            return Err(Error::Revoked);
        }
        self.stopped = true;
        let p = &self.program;
        let pending = self.owner.locked(|live| {
            if current(live, p) {
                draw(p)
            } else {
                Err(Error::Revoked)
            }
        })?;
        let result = self.owner.locked(|live| {
            if current(live, p) {
                publish(pending)
            } else {
                Err(Error::Revoked)
            }
        })?;
        self.stopped = false;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_plan::{SceneBook, SourceRef};
    use crate::scene_storage::UnboundSetup;
    use std::cell::{Cell, RefCell};
    #[derive(Clone)]
    struct Row {
        stamp: Stamp<u64>,
        granted: bool,
    }
    struct Table {
        epoch: u64,
        rows: Vec<Row>,
        queries: RefCell<Vec<u64>>,
    }
    impl Current<u64> for Table {
        fn epoch(&self) -> u64 {
            self.epoch
        }
        fn retained(&self, id: u64) -> Option<&Stamp<u64>> {
            self.queries.borrow_mut().push(id);
            self.rows
                .iter()
                .find(|r| r.granted && r.stamp.source == id)
                .map(|r| &r.stamp)
        }
    }
    struct Host {
        state: RefCell<Table>,
        locks: Cell<u32>,
        revoke_on: Cell<u32>,
    }
    impl Authority for Host {
        type Identity = u64;
        fn locked<R>(&self, f: impl FnOnce(&dyn Current<u64>) -> R) -> R {
            let next = self.locks.get() + 1;
            self.locks.set(next);
            if self.revoke_on.get() == next {
                self.state.borrow_mut().rows[0].granted = false;
            }
            f(&*self.state.borrow())
        }
    }
    fn fixture() -> (SceneEditor, Host) {
        let mut b = SceneBook::default();
        let a = b.create("Game").unwrap();
        let z = b.create("Camera").unwrap();
        let sr = |k, n| SourceRef::new(k, n).unwrap();
        let game = sr(SourceKind::Game, 41);
        let cam = sr(SourceKind::Camera, 80);
        let private = sr(SourceKind::Window, 73);
        // Old scene has a hidden, deliberately ungranted source. Incoming draws camera below game.
        b.add_layer(a, game, Layout::FULL).unwrap();
        b.add_layer(a, private, Layout::FULL).unwrap();
        b.set_visible(a, private, false).unwrap();
        b.add_layer(z, cam, Layout::FULL).unwrap();
        b.add_layer(
            z,
            game,
            Layout::new(100, 200, 3000, 4000, Fit::Cover).unwrap(),
        )
        .unwrap();
        b.set_transition(z, Transition::fade(250).unwrap()).unwrap();
        let rows = [(game, 14, [1920, 1080]), (cam, 17, [1280, 720])]
            .into_iter()
            .map(|(s, id, size)| Row {
                stamp: Stamp {
                    session: 900,
                    source: id,
                    target_key: id * 3,
                    identity: id * 2,
                    lease_epoch: id + 17,
                    kind: s.kind(),
                    device: 233,
                    size,
                },
                granted: true,
            })
            .collect();
        (
            SceneEditor::open(UnboundSetup::from_book(&b)).unwrap(),
            Host {
                state: RefCell::new(Table {
                    epoch: 900,
                    rows,
                    queries: RefCell::new(vec![]),
                }),
                locks: Cell::new(0),
                revoke_on: Cell::new(0),
            },
        )
    }
    fn picks(e: &SceneEditor, h: &Host) -> (Vec<Assignment<u64>>, Switch) {
        let (aid, a) = e.scenes().next().unwrap();
        let (zid, z) = e.scenes().nth(1).unwrap();
        let rows = &h.state.borrow().rows;
        let assignments = vec![
            Assignment {
                from: aid,
                slot: a.layers()[0].placeholder,
                expected: rows[0].stamp.clone(),
            },
            Assignment {
                from: zid,
                slot: z.layers()[0].placeholder,
                expected: rows[1].stamp.clone(),
            },
        ];
        (
            assignments,
            Switch {
                from: Some(aid),
                to: zid,
                master: a.layers()[0].placeholder,
                canvas: [1920, 1080],
                device: 233,
            },
        )
    }
    #[test]
    fn explicit_fade_resolves_exact_visible_union_and_preserves_native_draw_order() {
        let (mut e, h) = fixture();
        let (a, sw) = picks(&e, &h);
        let z = sw.to;
        let aid = sw.from.unwrap();
        let cam = a[1].slot;
        let mut resolved = Resolved::compile(&h, &e, sw, &a).unwrap();
        let fingerprint = resolved
            .frame(
                |p| {
                    assert_eq!(
                        p.sources.iter().map(|r| r.source).collect::<Vec<_>>(),
                        [14, 17]
                    );
                    assert_eq!(
                        p.outgoing
                            .iter()
                            .map(|l| l.source_index)
                            .collect::<Vec<_>>(),
                        [0]
                    );
                    assert_eq!(
                        p.incoming
                            .iter()
                            .map(|l| l.source_index)
                            .collect::<Vec<_>>(),
                        [1, 0]
                    );
                    assert_eq!(p.incoming[1].layout.rect(), [100, 200, 3000, 4000]);
                    assert_eq!(p.transition.duration_ms(), 250);
                    assert_eq!(p.shelf_bytes, 8 * (1920 * 1080 + 1280 * 720));
                    Ok(100)
                },
                |private| Ok(private + 1),
            )
            .unwrap();
        assert_eq!(fingerprint, 101);
        assert!(
            h.state
                .borrow()
                .queries
                .borrow()
                .iter()
                .all(|id| [14, 17].contains(id))
        );
        // Explicit cut ignores old side completely; a now-hidden camera must not be opened for it.
        e.set_transition(z, Transition::Cut).unwrap();
        e.set_visible(z, cam, false).unwrap();
        let (mut a, sw) = picks(&e, &h);
        let hidden = a.pop().unwrap();
        h.state.borrow_mut().rows[1].granted = false;
        h.state.borrow().queries.borrow_mut().clear();
        let mut cut = Resolved::compile(&h, &e, sw, &a).unwrap();
        cut.frame(
            |p| {
                assert!(p.outgoing.is_empty());
                assert_eq!(p.sources.len(), 1);
                Ok(())
            },
            Ok,
        )
        .unwrap();
        assert!(h.state.borrow().queries.borrow().iter().all(|id| *id == 14));
        let master = a[0].slot;
        a.push(hidden);
        assert!(matches!(
            Resolved::compile(
                &h,
                &e,
                Switch {
                    from: Some(aid),
                    to: z,
                    master,
                    canvas: [1920, 1080],
                    device: 233
                },
                &a
            ),
            Err(Error::UnusedAssignment)
        ));
    }
    #[test]
    fn pixel_crop_then_contain_or_cover_and_clamp_linear_footprint() {
        let src = Crop::new(2500, 2500, 5000, 5000).unwrap(); // [2,1,6,3] in 8x4
        let fit = place(Layout::FULL, src, [7, 7], [8, 4]).unwrap();
        assert_eq!(fit.source_edges, [2, 1, 6, 3]);
        assert_eq!(fit.canvas_edges, [0, 1, 7, 5]); // round 3.5 to 4
        assert_eq!(fit.uv, [0.25, 0.25, 0.5, 0.5]);
        assert_eq!(fit.texel_centers, [0.3125, 0.375, 0.6875, 0.625]);
        let fill = place(
            Layout::new(0, 0, 10000, 10000, Fit::Cover).unwrap(),
            src,
            [7, 7],
            [8, 4],
        )
        .unwrap();
        assert_eq!(fill.canvas_edges, [0, 0, 7, 7]);
        assert_eq!(fill.uv, [0.375, 0.25, 0.25, 0.5]);
        let tall = place(
            Layout::new(0, 0, 10000, 10000, Fit::Cover).unwrap(),
            src,
            [7, 7],
            [4, 8],
        )
        .unwrap();
        assert_eq!(tall.uv, [0.25, 0.375, 0.5, 0.25]);
        // Adjacent normalized source areas meet at the same exact pixel, even at odd extents.
        for n in [7, 1919, 1920, 1921, 8192] {
            let a = place(
                Layout::FULL,
                Crop::new(0, 0, 3333, 10000).unwrap(),
                [600, 600],
                [n, 11],
            )
            .unwrap();
            let b = place(
                Layout::FULL,
                Crop::new(3333, 0, 6667, 10000).unwrap(),
                [600, 600],
                [n, 11],
            )
            .unwrap();
            assert_eq!(a.source_edges[2], b.source_edges[0]);
            assert_eq!(b.source_edges[2], n);
        }
        let one = place(
            Layout::FULL,
            Crop::new(2500, 2500, 1250, 2500).unwrap(),
            [600, 600],
            [8, 4],
        )
        .unwrap();
        assert_eq!(one.texel_centers, [0.3125, 0.375, 0.3125, 0.375]);
        assert_eq!(
            place(
                Layout::FULL,
                Crop::new(0, 0, 1, 1).unwrap(),
                [600, 600],
                [8, 4]
            ),
            Err(Error::InvalidGeometry)
        );
    }

    #[test]
    fn rejects_foreign_assignment_mismatches_duplicates_and_empty_geometry() {
        let (mut e, h) = fixture();
        let (foreign, _) = fixture();
        let (foreign_choices, _) = picks(&foreign, &h);
        assert!(matches!(
            Resolved::compile(&h, &e, picks(&e, &h).1, &foreign_choices),
            Err(Error::MissingScene)
        ));
        let (a, sw) = picks(&e, &h);
        assert!(matches!(
            Resolved::compile(&h, &e, sw, &a[..1]),
            Err(Error::MissingAssignment)
        ));
        let (mut a, sw) = picks(&e, &h);
        a[1].from = a[0].from;
        a[1].slot = a[0].slot;
        a[1].expected = a[0].expected.clone();
        assert!(matches!(
            Resolved::compile(&h, &e, sw, &a),
            Err(Error::DuplicateAssignment)
        ));
        for k in 0..5 {
            let (mut a, sw) = picks(&e, &h);
            match k {
                0 => a[1].expected.identity += 1,
                1 => a[1].expected.lease_epoch += 1,
                2 => a[1].expected.session += 1,
                3 => a[1].expected.size[0] += 1,
                _ => a[1].expected.device += 1,
            }
            assert!(Resolved::compile(&h, &e, sw, &a).is_err());
        }
        let (mut a, sw) = picks(&e, &h);
        a[1].expected.target_key = a[0].expected.target_key;
        assert!(matches!(
            Resolved::compile(&h, &e, sw, &a),
            Err(Error::DuplicateTarget)
        ));
        let (a, sw) = picks(&e, &h);
        let dest = sw.to;
        let cam = a[1].slot;
        e.set_layout(dest, cam, Layout::new(0, 0, 1, 2, Fit::Cover).unwrap())
            .unwrap();
        assert!(matches!(
            Resolved::compile(&h, &e, sw, &a),
            Err(Error::InvalidGeometry)
        ));
        e.set_layout(dest, cam, Layout::FULL).unwrap();
        e.set_crop(dest, cam, Crop::new(1, 2, 4000, 5000).unwrap())
            .unwrap();
        let mut cropped = Resolved::compile(&h, &e, picks(&e, &h).1, &a).unwrap();
        cropped
            .frame(
                |p| {
                    let c = p.incoming[0];
                    assert_eq!(c.crop.rect(), [1, 2, 4000, 5000]);
                    assert_eq!(c.placement.source_edges, [0, 0, 512, 360]);
                    assert_eq!(c.placement.canvas_edges, [192, 0, 1728, 1080]);
                    Ok(())
                },
                Ok,
            )
            .unwrap();
        e.set_crop(dest, cam, Crop::FULL).unwrap();
        h.state.borrow_mut().rows[0].stamp.size = [4096, 2160];
        let (a, sw) = picks(&e, &h);
        assert!(matches!(
            Resolved::compile(&h, &e, sw, &a),
            Err(Error::Capacity)
        ));
    }
    #[test]
    fn revocation_between_draw_and_publication_drops_private_scratch_and_permanently_refuses() {
        let (e, h) = fixture();
        let (a, sw) = picks(&e, &h);
        let mut r = Resolved::compile(&h, &e, sw, &a).unwrap();
        struct Scratch<'x>(&'x Cell<u32>);
        impl Drop for Scratch<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let dropped = Cell::new(0);
        let published = Cell::new(0);
        h.revoke_on.set(3); // compile, draw (valid), publish (lost)
        assert_eq!(
            r.frame(
                |_| Ok(Scratch(&dropped)),
                |_s| {
                    published.set(1);
                    Ok(())
                }
            ),
            Err(Error::Revoked)
        );
        assert!(r.stopped());
        assert_eq!(dropped.get(), 1);
        assert_eq!(published.get(), 0);
        h.state.borrow_mut().rows[0].granted = true; // even a lookalike restoring every number cannot revive this plan
        assert_eq!(
            r.frame(|_| panic!("never redraw stale plan"), |_: ()| Ok(())),
            Err(Error::Revoked)
        );
        let (a, sw) = picks(&e, &h);
        let mut new_plan = Resolved::compile(&h, &e, sw, &a).unwrap();
        h.state.borrow_mut().rows[1].stamp.size = [640, 480];
        assert_eq!(
            new_plan.frame(|_| panic!("geometry changed"), |_: ()| Ok(())),
            Err(Error::Revoked)
        );
    }
    #[test]
    fn explicit_stop_or_wrong_session_and_backend_failure_do_not_publish() {
        let (e, h) = fixture();
        let (a, sw) = picks(&e, &h);
        let mut r = Resolved::compile(&h, &e, sw, &a).unwrap();
        assert_eq!(
            r.frame(|_| Err(Error::DrawFailed), |_: ()| panic!("draw failed")),
            Err::<(), _>(Error::DrawFailed)
        );
        assert!(r.stopped());
        let (a, sw) = picks(&e, &h);
        let mut r = Resolved::compile(&h, &e, sw, &a).unwrap();
        assert_eq!(
            r.frame(|_| Ok(()), |_| Err::<(), _>(Error::PublishFailed)),
            Err(Error::PublishFailed)
        );
        assert!(r.stopped());
        let (a, sw) = picks(&e, &h);
        let mut r = Resolved::compile(&h, &e, sw, &a).unwrap();
        r.stop();
        assert_eq!(
            r.frame(|_| panic!("Stopped"), |_: ()| Ok(())),
            Err(Error::Revoked)
        );
        let (a, sw) = picks(&e, &h);
        h.state.borrow_mut().epoch += 1;
        assert!(matches!(
            Resolved::compile(&h, &e, sw, &a),
            Err(Error::Revoked)
        ));
    }
}
