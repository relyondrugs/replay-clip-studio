//! QA only: checks picture controls, encoders and graphics cards of the recorder
//! using generated pictures and text. No window, camera, screen or sound is opened.
//! usage: engine_check <existing empty folder with probe.png> [card id]
use replay_clip_core::{
    compositor_runtime::{self as rt, *},
    live_window::{EncodeTarget, OutputResolution, VideoOptions},
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

fn wait(limit: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(limit);
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let folder = PathBuf::from(&a[0]);
    let card = a.get(1).cloned().unwrap_or_default();
    let tag = card.replace(':', "_");
    let s = Session::start(folder.clone(), folder.join(".clip-stems"), card, || {}).unwrap();
    let mut layers = vec![];
    let mut back = Layer::new("back", Kind::Text);
    (back.visible, back.scale, back.scale_y) = (true, 100., 100.);
    back.text = "BACKGROUND".into();
    layers.push((back, Source::Text));
    let picture = Source::File(folder.join("probe.png"));
    for i in 0..12 {
        let mut l = Layer::new(format!("p{i}"), Kind::Image);
        l.visible = true;
        l.scale = 20.;
        l.pos_x = -37.5 + 25. * (i % 4) as f32;
        l.pos_y = -33. + 33. * (i / 4) as f32;
        match i {
            1 => l.rotation = 30.,
            2 => l.flip_h = true,
            3 => (l.flip_v, l.crop) = (true, [0., 0., 50., 0.]),
            4 => (l.fit, l.scale_y) = (FitMode::Fill, 8.),
            5 => l.sharp = true,
            6 => l.brightness = 60.,
            7 => l.saturation = -100.,
            8..12 => l.blend = [Blend::Add, Blend::Screen, Blend::Multiply, Blend::Darken][i - 8],
            _ => (),
        }
        layers.push((l, picture.clone()));
    }
    s.scene(SceneSpec {
        id: "looks".into(),
        layers,
        transition: Transition::Cut,
    });
    s.preview(60);
    let mut frames = 0;
    let ok = wait(20, || {
        frames += u32::from(s.take_frame().is_some());
        frames > 20 || s.status().failed.is_some()
    });
    println!("preview={ok} failed={:?}", s.status().failed);
    println!("cards={:?}", s.status().cards);
    wait(3, || !s.status().sources.is_empty());
    println!("sources={:?}", s.status().sources);
    s.screenshot(format!("all{tag}.png"), None);
    s.screenshot(format!("one{tag}.png"), Some("p1".into()));
    let mut done = 0;
    let got = wait(10, || {
        for n in s.notices() {
            println!("{n:?}");
            done += 1;
        }
        done == 2
    });
    println!("pictures={got}");
    s.preview(0);
    let video = VideoOptions {
        fps: 60,
        replay_ms: 15_000,
    };
    let target = EncodeTarget {
        resolution: OutputResolution::P1080,
        bitrate_mbps: 16,
    };
    // A replay clip, as the shortcut saves it.
    s.arm(rt::profile(video, target, "").unwrap());
    let ready = wait(15, || s.status().can_save || s.status().failed.is_some());
    std::thread::sleep(Duration::from_secs(4));
    let dispatch = replay_clip_core::replay_dispatch::ReplayDispatch::new(|| {});
    println!("save asked={:?}", s.save_session(&dispatch).request());
    let mut saved = None;
    wait(15, || {
        saved = saved.take().or(dispatch.drain().pop());
        saved.is_some()
    });
    println!("replay: ready={ready} fps={:.1} saved={saved:?}", s.status().stats.fps);
    s.stop_replay();
    wait(10, || !s.status().busy());
    let mut list = vec![("".to_owned(), "Auto".to_owned())];
    list.extend(s.status().encoders);
    for (id, name) in list {
        s.record(rt::profile(video, target, &id).unwrap());
        let on = wait(15, || {
            s.status().recording == RecordingPhase::Recording || s.status().failed.is_some()
        });
        std::thread::sleep(Duration::from_millis(2500));
        let st = s.status();
        s.stop_recording();
        let mut file = None;
        wait(20, || {
            for n in s.notices() {
                match n {
                    Notice::Recorded(p) => file = Some(p),
                    n => println!("  {n:?}"),
                }
            }
            file.is_some() && !s.status().busy() || s.status().failed.is_some()
        });
        println!(
            "{name}: on={on} used={} fps={:.1} file={file:?} failed={:?}",
            st.stats.encoder,
            st.stats.fps,
            s.status().failed
        );
        if s.status().failed.is_some() {
            break;
        }
    }
}
