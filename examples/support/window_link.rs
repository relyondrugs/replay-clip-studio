//! The window is a second copy of this program. The first copy owns the tray, the
//! shortcuts and the recorder, and stays small because it never opens a window.
//! They talk over the window's own stdin and stdout; closing the window, or losing
//! it, hands everything back while capture keeps running.
use super::*;
use app_desktop::{Event, push, wait};
use desktop_shell::{TrayEvent, TrayState};
use replay_clip_core::compositor_runtime::{
    self as rt, Feed, Notice, PreviewFrame, Session, Status,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    process::{Child, Command, Stdio},
    sync::{Condvar, Mutex, OnceLock, mpsc},
};

const MAX_MESSAGE: usize = 32 << 20;
const TRAY: [(TrayEvent, &str); 4] = [
    (TrayEvent::Open, "open"),
    (TrayEvent::Save, "save"),
    (TrayEvent::Stop, "stop"),
    (TrayEvent::Exit, "exit"),
];

// ------------------------------------------------------------------- messages
enum Message {
    Note(Value),
    Frame(u64, PreviewFrame),
}
fn write_message(w: &mut impl Write, m: &Message) -> io::Result<()> {
    match m {
        Message::Note(v) => {
            let b = serde_json::to_vec(v).map_err(io::Error::other)?;
            w.write_all(&(b.len() as u32).to_le_bytes())?;
            w.write_all(&[0])?;
            w.write_all(&b)?;
        }
        Message::Frame(id, f) => {
            w.write_all(&(f.rgba.len() as u32 + 32).to_le_bytes())?;
            w.write_all(&[1])?;
            for n in [*id, f.generation, f.sequence] {
                w.write_all(&n.to_le_bytes())?;
            }
            w.write_all(&f.width.to_le_bytes())?;
            w.write_all(&f.height.to_le_bytes())?;
            w.write_all(&f.rgba)?;
        }
    }
    w.flush()
}
fn read_message(r: &mut impl Read) -> io::Result<Message> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
    if len > MAX_MESSAGE || head[4] == 1 && len < 32 {
        return Err(io::Error::other("Invalid message"));
    }
    if head[4] == 0 {
        let mut b = vec![0; len];
        r.read_exact(&mut b)?;
        return serde_json::from_slice(&b)
            .map(Message::Note)
            .map_err(io::Error::other);
    }
    let mut h = [0u8; 32];
    r.read_exact(&mut h)?;
    let mut rgba = vec![0; len - 32];
    r.read_exact(&mut rgba)?;
    let long = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
    let short = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let f = PreviewFrame {
        width: short(24),
        height: short(28),
        generation: long(8),
        sequence: long(16),
        rgba,
    };
    if f.rgba.len() as u64 != u64::from(f.width) * u64::from(f.height) * 4 {
        return Err(io::Error::other("Invalid picture"));
    }
    Ok(Message::Frame(long(0), f))
}

/// Sends from its own thread. A waiting picture is replaced, never queued.
#[derive(Clone)]
struct Outbox(Arc<(Mutex<Queue>, Condvar)>);
#[derive(Default)]
struct Queue {
    notes: VecDeque<Value>,
    /// Newest sound levels only.
    levels: Option<Value>,
    frame: Option<(u64, PreviewFrame)>,
    busy: bool,
    closed: bool,
}
impl Outbox {
    fn start(mut to: impl Write + Send + 'static) -> Self {
        let me = Self(Arc::new((Mutex::new(Queue::default()), Condvar::new())));
        let q = me.clone();
        std::thread::spawn(move || {
            let (lock, bell) = &*q.0;
            loop {
                let mut s = lock.lock().unwrap();
                s.busy = false;
                bell.notify_all();
                while s.notes.is_empty() && s.levels.is_none() && s.frame.is_none() && !s.closed {
                    s = bell.wait(s).unwrap();
                }
                let next = s.notes.pop_front().or_else(|| s.levels.take());
                let next = next.map(Message::Note);
                let next = next.or_else(|| s.frame.take().map(|(id, f)| Message::Frame(id, f)));
                let Some(m) = next else { return };
                s.busy = true;
                drop(s);
                if write_message(&mut to, &m).is_err() {
                    let mut s = lock.lock().unwrap();
                    (s.closed, s.busy) = (true, false);
                    s.notes.clear();
                    s.levels = None;
                    s.frame = None;
                    bell.notify_all();
                    return;
                }
            }
        });
        me
    }
    fn note(&self, v: Value) {
        let mut s = self.0.0.lock().unwrap();
        if !s.closed {
            s.notes.push_back(v);
            self.0.1.notify_all();
        }
    }
    fn levels(&self, v: Value) {
        let mut s = self.0.0.lock().unwrap();
        if !s.closed {
            s.levels = Some(v);
            self.0.1.notify_all();
        }
    }
    fn frame(&self, id: u64, f: PreviewFrame) {
        let mut s = self.0.0.lock().unwrap();
        if !s.closed {
            s.frame = Some((id, f));
            self.0.1.notify_all();
        }
    }
    fn close(&self) {
        self.0.0.lock().unwrap().closed = true;
        self.0.1.notify_all();
    }
    fn flush(&self) {
        let s = self.0.0.lock().unwrap();
        let more = |s: &mut Queue| !s.closed && (s.busy || !s.notes.is_empty());
        let _ = self.0.1.wait_timeout_while(s, Duration::from_secs(5), more);
    }
}

