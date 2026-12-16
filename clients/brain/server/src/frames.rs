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
        self.frames.iter().rev().find(|f| {
            f.changed && (f.t > t || matches!((client_t, f.captured), (Some(c), Some(cap)) if cap > c))
        })
    }
}

#[cfg(test)]
mod tests {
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
}
