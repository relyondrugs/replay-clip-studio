//! Plays the clip open in the Editor exactly as it would be saved: the kept parts of
//! the picture, and each track with its own parts and volume. Everything is released
//! as soon as playback stops.
use eframe::egui::Color32;
use replay_clip_core::{
    clip_edit::{self, Cut},
    clip_layers,
    clip_style::Tone,
    desktop_shell,
};
use std::{
    cell::Cell,
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, sync_channel},
    },
    time::{Duration, Instant},
};

/// One picture, and next to it the sources that were moved, to be drawn on top.
pub(super) struct Shot {
    pub main: Vec<Color32>,
    pub moved: Option<Vec<Color32>>,
}
fn colors(raw: &[u8]) -> Vec<Color32> {
    raw.chunks_exact(4)
        .map(|c| Color32::from_rgba_premultiplied(c[0], c[1], c[2], c[3]))
        .collect()
}
pub(super) struct Player {
    fps: u64,
    end: u64,
    stop: Arc<AtomicBool>,
    heard: Option<Arc<AtomicU64>>,
    broken: Arc<AtomicBool>,
    frames: Receiver<Shot>,
    taken: u64,
    held: Option<Shot>,
    /// The window ran out of pictures and wants to hear about the next one.
    hungry: Arc<AtomicBool>,
    clock: Cell<Clock>,
    began: Option<Instant>,
    children: Vec<Child>,
    ended: Arc<AtomicBool>,
}
/// Sound devices report their position only now and then. This runs evenly between
/// those reports and is pulled gently towards them, so pictures come out evenly.
#[derive(Clone, Copy, Default)]
struct Clock {
    heard: u64,
    /// Microseconds, and when that was true.
    at: f64,
    when: Option<Instant>,
}
impl Clock {
    fn read(&mut self, heard: u64, now: Instant) -> u64 {
        if heard == 0 {
            return 0;
        }
        let real = heard as f64 * 1000.0 / 48.0;
        let run = self.when.map_or(0.0, |t| {
            now.saturating_duration_since(t).as_secs_f64() * 1e6
        });
        let mut at = self.at + run;
        if heard != self.heard {
            let off = real - at;
            // A long way off means the sound stalled or just started.
            at = if self.when.is_none() || off.abs() > 100_000.0 {
                real
            } else {
                at + off * 0.1
            };
            self.heard = heard;
        }
        // Without new reports the sound is standing still, and so is the picture.
        at = at.min(real + 90_000.0).max(self.at.min(real + 90_000.0));
        (self.at, self.when) = (at, Some(now));
        at as u64
    }
}
fn ffmpeg(clip: &Path, cut: &Cut, picture: Option<(usize, usize, u64)>) -> Command {
    let mut c = replay_clip_core::tools::command("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.args(clip_edit::play_args(clip, cut, picture))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    c
}
/// Test builds only: stands in for the speakers, with the same 40 ms steps.
#[cfg(feature = "ui-script")]
fn quiet(mut from: impl Read, stop: &AtomicBool, heard: &AtomicU64) {
    let mut chunk = vec![0; 48_000 / 25 * 4];
    let mut began = None;
    let mut n = 0u32;
    while !stop.load(Ordering::Acquire) && from.read_exact(&mut chunk).is_ok() {
        let t = *began.get_or_insert_with(Instant::now);
        n += 1;
        std::thread::sleep((std::time::Duration::from_millis(40) * n).saturating_sub(t.elapsed()));
        heard.store(u64::from(n) * 1920, Ordering::Release);
    }
}
impl Player {
    pub fn start(
        clip: &Path,
        cut: &Cut,
        [w, h]: [usize; 2],
        fps: u64,
        wake: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let broken = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let mut child = ffmpeg(clip, cut, Some((w, h, fps))).spawn()?;
        let mut pipe = child.stdout.take().unwrap();
        let (tx, frames) = sync_channel(3);
        let done = ended.clone();
        let hungry = Arc::new(AtomicBool::new(true));
        let wanted = hungry.clone();
        let parts = cut.second().cloned();
        let cut2 = cut.clone();
        std::thread::spawn(move || {
            let one = w * h * 4;
            let mut raw = vec![0; if parts.is_some() { one * 2 } else { one }];
            let tone = Tone::new(cut2.look, cut2.strength);
            let mut n = 0;
            while pipe.read_exact(&mut raw).is_ok() {
                let moved = parts.as_ref().map(|p| {
                    let (main, second) = raw.split_at_mut(one);
                    let us = cut2.source_at_us((n * 2 + 1) * 500_000 / fps);
                    let over = clip_layers::compose(
                        main,
                        second,
                        [w, h],
                        p,
                        p.at_us(us),
                        &cut2.extra.moved,
                        tone.as_ref(),
                        true,
                    );
                    colors(&over)
                });
                n += 1;
                let shot = Shot { main: colors(&raw[..one]), moved };
                if tx.send(shot).is_err() {
                    break;
                }
                if wanted.swap(false, Ordering::AcqRel) {
                    wake();
                }
            }
            done.store(true, Ordering::Release);
            wake();
        });
        let mut me = Self {
            fps,
            end: cut.length_ms(),
            stop,
            heard: None,
            broken,
            frames,
            taken: 0,
            held: None,
            hungry,
            clock: Default::default(),
            began: None,
            children: vec![child],
            ended,
        };
        if !cut.has_sound() {
            return Ok(me);
        }
        let mut child = ffmpeg(clip, cut, None).spawn()?;
        let pipe = child.stdout.take().unwrap();
        me.children.push(child);
        let heard = Arc::new(AtomicU64::new(0));
        me.heard = Some(heard.clone());
        let (stop, broken) = (me.stop.clone(), me.broken.clone());
        std::thread::spawn(move || {
            #[cfg(feature = "ui-script")]
            if std::env::var_os("REPLAY_STUDIO_QUIET").is_some() {
                return quiet(pipe, &stop, &heard);
            }
            if desktop_shell::play_pcm(pipe, &stop, &heard).is_err() {
                broken.store(true, Ordering::Release); // keep playing silently
            }
        });
        Ok(me)
    }
    pub fn silent_output(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }
    /// Microseconds played, following the sound when there is any.
    fn at_us(&self) -> u64 {
        let us = match &self.heard {
            Some(h) if !self.silent_output() => {
                let mut c = self.clock.get();
                let us = c.read(h.load(Ordering::Acquire), Instant::now());
                self.clock.set(c);
                us
            }
            _ => self.began.map_or(0, |t| t.elapsed().as_micros() as u64),
        };
        us.min(self.end * 1000)
    }
    /// Milliseconds played.
    pub fn at(&self) -> u64 {
        self.at_us() / 1000
    }
    /// How long until the next picture is due. `None`: it has not arrived, and its
    /// arrival wakes the window.
    pub fn next_in(&mut self) -> Option<Duration> {
        if self.held.is_none() {
            self.hungry.store(true, Ordering::Release);
            self.held = self.frames.try_recv().ok();
        }
        self.held.as_ref()?;
        let due = self.taken * 1_000_000 / self.fps;
        Some(Duration::from_micros(due.saturating_sub(self.at_us())))
    }
    /// The newest picture that is due, if it has not been taken yet.
    pub fn frame(&mut self) -> Option<Shot> {
        let mut due = None;
        loop {
            if self.held.is_none() {
                self.held = self.frames.try_recv().ok();
                if self.held.is_some() && self.began.is_none() {
                    self.began = Some(Instant::now());
                }
            }
            if self.held.is_none() || self.taken * 1_000_000 / self.fps > self.at_us() {
                return due;
            }
            due = self.held.take();
            self.taken += 1;
        }
    }
    pub fn finished(&self) -> bool {
        self.at() >= self.end
            || (self.ended.load(Ordering::Acquire) && self.held.is_none() && self.heard.is_none())
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pictures_come_evenly_between_sound_reports() {
        // Reports every 40 ms, a little early or late, as real devices do.
        let t0 = Instant::now();
        let (mut c, mut last, mut due) = (Clock::default(), 0, vec![]);
        for ms in 0..4000u64 {
            let n = ms / 40;
            let heard = n * 1920 + if n > 0 { n % 3 * 96 } else { 0 };
            let us = c.read(heard, t0 + Duration::from_millis(ms));
            assert!(us >= last);
            if us * 60 / 1_000_000 > last * 60 / 1_000_000 {
                due.push(ms);
            }
            last = us;
        }
        let gaps: Vec<_> = due[30..].windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().all(|g| (15..=19).contains(g)), "{gaps:?}");
        assert!((3_940_000..4_020_000).contains(&last), "{last}");
        // The sound stops: the picture stops soon after.
        let end = c.read(99 * 1920, t0 + Duration::from_millis(9000));
        assert!(end <= 99 * 40_000 + 90_000);
    }
    #[test]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn silent_playback_keeps_real_time_and_stops() {
        let f = std::env::temp_dir().join(format!("replay-player-{}.mp4", std::process::id()));
        let ok = replay_clip_core::tools::command("ffmpeg")
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .args([
                "testsrc2=size=320x180:rate=60:duration=3",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&f)
            .status()
            .unwrap();
        assert!(ok.success());
        // Two parts, 1.5 s together, one after the other.
        let cut = Cut {
            video: vec![[500, 1500], [2000, 2500]],
            ..Default::default()
        };
        let mut p = Player::start(&f, &cut, [320, 180], 30, || {}).unwrap();
        let (t, mut n) = (Instant::now(), 0);
        while !p.finished() && t.elapsed().as_secs() < 8 {
            n += p.frame().is_some() as u32;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!((35..=46).contains(&n), "{n} pictures");
        assert!((1300..4000).contains(&t.elapsed().as_millis()));
        drop(p);
        std::fs::remove_file(f).unwrap(); // no process still holds the clip
    }
}
