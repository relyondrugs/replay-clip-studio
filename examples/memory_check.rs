//! QA only: memory of the recorder with replay running and no window open.
//! No camera, screen or sound is opened, and only a window made for tests is captured.
//! usage: memory_check <empty folder> <source> <seconds> [second to save a clip]
//! source: a generated video, `text`, a ReplayGuiFixture- window title, or
//! `shake:<seconds>:<picture>`, which moves a picture that long and then holds it still
use replay_clip_core::{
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
    size: u32,
    faults: u32,
    peak_working: usize,
    working: usize,
    pools: [usize; 4],
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}
#[repr(C)]
#[derive(Default)]
struct Heap {
    size: u32,
    used: usize,
    committed: usize,
    reserved: usize,
    limit: usize,
}
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessHeap() -> isize;
    fn HeapSummary(heap: isize, flags: u32, out: *mut Heap) -> i32;
    fn K32GetProcessMemoryInfo(process: isize, out: *mut Counters, size: u32) -> i32;
}
/// Working set and private bytes in MB.
fn memory() -> (f64, f64) {
    let size = size_of::<Counters>() as u32;
    let mut c = Counters { size, ..Default::default() };
    // SAFETY: `c` is a correctly sized PROCESS_MEMORY_COUNTERS_EX for this process.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) };
    (c.working as f64 / 1048576., c.private as f64 / 1048576.)
}
/// Bytes in use and bytes taken from Windows by the normal heap, in MB.
fn heap() -> (f64, f64) {
    let mut h = Heap { size: size_of::<Heap>() as u32, ..Default::default() };
    // SAFETY: `h` is a correctly sized HEAP_SUMMARY; the process heap always exists.
    unsafe { HeapSummary(GetProcessHeap(), 0, &mut h) };
    (h.used as f64 / 1048576., h.committed as f64 / 1048576.)
}
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let folder = PathBuf::from(&a[0]);
    let seconds: u64 = a[2].parse().unwrap();
    let s = Session::start(folder.clone(), folder.join(".clip-stems"), String::new(), || {}).unwrap();
    // "text" instead of a video: what the recorder needs with a still picture.
    let shake = a[1].strip_prefix("shake:").and_then(|v| v.split_once(':'));
    let shake_for = shake.map_or(0, |(n, _)| n.parse().unwrap());
    let (kind, source) = if let Some((_, file)) = shake {
        (Kind::Image, Source::File(PathBuf::from(file)))
    } else if a[1] == "text" {
        (Kind::Text, Source::Text)
    } else if a[1].starts_with("ReplayGuiFixture-") {
        let all = window_targets::list();
        let w = all.iter().find(|w| w.title == a[1]).expect("test window not found");
        let pin = PinnedWindowIdentity::pin(w).unwrap();
        (Kind::Window, Source::Window(Arc::new(pin)))
    } else {
        (Kind::Media, Source::File(PathBuf::from(&a[1])))
    };
    let save_at: Option<u64> = a.get(3).and_then(|n| n.parse().ok());
    let mut l = Layer::new("video", kind);
    l.text = "MEMORY TEST".into();
    let size = if shake.is_some() { 120. } else { 100. };
    (l.visible, l.scale, l.scale_y) = (true, size, size);
    let scene = |x: f32, y: f32| {
        let mut l = l.clone();
        (l.pos_x, l.pos_y) = (x, y);
        s.scene(SceneSpec {
            id: "memory".into(),
            layers: vec![(l, source.clone())],
            transition: Transition::Cut,
        });
    };
    scene(0., 0.);
    // As if the window had been open for a moment.
    s.preview(60);
    let (end, mut frames) = (Instant::now() + Duration::from_secs(4), 0);
    while Instant::now() < end {
        frames += u32::from(s.take_frame().is_some());
        std::thread::sleep(Duration::from_millis(5));
    }
    s.preview(0);
    let video = VideoOptions { fps: 60, replay_ms: 30_000 };
    let target = EncodeTarget { resolution: OutputResolution::P1080, bitrate_mbps: 16 };
    s.arm(rt::profile(video, target, "").unwrap());
    println!("pid={} preview_frames={frames}", std::process::id());
    println!("second,ring_mb,working_mb,private_mb,heap_used,heap_taken,heap_gaps,fps,held_s");
    let dispatch = ReplayDispatch::new(|| {});
    let save = s.save_session(&dispatch);
    let mut asked = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let next = Instant::now() + Duration::from_secs(2);
        while Instant::now() < next {
            // Busy for four seconds, calmer for two, like a game.
            let t = start.elapsed().as_secs_f32();
            if t < shake_for as f32 {
                let far = if t % 6. < 4. { 9. } else { 0.4 };
                scene(far * (t * 7.3).sin(), far * (t * 5.1).cos());
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        let st = s.status();
        if let Some(why) = st.failed {
            println!("failed: {why}");
            return;
        }
        if save_at.is_some_and(|n| start.elapsed().as_secs() >= n) && !asked {
            asked = true;
            println!("asked for a clip: {:?}", save.request());
        }
        for done in dispatch.drain() {
            println!("clip: {:?}", done.map(|r| r.path));
        }
        let (ring, (w, p)) = (st.stats.ring_bytes as f64 / 1048576., memory());
        let (used, taken) = heap();
        println!(
            "{},{ring:.1},{w:.1},{p:.1},{used:.2},{taken:.1},{:.1},{:.1},{:.1}",
            start.elapsed().as_secs(),
            taken - used,
            st.stats.fps,
            st.stats.held_ms as f64 / 1000.
        );
    }
    // The preview was given back long ago and has to return.
    s.preview(60);
    let (end, mut frames) = (Instant::now() + Duration::from_secs(2), 0);
    while Instant::now() < end {
        frames += u32::from(s.take_frame().is_some());
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("preview again: {frames} frames, failed {:?}", s.status().failed);
}