// ----------------------------------------------------------------- the window
struct Link {
    out: Outbox,
    feed: Mutex<Option<(u64, Feed)>>,
    next: Mutex<u64>,
    /// State handed over once the window is up.
    hello: Mutex<Option<mpsc::Receiver<Value>>>,
    last: Mutex<(Option<Instant>, String)>,
}
static LINK: OnceLock<Link> = OnceLock::new();

/// Called first thing in the window's copy.
pub(crate) fn join_host() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        fn SetHandleInformation(h: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    // Media helpers started by the window must not hold these pipes open.
    // SAFETY: only clears the inherit flag of this process's own handles.
    unsafe {
        for which in [-10i32, -11] {
            SetHandleInformation(GetStdHandle(which as u32), 1, 0);
        }
    }
    let (tx, hello) = mpsc::channel();
    let link = Link {
        out: Outbox::start(io::stdout()),
        feed: Mutex::new(None),
        next: Mutex::new(1),
        hello: Mutex::new(Some(hello)),
        last: Mutex::new((None, String::new())),
    };
    assert!(LINK.set(link).is_ok(), "joined twice");
    std::thread::spawn(move || {
        let link = LINK.get().unwrap();
        let mut from = io::BufReader::new(io::stdin());
        while let Ok(m) = read_message(&mut from) {
            match m {
                Message::Note(v) if v["k"] == "hello" => {
                    let _ = tx.send(v);
                }
                Message::Note(v) if v["k"] == "tray" => {
                    if let Some((e, _)) = TRAY.iter().find(|(_, s)| v["event"] == **s) {
                        push(Event::Tray(*e));
                    }
                }
                Message::Note(v) => {
                    let mut slot = link.feed.lock().unwrap();
                    let Some((_, feed)) = slot.as_ref().filter(|(id, _)| v["id"] == *id) else {
                        continue;
                    };
                    match v["k"].as_str() {
                        Some("status") => {
                            if let Some(s) = rt::status_from_json(&v["status"]) {
                                feed.status(s, v["seen"].as_u64().unwrap_or(0));
                            }
                        }
                        Some("levels") => feed.levels(rt::levels_from_json(&v["levels"])),
                        Some("recorded") => {
                            if let Some(p) = v["path"].as_str() {
                                feed.notice(Notice::Recorded(p.into()));
                            }
                        }
                        Some("picture") => {
                            if let Some(p) = v["path"].as_str() {
                                feed.notice(Notice::Picture(p.into()));
                            }
                        }
                        Some("problem") => feed.notice(Notice::Problem(
                            v["text"].as_str().unwrap_or_default().into(),
                        )),
                        Some("saved") => {
                            let r = match v["path"].as_str() {
                                Some(p) => Ok(PathBuf::from(p)),
                                None => Err(v["error"].as_str().unwrap_or_default().into()),
                            };
                            feed.saved(v["save"].as_u64().unwrap_or(0), r);
                        }
                        Some("finished") => {
                            feed.finished();
                            *slot = None;
                        }
                        _ => (),
                    }
                }
                Message::Frame(id, f) => {
                    if let Some((_, feed)) =
                        link.feed.lock().unwrap().as_ref().filter(|s| s.0 == id)
                    {
                        feed.frame(f);
                    }
                }
            }
        }
        // The tray program is gone and took the recorder with it.
        if let Some((_, f)) = link.feed.lock().unwrap().take() {
            f.lost();
        }
        push(Event::Tray(TrayEvent::Exit));
    });
}
fn remote(link: &'static Link, id: u64, store: PathBuf, now: Option<Status>) -> Session {
    let out = link.out.clone();
    let send = move |c: Value| out.note(json!({"k": "do", "id": id, "c": c}));
    let (session, feed) = Session::remote(store, now, send, wake);
    *link.feed.lock().unwrap() = Some((id, feed));
    session
}
/// Starts a recorder here, or in the tray program when this is its window.
pub(crate) fn start_session(folder: PathBuf, store: PathBuf, card: String) -> io::Result<Session> {
    let Some(link) = LINK.get() else {
        return Session::start(folder, store, card, wake);
    };
    let id = {
        let mut n = link.next.lock().unwrap();
        *n += 1;
        *n
    };
    let (Some(f), Some(s)) = (folder.to_str(), store.to_str()) else {
        return Err(io::Error::other("The clip folder name is not supported"));
    };
    link.out
        .note(json!({"k": "start", "id": id, "folder": f, "store": s, "card": card}));
    Ok(remote(link, id, store, None))
}

