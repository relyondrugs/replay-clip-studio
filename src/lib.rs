use std::{collections::VecDeque, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    InvalidRange,
    Overlap,
    TooLarge,
    Empty,
}
#[derive(Debug, Clone)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub encoded: Arc<[u8]>,
}
pub struct Replay {
    chunks: VecDeque<Segment>,
    bytes: usize,
    limit: usize,
    length_ms: u64,
}

impl Replay {
    pub fn new(length_ms: u64, limit: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            bytes: 0,
            limit,
            length_ms,
        }
    }
    // Caller supplies independently decodable, monotonically timed segments.
    pub fn push(&mut self, chunk: Segment) -> Result<(), Rejected> {
        if chunk.end_ms <= chunk.start_ms || self.length_ms == 0 {
            return Err(Rejected::InvalidRange);
        }
        if self
            .chunks
            .back()
            .is_some_and(|last| chunk.start_ms < last.end_ms)
        {
            return Err(Rejected::Overlap);
        }
        if chunk.encoded.is_empty() {
            return Err(Rejected::Empty);
        }
        if chunk.encoded.len() > self.limit {
            return Err(Rejected::TooLarge);
        }
        let cutoff = chunk.end_ms.saturating_sub(self.length_ms);
        while self.chunks.front().is_some_and(|old| {
            old.end_ms <= cutoff || chunk.encoded.len() > self.limit - self.bytes
        }) {
            self.bytes -= self.chunks.pop_front().unwrap().encoded.len();
        }
        self.bytes += chunk.encoded.len();
        self.chunks.push_back(chunk);
        Ok(())
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn last_end_ms(&self) -> Option<u64> {
        self.chunks.back().map(|s| s.end_ms)
    }
    pub fn snapshot(&self, requested_ms: u64) -> Vec<Segment> {
        let Some(last) = self.chunks.back() else {
            return vec![];
        };
        if requested_ms == 0 {
            return vec![];
        }
        let cutoff = last.end_ms.saturating_sub(self.length_ms.min(requested_ms));
        // Keep the first partial segment whole so decoding can begin at its keyframe.
        // Stop at discontinuities rather than implying the replay spans a gap.
        let mut expected = last.end_ms;
        let mut found = Vec::new();
        for item in self.chunks.iter().rev() {
            if item.end_ms != expected || item.end_ms <= cutoff {
                break;
            }
            found.push(item.clone());
            expected = item.start_ms;
        }
        found.reverse();
        found
    }
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.bytes = 0;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn seg(s: u64, n: usize) -> Segment {
        Segment {
            start_ms: s,
            end_ms: s + 1000,
            encoded: vec![7; n].into(),
        }
    }
    #[test]
    fn enforces_time_and_memory() {
        let mut r = Replay::new(2000, 7);
        for s in [0, 1000, 2000] {
            r.push(seg(s, 3)).unwrap();
        }
        assert_eq!(r.snapshot(9000)[0].start_ms, 1000);
        r.push(seg(3000, 6)).unwrap();
        assert_eq!(r.bytes(), 6);
        assert!(matches!(r.push(seg(4000, 8)), Err(Rejected::TooLarge)));
        assert_eq!(r.snapshot(2000).len(), 1);
    }
    #[test]
    fn snapshots_hold_and_clear() {
        let mut r = Replay::new(30_000, 64);
        r.push(seg(0, 4)).unwrap();
        assert_eq!(r.push(seg(1, 4)), Err(Rejected::Overlap));
        let clip = r.snapshot(1000);
        r.clear();
        assert_eq!(r.bytes(), 0);
        assert!(r.snapshot(1000).is_empty());
        assert_eq!(clip[0].encoded.len(), 4);
    }
    #[test]
    fn gaps_and_empty() {
        let mut r = Replay::new(30_000, 64);
        assert!(r.snapshot(1000).is_empty());
        assert_eq!(r.push(seg(0, 0)), Err(Rejected::Empty));
        r.push(seg(0, 1)).unwrap();
        r.push(seg(3000, 1)).unwrap();
        assert_eq!(r.snapshot(3000).len(), 1);
        assert!(r.snapshot(0).is_empty());
    }
}
pub mod gallery;
pub mod game_finder;

#[cfg(windows)]
pub mod hotkey;

pub mod capture_state;

pub mod audio_route;

pub mod audio_tracks;

pub mod audio_mixer;

pub mod session_replay;

pub mod ts_segments;

#[cfg(windows)]
pub mod live_window;
pub mod replay_export;
#[cfg(windows)]
pub mod window_targets;

#[cfg(windows)]
mod raw_key;
#[cfg(windows)]
pub mod shortcut;
#[cfg(windows)]
pub mod pad;

#[cfg(windows)]
pub mod buffer_preview;

#[cfg(windows)]
pub mod audio_devices;
#[cfg(windows)]
pub mod clip_thumbnail;

#[cfg(windows)]
pub mod dwm_preview;

pub mod clip_inspect;

pub mod audio_replay;

#[cfg(windows)]
pub mod wasapi_capture;

pub mod audio_mux;

pub mod clip_edit;
#[cfg(windows)]
pub mod clip_layers;
pub mod clip_style;

#[cfg(windows)]
pub mod studio_preferences;

#[cfg(windows)]
pub mod audio_session;

#[cfg(feature = "desktop-ui")]
pub mod studio_theme;

#[cfg(windows)]
pub mod display_targets;

#[cfg(windows)]
pub mod clip_provenance;

#[cfg(windows)]
pub mod camera_targets;

#[cfg(windows)]
pub mod save_coordinator;

#[cfg(windows)]
pub mod replay_dispatch;

pub mod native_replay;

pub mod native_mux;

pub mod native_stream;

#[cfg(windows)]
pub mod native_save;

#[cfg(windows)]
pub mod window_identity;

#[cfg(windows)]
pub mod audio_plan;

#[cfg(windows)]
pub mod native_session;

#[cfg(windows)]
pub mod native_audio_binding;

#[cfg(windows)]
pub mod native_broker;

#[cfg(windows)]
pub mod native_runtime;

#[cfg(windows)]
pub mod native_av_runtime;

pub mod scene_plan;

pub mod scene_storage;

pub mod tools;
#[cfg(windows)]
pub mod trouble;
#[cfg(windows)]
pub mod updater;
#[cfg(any(test, feature = "package"))]
mod unlzma;

#[cfg(all(windows, feature = "desktop-ui"))]
pub mod compositor_runtime;
#[cfg(all(windows, feature = "desktop-ui"))]
pub use replay_desktop_shell as desktop_shell;
#[cfg(windows)]
pub mod hotkey_set;
