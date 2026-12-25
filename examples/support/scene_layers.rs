//! Inert scene workspace. This module manipulates only unbound data; the canvas is a
//! diagram of destination rectangles, not a feed, compositor, or permission grant.
use eframe::egui::{self, Align2, Color32, Rect, Stroke, StrokeKind};
use replay_clip_core::{
    scene_plan::{
        CANVAS_UNITS as UNITS, Fit, Layout, MAX_FADE_MS, MAX_LAYERS, MIN_FADE_MS, SourceKind,
        Transition,
    },
    scene_storage::{
        Crop, Placeholder, UnboundLayer,
        editor::{EditError, EditId, SceneEditor, SlotChoice},
    },
};

#[derive(Default)]
pub(super) struct Workbench {
    // A slot number alone is ambiguous across duplicated scenes and reopened files.
    focus: Option<(EditId, Placeholder)>,
    removing: Option<(EditId, Placeholder)>,
}
#[derive(Clone, Copy)]
enum Op {
    Add(SourceKind),
    Remove(Placeholder),
    Move(Placeholder, usize),
    Visible(Placeholder, bool),
    Lock(Placeholder, bool),
    Place(Placeholder, Layout),
    Crop(Placeholder, Crop),
    Transition(Transition),
}
fn names() -> [(SourceKind, &'static str); 5] {
    [
        (SourceKind::Game, "Game"),
        (SourceKind::Window, "Window"),
        (SourceKind::Display, "Display"),
        (SourceKind::Camera, "Camera"),
        (SourceKind::Browser, "Browser"),
    ]
}
fn inset() -> Layout {
    Layout::new(6850, 6500, 2850, 3000, Fit::Contain).expect("constant contained rect")
}
fn percent_text(value: f64, _: std::ops::RangeInclusive<usize>) -> String {
    format!("{:.2}", value / 100.0)
}
fn percent_value(s: &str) -> Option<f64> {
    let x = s.trim().trim_end_matches('%').trim().parse::<f64>().ok()?;
    (x.is_finite() && (0.0..=100.0).contains(&x)).then(|| (x * 100.0).round())
}
// Coordinates are integral hundredths of a percent. Independent ranges prevent
// invalid rectangles; shrink W/H before moving a full-frame rectangle.
fn rect_values(ui: &mut egui::Ui, r: &mut [u16; 4]) -> bool {
    let original = *r;
    ui.horizontal_wrapped(|ui| {
        for (i, label) in ["Left", "Top", "Width", "Height"].into_iter().enumerate() {
            let limits = match i {
                0 => 0..=UNITS - r[2],
                1 => 0..=UNITS - r[3],
                2 => 1..=UNITS - r[0],
                _ => 1..=UNITS - r[1],
            };
            ui.horizontal(|ui| {
                let text = ui.label(label);
                ui.add(
                    egui::DragValue::new(&mut r[i])
                        .range(limits)
                        .speed(12)
                        .custom_formatter(percent_text)
                        .custom_parser(percent_value)
                        .suffix("%"),
                )
                .labelled_by(text.id);
            });
        }
    });
    *r != original
}
fn mapped(rect: Rect, [x, y, w, h]: [u16; 4]) -> Rect {
    let scale = 1.0 / f32::from(UNITS);
    Rect::from_min_max(
        egui::pos2(
            rect.left() + f32::from(x) * scale * rect.width(),
            rect.top() + f32::from(y) * scale * rect.height(),
        ),
        egui::pos2(
            rect.left() + f32::from(x + w) * scale * rect.width(),
            rect.top() + f32::from(y + h) * scale * rect.height(),
        ),
    )
}
fn diagram(ui: &mut egui::Ui, layers: &[UnboundLayer], focus: Option<Placeholder>) {
    ui.strong("Layout diagram");
    let w = ui.available_width().clamp(1., 390.);
    let (allocated, _) = ui.allocate_exact_size(egui::vec2(w, w * 9. / 16.), egui::Sense::hover());
    if ui.is_rect_visible(allocated) {
        let p = ui.painter_at(allocated);
        let canvas = allocated.shrink(1.);
        p.rect_filled(canvas, 3., Color32::from_rgb(17, 21, 27));
        p.rect_stroke(
            canvas,
            3.,
            Stroke::new(1_f32, Color32::from_gray(90)),
            StrokeKind::Inside,
        );
        let mut visible = 0;
        for l in layers.iter().filter(|l| l.visible) {
            visible += 1;
            let r = mapped(canvas, l.layout.rect());
            let selected = focus == Some(l.placeholder);
            let color = if selected {
                Color32::from_rgb(114, 181, 236)
            } else {
                Color32::from_rgb(123, 145, 166)
            };
            // Fill back-to-front: a hidden or completely covered layer should not
            // manufacture a source image or suggest a live preview.
            p.rect_filled(
                r,
                1.,
                if selected {
                    Color32::from_rgb(36, 58, 77)
                } else {
                    Color32::from_rgb(40, 47, 56)
                },
            );
            p.rect_stroke(
                r,
                1.,
                Stroke::new(if selected { 2_f32 } else { 1_f32 }, color),
                StrokeKind::Inside,
            );
            if r.width() > 36. && r.height() > 18. {
                p.with_clip_rect(r.intersect(allocated)).text(
                    r.left_top() + egui::vec2(5., 3.),
                    Align2::LEFT_TOP,
                    format!("{}  {:?}", l.placeholder.number(), l.kind),
                    egui::FontId::proportional(12.),
                    color,
                );
            }
        }
        if visible == 0 && canvas.width() > 140. {
            p.text(
                canvas.center(),
                Align2::CENTER_CENTER,
                "No visible placeholders",
                egui::FontId::proportional(13.),
                Color32::from_gray(155),
            );
        }
    }
    ui.weak("16:9 guide | placement only, no source pixels");
}
impl Workbench {
    fn apply(&mut self, doc: &mut SceneEditor, id: EditId, op: Op) -> Result<(), EditError> {
        if doc.selected() != Some(id) {
            return Err(replay_clip_core::scene_plan::SceneError::MissingScene.into());
        }
        match op {
            Op::Add(kind) => {
                let has_layers = doc
                    .scenes()
                    .find(|(i, _)| *i == id)
                    .is_some_and(|(_, s)| !s.layers().is_empty());
                let layout = if kind == SourceKind::Camera && has_layers {
                    inset()
                } else {
                    Layout::FULL
                };
                let slot = doc.add_layer(id, SlotChoice::New(kind), layout)?;
                self.focus = Some((id, slot));
                self.removing = None;
                Ok(())
            }
            Op::Remove(slot) => {
                doc.remove_layer(id, slot)?;
                self.removing = None;
                self.focus = None;
                Ok(())
            }
            Op::Move(slot, to) => doc.move_layer(id, slot, to),
            Op::Visible(slot, value) => doc.set_visible(id, slot, value),
            Op::Lock(slot, value) => doc.set_locked(id, slot, value),
            Op::Place(slot, value) => doc.set_layout(id, slot, value),
            Op::Crop(slot, value) => doc.set_crop(id, slot, value),
            Op::Transition(t) => doc.set_transition(id, t),
        }
    }
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        doc: &mut SceneEditor,
    ) -> Option<Result<(), EditError>> {
        let id = doc.selected()?;
        let (_, s) = doc.scenes().find(|(i, _)| *i == id)?;
        let rows = s.layers();
        let chosen = self
            .focus
            .filter(|(i, k)| *i == id && rows.iter().any(|l| l.placeholder == *k))
            .or_else(|| rows.last().map(|l| (id, l.placeholder)));
        self.focus = chosen;
        if self.removing != chosen {
            self.removing = None;
        }
        let mut op = None;
        ui.separator();
        ui.strong(format!(
            "Source placeholders   {}/{}",
            rows.len(),
            MAX_LAYERS
        ));
        ui.weak("Add the type of layer you want. No device, app or website is opened.");
        ui.add_enabled_ui(rows.len() < MAX_LAYERS && self.removing.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                for (kind, name) in names() {
                    if ui.button(format!("+ {name}")).clicked() {
                        op = Some(Op::Add(kind));
                    }
                }
            });
        });
        let focus = self.focus.map(|(_, k)| k);
        if !rows.is_empty() {
            ui.weak("Stack: front to back");
            for l in rows.iter().rev() {
                let label = format!(
                    "{}   {:?}{}{}",
                    l.placeholder.number(),
                    l.kind,
                    if l.visible { "" } else { "  |  Hidden" },
                    if l.locked { "  |  Locked" } else { "" }
                );
                if ui
                    .selectable_label(focus == Some(l.placeholder), label)
                    .clicked()
                {
                    self.focus = Some((id, l.placeholder));
                    self.removing = None;
                }
            }
            let slot = self.focus.unwrap().1;
            if let Some((index, l)) = rows.iter().enumerate().find(|(_, l)| l.placeholder == slot) {
                ui.push_id((s.name(),slot.number()),|ui|{
                    ui.horizontal_wrapped(|ui|{
                        if ui.button(if l.visible {"Hide layer"}else{"Show layer"}).clicked(){
                            op=Some(Op::Visible(slot,!l.visible));}
                        if ui.button(if l.locked {"Unlock layer"}else{"Lock layer"}).clicked(){
                            op=Some(Op::Lock(slot,!l.locked));}
                        let f=!l.locked && rows.get(index+1).is_some_and(|n|!n.locked);
                        let b=!l.locked && index>0 && !rows[index-1].locked;
                        if ui.add_enabled(f,egui::Button::new("Forward")).on_hover_text("One layer closer to the front; a locked layer cannot be crossed.").clicked(){
                            op=Some(Op::Move(slot,index+1));}
                        if ui.add_enabled(b,egui::Button::new("Backward")).on_hover_text("One layer closer to the back; a locked layer cannot be crossed.").clicked(){
                            op=Some(Op::Move(slot,index-1));}
                        if ui.add_enabled(!l.locked,egui::Button::new("Remove layer")).clicked(){self.removing=Some((id,slot));}
                    });
                    if self.removing==Some((id,slot)) {
                        ui.horizontal_wrapped(|ui|{
                            ui.label(format!("Remove {:?} slot {} from this scene only?",l.kind,slot.number()));
                            if ui.button("Keep layer").clicked(){self.removing=None;}
                            if ui.add_enabled(!l.locked,egui::Button::new("Confirm layer removal")).clicked(){op=Some(Op::Remove(slot));}
                        });
                    }
                    ui.add_enabled_ui(!l.locked,|ui|{
                        egui::CollapsingHeader::new("Placement & crop").id_salt("rect-editor").show(ui,|ui|{
                            ui.strong("Destination on canvas");
                            ui.weak("Reduce width or height to move a full-frame rectangle.");
                            ui.horizontal_wrapped(|ui|{
                                if ui.button("Full frame").clicked(){op=Some(Op::Place(slot,Layout::FULL));}
                                if ui.button("Corner inset").clicked(){op=Some(Op::Place(slot,inset()));}
                            });
                            let mut r=l.layout.rect();
                            let mut fit=l.layout.fit();
                            let changed=ui.push_id("placement",|ui|rect_values(ui,&mut r)).inner;
                            ui.horizontal_wrapped(|ui|{
                                ui.label("Fit");
                                ui.selectable_value(&mut fit,Fit::Contain,"Contain");
                                ui.selectable_value(&mut fit,Fit::Cover,"Cover");
                            });
                            if changed||fit!=l.layout.fit() {
                                if let Ok(layout)=Layout::new(r[0],r[1],r[2],r[3],fit){op=Some(Op::Place(slot,layout));}
                            }
                            ui.strong("Crop within source");
                            ui.weak("Source coordinates before fitting. Crop is not a capture privacy mask.");
                            let mut c=l.crop.rect();
                            if ui.push_id("source-crop",|ui|rect_values(ui,&mut c)).inner{
                                if let Ok(crop)=Crop::new(c[0],c[1],c[2],c[3]) {op=Some(Op::Crop(slot,crop));}
                            }
                            if ui.add_enabled(l.crop!=Crop::FULL,egui::Button::new("Reset crop")).clicked(){op=Some(Op::Crop(slot,Crop::FULL));}
                        });
                    });
                });
            }
        } else {
            ui.label("No layers yet. Add a placeholder above.");
        }
        diagram(ui, rows, self.focus.map(|(_, slot)| slot));
        ui.push_id(s.name(), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Transition draft");
                let ms = s.transition().duration_ms();
                if ui.selectable_label(ms == 0, "Cut").clicked() && ms != 0 {
                    op = Some(Op::Transition(Transition::Cut));
                }
                if ui.selectable_label(ms > 0, "Fade").clicked() && ms == 0 {
                    op = Some(Op::Transition(Transition::fade(250).unwrap()));
                }
                if ms > 0 {
                    let mut t = ms;
                    let label = ui.label("Duration");
                    if ui
                        .add(
                            egui::DragValue::new(&mut t)
                                .range(MIN_FADE_MS..=MAX_FADE_MS)
                                .suffix(" ms"),
                        )
                        .labelled_by(label.id)
                        .changed()
                    {
                        if let Ok(t) = Transition::fade(t) {
                            op = Some(Op::Transition(t));
                        }
                    }
                }
            })
        });
        op.map(|op| self.apply(doc, id, op))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, Modifiers, PointerButton, Pos2, Shape, Vec2};
    use replay_clip_core::{scene_plan::SceneBook, scene_storage::UnboundSetup};
    fn doc() -> SceneEditor {
        let mut d = SceneEditor::open(UnboundSetup::from_book(&SceneBook::default())).unwrap();
        d.create("Fixture").unwrap();
        d
    }
    fn rect_text(shape: &Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
        match shape {
            Shape::Text(t) => {
                let rect = t.galley.rect.translate(t.pos.to_vec2());
                if clip.expand(1.).contains_rect(rect) {
                    out.push((t.galley.text().into(), rect));
                }
            }
            Shape::Vec(s) => {
                for x in s {
                    rect_text(x, clip, out)
                }
            }
            _ => (),
        }
    }
    struct Fixture {
        doc: SceneEditor,
        desk: Workbench,
        ctx: Context,
        size: Vec2,
        t: f64,
    }
    impl Fixture {
        fn new(size: Vec2) -> Self {
            let ctx = Context::default();
            ctx.all_styles_mut(|s| s.animation_time = 0.);
            Self {
                doc: doc(),
                desk: Workbench::default(),
                ctx,
                size,
                t: 0.,
            }
        }
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Rect)> {
            self.t += 0.042;
            let output = self.ctx.run(
                egui::RawInput {
                    time: Some(self.t),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if let Some(r) = self.desk.show(ui, &mut self.doc) {
                            r.unwrap();
                        }
                    });
                },
            );
            let mut seen = Vec::new();
            for shape in output.shapes {
                rect_text(&shape.shape, shape.clip_rect, &mut seen);
            }
            seen
        }
        fn at(&mut self, label: &str) -> Pos2 {
            let seen = self.frame(vec![]);
            seen.iter()
                .find(|(t, _)| t == label)
                .unwrap_or_else(|| {
                    panic!(
                        "Missing {label}: {:?}",
                        seen.iter().map(|x| x.0.as_str()).collect::<Vec<_>>()
                    )
                })
                .1
                .center()
        }
        fn pointer(&mut self, p: Pos2, press: bool) {
            self.frame(vec![
                Event::PointerMoved(p),
                Event::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed: press,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        fn click(&mut self, label: &str) {
            let p = self.at(label);
            self.pointer(p, true);
            self.pointer(p, false);
        }
        fn edit_crop_width(&mut self) {
            let seen = self.frame(vec![]);
            let crop = seen.iter().find(|x| x.0 == "Crop within source").unwrap().1;
            let width = seen
                .iter()
                .find(|(s, r)| s == "Width" && r.center().y > crop.center().y)
                .unwrap()
                .1;
            let p = seen
                .iter()
                .filter(|(s, r)| {
                    s.starts_with("100.00")
                        && (r.center().y - width.center().y).abs() < 3.
                        && r.left() > width.right()
                })
                .min_by(|a, b| a.1.left().total_cmp(&b.1.left()))
                .unwrap()
                .1
                .center();
            self.pointer(p, true);
            self.pointer(p, false);
            self.frame(vec![
                Event::Key {
                    key: egui::Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::COMMAND,
                },
                Event::Text("62.34".into()),
                Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        fn layers(&self) -> &[UnboundLayer] {
            self.doc
                .scenes()
                .find(|(id, _)| Some(*id) == self.doc.selected())
                .unwrap()
                .1
                .layers()
        }
    }
    #[test]
    fn layer_workspace_real_controls_change_only_draft_at_two_widths() {
        for width in [480., 1080.] {
            let mut f = Fixture::new(egui::vec2(width, 960.));
            f.click("+ Game");
            f.click("+ Camera");
            let camera = f.layers()[1].placeholder;
            let game = f.layers()[0].placeholder;
            assert_eq!(f.layers()[1].layout, inset());
            f.click("Backward");
            assert_eq!(f.layers()[0].placeholder, camera);
            f.click("Forward");
            assert_eq!(f.layers()[0].placeholder, game);
            f.click("Lock layer");
            assert!(f.layers()[1].locked);
            f.click("Backward");
            assert_eq!(f.layers()[1].placeholder, camera);
            f.click("1   Game");
            f.click("Forward");
            assert_eq!(f.layers()[0].placeholder, game);
            f.click("2   Camera  |  Locked");
            f.click("Hide layer");
            assert!(!f.layers()[1].visible);
            f.click("Show layer");
            f.click("Unlock layer");
            assert!(!f.layers()[1].locked && f.layers()[1].visible);
            f.click("Placement & crop");
            f.click("Full frame");
            assert_eq!(f.layers()[1].layout, Layout::FULL);
            f.click("Corner inset");
            assert_eq!(f.layers()[1].layout, inset());
            f.click("Cover");
            assert_eq!(f.layers()[1].layout.fit(), Fit::Cover);
            f.edit_crop_width();
            assert_eq!(f.layers()[1].crop.rect(), [0, 0, 6234, 10000]);
            f.click("Reset crop");
            assert_eq!(f.layers()[1].crop, Crop::FULL);
            f.click("Fade");
            assert_eq!(
                f.doc.scenes().next().unwrap().1.transition().duration_ms(),
                250
            );
            f.click("Remove layer");
            f.click("Keep layer");
            assert_eq!(f.layers().len(), 2);
            f.click("Remove layer");
            f.click("Confirm layer removal");
            assert_eq!(f.layers().len(), 1);
            f.click("Hide layer");
            let seen = f.frame(vec![]);
            assert!(seen.iter().any(|x| x.0 == "No visible placeholders"));
            for label in ["+ Window", "+ Browser", "+ Display"] {
                f.click(label);
            }
            assert_eq!(
                f.layers().iter().map(|l| l.kind).collect::<Vec<_>>(),
                [
                    SourceKind::Game,
                    SourceKind::Window,
                    SourceKind::Browser,
                    SourceKind::Display
                ]
            );
        }
    }
    #[test]
    fn stale_scene_cannot_apply_an_old_slot_and_geometry_is_normalized() {
        let mut f = Fixture::new(egui::vec2(680., 560.));
        f.click("+ Window");
        let scene = f.doc.selected().unwrap();
        let old = f.layers()[0].placeholder;
        f.click("Remove layer");
        let copy = f.doc.duplicate(scene, "Copy").unwrap();
        let _ = f.frame(vec![]);
        assert_eq!(f.desk.removing, None);
        assert_eq!(f.desk.focus, Some((copy, old)));
        assert!(f.desk.apply(&mut f.doc, scene, Op::Remove(old)).is_err());
        assert_eq!(f.layers().len(), 1);
        let r = mapped(
            Rect::from_min_max(egui::pos2(13., 19.), egui::pos2(333., 199.)),
            [2500, 5000, 7500, 5000],
        );
        assert!(
            (r.min.x - 93.).abs() < 0.001
                && (r.min.y - 109.).abs() < 0.001
                && (r.max.x - 333.).abs() < 0.001
        );
        for s in ["-10", "410%", "nan", "inf", "oops"] {
            assert_eq!(percent_value(s), None);
        }
        assert_eq!(percent_value("62.34%"), Some(6234.));
    }
}