impl App {
    /// The window is up: take over from the tray program.
    pub(crate) fn take_over(&mut self) {
        let Some(link) = LINK.get() else { return };
        let Some(hello) = link.hello.lock().unwrap().take() else {
            return;
        };
        link.out.note(json!({"k": "ready"}));
        let Ok(v) = hello.recv_timeout(Duration::from_secs(20)) else {
            self.desktop.exiting = true;
            return;
        };
        self.desktop.enabled = true;
        self.desktop.hosted = v["tray"] == true;
        self.adopt(&v["state"]);
        if let Some(id) = v["live"]["id"].as_u64() {
            *link.next.lock().unwrap() = id;
            let now = rt::status_from_json(&v["live"]["status"]);
            let s = remote(link, id, self.provenance_store.clone(), now);
            self.keep_session(s, v["live"]["quit"] == true);
        }
    }
    pub(crate) fn report(&mut self, tray: TrayState) {
        let Some(link) = LINK.get() else { return };
        let mut last = link.last.lock().unwrap();
        if last
            .0
            .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        let v = json!({"k": "state", "state": self.carry(),
            "tray": [tray.ready, tray.capturing, tray.recording]});
        let text = v.to_string();
        if text != last.1 {
            *last = (Some(Instant::now()), text);
            link.out.note(v);
        }
    }
    /// The window has closed: finish what it started, then hand everything back.
    pub(crate) fn hand_back(&mut self) {
        let Some(link) = LINK.get() else { return };
        while self.dispatch.busy()
            || self.saving.is_some()
            || self.desktop.moving > 0
            || (self.desktop.exiting && self.studio.stopping())
        {
            wait(Duration::from_millis(200));
            self.service(false);
        }
        self.service(false);
        self.disarm_save();
        self.desktop.release_keys();
        self.studio.let_go();
        let exit = self.desktop.exiting || !self.desktop.to_tray;
        link.out
            .note(json!({"k": "closing", "state": self.carry(), "exit": exit,
            "restart": self.desktop.restart.is_some(), "open": self.take_show()}));
        link.out.flush();
    }

