//! Replay data from a previous capture session cannot enter the new buffer.
use crate::{Rejected, Replay, Segment};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionId(u64);
#[derive(Debug, PartialEq, Eq)]
pub enum IngestError {
    StaleSession,
    InvalidSegment(Rejected),
}

pub struct SessionReplay {
    next: u64,
    active: Option<SessionId>,
    replay: Replay,
}
impl SessionReplay {
    pub fn new(length_ms: u64, limit: usize) -> Self {
        Self {
            next: 0,
            active: None,
            replay: Replay::new(length_ms, limit),
        }
    }
    pub fn begin(&mut self) -> Option<SessionId> {
        self.end();
        self.next = self.next.checked_add(1)?;
        let id = SessionId(self.next);
        self.active = Some(id);
        Some(id)
    }
    pub fn end(&mut self) {
        self.active = None;
        self.replay.clear();
    }
    pub fn push(&mut self, id: SessionId, segment: Segment) -> Result<(), IngestError> {
        if self.active != Some(id) {
            return Err(IngestError::StaleSession);
        }
        self.replay
            .push(segment)
            .map_err(IngestError::InvalidSegment)
    }
    pub fn snapshot(&self, id: SessionId, ms: u64) -> Result<Vec<Segment>, IngestError> {
        if self.active != Some(id) {
            return Err(IngestError::StaleSession);
        }
        Ok(self.replay.snapshot(ms))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn chunk(start_ms: u64, v: u8) -> Segment {
        Segment {
            start_ms,
            end_ms: start_ms + 1000,
            encoded: vec![v].into(),
        }
    }
    #[test]
    fn late_source_callback_never_mixes_into_new_session() {
        let mut x = SessionReplay::new(30_000, 100);
        let a = x.begin().unwrap();
        x.push(a, chunk(0, 1)).unwrap();
        let b = x.begin().unwrap();
        assert!(x.snapshot(b, 30_000).unwrap().is_empty());
        assert_eq!(x.push(a, chunk(1000, 1)), Err(IngestError::StaleSession));
        x.push(b, chunk(1000, 2)).unwrap();
        assert_eq!(x.snapshot(b, 30_000).unwrap()[0].encoded.as_ref(), [2]);
        assert!(matches!(
            x.snapshot(a, 30_000),
            Err(IngestError::StaleSession)
        ));
        x.end();
        assert_eq!(x.push(b, chunk(2000, 2)), Err(IngestError::StaleSession));
    }
}
