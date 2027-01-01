//! QA only: records generated `ReplayGuiFixture-` windows without any UI, then
//! prints what the recorder reports and this process's own private memory.
//! usage: compositor_probe <fixture title> <existing folder> <seconds> <mode> [device]...
//!   mode `window`: one window, replay only
//!   mode `scenes`: two scenes (window; window + image + looping video + text),
//!                  fades between them while replay and a long recording both run
//!   mode `lost`: the window closes while replay and a recording run
//!   mode `web:<http://127.0.0.1...>`: a local generated page over the window
//! A microphone is opened only when named with an explicit `mic:` prefix.
use replay_clip_core::{
    audio_devices::{self, AudioFlow},
    audio_session::AudioSelection,
    clip_provenance,
    compositor_runtime::{self as rt, *},
    live_window::{EncodeTarget, OutputResolution, VideoOptions},
    replay_dispatch::ReplayDispatch,
    window_identity::PinnedWindowIdentity,
    window_targets,
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[repr(C)]
#[derive(Default)]
struct Counters {
    cb: u32,
    faults: u32,
    sizes: [usize; 10], // [0] peak WS, [1] WS, [6] pagefile, [8] private usage, [9] private WS
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn K32GetProcessMemoryInfo(process: isize, out: *mut Counters, cb: u32) -> i32;
}
fn memory(label: &str) {
    let mut c = Counters {
        cb: size_of::<Counters>() as u32,
        ..Default::default()
    };
    // SAFETY: PROCESS_MEMORY_COUNTERS_EX2-sized writable buffer, own process.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb + 8) };
    let mib = |n: usize| n as f64 / 1048576.0;
    println!(
        "MEM {label}: private-ws {:.1} MiB, commit {:.1} MiB, ws {:.1} MiB (ok={ok})",
        mib(c.sizes[9]),
        mib(c.sizes[8]),
        mib(c.sizes[1])
    );
}
fn until(limit: f64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(limit);
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}
fn layer(id: &str, kind: Kind, x: f32, y: f32, scale: f32) -> Layer {
    let mut l = Layer::new(id, kind);
    l.visible = true;
    l.capture_cursor = false;
    (l.pos_x, l.pos_y, l.scale) = (x, y, scale);
    l
}
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [title, folder, secs, mode, sounds @ ..] = a.as_slice() else {
        panic!("see the usage at the top of this file")
    };
    assert!(
        title.starts_with("ReplayGuiFixture-"),
        "generated fixtures only"
    );
    let devices = audio_devices::list_audio_devices().unwrap();
    let audio: Vec<AudioInput> = sounds
        .iter()
        .map(|arg| {
            let (flow, name, label) = match arg.strip_prefix("mic:") {
                Some(name) => (AudioFlow::Capture, name, "Mic"),
                None => (AudioFlow::Render, arg.as_str(), "Game"),
            };
            AudioInput {
                selection: AudioSelection {
                    device: devices
                        .iter()
                        .find(|d| d.flow == flow && d.name == name)
                        .expect("named sound device not found")
                        .clone(),
                    label: label.into(),
                },
                gain_db: 0.0,
                muted: false,
                filter: 0,
            }
        })
        .collect();
    let folder = PathBuf::from(folder);
    let store = folder.join(".clip-stems");
    let secs: f64 = secs.parse().unwrap();
    memory("before");
    let target = window_targets::list()
        .into_iter()
        .find(|w| &w.title == title)
        .expect("fixture window not found");
    let window = Source::Window(Arc::new(PinnedWindowIdentity::pin(&target).unwrap()));
    let full = |id: &str| (layer(id, Kind::Window, 0., 0., 100.), window.clone());
    let one = SceneSpec {
        id: "one".into(),
        layers: vec![full("w1")],
        transition: Transition::Fade { ms: 250 },
    };
    let mut two = SceneSpec {
        id: "two".into(),
        layers: vec![full("w2")],
        transition: Transition::Fade { ms: 500 },
    };
    if let Some(url) = mode.strip_prefix("web:") {
        assert!(url.starts_with("http://127.0.0.1"), "local pages only");
        let spec = BrowserSpec::new(url, "", 640, 360, 15).unwrap();
        let mut l = layer("web", Kind::Browser, 0., 0., 50.);
        (l.browser_w, l.browser_h) = (640, 360);
        two.layers.push((l, Source::Browser(spec)));
    } else {
        let file = |n: &str| Source::File(folder.join(n));
        two.layers = vec![
            (layer("w2", Kind::Window, -25., -25., 50.), window.clone()),
            (layer("img", Kind::Image, 25., -25., 40.), file("probe.png")),
            (layer("vid", Kind::Media, -25., 25., 40.), file("probe.mp4")),
        ];
        let mut t = layer("txt", Kind::Text, 25., 25., 40.);
        t.text = "PROBE".into();
        two.layers.push((t, Source::Text));
    }
    let profile = rt::profile(
        VideoOptions {
            fps: 60,
            replay_ms: 30_000,
        },
        EncodeTarget {
            resolution: OutputResolution::P1080,
            bitrate_mbps: 16,
        },
        "",
    )
    .unwrap();
    let dispatch = ReplayDispatch::new(|| {});
    let s = Session::start(folder.clone(), store.clone(), String::new(), || {}).unwrap();
    let show = |s: &Session| {
        for n in s.notices() {
            println!("NOTICE {n:?}");
        }
    };
    s.scene(one.clone());
    s.preview(60);
    let mut frames = 0;
    until(3., || {
        frames += s.take_frame().is_some() as u32;
        false
    });
    println!(
        "preview before replay: {frames} frames, busy {}",
        s.status().busy()
    );
    memory("preview only");
    s.preview(0);
    s.audio(audio);
    let t = Instant::now();
    s.arm(profile.clone());
    let save = s.save_session(&dispatch);
    assert!(
        until(15., || s.status().can_save || s.status().failed.is_some()),
        "never ready"
    );
    println!("armed in {:?}: {:?}", t.elapsed(), s.status());
    if mode == "lost" {
        s.record(profile);
        until(60., || {
            show(&s);
            s.status().failed.is_some()
        });
        println!("{:?}", s.status());
        println!("save after loss: {:?}", save.request());
        until(5., || !dispatch.drain().is_empty());
        until(16., || s.finished());
        until(1., || false);
        show(&s);
        return;
    }
    if mode != "window" {
        s.record(profile);
        until(2., || s.status().recording == RecordingPhase::Recording);
        for i in 0..6 {
            s.scene(if i % 2 == 0 { two.clone() } else { one.clone() });
            until(secs / 7., || false);
            show(&s);
        }
        s.scene(two.clone());
    }
    until(secs / 7., || false);
    until(if mode == "window" { secs } else { 1. }, || {
        s.status().failed.is_some()
    });
    println!("{:?}", s.status());
    memory("capturing, preview off");
    let t = Instant::now();
    save.request().expect("save accepted");
    let mut got = vec![];
    until(30., || {
        got = dispatch.drain();
        !got.is_empty()
    });
    println!("save in {:?}: {got:?}", t.elapsed());
    for r in got.iter().flatten() {
        println!(
            "tracks {:?}",
            clip_provenance::read_verified(&store, &r.path)
        );
    }
    if mode != "window" {
        s.stop_recording();
        until(10., || s.status().recording == RecordingPhase::Idle);
        println!("after recording stops, replay is {:?}", s.status().replay);
        until(3., || false);
        show(&s);
    }
    save.disarm();
    let t = Instant::now();
    s.quit();
    println!(
        "finished {} in {:?}, failed {:?}",
        until(16., || s.finished()),
        t.elapsed(),
        s.status().failed
    );
    show(&s);
    drop(s);
    until(1., || false);
    memory("after stop");
}