    // ------------------------------------------------------------ both sides
    /// Everything the other copy needs, including this run's exact picks.
    fn carry(&self) -> Value {
        let audio: Vec<_> = self
            .audio_plan
            .sources()
            .iter()
            .map(|s| json!({"of": rt::selection_to_json(&s.selection), "muted": s.muted}))
            .collect();
        let view = match self.view {
            View::Capture => "capture",
            View::Settings => "settings",
            View::Library | View::Editor => "library",
        };
        json!({"studio": self.studio.carry(), "audio": audio, "marks": self.marks,
            "binding": self.binding.text(), "fps": self.video_options.fps,
            "ms": self.video_options.replay_ms, "extras": self.extras.to_text().ok(),
            "folder": self.folder.to_str(), "last": self.last_clip.as_ref().and_then(|p| p.to_str()), "note": self.note, "view": view, "games": self.games.carry(),
            "place": self.desktop.place.map(|r| [r.min.x, r.min.y, r.width(), r.height()])})
    }
    fn adopt(&mut self, v: &Value) {
        let marks = v["marks"].as_array().into_iter().flatten();
        self.marks = marks.filter_map(Value::as_u64).take(200).collect();
        self.studio.adopt(&v["studio"]);
        self.audio_plan = AudioPlan::default();
        for a in v["audio"].as_array().into_iter().flatten() {
            if let Some(s) = rt::selection_from_json(&a["of"]) {
                let _ = self.audio_plan.add(&s.device, s.label);
                let _ = self.audio_plan.set_muted(&s.device.id, a["muted"] == true);
            }
        }
        if let Some(b) = v["binding"].as_str().and_then(|b| Binding::parse(b).ok()) {
            self.binding = b;
        }
        if let (Some(fps), Some(ms)) = (v["fps"].as_u64(), v["ms"].as_u64()) {
            (self.video_options.fps, self.video_options.replay_ms) = (fps as u32, ms);
        }
        if let Some(Ok(e)) = v["extras"]
            .as_str()
            .map(studio_extras::StudioExtras::from_text)
        {
            self.extras = e;
        }
        if let Some(f) = v["folder"].as_str() {
            self.folder = f.into();
        }
        self.games.adopt(&v["games"]);
        self.last_clip = v["last"].as_str().map(PathBuf::from);
        self.note = v["note"].as_str().map(str::to_owned);
        self.view = match v["view"].as_str() {
            Some("capture") => View::Capture,
            Some("settings") => View::Settings,
            _ => View::Library,
        };
        let at = |i: usize| v["place"][i].as_f64().map(|n| n as f32);
        if let (Some(x), Some(y), Some(w), Some(h)) = (at(0), at(1), at(2), at(3)) {
            self.desktop.place = Some(egui::Rect::from_min_size(
                egui::pos2(x, y),
                egui::vec2(w, h),
            ));
        }
    }
    fn keep_session(&mut self, s: Session, quit: bool) {
        let note = self.note.take();
        if let Some(save) = self.studio.keep_session(s, quit, &self.dispatch) {
            self.install_save(save); // may explain that the shortcut is taken
        }
        self.note = self.note.take().or(note);
    }

