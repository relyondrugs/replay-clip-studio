//! One decoder shared between visible Library posters and explicit frame review.
//! No playback, mixer output, capture, or per-frame filesystem checks.
use super::ThumbKey;
use eframe::egui;
use replay_clip_core::{
    clip_style::{Look, Tone},
    clip_thumbnail::{SeekPreview, Thumbnail},
};
use std::{
    io,
    path::{Path, PathBuf},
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
    look: (Look, f32),
}
impl Cursor {
    /// Colours the still picture. Playback already comes with its look.
    pub fn tint(&mut self, look: Look, strength: f32) {
        if self.look != (look, strength) {
            self.look = (look, strength);
            self.paint();
        }
    }
    fn paint(&mut self) {
        let Some(s) = &self.still else { return };
        let mut px = s.rgba.clone();
        if let Some(t) = Tone::new(self.look.0, self.look.1) {
            t.paint(&mut px);
        }
        let img = egui::ColorImage::from_rgba_unmultiplied([s.width, s.height], &px);
        if let Some((_, t)) = &mut self.shown {
            t.set(img, egui::TextureOptions::LINEAR);
        }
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
        px: Vec<egui::Color32>,
    ) {
        let img = egui::ColorImage::new(size, px);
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
                let one = egui::ColorImage::from_rgba_unmultiplied([t.width, t.height], &t.rgba);
                let tex = ctx.load_texture("clip-still", one, egui::TextureOptions::LINEAR);
                self.shown = Some((at, tex));
                self.still = Some(t);
                if self.look.0 != Look::None {
                    self.paint();
                }
                self.error = None;
            }
            Err(e) => self.error = Some(format!("Could not read that frame: {e}")),
        }
    }
}
