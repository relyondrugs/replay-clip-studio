//! Plays the clip open in the Editor exactly as it would be saved: the kept parts of
//! the picture, and each track with its own parts and volume. Everything is released
//! as soon as playback stops.
use replay_clip_core::{
    clip_edit::{self, Cut},
    desktop_shell,
};
use std::{
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, sync_channel},
    },
    time::Instant,
};

pub(super) struct Player {
    fps: u64,
    end: u64,
    stop: Arc<AtomicBool>,
    heard: Option<Arc<AtomicU64>>,
    broken: Arc<AtomicBool>,
    frames: Receiver<Vec<u8>>,
    taken: u64,
    held: Option<Vec<u8>>,
    began: Option<Instant>,
    children: Vec<Child>,
    ended: Arc<AtomicBool>,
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
        let (tx, frames) = sync_channel(2);
        let done = ended.clone();
        std::thread::spawn(move || {
            loop {
                let mut px = vec![0; w * h * 4];
                if pipe.read_exact(&mut px).is_err() || tx.send(px).is_err() {
                    break;
                }
                wake();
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
            began: None,
            children: vec![child],
            ended,
        };
        if cut.lanes.is_empty() {
            return Ok(me);
        }
        let mut child = ffmpeg(clip, cut, None).spawn()?;
        let pipe = child.stdout.take().unwrap();
        me.children.push(child);
        let heard = Arc::new(AtomicU64::new(0));
        me.heard = Some(heard.clone());
        let (stop, broken) = (me.stop.clone(), me.broken.clone());
        std::thread::spawn(move || {
            if desktop_shell::play_pcm(pipe, &stop, &heard).is_err() {
                broken.store(true, Ordering::Release); // keep playing silently
            }
        });
        Ok(me)
    }
    pub fn silent_output(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }
    /// Milliseconds played, following the sound when there is any.
    pub fn at(&self) -> u64 {
        let ms = match &self.heard {
            Some(h) if !self.silent_output() => h.load(Ordering::Acquire) / 48,
            _ => self.began.map_or(0, |t| t.elapsed().as_millis() as u64),
        };
        ms.min(self.end)
    }
    /// The newest picture that is due, if it has not been taken yet.
    pub fn frame(&mut self) -> Option<Vec<u8>> {
        let mut due = None;
        loop {
            if self.held.is_none() {
                self.held = self.frames.try_recv().ok();
                if self.held.is_some() && self.began.is_none() {
                    self.began = Some(Instant::now());
                }
            }
            if self.held.is_none() || self.taken * 1000 / self.fps > self.at() {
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