    // ---------------------------------------------------------- the tray copy
    /// Opens the window and serves it until it closes. Afterwards this copy has
    /// everything back; `exiting` tells whether the person asked to quit.
    pub(crate) fn run_window(&mut self) {
        let mut host = match Host::open(self.desktop.place) {
            Ok(h) => h,
            Err(e) => {
                trouble::note(&format!("The window could not be opened: {e}"));
                self.note = Some(format!("The window could not be opened: {e}"));
                return;
            }
        };
        let mut state = None;
        let mut closing = None;
        while closing.is_none() {
            wait(match &host.slot {
                Some(_) => Duration::from_secs(1),
                None => Duration::from_secs(5),
            });
            let ended = matches!(host.child.try_wait(), Ok(Some(_)) | Err(_));
            if ended && let Some(r) = host.reader.take() {
                let _ = r.join(); // everything it sent is now in the queue
            }
            while let Ok(v) = host.inbox.try_recv() {
                match v["k"].as_str() {
                    // Shortcuts and capture stay here until the window is really up.
                    Some("ready") if !host.ready => {
                        while self.dispatch.busy() {
                            wait(Duration::from_millis(50));
                            self.service(false);
                        }
                        self.disarm_save();
                        self.desktop.release_keys();
                        host.take(self.studio.give_session());
                        host.ready = true;
                        host.out.note(json!({"k": "hello", "state": self.carry(),
                            "tray": self.desktop.has_tray(),
                            "live": host.slot.as_ref().map(|s| json!({"id": s.id,
                                "status": rt::status_to_json(&s.session.status()),
                                "quit": s.quit}))}));
                    }
                    Some("state") => {
                        let on = |i: usize| v["tray"][i] == true;
                        self.desktop.show_tray(TrayState {
                            ready: on(0),
                            capturing: on(1),
                            recording: on(2),
                        });
                        // This copy does the downloading, so it must know about a game.
                        updater::BUSY.store(on(1), std::sync::atomic::Ordering::Relaxed);
                        state = Some(v["state"].clone());
                    }
                    Some("closing") => closing = Some(v),
                    _ => host.request(&v),
                }
            }
            if host.ready {
                self.forward(&host);
                host.report();
            } else {
                self.service(false);
            }
            if ended && closing.is_none() {
                if !host.ready {
                    trouble::note("The window ended before it was ready");
                    self.desktop.tell("The window could not be opened", "Restart the app to try again");
                    self.note = Some("The window could not be opened.".into());
                    return;
                }
                // It crashed or was ended. Capture never noticed.
                let code = host.child.try_wait().ok().flatten().and_then(|s| s.code());
                let code = code.map_or(String::new(), |c| format!(" (code {c:#x})"));
                trouble::note(&format!("The window ended by itself{code}"));
                self.desktop.tell("The window closed by itself", "Replay keeps running. Click the icon to open it again");
                closing = Some(json!({"state": state.take()}));
            }
        }
        let v = closing.unwrap();
        host.out.close();
        self.adopt(&v["state"]);
        self.view = View::Capture; // where the next window opens
        let place = (self.desktop.place).map(|r| [r.min.x, r.min.y, r.width(), r.height()]);
        if place != self.studio.window {
            self.studio.window = place;
            self.studio.touch();
        }
        self.studio.save_if_needed();
        if let Some(s) = host.slot.take() {
            self.keep_session(s.session, s.quit);
        }
        if v["restart"] == true {
            self.desktop.restart = Some(false);
        }
        if v["exit"] == true {
            self.desktop.exiting = true;
            self.retire_capture();
        }
        self.desktop.set_show(v["open"] == true);
        host.finish();
    }
    fn forward(&mut self, host: &Host) {
        while let Some(e) = app_desktop::next_event() {
            match e {
                Event::Tray(e) => {
                    desktop_shell::allow_foreground(host.child.id());
                    let name = TRAY.iter().find(|(t, _)| *t == e).map(|(_, s)| *s);
                    host.out.note(json!({"k": "tray", "event": name}));
                }
                Event::Library => (), // the window watches the folder itself
                e => self.event(e),
            }
        }
    }
}

