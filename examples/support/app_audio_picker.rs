//! Session-local, metadata-only UI for an experimental, explicit process-tree selection.
//! A listed window is only a hint. Inspection holds a live identity; confirmation pins
//! exactly that PID+creation time again. Names/PIDs are never restored from disk.
use super::WindowTarget;
use eframe::egui;
use replay_clip_core::{
    audio_session::app::{AppIdentity, PinnedApp},
    window_targets,
};
pub(super) trait Apps {
    type Pin;
    fn list(&mut self) -> Vec<WindowTarget>;
    fn inspect(&mut self, row: &WindowTarget) -> Result<(AppIdentity, Self::Pin), String>;
    fn confirm(
        &mut self,
        row: &WindowTarget,
        id: AppIdentity,
        held: &Self::Pin,
    ) -> Result<Self::Pin, String>;
}
pub(super) struct Windows;
fn current(w: &WindowTarget) -> Result<(), String> {
    if w.is_valid() && window_targets::list().iter().any(|r| r == w) {
        Ok(())
    } else {
        Err("The chosen window changed or closed. List applications again.".into())
    }
}
impl Apps for Windows {
    type Pin = PinnedApp;
    fn list(&mut self) -> Vec<WindowTarget> {
        window_targets::list()
    }
    fn inspect(&mut self, row: &WindowTarget) -> Result<(AppIdentity, PinnedApp), String> {
        current(row)?;
        let pin = PinnedApp::at_selection(row.pid)?;
        current(row)?;
        pin.alive()?;
        Ok((pin.identity(), pin))
    }
    fn confirm(
        &mut self,
        row: &WindowTarget,
        id: AppIdentity,
        held: &PinnedApp,
    ) -> Result<PinnedApp, String> {
        if held.identity() != id || id.pid != row.pid {
            return Err("The selected application changed.".into());
        }
        current(row)?;
        held.alive()?;
        let pin = PinnedApp::pin_expected(id)?;
        current(row)?;
        Ok(pin)
    }
}
struct Choice<P> {
    row: WindowTarget,
    id: AppIdentity,
    pin: P,
}
pub(super) struct Picker<P = PinnedApp> {
    pub allowed: bool,
    mode: bool,
    rows: Vec<WindowTarget>,
    checked: Option<Choice<P>>,
    chosen: Option<Choice<P>>,
    using: Option<WindowTarget>,
    note: Option<String>,
}
impl<P> Default for Picker<P> {
    fn default() -> Self {
        Self {
            allowed: false,
            mode: false,
            rows: vec![],
            checked: None,
            chosen: None,
            using: None,
            note: None,
        }
    }
}
impl<P> Picker<P> {
    pub fn mode(&self) -> bool {
        self.allowed && self.mode
    }
    pub fn ready(&self, any_endpoint: bool) -> bool {
        self.mode() && !any_endpoint && self.chosen.is_some()
    }
    pub fn name(&self) -> Option<String> {
        self.chosen
            .as_ref()
            .map(|c| &c.row)
            .or(self.using.as_ref())
            .map(|r| format!("{} (PID {})", r.title, r.pid))
    }
    pub fn revoke(&mut self) {
        self.rows.clear();
        self.checked = None;
        self.chosen = None;
        self.using = None;
        self.note = None;
    }
    pub fn take_for_arm(
        &mut self,
        provider: &mut impl Apps<Pin = P>,
        any_endpoint: bool,
    ) -> Result<P, String> {
        if !self.ready(any_endpoint) {
            return Err("Choose one exact application and mute all endpoint sources first.".into());
        }
        let c = self.chosen.take().unwrap();
        let pin = provider.confirm(&c.row, c.id, &c.pin)?;
        self.using = Some(c.row);
        self.rows.clear();
        Ok(pin)
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        active: bool,
        any_endpoint: bool,
        provider: &mut impl Apps<Pin = P>,
    ) {
        if !self.allowed {
            return;
        }
        let old = self.mode;
        ui.add_enabled_ui(!active, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Audio mode");
                ui.selectable_value(&mut self.mode, false, "Endpoints");
                ui.selectable_value(&mut self.mode, true, "Application only (lab)");
            })
        });
        if self.mode != old {
            self.revoke();
        }
        if !self.mode {
            return;
        }
        ui.label("Captures playback from the chosen process and its child processes, including other windows or tabs they own. No other output mix or microphone. Not certified.");
        ui.add_enabled_ui(!active, |ui| {
            if ui.button("List application windows").clicked() {
                self.revoke();
                self.rows = provider.list();
                if self.rows.is_empty() {
                    self.note = Some("No eligible application windows.".into());
                }
            }
            if !self.rows.is_empty() {
                let mut inspect = None;
                egui::ComboBox::from_id_salt("audio_app_row")
                    .truncate()
                    .width(ui.available_width().min(330.))
                    .selected_text(
                        self.checked
                            .as_ref()
                            .map(|c| c.row.title.as_str())
                            .or_else(|| self.chosen.as_ref().map(|c| c.row.title.as_str()))
                            .unwrap_or("Choose an application window"),
                    )
                    .show_ui(ui, |ui| {
                        for w in &self.rows {
                            let name = format!("{} (PID {})", w.title, w.pid);
                            if ui
                                .selectable_label(false, &name)
                                .on_hover_text(&name)
                                .clicked()
                            {
                                inspect = Some(w.clone());
                            }
                        }
                    });
                if let Some(row) = inspect {
                    self.chosen = None;
                    self.checked = None;
                    self.note = None;
                    match provider.inspect(&row) {
                        Ok((id, pin)) if row.pid == id.pid && id.created_filetime != 0 => {
                            self.checked = Some(Choice { row, id, pin })
                        }
                        Ok(_) => {
                            self.note =
                                Some("Unverified application instance. Choose again.".into())
                        }
                        Err(e) => self.note = Some(e),
                    }
                }
            }
            if let Some(c) = self.checked.as_ref() {
                ui.label(format!(
                    "Confirm: {} (PID {}). Only this running instance and its children.",
                    c.row.title, c.id.pid
                ));
                if ui.button("Use this application").clicked() {
                    let c = self.checked.take().unwrap();
                    match provider.confirm(&c.row, c.id, &c.pin) {
                        Ok(pin) => {
                            self.chosen = Some(Choice { pin, ..c });
                            self.note = None;
                        }
                        Err(e) => self.note = Some(e),
                    }
                }
            }
            if self.chosen.is_some() && ui.button("Clear application").clicked() {
                self.revoke();
            }
        });
        if let Some(n) = self.name() {
            ui.label(format!("Audio application: {n}"));
        } else {
            ui.weak("No confirmed audio application.");
        }
        if let Some(s) = &self.note {
            ui.colored_label(ui.visuals().warn_fg_color, s);
        }
        if any_endpoint {
            ui.colored_label(ui.visuals().warn_fg_color,"Arm is blocked. Mute or remove every endpoint source below; this mode is app-only.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, Rect, Shape};
    // No Windows API, app/device discovery, audio or capture is linked into this provider.
    struct Mock {
        birth: u64,
        listed: u8,
        peek: u8,
        pins: u8,
    }
    impl Default for Mock {
        fn default() -> Self {
            Self {
                birth: 100,
                listed: 0,
                peek: 0,
                pins: 0,
            }
        }
    }
    fn row(pid: u32) -> WindowTarget {
        WindowTarget {
            pid,
            title: "Fixture game".into(),
            hwnd: pid as usize + 1000,
        }
    }
    impl Apps for Mock {
        type Pin = AppIdentity;
        fn list(&mut self) -> Vec<WindowTarget> {
            self.listed += 1;
            vec![row(510), row(511)]
        }
        fn inspect(&mut self, w: &WindowTarget) -> Result<(AppIdentity, Self::Pin), String> {
            self.peek += 1;
            let i = AppIdentity {
                pid: w.pid,
                created_filetime: self.birth,
            };
            Ok((i, i))
        }
        fn confirm(
            &mut self,
            w: &WindowTarget,
            id: AppIdentity,
            held: &Self::Pin,
        ) -> Result<Self::Pin, String> {
            self.pins += 1;
            if id != *held || id.pid != w.pid || self.birth != id.created_filetime {
                return Err("Synthetic app instance expired.".into());
            }
            Ok(*held)
        }
    }
    struct TestUi {
        ctx: egui::Context,
        p: Picker<AppIdentity>,
        m: Mock,
        t: f64,
    }
    impl TestUi {
        fn new() -> Self {
            let ctx = egui::Context::default();
            ctx.all_styles_mut(|s| s.animation_time = 0.);
            Self {
                ctx,
                p: Picker::default(),
                m: Mock::default(),
                t: 0.,
            }
        }
        fn frame(&mut self, input: Vec<Event>, active: bool) -> Vec<(String, Rect)> {
            self.t += 0.04;
            let out = self.ctx.run(
                egui::RawInput {
                    time: Some(self.t),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(510., 560.))),
                    events: input,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .show(ctx, |ui| self.p.show(ui, active, false, &mut self.m));
                },
            );
            let mut list = vec![];
            fn read(sh: &Shape, clip: Rect, list: &mut Vec<(String, Rect)>) {
                match sh {
                    Shape::Text(t) => {
                        let r = t.galley.rect.translate(t.pos.to_vec2());
                        if clip.expand(1.).contains_rect(r) {
                            list.push((t.galley.text().into(), r));
                        }
                    }
                    Shape::Vec(xs) => {
                        for x in xs {
                            read(x, clip, list)
                        }
                    }
                    _ => (),
                }
            }
            for s in out.shapes {
                read(&s.shape, s.clip_rect, &mut list);
            }
            list
        }
        fn click(&mut self, text: &str, active: bool) {
            self.frame(vec![], active);
            let nodes = self.frame(vec![], active);
            let pos = nodes
                .iter()
                .find(|(s, _)| s == text)
                .unwrap_or_else(|| {
                    panic!(
                        "Missing {text}: {:?}",
                        nodes.iter().map(|x| x.0.as_str()).collect::<Vec<_>>()
                    )
                })
                .1
                .center();
            for pressed in [true, false] {
                self.frame(
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            pressed,
                            button: PointerButton::Primary,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                    active,
                );
            }
        }
        fn pick(&mut self) {
            self.click("List application windows", false);
            self.click("Choose an application window", false);
            self.click("Fixture game (PID 511)", false);
            assert!(self.p.checked.is_some() && !self.p.ready(false));
        }
    }
    #[test]
    fn exact_instance_gate_no_enumeration_no_device_no_fallback() {
        let mut t = TestUi::new();
        assert!(t.frame(vec![], false).is_empty());
        t.p.allowed = true;
        for _ in 0..30 {
            t.frame(vec![], false);
        }
        assert_eq!((t.m.listed, t.m.peek, t.m.pins), (0, 0, 0));
        t.click("Application only (lab)", false);
        t.click("List application windows", true);
        assert_eq!(t.m.listed, 0, "disabled UI accessed provider");
        t.pick();
        t.m.birth = 101;
        t.click("Use this application", false);
        assert!(!t.p.ready(false) && t.p.checked.is_none());
        assert!(t.p.take_for_arm(&mut t.m, false).is_err());
        t.pick();
        t.click("Use this application", false);
        assert!(t.p.ready(false));
        assert!(!t.p.ready(true));
        let n = t.m.pins;
        assert!(t.p.take_for_arm(&mut t.m, true).is_err());
        assert_eq!(
            t.m.pins, n,
            "mixed endpoint must be rejected before any new handle"
        );
        t.m.birth = 102;
        assert!(t.p.take_for_arm(&mut t.m, false).is_err());
        assert!(!t.p.ready(false));
        t.pick();
        t.click("Use this application", false);
        let pin = t.p.take_for_arm(&mut t.m, false).unwrap();
        assert_eq!((pin.pid, pin.created_filetime), (511, 102));
        assert!(t.p.mode() && !t.p.ready(false) && t.p.using.is_some());
        t.p.revoke();
        assert!(t.p.mode() && !t.p.ready(false) && t.p.name().is_none() && t.p.rows.is_empty());
    }
}
