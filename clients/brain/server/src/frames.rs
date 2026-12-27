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

/// How long (seconds) a client that says what changed in its frames is waited
/// for: its word (`media.frame.meta`) comes right behind the pixels.
pub const META_WAIT_S: f64 = 0.25;

#[derive(Debug, Default)]
pub struct FrameRing {
    frames: VecDeque<Frame>,
    cap: usize,
    /// The newest accepted seq.
    pub seq: u64,
    /// How many accepted frames differed from the one before.
    pub changes: u64,
    /// The newest frame (seq and arrival), its bytes different, while the
    /// client has not said yet whether it is only a heartbeat (`told`).
    pending: Option<(u64, f64)>,
    /// This client sends the metadata of its frames.
    tells: bool,
}

impl FrameRing {
    pub fn new(cap: usize) -> FrameRing {
        FrameRing {
            frames: VecDeque::new(),
            cap: cap.max(1),
            seq: 0,
            changes: 0,
            pending: None,
            tells: false,
        }
    }

    /// `frame.changed`: its bytes differ from the frame before.
    pub fn push(&mut self, mut frame: Frame) {
        self.seq = frame.seq;
        self.count_pending();
        if frame.changed && self.tells {
            frame.changed = false;
            self.pending = Some((frame.seq, frame.t));
        } else if frame.changed {
            self.changes += 1;
        }
        self.frames.push_back(frame);
        while self.frames.len() > self.cap {
            self.frames.pop_front();
        }
    }

    /// The client's metadata of frame `seq` is in. An empty rect is a
    /// heartbeat, no screen change, though its JPEG bytes may differ (a caret
    /// under the client's threshold); without a rect the bytes decide.
    pub fn told(&mut self, seq: u64, changed_rect: Option<&[i64]>) {
        self.tells = true;
        if self.pending.is_some_and(|(s, _)| s == seq) {
            if changed_rect.is_some_and(<[i64]>::is_empty) {
                self.pending = None;
            } else {
                self.count_pending();
            }
        }
    }

    /// A frame whose metadata never came counts as its bytes say.
    pub fn overdue(&mut self, now: f64) {
        if self.pending.is_some_and(|(_, t)| now - t >= META_WAIT_S) {
            self.count_pending();
        }
    }

    /// The metadata of the newest frame may still be on its way.
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    fn count_pending(&mut self) {
        if let Some((seq, _)) = self.pending.take() {
            self.changes += 1;
            if let Some(f) = self.get_mut(seq) {
                f.changed = true;
            }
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

    /// Whether the bytes of any frame after `t` differ from the frame before
    /// it: also a change too small for the client to count (a caret). Enough
    /// to end the wait after a line, though it is no screen change.
    pub fn differs_after(&self, t: f64, client_t: Option<f64>) -> bool {
        self.frames.iter().zip(self.frames.iter().skip(1)).any(|(a, b)| shows_after(b, t, client_t) && a.jpeg != b.jpeg)
    }

    /// When the newest frame whose bytes differ from the frame before came,
    /// counted as a screen change or not.
    pub fn last_differing_t(&self) -> Option<f64> {
        let mut pairs = self.frames.iter().zip(self.frames.iter().skip(1)).rev();
        pairs.find(|(a, b)| a.jpeg != b.jpeg).map(|(_, b)| b.t)
    }

    /// Whether any frame, changed or not, shows the screen after `t` (the
    /// same cut as `changed_after`): the stream is alive, so a screen that
    /// did not change after a line really did not.
    pub fn seen_after(&self, t: f64, client_t: Option<f64>) -> bool {
        self.frames.iter().any(|f| shows_after(f, t, client_t))
    }
}

/// The frame shows the screen after session time `t`. When the client said
/// when it posted the input and when it captured the frame (one clock), that
/// decides (`ring.shows_after`): a frame captured before the input never
/// counts, however late it arrives.
fn shows_after(f: &Frame, t: f64, client_t: Option<f64>) -> bool {
    match (client_t, f.captured) {
        (Some(c), Some(cap)) => cap > c,
        _ => f.t > t,
    }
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
    fn a_heartbeat_with_other_bytes_is_no_change_but_differs() {
        let mut r = FrameRing::new(8);
        r.push(frame(1, 0.1, b"a", true));
        assert_eq!(r.changes, 1, "a client that has not said anything is judged by the bytes");
        r.told(1, None);
        r.push(frame(2, 0.2, b"b", true));
        assert_eq!(r.changes, 1, "not before the client said what changed");
        assert!(r.changed_after(0.1, None).is_none());
        r.told(2, Some(&[]));
        assert_eq!(r.changes, 1);
        assert!(r.changed_after(0.1, None).is_none() && r.differs_after(0.1, None));
        r.push(frame(3, 0.3, b"b", false));
        r.told(3, Some(&[]));
        assert!(!r.differs_after(0.2, None), "the same bytes");
        r.push(frame(4, 0.4, b"c", true));
        r.told(4, Some(&[0, 0, 9, 9]));
        assert_eq!(r.changes, 2);
        assert_eq!(r.changed_after(0.3, None).map(|f| f.seq), Some(4));
        // It cannot tell what changed: the bytes decide.
        r.push(frame(5, 0.5, b"d", true));
        r.told(5, None);
        assert_eq!(r.changes, 3);
        // It said nothing at all: the next frame settles it, or a short while does.
        r.push(frame(6, 0.6, b"e", true));
        r.push(frame(7, 0.7, b"f", true));
        assert_eq!(r.changes, 4);
        r.overdue(0.75);
        assert_eq!(r.changes, 4);
        r.overdue(0.7 + META_WAIT_S);
        assert_eq!(r.changes, 5);
        assert_eq!(r.changed_after(0.6, None).map(|f| f.seq), Some(7));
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
        assert!(!r.seen_after(0.22, Some(6.0)), "it came after the line but was captured before it");
    }
}