struct Slot {
    id: u64,
    session: Session,
    quit: bool,
    seen: u64,
    sent: Option<(Status, u64)>,
    levels: Vec<rt::Level>,
}
struct Host {
    child: Child,
    out: Outbox,
    inbox: mpsc::Receiver<Value>,
    reader: Option<std::thread::JoinHandle<()>>,
    slot: Option<Slot>,
    ready: bool,
}
impl Host {
    fn open(place: Option<egui::Rect>) -> io::Result<Self> {
        let mut c = Command::new(std::env::current_exe()?);
        c.arg("--window");
        // The same test folder and options, without the tray switch.
        c.args(std::env::args_os().skip(1).filter(|a| a != "--tray"));
        if let Some(r) = place {
            c.env(
                "REPLAY_STUDIO_PLACE",
                format!("{},{},{},{}", r.min.x, r.min.y, r.width(), r.height()),
            );
        }
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        desktop_shell::allow_foreground(child.id());
        let out = Outbox::start(child.stdin.take().unwrap());
        let mut from = io::BufReader::new(child.stdout.take().unwrap());
        let (tx, inbox) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            while let Ok(Message::Note(v)) = read_message(&mut from) {
                if tx.send(v).is_err() {
                    break;
                }
                wake();
            }
            wake();
        });
        Ok(Self {
            child,
            out,
            inbox,
            reader: Some(reader),
            slot: None,
            ready: false,
        })
    }
    fn take(&mut self, s: Option<(Session, bool)>) {
        self.slot = s.map(|(session, quit)| Slot {
            id: 1,
            session,
            quit,
            seen: 0,
            sent: None,
            levels: vec![],
        });
    }
    fn request(&mut self, v: &Value) {
        let Some(id) = v["id"].as_u64() else { return };
        if v["k"] == "start" {
            let (Some(f), Some(s)) = (v["folder"].as_str(), v["store"].as_str()) else {
                return;
            };
            self.report();
            let card = v["card"].as_str().unwrap_or("").to_owned();
            match Session::start(f.into(), s.into(), card, wake) {
                Ok(session) => {
                    self.slot = Some(Slot {
                        id,
                        session,
                        quit: false,
                        seen: 0,
                        sent: None,
                        levels: vec![],
                    })
                }
                Err(e) => {
                    self.out
                        .note(json!({"k": "problem", "id": id, "text": e.to_string()}));
                    self.out.note(json!({"k": "finished", "id": id}));
                }
            }
            return;
        }
        let Some(s) = self.slot.as_mut().filter(|s| s.id == id && v["k"] == "do") else {
            return;
        };
        let c = &v["c"];
        s.quit |= c["do"] == "quit";
        if let Some(n) = c["n"].as_u64() {
            s.seen = n;
        }
        let out = self.out.clone();
        let done = move |save, r: Result<PathBuf, String>| {
            out.note(match r {
                Ok(p) => json!({"k": "saved", "id": id, "save": save, "path": p.to_str()}),
                Err(e) => json!({"k": "saved", "id": id, "save": save, "error": e}),
            });
        };
        if !s.session.apply(c, done) {
            self.out.note(
                json!({"k": "problem", "id": id, "text": "That change could not be applied."}),
            );
        }
    }
    /// Passes on whatever is new since the last call.
    fn report(&mut self) {
        let Some(s) = &mut self.slot else { return };
        let id = s.id;
        let finished = s.session.finished(); // read first, so nothing is missed
        let now = (s.session.status(), s.seen);
        for n in s.session.notices() {
            self.out.note(match n {
                Notice::Recorded(p) => json!({"k": "recorded", "id": id, "path": p.to_str()}),
                Notice::Picture(p) => json!({"k": "picture", "id": id, "path": p.to_str()}),
                Notice::Problem(t) => json!({"k": "problem", "id": id, "text": t}),
            });
        }
        if s.sent.as_ref() != Some(&now) {
            self.out.note(json!({"k": "status", "id": id, "seen": now.1,
                "status": rt::status_to_json(&now.0)}));
            s.sent = Some(now);
        }
        let levels = s.session.levels();
        if levels != s.levels {
            self.out
                .levels(json!({"k": "levels", "id": id, "levels": rt::levels_to_json(&levels)}));
            s.levels = levels;
        }
        if let Some(f) = s.session.take_frame() {
            self.out.frame(id, f);
        }
        if finished {
            self.out.note(json!({"k": "finished", "id": id}));
            self.slot = None;
        }
    }
    fn finish(mut self) {
        // It has said goodbye; give it a moment, then make sure it is gone.
        for _ in 0..100 {
            if matches!(self.child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn messages_and_pictures_round_trip_and_bad_ones_are_refused() {
        let mut b = vec![];
        write_message(&mut b, &Message::Note(json!({"k": "é"}))).unwrap();
        let f = PreviewFrame {
            width: 2,
            height: 1,
            generation: 3,
            sequence: 9,
            rgba: (0..8).collect(),
        };
        write_message(&mut b, &Message::Frame(7, f)).unwrap();
        let mut r = &b[..];
        assert!(matches!(read_message(&mut r), Ok(Message::Note(v)) if v["k"] == "é"));
        let Ok(Message::Frame(7, f)) = read_message(&mut r) else {
            panic!()
        };
        assert_eq!((f.width, f.height, f.sequence), (2, 1, 9));
        assert_eq!(f.rgba, (0..8).collect::<Vec<u8>>());
        assert!(read_message(&mut r).is_err());
        assert!(read_message(&mut &[255u8, 255, 255, 255, 0][..]).is_err());
        assert!(read_message(&mut &[3u8, 0, 0, 0, 1, 0, 0, 0][..]).is_err());
    }
}
