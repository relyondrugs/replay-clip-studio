//! The settings of one camera: size, frame rate, format and picture controls. The
//! choices are words in the layer's text (see camera_setup.hpp); without any the camera
//! is used exactly as it comes.
use super::*;
use replay_clip_core::compositor_runtime::{self, Layer};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
struct Mode {
    w: u32,
    h: u32,
    num: u32,
    den: u32,
    format: String,
}
impl Mode {
    fn fps(&self) -> f32 {
        self.num as f32 / self.den.max(1) as f32
    }
    fn word(&self) -> String {
        format!("{}x{},{}/{},{}", self.w, self.h, self.num, self.den, self.format)
    }
    fn read(s: &str) -> Option<Self> {
        let mut p = s.split(',');
        let (w, h) = p.next()?.split_once('x')?;
        let (num, den) = p.next()?.split_once('/')?;
        let n = |s: &str| s.parse().ok();
        Some(Self { w: n(w)?, h: n(h)?, num: n(num)?, den: n(den)?, format: p.next()?.into() })
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Knob {
    name: String,
    lo: f32,
    hi: f32,
    step: f32,
    home: f32,
    now: f32,
    can_auto: bool,
    auto: bool,
}
#[derive(Clone, Debug, PartialEq)]
struct Info {
    modes: Vec<Mode>,
    knobs: Vec<Knob>,
}
fn read_info(text: &str) -> Option<Info> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let modes = v["modes"].as_array()?.iter().filter_map(|m| {
        let n = |i: usize| m[i].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
        Some(Mode { w: n(0)?, h: n(1)?, num: n(2)?, den: n(3)?, format: m[4].as_str()?.into() })
    });
    let knobs = v["knobs"].as_array()?.iter().filter_map(|k| {
        let n = |i: &str| k[i].as_f64().map(|n| n as f32);
        Some(Knob {
            name: k["name"].as_str()?.into(),
            lo: n("lo")?,
            hi: n("hi")?,
            step: n("step")?.max(1.0),
            home: n("home")?,
            now: n("now")?,
            can_auto: k["canAuto"] == true,
            auto: k["auto"] == true,
        })
    });
    Some(Info { modes: modes.collect(), knobs: knobs.collect() })
}
fn word(text: &str, name: &str) -> Option<String> {
    let mut all = text.split_whitespace().filter_map(|w| w.split_once('='));
    all.find(|w| w.0 == name).map(|w| w.1.to_owned())
}
fn set_word(text: &mut String, name: &str, v: Option<&str>) {
    let keep = text.split_whitespace().filter(|w| w.split_once('=').is_none_or(|w| w.0 != name));
    let mut all: Vec<String> = keep.map(str::to_owned).collect();
    all.extend(v.map(|v| format!("{name}={v}")));
    *text = all.join(" ");
}
/// The smoothest way up to 60 pictures a second; of equal ones the least compressed.
fn best<'a>(all: impl Iterator<Item = &'a Mode>) -> Option<&'a Mode> {
    let rank = |f: &str| ["NV12", "YUY2", "UYVY", "I420", "MJPG"].iter().position(|n| *n == f).unwrap_or(9);
    all.max_by(|a, b| {
        let fps = |m: &Mode| if m.fps() > 60.5 { -m.fps() } else { m.fps() };
        fps(a).total_cmp(&fps(b)).then(rank(&b.format).cmp(&rank(&a.format)))
    })
}
fn rate(f: f32) -> String {
    let whole = (f - f.round()).abs() < 0.02;
    if whole { format!("{f:.0} fps") } else { format!("{f:.2} fps") }
}
fn format_title(f: &str) -> String {
    match f {
        "MJPG" => "MJPG, compressed".into(),
        "H264" => "H.264, compressed".into(),
        "NV12" | "YUY2" | "UYVY" | "I420" => format!("{f}, uncompressed"),
        f => f.into(),
    }
}
fn knob_title(n: &str) -> &str {
    match n {
        "brightness" => "Brightness",
        "contrast" => "Contrast",
        "saturation" => "Color strength",
        "sharpness" => "Sharpness",
        "hue" => "Tint",
        "gamma" => "Gamma",
        "white" => "White balance",
        "backlight" => "Backlight",
        "gain" => "Gain",
        "flicker" => "Lamp flicker",
        "exposure" => "Exposure",
        "focus" => "Focus",
        "iris" => "Iris",
        "zoom" => "Zoom",
        "pan" => "Left and right",
        "tilt" => "Up and down",
        "roll" => "Turn",
        n => n,
    }
}

