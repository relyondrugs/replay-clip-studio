//! Test builds only (feature `ui-script`): input arrives as lines on standard input,
//! so a check never depends on, or disturbs, the person using the PC.
use super::egui::{self, Event, Key, Modifiers, PointerButton, pos2};
use std::{
    io::BufRead,
    sync::{Mutex, OnceLock, mpsc},
};

static LINES: OnceLock<Mutex<mpsc::Receiver<Vec<Event>>>> = OnceLock::new();

fn parse(line: &str, at: &mut egui::Pos2) -> Vec<Event> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let mods = |s: &str| Modifiers {
        ctrl: s.contains('c'),
        command: s.contains('c'),
        shift: s.contains('s'),
        alt: s.contains('a'),
        mac_cmd: false,
    };
    let button = |b, pressed, m: Modifiers, at: egui::Pos2| Event::PointerButton {
        pos: at,
        button: b,
        pressed,
        modifiers: m,
    };
    let which = |s: Option<&&str>| match s {
        Some(&"r") => PointerButton::Secondary,
        Some(&"m") => PointerButton::Middle,
        _ => PointerButton::Primary,
    };
    let m = mods(w.get(2).unwrap_or(&""));
    match w[0] {
        "move" => {
            *at = pos2(w[1].parse().unwrap(), w[2].parse().unwrap());
            vec![Event::PointerMoved(*at)]
        }
        "down" => vec![button(which(w.get(1)), true, m, *at)],
        "up" => vec![button(which(w.get(1)), false, m, *at)],
        "key" => [true, false]
            .map(|pressed| Event::Key {
                key: Key::from_name(w[1]).unwrap(),
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: m,
            })
            .to_vec(),
        "text" => vec![Event::Text(line[5..].into())],
        "zoom" => vec![Event::Zoom(w[1].parse().unwrap())],
        "wheel" => vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, w[1].parse().unwrap()),
            modifiers: Default::default(),
        }],
        _ => vec![],
    }
}
pub(crate) fn start(ctx: &egui::Context) {
    let (tx, rx) = mpsc::channel();
    let _ = LINES.set(Mutex::new(rx));
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut at = egui::Pos2::ZERO;
        // The window of a hosted app already uses standard input for the recorder.
        let from: Box<dyn std::io::Read> = match std::env::var("REPLAY_SCRIPT_PORT") {
            Ok(port) => match std::net::TcpStream::connect(format!("127.0.0.1:{port}")) {
                Ok(s) => Box::new(s),
                Err(_) => return,
            },
            Err(_) => Box::new(std::io::stdin()),
        };
        for line in std::io::BufReader::new(from).lines().map_while(Result::ok) {
            if !line.trim().is_empty() && tx.send(parse(&line, &mut at)).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
}
pub(crate) fn feed(ctx: &egui::Context, raw: &mut egui::RawInput) {
    raw.events.retain(|e| {
        !matches!(
            e,
            Event::PointerMoved(_)
                | Event::PointerButton { .. }
                | Event::PointerGone
                | Event::MouseMoved(_)
                | Event::MouseWheel { .. }
                | Event::Key { .. }
                | Event::Text(_)
        )
    });
    raw.focused = true;
    // One line in each picture, as real input arrives.
    if let Some(e) = LINES.get().and_then(|l| l.lock().unwrap().try_recv().ok()) {
        for e in &e {
            if let Event::PointerButton { modifiers, .. } | Event::Key { modifiers, .. } = e {
                raw.modifiers = *modifiers;
            }
        }
        raw.events.extend(e);
        ctx.request_repaint();
    }
}

// ------------------------------------------------------------- layout check
/// Writes every text that is drawn over another text, over the edge of a control or
/// cut off at the side, for the picture just made. Nothing means the page is clean.
pub(crate) fn check_layout(ctx: &egui::Context) {
    use std::fmt::Write;
    static FILE: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| std::env::var_os("REPLAY_STUDIO_LAYOUT")) else {
        return;
    };
    fn texts(s: &egui::Shape, clip: egui::Rect, out: &mut Vec<(egui::Rect, egui::Rect, String)>) {
        match s {
            egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, clip, out)),
            egui::Shape::Text(t) if !t.galley.text().trim().is_empty() => {
                let r = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                if r.is_positive() && clip.intersect(r).is_positive() {
                    out.push((r, clip, t.galley.text().to_owned()));
                }
            }
            _ => (),
        }
    }
    let mut report = String::new();
    let layers: Vec<_> = ctx.memory(|m| m.layer_ids().collect());
    for layer in layers {
        let mut all = vec![];
        ctx.graphics(|g| {
            for c in g.get(layer).into_iter().flat_map(|l| l.all_entries()) {
                texts(&c.shape, c.clip_rect, &mut all);
            }
        });
        let controls: Vec<egui::Rect> = ctx.viewport(|v| {
            v.this_pass
                .widgets
                .get_layer(layer)
                .filter(|w| w.sense.interactive() && w.interact_rect.is_positive())
                .map(|w| w.interact_rect)
                .collect()
        });
        for (i, (r, clip, text)) in all.iter().enumerate() {
            let seen = r.intersect(*clip);
            if r.width() - seen.width() > 2.0 {
                let _ = writeln!(report, "CUT {text:?} {r:?}");
            }
            for (r2, clip2, text2) in &all[..i] {
                let both = seen.intersect(r2.intersect(*clip2));
                if both.width() > 1.5 && both.height() > 2.0 {
                    let _ = writeln!(report, "TEXT {text:?} over {text2:?} {both:?}");
                }
            }
            for c in &controls {
                let both = seen.intersect(*c);
                if both.width() > 2.0 && both.height() > 3.0 && !c.expand(2.0).contains_rect(seen) {
                    let _ = writeln!(report, "CONTROL {text:?} {seen:?} on {c:?}");
                }
            }
        }
        for (i, a) in controls.iter().enumerate() {
            for b in &controls[..i] {
                let both = a.intersect(*b);
                let inside = a.expand(1.0).contains_rect(*b) || b.expand(1.0).contains_rect(*a);
                if both.width() > 3.0 && both.height() > 3.0 && !inside {
                    let _ = writeln!(report, "CONTROLS {a:?} and {b:?}");
                }
            }
        }
    }
    let _ = std::fs::write(file, report);
}
