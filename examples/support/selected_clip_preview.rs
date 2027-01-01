//! One decoder shared between visible Library posters and explicit frame review.
//! No playback, mixer output, capture, or per-frame filesystem checks.
use super::ThumbKey;
use eframe::egui;
use replay_clip_core::{
    clip_edit,
    clip_layers::{self, Moved, Parts},
    clip_style::{Look, Tone},
    clip_thumbnail::{SeekPreview, Thumbnail},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, mpsc::Receiver},
};

pub(super) enum Purpose {
    Poster(ThumbKey),
    Frame {
        path: PathBuf,
        at: u64,
    },
    /// A small picture from inside a clip, under the pointer in the Library.
    Peek {
        path: PathBuf,
        at: u64,
    },
}
#[derive(Default)]
pub(super) struct Deck {
    worker: SeekPreview,
    pending: Option<(u64, Purpose)>,
}
impl Deck {
    pub fn idle(&self) -> bool {
        self.pending.is_none()
    }
    pub fn cancel(&mut self) {
        if self.pending.take().is_some() {
            self.worker.cancel();
        }
    }
    pub fn poster(&mut self, key: ThumbKey, ctx: &egui::Context) -> io::Result<()> {
        let ctx = ctx.clone();
        let id = self
            .worker
            .request_thumbnail(&key.path, move || ctx.request_repaint())?;
        self.pending = Some((id, Purpose::Poster(key)));
        Ok(())
    }
    fn same(&self, p: &Path, ms: u64) -> bool {
        matches!(&self.pending,Some((_,Purpose::Frame{path,at})) if path==p && *at==ms)
    }
    fn seek(
        &mut self,
        path: &Path,
        ms: u64,
        duration: u64,
        size: [usize; 2],
        ctx: &egui::Context,
    ) -> io::Result<()> {
        let at = ms.min(duration.saturating_sub(1));
        self.cancel();
        let ctx = ctx.clone();
        let id = self
            .worker
            .request_sized(path, at, duration, (size[0], size[1]), move || {
                ctx.request_repaint()
            })?;
        let path = path.to_owned();
        self.pending = Some((id, Purpose::Frame { path, at }));
        Ok(())
    }
    pub fn peek(&mut self, path: &Path, at: u64, duration: u64, ctx: &egui::Context) {
        self.cancel();
        let ctx = ctx.clone();
        let id = self
            .worker
            .request(path, at, duration, move || ctx.request_repaint());
        if let Ok(id) = id {
            let path = path.to_owned();
            self.pending = Some((id, Purpose::Peek { path, at }));
        }
    }
    pub fn take(&mut self) -> Option<(Purpose, io::Result<Thumbnail>)> {
        let expected = self.pending.as_ref()?.0;
        let (id, result) = self.worker.try_take()?;
        if expected != id {
            return None;
        }
        Some((self.pending.take()?.1, result))
    }
}
pub(super) fn texture(ctx: &egui::Context, t: Thumbnail) -> egui::TextureHandle {
    ctx.load_texture(
        "saved-clip-still",
        egui::ColorImage::from_rgba_unmultiplied([t.width, t.height], &t.rgba),
        egui::TextureOptions::LINEAR,
    )
}
/// The picture shown in the Editor and the position it belongs to.
#[derive(Default)]
pub(super) struct Cursor {
    at: u64,
    shown: Option<(u64, egui::TextureHandle)>,
    asked: Option<(u64, [usize; 2])>,
    pub error: Option<String>,
    /// The still before its look, so a look can change without reading it again.
    still: Option<Thumbnail>,
    still_at: u64,
    look: (Look, f32),
    /// What was moved, and the still of the second video for the same position.
    over: (Option<Arc<Parts>>, Vec<Moved>),
    second: Option<(Spot, Option<Vec<u8>>)>,
    fetch: Option<Receiver<(Spot, Option<Vec<u8>>)>>,
    /// Only the moved sources, each where it is in the second video.
    sheet: Option<egui::TextureHandle>,
}
type Spot = (u64, [usize; 2]);
fn put(
    ctx: &egui::Context,
    tex: &mut Option<egui::TextureHandle>,
    name: &str,
    img: egui::ColorImage,
) {
    match tex {
        Some(t) if t.size() == img.size => t.set(img, egui::TextureOptions::LINEAR),
        t => *t = Some(ctx.load_texture(name, img, egui::TextureOptions::LINEAR)),
    }
}
impl Cursor {
    /// Colours the still picture. Playback already comes with its look.
    pub fn tint(&mut self, ctx: &egui::Context, look: Look, strength: f32) {
        if self.look != (look, strength) {
            self.look = (look, strength);
            self.paint(ctx);
        }
    }
    pub fn rearrange(&mut self, ctx: &egui::Context, parts: Option<&Arc<Parts>>, moved: &[Moved]) {
        let same = match (&self.over.0, parts) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same || self.over.1 != moved {
            self.over = (parts.cloned(), moved.to_vec());
            self.paint(ctx);
        }
    }
    /// The moved sources, for drawing on top.
    pub fn sheet(&self) -> Option<&egui::TextureHandle> {
        self.sheet.as_ref().filter(|_| !self.over.1.is_empty())
    }
    fn spot(&self) -> Option<Spot> {
        let s = self.still.as_ref()?;
        Some((self.still_at, [s.width, s.height]))
    }
    /// Gets the second video's picture for the still, one at a time and off this thread.
    pub fn get_second(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.fetch {
            match rx.try_recv() {
                Ok(got) => {
                    self.fetch = None;
                    let here = self.spot() == Some(got.0);
                    self.second = Some(got);
                    if here {
                        self.paint(ctx);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => self.fetch = None,
            }
        }
        let (Some(spot), Some(parts)) = (self.spot(), self.over.0.clone()) else { return };
        if self.second.as_ref().is_some_and(|s| s.0 == spot) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.fetch = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let px = clip_edit::second_still(&parts, spot.0, spot.1).ok();
            let _ = tx.send((spot, px));
            ctx.request_repaint();
        });
    }
    fn paint(&mut self, ctx: &egui::Context) {
        let Some(spot) = self.spot() else { return };
        let moved = self.over.0.is_some() && !self.over.1.is_empty();
        let second = self.second.as_ref().filter(|s| s.0 == spot);
        if moved && second.is_none() {
            return; // the old picture stays until both are there
        }
        let s = self.still.as_ref().unwrap();
        let (size, mut px) = ([s.width, s.height], s.rgba.clone());
        let tone = Tone::new(self.look.0, self.look.1);
        match (&self.over.0, second.and_then(|s| s.1.as_ref())) {
            (Some(p), Some(second)) if moved => {
                // The still is the first picture at or after its position.
                let layers = p.at_us(spot.0 * 1000 + 8_000);
                let over = clip_layers::compose(
                    &mut px, second, size, p, layers, &self.over.1, tone.as_ref(), false,
                );
                let img = egui::ColorImage::from_rgba_premultiplied(size, &over);
                put(ctx, &mut self.sheet, "clip-moved", img);
            }
            _ => {
                self.sheet = None;
                if let Some(t) = tone {
                    t.paint(&mut px);
                }
            }
        }
        let mut tex = self.shown.take().map(|s| s.1);
        let img = egui::ColorImage::from_rgba_unmultiplied(size, &px);
        put(ctx, &mut tex, "clip-still", img);
        self.shown = tex.map(|t| (spot.0, t));
    }
    pub fn at(&self) -> u64 {
        self.at
    }
    pub fn move_to(&mut self, at: u64) {
        self.at = at;
    }
    pub fn picture(&self) -> Option<&egui::TextureHandle> {
        self.shown.as_ref().map(|(_, t)| t)
    }
    /// One picture from playback; reuses the same texture.
    pub fn play_frame(
        &mut self,
        ctx: &egui::Context,
        at: u64,
        size: [usize; 2],
        shot: super::clip_player::Shot,
    ) {
        let img = egui::ColorImage::new(size, shot.main);
        match shot.moved {
            Some(m) => put(ctx, &mut self.sheet, "clip-moved", egui::ColorImage::new(size, m)),
            None => self.sheet = None,
        }
        self.second = None;
        self.error = None;
        self.asked = None;
        self.still = None;
        match &mut self.shown {
            Some((t, tex)) if tex.size() == size => {
                *t = at;
                tex.set(img, egui::TextureOptions::LINEAR);
            }
            s => {
                let t = ctx.load_texture("clip-playback", img, egui::TextureOptions::LINEAR);
                *s = Some((at, t));
            }
        }
    }
    /// Asks for the picture at the current position. Newest wins, and nothing is
    /// asked twice, so this can be called on every redraw while paused.
    pub fn show_here(
        &mut self,
        ctx: &egui::Context,
        deck: &mut Deck,
        path: &Path,
        duration: u64,
        size: [usize; 2],
    ) {
        let at = self.at.min(duration.saturating_sub(1));
        if duration == 0 || deck.same(path, at) || self.asked == Some((at, size)) {
            return;
        }
        // One picture at a time while dragging; the last position always follows.
        if !deck.idle() && self.asked.is_some() && ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        self.asked = Some((at, size));
        self.error = deck
            .seek(path, at, duration, size, ctx)
            .err()
            .map(|e| format!("Could not read that frame: {e}"));
    }
    pub fn accept(&mut self, ctx: &egui::Context, at: u64, result: io::Result<Thumbnail>) {
        match result {
            Ok(t) => {
                (self.still, self.still_at) = (Some(t), at);
                self.paint(ctx);
                self.error = None;
            }
            Err(e) => self.error = Some(format!("Could not read that frame: {e}")),
        }
    }
}