type Answer = Arc<Mutex<Option<Result<Info, String>>>>;
/// Asks the camera once when the window opens, off the window's own thread.
#[derive(Default)]
pub(crate) struct CameraSetup {
    answer: Answer,
    asked: Option<Instant>,
}
impl CameraSetup {
    fn ask(&mut self, link: String, ctx: &egui::Context) {
        self.asked = Some(Instant::now());
        self.answer = Answer::default();
        let (out, ctx) = (self.answer.clone(), ctx.clone());
        std::thread::spawn(move || {
            #[cfg(feature = "ui-script")]
            let fake = std::env::var("REPLAY_STUDIO_FAKE_CAMERA").ok().map(Ok);
            #[cfg(not(feature = "ui-script"))]
            let fake = None;
            let said = fake.unwrap_or_else(|| compositor_runtime::camera_info(&link));
            let r = said.and_then(|t| read_info(&t).ok_or_else(|| "This camera gave no list".into()));
            *out.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }
    /// True when it was closed. `picture` is the scene as it looks now.
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        l: &mut Layer,
        link: Option<&str>,
        problem: Option<&str>,
        picture: Option<&egui::TextureHandle>,
    ) -> bool {
        if self.asked.is_none()
            && let Some(id) = link
        {
            self.ask(id.to_owned(), ctx);
        }
        let screen = ctx.content_rect();
        let wide = (screen.width() - 60.0).min(920.0);
        let tall = (screen.height() - 210.0).clamp(240.0, 560.0);
        dialog(ctx, "camera", "Camera settings", wide, |ui| {
            let side = 400.0f32.min(wide * 0.5);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(ui.available_width() - side - 20.0, tall), egui::Layout::top_down(egui::Align::Min), |ui| {
                    let w = ui.available_width();
                    let size = picture.map_or(vec2(16.0, 9.0), |t| t.size_vec2());
                    let k = (w / size.x).min(tall * 0.8 / size.y);
                    let (r, _) = ui.allocate_exact_size(vec2(w, size.y * k), Sense::hover());
                    ui.painter().rect_filled(r, 6.0, Color32::BLACK);
                    let shown = Rect::from_center_size(r.center(), size * k);
                    match picture {
                        Some(t) => {
                            let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                            ui.painter().image(t.id(), shown, uv, Color32::WHITE);
                        }
                        None => {
                            let why = if link.is_some() { "No picture yet" } else { "This camera is not connected" };
                            ui.painter().text(r.center(), Align2::CENTER_CENTER, why, body(14.0), MUTED);
                        }
                    }
                    ui.add_space(8.0);
                    note(ui, "Your scene as it looks now. Changes show right away.");
                    if let Some(p) = problem {
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(egui::RichText::new(p).size(13.5).color(GOLD)).wrap());
                    }
                });
                ui.add_space(20.0);
                ui.allocate_ui_with_layout(vec2(side, tall), egui::Layout::top_down(egui::Align::Min), |ui| {
                    egui::ScrollArea::vertical().id_salt("camera").auto_shrink([false, false]).max_height(tall).show(ui, |ui| {
                        ui.set_width(side - 12.0);
                        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                        self.controls(ui, l, link);
                    });
                });
            });
            match dialog_buttons(ui, &[("Put everything back", false), ("Done", true)]) {
                Some(0) => {
                    l.text.clear();
                    (l.flip_h, l.flip_v) = (false, false);
                    false
                }
                hit => hit.is_some(),
            }
        })
    }
    fn controls(&mut self, ui: &mut Ui, l: &mut Layer, link: Option<&str>) {
        fn line_of(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui)) {
            ui.horizontal(|ui| {
                ui.set_height(32.0);
                label(ui, name, body(14.0), TEXT);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add);
            });
        }
        fn pick_one<T: PartialEq + Clone>(ui: &mut Ui, now: &str, all: &[(T, String)], on: Option<&T>) -> Option<T> {
            let b = button(ui, now, Look { after: "down", height: 32.0, width: 210.0, ..Default::default() });
            let mut hit = None;
            drop_menu(&b, |ui| {
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (v, name) in all {
                        if tick(ui, name, on == Some(v)) {
                            hit = Some(v.clone());
                        }
                    }
                });
            });
            hit
        }
        label(ui, "Flip", bold(14.0), TEXT);
        line_of(ui, "Mirror", |ui| _ = switch(ui, &mut l.flip_h, "Mirror"));
        line_of(ui, "Upside down", |ui| _ = switch(ui, &mut l.flip_v, "Upside down"));
        ui.add_space(10.0);
        let Some(link) = link else {
            note(ui, "Connect this camera to see what it offers.");
            return;
        };
        let answer = self.answer.lock().unwrap().clone();
        let info = match answer {
            None => {
                let late = self.asked.is_some_and(|t| t.elapsed() > Duration::from_secs(12));
                note(ui, if late { "This camera does not answer. Another program may be using it." } else { "Asking the camera what it offers…" });
                ui.ctx().request_repaint_after(Duration::from_millis(500));
                if late && button(ui, "Ask again", Look { height: 32.0, ..Default::default() }).clicked() {
                    self.ask(link.to_owned(), ui.ctx());
                }
                return;
            }
            Some(Err(e)) => {
                ui.add(egui::Label::new(egui::RichText::new(e).size(13.5).color(DANGER)).wrap());
                if button(ui, "Ask again", Look { height: 32.0, ..Default::default() }).clicked() {
                    self.ask(link.to_owned(), ui.ctx());
                }
                return;
            }
            Some(Ok(i)) => i,
        };
        label(ui, "Resolution", bold(14.0), TEXT);
        let now = word(&l.text, "mode").and_then(|m| Mode::read(&m));
        let mut sizes: Vec<(u32, u32)> = info.modes.iter().map(|m| (m.w, m.h)).collect();
        sizes.sort_by_key(|s| std::cmp::Reverse((s.0 * s.1, s.0)));
        sizes.dedup();
        let name = |s: (u32, u32)| format!("{} × {}", s.0, s.1);
        let mut list = vec![(None, "Camera's own choice".to_owned())];
        list.extend(sizes.iter().map(|s| (Some(*s), name(*s))));
        let size = now.as_ref().map(|m| (m.w, m.h));
        let mut next = None;
        line_of(ui, "Size", |ui| {
            let shown = size.map_or("Camera's own choice".into(), name);
            if let Some(s) = pick_one(ui, &shown, &list, Some(&size)) {
                next = Some(s.and_then(|s| best(info.modes.iter().filter(|m| (m.w, m.h) == s)).cloned()));
            }
        });
        if let Some(m) = &now {
            let same = |o: &&Mode| (o.w, o.h) == (m.w, m.h);
            let mut rates: Vec<(u32, u32)> = info.modes.iter().filter(same).map(|m| (m.num, m.den)).collect();
            rates.sort_by(|a, b| (b.0 as f32 / b.1 as f32).total_cmp(&(a.0 as f32 / a.1 as f32)));
            rates.dedup();
            let list: Vec<_> = rates.iter().map(|r| (*r, rate(r.0 as f32 / r.1 as f32))).collect();
            line_of(ui, "Frame rate", |ui| {
                if let Some(r) = pick_one(ui, &rate(m.fps()), &list, Some(&(m.num, m.den))) {
                    let all = || info.modes.iter().filter(same).filter(|o| (o.num, o.den) == r);
                    next = Some(all().find(|o| o.format == m.format).or_else(|| best(all())).cloned());
                }
            });
            let list: Vec<_> = info.modes.iter().filter(same).filter(|o| (o.num, o.den) == (m.num, m.den))
                .map(|o| (o.clone(), format_title(&o.format))).collect();
            line_of(ui, "Format", |ui| {
                if let Some(o) = pick_one(ui, &format_title(&m.format), &list, Some(m)) {
                    next = Some(Some(o));
                }
            });
        }
        if let Some(m) = next {
            set_word(&mut l.text, "mode", m.map(|m| m.word()).as_deref());
        }
        ui.add_space(10.0);
        label(ui, "Picture", bold(14.0), TEXT);
        if info.knobs.is_empty() {
            note(ui, "This camera has no picture controls.");
        }
        for k in &info.knobs {
            let said = word(&l.text, &k.name);
            let mut auto = match &said {
                Some(v) => v == "auto",
                None => k.can_auto && k.auto,
            };
            let was = said.as_ref().and_then(|v| v.parse().ok()).unwrap_or(if said.is_some() { k.home } else { k.now });
            let mut v: f32 = was;
            if k.name == "flicker" {
                line_of(ui, knob_title(&k.name), |ui| {
                    let all: Vec<(u32, String)> = [(0, "Off"), (1, "50 Hz, Europe and Asia"), (2, "60 Hz, the Americas"), (3, "Automatic")]
                        .into_iter().filter(|a| (k.lo..=k.hi).contains(&(a.0 as f32))).map(|a| (a.0, a.1.to_owned())).collect();
                    let shown = all.iter().find(|a| a.0 as f32 == v).map_or("Off", |a| &a.1).to_owned();
                    if let Some(n) = pick_one(ui, &shown, &all, Some(&(v as u32))) {
                        set_word(&mut l.text, &k.name, Some(&n.to_string()));
                    }
                });
                continue;
            }
            line_of(ui, knob_title(&k.name), |ui| {
                ui.set_width(ui.available_width());
                let (r, _) = ui.allocate_exact_size(vec2(44.0, 20.0), Sense::hover());
                if auto {
                    ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, "Auto", body(13.5), MUTED);
                } else {
                    ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, format!("{v:.0}"), num(13.5), MUTED);
                }
                if k.can_auto {
                    if switch(ui, &mut auto, &format!("{} by itself", knob_title(&k.name))).on_hover_text("The camera decides").changed() {
                        let n = format!("{v:.0}");
                        set_word(&mut l.text, &k.name, Some(if auto { "auto" } else { &n }));
                    }
                }
                let w = if k.can_auto { 130.0 } else { 178.0 };
                ui.add_enabled_ui(!auto, |ui| {
                    if slider(ui, &mut v, k.lo..=k.hi, k.home, w, knob_title(&k.name)).changed() {
                        v = (k.lo + ((v - k.lo) / k.step).round() * k.step).clamp(k.lo, k.hi);
                        if v != was {
                            set_word(&mut l.text, &k.name, Some(&format!("{v:.0}")));
                        }
                    }
                });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn m(s: &str) -> Mode {
        Mode::read(s).unwrap()
    }
    #[test]
    fn words_of_a_camera_change_one_at_a_time() {
        let mut t = String::new();
        set_word(&mut t, "mode", Some("1280x720,30000/1001,MJPG"));
        set_word(&mut t, "exposure", Some("-5"));
        set_word(&mut t, "exposure", Some("auto"));
        assert_eq!(t, "mode=1280x720,30000/1001,MJPG exposure=auto");
        assert_eq!(m(&word(&t, "mode").unwrap()).word(), "1280x720,30000/1001,MJPG");
        set_word(&mut t, "mode", None);
        set_word(&mut t, "exposure", None);
        assert_eq!(t, "");
    }
    #[test]
    fn a_size_starts_with_its_smoothest_way() {
        let all = [m("1920x1080,5/1,YUY2"), m("1920x1080,30/1,MJPG"), m("1920x1080,120/1,MJPG"), m("1920x1080,60/1,MJPG"), m("1920x1080,60/1,NV12")];
        assert_eq!(best(all.iter()).unwrap().word(), "1920x1080,60/1,NV12");
        assert_eq!(best(all[..3].iter()).unwrap().word(), "1920x1080,30/1,MJPG");
        assert_eq!(best(all[2..3].iter()).unwrap().word(), "1920x1080,120/1,MJPG");
    }
    #[test]
    fn a_strange_answer_is_not_trusted() {
        assert!(read_info("nonsense").is_none());
        let i = read_info(r#"{"modes":[[0,1,1,1,"A"],[640,480,30,1,"YUY2"]],"knobs":[{"name":"zoom"}]}"#).unwrap();
        assert_eq!((i.modes.len(), i.knobs.len()), (1, 0));
    }
}
