//! Lets the window run as its own program. The recorder stays in the tray program;
//! the window holds a `Session` that looks the same but passes requests along.
//! Both ends are the same executable joined by private pipes, and only choices the
//! person made in this run are passed on. Nothing here is written to disk.
use super::*;
use crate::{
    audio_devices::AudioDevice, display_targets::MonitorRect, window_targets::WindowTarget,
};
use serde_json::{Value, json};

const KINDS: [(Kind, &str); 9] = [
    (Kind::Game, "game"),
    (Kind::Window, "window"),
    (Kind::Display, "display"),
    (Kind::Camera, "camera"),
    (Kind::Text, "text"),
    (Kind::Image, "image"),
    (Kind::Media, "media"),
    (Kind::Browser, "browser"),
    (Kind::Pad, "pad"),
];
const REPLAY: [(ReplayPhase, &str); 5] = [
    (ReplayPhase::Idle, "idle"),
    (ReplayPhase::Arming, "arming"),
    (ReplayPhase::Armed, "armed"),
    (ReplayPhase::Stopping, "stopping"),
    (ReplayPhase::Failed, "failed"),
];
const RECORDING: [(RecordingPhase, &str); 4] = [
    (RecordingPhase::Idle, "idle"),
    (RecordingPhase::Starting, "starting"),
    (RecordingPhase::Recording, "recording"),
    (RecordingPhase::Stopping, "stopping"),
];
const FITS: [(FitMode, &str); 3] = [
    (FitMode::Contain, "contain"),
    (FitMode::Cover, "cover"),
    (FitMode::Fill, "fill"),
];
const BLENDS: [(Blend, &str); 6] = [
    (Blend::Normal, "normal"),
    (Blend::Add, "add"),
    (Blend::Screen, "screen"),
    (Blend::Multiply, "multiply"),
    (Blend::Lighten, "lighten"),
    (Blend::Darken, "darken"),
];
fn word<T: Copy + PartialEq>(list: &[(T, &'static str)], v: T) -> &'static str {
    list.iter().find(|(k, _)| *k == v).map_or("", |(_, s)| s)
}
fn value<T: Copy>(list: &[(T, &'static str)], v: &Value) -> Option<T> {
    list.iter().find(|(_, s)| *v == **s).map(|(k, _)| *k)
}
fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}
fn num(v: &Value) -> Option<u32> {
    v.as_u64()?.try_into().ok()
}
fn real(v: &Value) -> Option<f32> {
    v.as_f64().map(|n| n as f32)
}
fn size(v: &Value) -> Option<usize> {
    v.as_u64()?.try_into().ok()
}

pub fn source_to_json(s: &Source) -> Value {
    match s {
        Source::Text => json!({"t": "text"}),
        Source::Window(w) => {
            json!({"t": "window", "hwnd": w.hwnd(), "pid": w.pid(), "born": w.creation_filetime()})
        }
        Source::Display(d) => json!({"t": "display", "id": d.hmonitor, "name": d.device_name, "monitor": d.monitor,
            "rect": [d.rect.left, d.rect.top, d.rect.right, d.rect.bottom]}),
        Source::Camera(c) => json!({"t": "camera", "id": c.id, "name": c.name}),
        Source::File(p) => json!({"t": "file", "path": p.to_str()}),
        Source::Browser(b) => json!({"t": "web", "url": b.url, "css": b.css, "w": b.width,
            "h": b.height, "fps": b.fps}),
    }
}
/// `None` when the exact window or file no longer exists; nothing is substituted.
pub fn source_from_json(v: &Value) -> Option<Source> {
    Some(match v["t"].as_str()? {
        "text" => Source::Text,
        "window" => {
            let w = PinnedWindowIdentity::pin(&WindowTarget {
                hwnd: size(&v["hwnd"])?,
                pid: num(&v["pid"])?,
                title: String::new(),
            })
            .ok()?;
            // The same numbers in a restarted program are a different window.
            if Some(w.creation_filetime()) != v["born"].as_u64() {
                return None;
            }
            Source::Window(Arc::new(w))
        }
        "display" => {
            let edge = |i: usize| v["rect"][i].as_i64().map(|n| n as i32);
            Source::Display(DisplayTarget {
                hmonitor: size(&v["id"])?,
                device_name: text(&v["name"])?,
                rect: MonitorRect {
                    left: edge(0)?,
                    top: edge(1)?,
                    right: edge(2)?,
                    bottom: edge(3)?,
                },
                monitor: text(&v["monitor"])?,
            })
        }
        "camera" => Source::Camera(CameraTarget {
            id: text(&v["id"])?,
            name: text(&v["name"])?,
        }),
        "file" => Source::File(PathBuf::from(v["path"].as_str()?)),
        "web" => Source::Browser(
            BrowserSpec::new(
                v["url"].as_str()?,
                v["css"].as_str()?,
                num(&v["w"])?,
                num(&v["h"])?,
                num(&v["fps"])?,
            )
            .ok()?,
        ),
        _ => return None,
    })
}
pub fn selection_to_json(s: &AudioSelection) -> Value {
    json!({"id": s.device.id, "name": s.device.name, "mic": s.device.flow == AudioFlow::Capture,
        "label": s.label})
}
pub fn selection_from_json(v: &Value) -> Option<AudioSelection> {
    Some(AudioSelection {
        device: AudioDevice {
            id: text(&v["id"])?,
            name: text(&v["name"])?,
            flow: if v["mic"].as_bool()? {
                AudioFlow::Capture
            } else {
                AudioFlow::Render
            },
        },
        label: text(&v["label"])?,
    })
}
fn layer_to_json(l: &Layer) -> Value {
    json!({"id": l.id, "kind": word(&KINDS, l.kind), "visible": l.visible, "locked": l.locked,
        "cursor": l.capture_cursor, "border": l.show_border, "opacity": l.opacity,
        "x": l.pos_x, "y": l.pos_y, "scale": l.scale, "crop": l.crop, "fit": word(&FITS, l.fit),
        "text": l.text, "font": l.font_size, "color": l.color, "bg": l.bg,
        "loop": l.loop_media, "muted": l.muted, "playing": l.playing,
        "w": l.browser_w, "h": l.browser_h, "sy": l.scale_y, "turn": l.rotation, "fx": l.flip_h,
        "fy": l.flip_v, "sharp": l.sharp, "blend": word(&BLENDS, l.blend), "bri": l.brightness,
        "con": l.contrast, "sat": l.saturation, "name": l.name})
}
fn layer_from_json(v: &Value) -> Option<Layer> {
    let mut l = Layer::new(text(&v["id"])?, value(&KINDS, &v["kind"])?);
    l.visible = v["visible"].as_bool()?;
    l.locked = v["locked"].as_bool()?;
    l.capture_cursor = v["cursor"].as_bool()?;
    l.show_border = v["border"].as_bool()?;
    l.opacity = real(&v["opacity"])?;
    (l.pos_x, l.pos_y, l.scale) = (real(&v["x"])?, real(&v["y"])?, real(&v["scale"])?);
    for i in 0..4 {
        l.crop[i] = real(&v["crop"][i])?;
    }
    l.fit = value(&FITS, &v["fit"])?;
    l.text = text(&v["text"])?;
    l.font_size = real(&v["font"])?;
    l.color = text(&v["color"])?;
    l.bg = v["bg"].as_bool()?;
    l.loop_media = v["loop"].as_bool()?;
    l.muted = v["muted"].as_bool()?;
    l.playing = v["playing"].as_bool()?;
    (l.browser_w, l.browser_h) = (num(&v["w"])?, num(&v["h"])?);
    (l.scale_y, l.rotation) = (real(&v["sy"])?, real(&v["turn"])?);
    (l.flip_h, l.flip_v) = (v["fx"].as_bool()?, v["fy"].as_bool()?);
    l.sharp = v["sharp"].as_bool()?;
    l.blend = value(&BLENDS, &v["blend"])?;
    (l.brightness, l.contrast, l.saturation) = (real(&v["bri"])?, real(&v["con"])?, real(&v["sat"])?);
    l.name = text(&v["name"])?;
    Some(l)
}
fn profile_to_json(p: &Profile) -> Value {
    json!({"native": p.native_size, "w": p.width, "h": p.height, "fps": p.fps,
        "mbps": p.bitrate_mbps, "ms": p.replay_ms, "encoder": p.encoder_id,
        "drive": p.on_drive, "lead": p.with_replay, "parts": p.parts})
}
fn profile_from_json(v: &Value) -> Option<Profile> {
    Some(Profile {
        native_size: v["native"].as_bool()?,
        width: num(&v["w"])?,
        height: num(&v["h"])?,
        fps: num(&v["fps"])?,
        bitrate_mbps: num(&v["mbps"])?,
        replay_ms: num(&v["ms"])?,
        encoder_id: text(&v["encoder"])?,
        on_drive: v["drive"] == true,
        with_replay: v["lead"] == true,
        parts: v["parts"] == true,
    })
}
fn command_to_json(c: &Command) -> Value {
    match c {
        Command::Scene(s) => {
            let layers: Vec<_> = s
                .layers
                .iter()
                .map(|(l, src)| json!([layer_to_json(l), source_to_json(src)]))
                .collect();
            let fade = match s.transition {
                Transition::Cut => None,
                Transition::Fade { ms } => Some(ms),
            };
            json!({"do": "scene", "id": s.id, "layers": layers, "fade": fade})
        }
        Command::Audio(a) => {
            let a: Vec<_> = a
                .iter()
                .map(|a| {
                    json!({"of": selection_to_json(&a.selection), "db": a.gain_db,
                        "muted": a.muted, "filter": a.filter})
                })
                .collect();
            json!({"do": "audio", "inputs": a})
        }
        Command::Preview(fps) => json!({"do": "preview", "fps": fps}),
        Command::Meters(on) => json!({"do": "meters", "on": on}),
        Command::Listen(on) => json!({"do": "listen", "on": on}),
        Command::CameraOut(on) => json!({"do": "camera_out", "on": on}),
        Command::Arm(p) => json!({"do": "arm", "profile": profile_to_json(p)}),
        Command::Record(p) => json!({"do": "record", "profile": profile_to_json(p)}),
        Command::RecordStop => json!({"do": "record_stop"}),
        Command::Save(_, p) => {
            json!({"do": "save", "last": p.last_ms, "after": p.after_ms, "fresh": p.fresh})
        }
        Command::Screenshot { name, layer } => {
            json!({"do": "screenshot", "name": name, "layer": layer})
        }
        Command::StopReplay => json!({"do": "replay_stop"}),
        Command::Stop => json!({"do": "stop"}),
        Command::Quit | Command::Leave => json!({"do": "quit"}),
        Command::Event => json!({}), // only ever inside the recorder's own worker
    }
}
pub fn status_to_json(s: &Status) -> Value {
    let t = &s.stats;
    json!({"replay": word(&REPLAY, s.replay), "recording": word(&RECORDING, s.recording),
        "can_save": s.can_save, "failed": s.failed, "encoder": t.encoder, "w": t.width,
        "h": t.height, "fps": t.fps, "held": t.held_ms, "ring": t.ring_bytes,
        "recorded": t.recorded_ms, "encoders": s.encoders, "sources": s.sources,
        "cards": s.cards, "camera": [s.camera.0, s.camera.1]})
}
pub fn status_from_json(v: &Value) -> Option<Status> {
    Some(Status {
        replay: value(&REPLAY, &v["replay"])?,
        recording: value(&RECORDING, &v["recording"])?,
        can_save: v["can_save"].as_bool()?,
        failed: text(&v["failed"]),
        encoders: v["encoders"]
            .as_array()?
            .iter()
            .filter_map(|e| Some((text(&e[0])?, text(&e[1])?)))
            .collect(),
        cards: v["cards"]
            .as_array()?
            .iter()
            .filter_map(|e| Some((text(&e[0])?, text(&e[1])?)))
            .collect(),
        camera: (v["camera"][0] == true, v["camera"][1] == true),
        sources: v["sources"]
            .as_array()?
            .iter()
            .filter_map(|e| {
                let n = |i: usize| e[i].as_u64().and_then(|n| u32::try_from(n).ok());
                Some((text(&e[0])?, n(1)?, n(2)?, text(&e[3])?))
            })
            .collect(),
        stats: RecorderStats {
            encoder: text(&v["encoder"])?,
            width: v["w"].as_u64()?,
            height: v["h"].as_u64()?,
            fps: v["fps"].as_f64()?,
            held_ms: v["held"].as_u64()?,
            ring_bytes: v["ring"].as_u64()?,
            recorded_ms: v["recorded"].as_u64()?,
        },
    })
}

pub fn levels_to_json(l: &[Level]) -> Value {
    l.iter()
        .map(|l| json!([l.db, l.hold, l.clip, l.lost, l.sides]))
        .collect()
}
pub fn levels_from_json(v: &Value) -> Vec<Level> {
    let list = v.as_array().into_iter().flatten();
    list.filter_map(|l| {
        Some(Level {
            db: real(&l[0])?,
            hold: real(&l[1])?,
            clip: l[2].as_bool()?,
            lost: l[3].as_bool()?,
            sides: [real(&l[4][0])?, real(&l[4][1])?],
        })
    })
    .collect()
}

/// The window's end of a running recorder: puts what the recorder reports in place.
pub struct Feed {
    shared: Arc<Shared>,
    saves: Arc<Mutex<HashMap<u64, SaveReply>>>,
}
impl Feed {
    /// `seen` is how many starts the recorder had received when it reported this.
    pub fn status(&self, new: Status, seen: u64) {
        let mut s = self.shared.state.lock().unwrap();
        s.answered(seen);
        s.status = new;
        drop(s);
        (self.shared.notify)();
    }
    pub fn levels(&self, l: Vec<Level>) {
        self.shared.state.lock().unwrap().levels = l;
        (self.shared.notify)();
    }
    pub fn notice(&self, n: Notice) {
        self.shared.notice(n);
    }
    pub fn frame(&self, f: PreviewFrame) {
        self.shared.state.lock().unwrap().frame = Some(f);
        (self.shared.notify)();
    }
    pub fn saved(&self, id: u64, result: Result<PathBuf, String>) {
        if let Some(reply) = self.saves.lock().unwrap().remove(&id) {
            let _ = reply.send(result);
        }
    }
    pub fn finished(&self) {
        self.saves.lock().unwrap().clear();
        self.shared.finished.store(true, Ordering::Release);
        (self.shared.notify)();
    }
    pub fn lost(&self) {
        self.shared.fail("The recorder is no longer running".into());
        self.finished();
    }
}

impl Session {
    pub fn remote(
        store: PathBuf,
        now: Option<Status>,
        send: impl Fn(Value) + Send + 'static,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> (Self, Feed) {
        let shared = Arc::new(Shared::new(notify));
        if let Some(s) = now {
            shared.state.lock().unwrap().status = s;
        }
        let saves = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::channel();
        let feed = Feed {
            shared: shared.clone(),
            saves: saves.clone(),
        };
        let worker = std::thread::spawn(move || {
            let (mut serial, mut starts) = (0u64, 0u64);
            for c in rx {
                if matches!(c, Command::Leave) {
                    return;
                }
                let mut v = command_to_json(&c);
                let last = matches!(c, Command::Quit);
                match c {
                    Command::Arm(_) | Command::Record(_) => {
                        // Counted in the order asked, so an older report is recognised.
                        starts += 1;
                        v["n"] = json!(starts);
                    }
                    Command::Save(reply, _) => {
                        serial += 1;
                        saves.lock().unwrap().insert(serial, reply);
                        v["save"] = json!(serial);
                    }
                    _ => (),
                }
                send(v);
                if last {
                    return;
                }
            }
        });
        let me = Self {
            store,
            shared,
            tx,
            worker: Some(worker),
        };
        (me, feed)
    }
    /// Lets go of a remote recorder without stopping it.
    pub fn leave(self) {
        self.send(Command::Leave);
    }
    /// Runs one request from the window. False if it could not be understood.
    pub fn apply(
        &self,
        v: &Value,
        saved: impl FnOnce(u64, Result<PathBuf, String>) + Send + 'static,
    ) -> bool {
        let done = (|| {
            match v["do"].as_str()? {
                "scene" => {
                    let mut layers = vec![];
                    for l in v["layers"].as_array()? {
                        // A source that has just closed is left out, as the window does.
                        if let Some(s) = source_from_json(&l[1]) {
                            layers.push((layer_from_json(&l[0])?, s));
                        }
                    }
                    self.scene(SceneSpec {
                        id: text(&v["id"])?,
                        layers,
                        transition: num(&v["fade"])
                            .map_or(Transition::Cut, |ms| Transition::Fade { ms }),
                    });
                }
                "audio" => {
                    let mut inputs = vec![];
                    for a in v["inputs"].as_array()? {
                        inputs.push(AudioInput {
                            selection: selection_from_json(&a["of"])?,
                            gain_db: real(&a["db"])?,
                            muted: a["muted"].as_bool()?,
                            filter: num(&a["filter"]).unwrap_or(0).min(2) as u8,
                        });
                    }
                    self.audio(inputs);
                }
                "preview" => self.preview(num(&v["fps"])?),
                "meters" => self.meters(v["on"].as_bool()?),
                "camera_out" => self.camera_out(v["on"].as_bool()?),
                "listen" => self.listen(v["on"].as_bool()?),
                "arm" => self.arm(profile_from_json(&v["profile"])?),
                "record" => self.record(profile_from_json(&v["profile"])?),
                "record_stop" => self.stop_recording(),
                "screenshot" => self.screenshot(text(&v["name"])?, text(&v["layer"])),
                "save" => {
                    let id = v["save"].as_u64()?;
                    let (reply, done) = mpsc::channel();
                    let part = Part {
                        last_ms: num(&v["last"]).unwrap_or(0),
                        after_ms: num(&v["after"]).unwrap_or(0),
                        fresh: v["fresh"] == true,
                    };
                    self.send(Command::Save(reply, part));
                    let (shared, store) = (self.shared.clone(), self.store.clone());
                    std::thread::spawn(move || {
                        let r = finish_save(&done, &shared, &store).map(|r| {
                            for w in r.warnings {
                                shared.notice(Notice::Problem(w));
                            }
                            r.path
                        });
                        saved(id, r.map_err(|e| e.to_string()));
                    });
                }
                "replay_stop" => self.stop_replay(),
                "stop" => self.stop(),
                "quit" => self.quit(),
                _ => return None,
            }
            Some(())
        })();
        done.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn idle() -> Status {
        Status {
            camera: (true, false),
            replay: ReplayPhase::Idle,
            recording: RecordingPhase::Idle,
            can_save: false,
            stats: RecorderStats::default(),
            failed: None,
            encoders: vec![("id".into(), "NVIDIA".into())],
            sources: vec![("l1-1".into(), 640, 360, String::new())],
            cards: vec![("10de:1".into(), "Card".into())],
        }
    }
    #[test]
    fn every_layer_and_status_value_survives_the_trip() {
        for (kind, _) in KINDS {
            let mut l = Layer::new("l4-2", kind);
            l.crop = [1.0, 2.5, 3.0, 4.0];
            l.fit = FitMode::Cover;
            l.text = "a \"quoted\"\nline é".into();
            l.browser_w = 777;
            let back = layer_from_json(&layer_to_json(&l)).unwrap();
            assert_eq!(format!("{l:?}"), format!("{back:?}"));
        }
        let mut s = idle();
        s.replay = ReplayPhase::Armed;
        s.stats.fps = 59.94;
        s.failed = Some("x".into());
        assert_eq!(status_from_json(&status_to_json(&s)).unwrap(), s);
        let l = vec![Level {
            db: -12.5,
            hold: -3.0,
            sides: [-12.5, -20.0],
            clip: true,
            lost: false,
        }];
        assert_eq!(levels_from_json(&levels_to_json(&l)), l);
        assert!(
            source_from_json(&json!({"t": "window", "hwnd": 1, "pid": 1, "born": 1})).is_none()
        );
        assert!(source_from_json(&json!({"t": "anything"})).is_none());
    }
    #[test]
    fn an_old_report_never_hides_a_new_start() {
        let (tx, rx) = mpsc::channel();
        let (s, feed) = Session::remote(PathBuf::new(), None, move |v| tx.send(v).unwrap(), || ());
        let p = Profile::default();
        s.arm(p);
        let sent = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((&sent["do"], &sent["n"]), (&json!("arm"), &json!(1)));
        feed.status(idle(), 0);
        assert!(s.status().busy());
        feed.status(idle(), 1);
        assert!(!s.status().busy());
        // Replay asked for while a recording runs: reports from before it do not end it.
        let busy = Status {
            recording: RecordingPhase::Recording,
            ..idle()
        };
        feed.status(busy.clone(), 1);
        s.arm(Profile::default());
        assert_eq!(s.status().replay, ReplayPhase::Arming);
        feed.status(busy.clone(), 1);
        assert_eq!(s.status().replay, ReplayPhase::Arming);
        assert_eq!(s.status().recording, RecordingPhase::Recording);
        feed.status(busy, 2); // refused
        assert_eq!(s.status().replay, ReplayPhase::Idle);
        s.record(Profile::default());
        feed.status(idle(), 2);
        assert_eq!(s.status().recording, RecordingPhase::Starting);
        assert_eq!(s.status().replay, ReplayPhase::Idle);
        while rx.recv_timeout(Duration::from_millis(300)).is_ok() {}
        s.leave(); // must neither stop the recorder nor wait for it
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_err());
    }
}
