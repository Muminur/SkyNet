//! The newest screen frames of a session (`capture/ring.py`). Waiting for a
//! frame happens on the session's condition variable (`session.rs`).

use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Frame {
    pub seq: u64,
    pub jpeg: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    /// Session clock when it reached the brain.
    pub t: f64,
    pub changed: bool,
    pub display: u32,
    /// The client's timestamp in the media header.
    pub client_ts: f64,
    /// When the pixels were captured, client clock (media.frame.meta).
    pub captured: Option<f64>,
    /// [x, y, w, h] in global points for a cropped (Private mode) frame.
    pub region: Option<[f64; 4]>,
    /// [x, y, w, h] that changed since the last frame; [] none; None: not said.
    pub changed_rect: Option<Vec<i64>>,
    /// How many target windows the frame shows (Private mode).
    pub windows: Option<u32>,
}

#[derive(Debug, Default)]
pub struct FrameRing {
    frames: VecDeque<Frame>,
    cap: usize,
    /// The newest accepted seq.
    pub seq: u64,
    /// How many accepted frames differed from the one before.
    pub changes: u64,
}

impl FrameRing {
    pub fn new(cap: usize) -> FrameRing {
        FrameRing {
            frames: VecDeque::new(),
            cap: cap.max(1),
            seq: 0,
            changes: 0,
        }
    }

    pub fn push(&mut self, frame: Frame) {
        self.seq = frame.seq;
        if frame.changed {
            self.changes += 1;
        }
        self.frames.push_back(frame);
        while self.frames.len() > self.cap {
            self.frames.pop_front();
        }
    }

    pub fn newest(&self) -> Option<&Frame> {
        self.frames.back()
    }

    /// The newest `n`, oldest first.
    pub fn latest(&self, n: usize) -> Vec<Frame> {
        let skip = self.frames.len().saturating_sub(n);
        self.frames.iter().skip(skip).cloned().collect()
    }

    pub fn get_mut(&mut self, seq: u64) -> Option<&mut Frame> {
        self.frames.iter_mut().find(|f| f.seq == seq)
    }

    /// A changed frame that shows what happened after session time `t` (or,
    /// with the client's post time, one captured after it).
    pub fn changed_after(&self, t: f64, client_t: Option<f64>) -> Option<&Frame> {
        self.frames.iter().rev().find(|f| f.changed && shows_after(f, t, client_t))
    }

    /// Whether any frame, changed or not, shows the screen after `t` (the
    /// same cut as `changed_after`): the stream is alive, so a screen that
    /// did not change after a line really did not.
    pub fn seen_after(&self, t: f64, client_t: Option<f64>) -> bool {
        self.frames.iter().any(|f| shows_after(f, t, client_t))
    }
}

fn shows_after(f: &Frame, t: f64, client_t: Option<f64>) -> bool {
    f.t > t || matches!((client_t, f.captured), (Some(c), Some(cap)) if cap > c)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn frame(seq: u64, t: f64, jpeg: &[u8], changed: bool) -> Frame {
        Frame {
            seq,
            jpeg: Arc::new(jpeg.to_vec()),
            width: 1280,
            height: 720,
            t,
            changed,
            display: 1,
            client_ts: t,
            captured: None,
            region: None,
            changed_rect: None,
            windows: None,
        }
    }

    #[test]
    fn keeps_the_newest_and_counts_changes() {
        let mut r = FrameRing::new(2);
        r.push(frame(1, 0.1, b"a", true));
        r.push(frame(2, 0.2, b"a", false));
        r.push(frame(3, 0.3, b"b", true));
        assert_eq!(r.latest(5).iter().map(|f| f.seq).collect::<Vec<_>>(), [2, 3]);
        assert_eq!((r.seq, r.changes), (3, 2));
        assert_eq!(r.changed_after(0.25, None).map(|f| f.seq), Some(3));
        assert!(r.changed_after(0.3, None).is_none());
    }

    #[test]
    fn a_frame_that_changed_nothing_still_shows_the_screen_after_a_line() {
        let mut r = FrameRing::new(4);
        assert!(!r.seen_after(0.0, None), "no frame at all");
        r.push(frame(1, 0.1, b"a", true));
        r.push(frame(2, 0.2, b"a", false));
        // A heartbeat after the line counts, though it changed nothing.
        assert!(r.seen_after(0.15, None));
        assert!(r.changed_after(0.15, None).is_none());
        // Nothing arrived after it: the screen has not been seen since.
        assert!(!r.seen_after(0.2, None));
        // With the client's post time: a frame captured after it counts.
        let mut late = frame(3, 0.25, b"a", false);
        late.captured = Some(5.0);
        r.push(late);
        assert!(r.seen_after(9.0, Some(4.0)));
        assert!(!r.seen_after(9.0, Some(6.0)));
        assert!(!r.seen_after(9.0, None));
    }
}
