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
