//! Capture intent is separate from rendering. Device commands still require a backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureState {
    has_source: bool,
    visible: bool,
    requested_preview: bool,
    armed: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Select,
    SourceLost,
    Visible(bool),
    Preview(bool),
    Arm,
    Stop,
    Close,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
    pub feed: bool,
    pub draw: bool,
    pub replay: bool,
}
impl CaptureState {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Select | Event::SourceLost => {
                self.has_source = event == Event::Select;
                self.requested_preview = false;
                self.armed = false;
            }
            Event::Visible(v) => self.visible = v,
            Event::Preview(p) => self.requested_preview = p && self.has_source && self.visible,
            Event::Arm => self.armed = self.has_source,
            Event::Stop => self.armed = false,
            Event::Close => {
                self.requested_preview = false;
                self.visible = false;
            }
        }
    }
    pub fn work(self) -> Work {
        let draw = self.has_source && self.visible && self.requested_preview;
        let replay = self.has_source && self.armed;
        Work {
            feed: draw || replay,
            draw,
            replay,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_preview_is_not_replay_and_never_starts_on_navigation() {
        let mut s = CaptureState::default();
        s.apply(Event::Visible(true));
        s.apply(Event::Select);
        assert_eq!(
            s.work(),
            Work {
                feed: false,
                draw: false,
                replay: false
            }
        );
        s.apply(Event::Preview(true));
        assert_eq!(
            s.work(),
            Work {
                feed: true,
                draw: true,
                replay: false
            }
        );
        s.apply(Event::Visible(false));
        assert_eq!(
            s.work(),
            Work {
                feed: false,
                draw: false,
                replay: false
            }
        );
    }
    #[test]
    fn hidden_replay_keeps_one_feed_until_stop_or_source_loss() {
        let mut s = CaptureState::default();
        for e in [
            Event::Select,
            Event::Visible(true),
            Event::Preview(true),
            Event::Arm,
            Event::Close,
        ] {
            s.apply(e);
        }
        assert_eq!(
            s.work(),
            Work {
                feed: true,
                draw: false,
                replay: true
            }
        );
        s.apply(Event::SourceLost);
        assert_eq!(
            s.work(),
            Work {
                feed: false,
                draw: false,
                replay: false
            }
        );
        s.apply(Event::Arm);
        assert!(!s.work().feed);
    }
}
