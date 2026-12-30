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

/// The heartbeat that says that the screen is at rest comes this soon (seconds)
/// after the frame with the change; a usual one a second after it.
const REST_WITHIN_S: f64 = 0.5;

/// How long (seconds) a client that says what changed in its frames is waited
/// for: its word (`media.frame.meta`) comes right behind the pixels.
pub const META_WAIT_S: f64 = 0.25;

/// A part of the picture that moves by itself (a spinner, a ticker, a small
/// video): so many changes since the model was asked, the last at most a second
/// ago, all within one area no bigger than this share of the picture. Fewer may
/// be an app that still draws, and a video that fills the window says nothing
/// about the rest.
const MOVING_CHANGES: usize = 3;
const MOVING_LATELY_S: f64 = 1.0;
/// (A ticker as wide as the window and one line high has it, or an animation of 200 x 200.)
const MOVING_SHARE: f64 = 0.04;
/// Pixels a change may reach past the area.
const MOVING_MARGIN: i64 = 8;

/// The area that moves by itself (`FrameRing::moving`), in frame pixels, and
/// the picture it was seen in.
#[derive(Debug, Clone, PartialEq)]
pub struct Moving {
    /// Left, top, right, bottom.
    area: [i64; 4],
    /// Width and height of its largest single change: a panel that opens in
    /// the area is no change of its own.
    most: [i64; 2],
    size: (u32, u32),
    region: Option<[f64; 4]>,
    windows: Option<u32>,
}

impl Moving {
    /// Everything that changed in `f` lies in the area, and is about as large as what changes there.
    fn holds(&self, f: &Frame) -> bool {
        let m = MOVING_MARGIN;
        f.changed
            && self.sees(f)
            && rect_of(f).is_some_and(|[l, t, r, b]| {
                l >= self.area[0] - m
                    && t >= self.area[1] - m
                    && r <= self.area[2] + m
                    && b <= self.area[3] + m
                    && r - l <= self.most[0] + 2 * m
                    && b - t <= self.most[1] + 2 * m
            })
    }

    /// The same view: no window came or went, nothing was resized.
    fn sees(&self, f: &Frame) -> bool {
        (self.size, self.region, self.windows) == ((f.width, f.height), f.region, f.windows)
    }
}

/// Where `f` changed: left, top, right, bottom.
fn rect_of(f: &Frame) -> Option<[i64; 4]> {
    match f.changed_rect.as_deref() {
        Some(&[x, y, w, h]) => Some([x, y, x.saturating_add(w), y.saturating_add(h)]),
        _ => None,
    }
}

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

    /// The screen changed after a line (`changed_after`) and has come to rest:
    /// the newest frame is one of which the client says that it shows the same
    /// picture (a heartbeat; `Looks::tells_rest`). `least`: only after a change
    /// of at least this share of the picture; 0: any.
    pub fn rest_after(&self, t: f64, client_t: Option<f64>, least: f64) -> bool {
        let share = |f: &Frame| {
            let [l, t, r, b] = rect_of(f).unwrap_or_default();
            (r - l) as f64 * (b - t) as f64 / (f.width as f64 * f.height as f64).max(1.0)
        };
        self.newest().is_some_and(|f| f.changed_rect.as_ref().is_some_and(Vec::is_empty))
            && self.frames.iter().any(|f| f.changed && shows_after(f, t, client_t) && (least <= 0.0 || share(f) >= least))
    }

    /// The seq of the frame whose elements are those of the picture in frame
    /// `seq`: the one before it when `seq` only says, with the same bytes, that
    /// the screen is at rest since. Any other frame, a usual heartbeat too,
    /// needs elements of its own: they may have changed since.
    pub fn elements_seq(&self, seq: u64) -> u64 {
        let pair = self.frames.iter().zip(self.frames.iter().skip(1)).find(|(_, b)| b.seq == seq);
        let Some((change, rest)) = pair else { return seq };
        let after = match (change.captured, rest.captured) {
            (Some(a), Some(b)) => b - a,
            _ => rest.t - change.t,
        };
        let same = rest.changed_rect.as_ref().is_some_and(Vec::is_empty) && change.jpeg == rest.jpeg;
        if same && change.changed && after < REST_WITHIN_S { change.seq } else { seq }
    }

    /// The part of the picture that has been moving by itself since `since`,
    /// when the model was asked: nobody has done anything since.
    pub fn moving(&self, since: f64, now: f64) -> Option<Moving> {
        let last = self.newest()?;
        let of = |area, most| Moving { area, most, size: (last.width, last.height), region: last.region, windows: last.windows };
        let changes: Vec<&Frame> = self.frames.iter().filter(|f| f.changed && f.t > since).collect();
        let lately = changes.last().is_some_and(|f| now - f.t <= MOVING_LATELY_S);
        if changes.len() < MOVING_CHANGES || !lately || !changes.iter().all(|f| of([0; 4], [0; 2]).sees(f)) {
            return None;
        }
        let rects: Vec<[i64; 4]> = changes.iter().map(|f| rect_of(f)).collect::<Option<_>>()?;
        let most = [0, 1].map(|i| rects.iter().map(|r| r[i + 2] - r[i]).max().unwrap_or(0));
        let all = rects.into_iter().reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])?;
        let share = (all[2] - all[0]) as f64 * (all[3] - all[1]) as f64;
        (share <= MOVING_SHARE * last.width as f64 * last.height as f64).then(|| of(all, most))
    }

    /// `last_differing_t` for what changed outside `moving`, once a line had an
    /// effect there. None: no such effect was seen (it may lie in that area, or
    /// still come), so nothing is left out.
    pub fn last_outside_t(&self, moving: &Moving, t: f64, client_t: Option<f64>) -> Option<f64> {
        let mut changes = self.frames.iter().filter(|f| f.changed && !moving.holds(f));
        if !changes.any(|f| shows_after(f, t, client_t)) {
            return None;
        }
        let mut pairs = self.frames.iter().zip(self.frames.iter().skip(1)).rev();
        pairs.find(|(a, b)| a.jpeg != b.jpeg && !moving.holds(b)).map(|(_, b)| b.t)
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

    /// A ring with frames at these times: their bytes, and what the client said changed.
    fn told(frames: &[(f64, &str, &[i64])]) -> FrameRing {
        let mut r = FrameRing::new(16);
        r.push(frame(1, 0.0, b"first", true));
        r.told(1, None);
        for (i, (t, jpeg, rect)) in frames.iter().enumerate() {
            let seq = i as u64 + 2;
            let differs = r.newest().unwrap().jpeg.as_slice() != jpeg.as_bytes();
            r.push(frame(seq, *t, jpeg.as_bytes(), differs));
            r.get_mut(seq).unwrap().changed_rect = Some(rect.to_vec());
            r.told(seq, Some(rect));
        }
        r
    }

    #[test]
    fn the_client_says_that_the_screen_is_at_rest_after_a_line() {
        let page: &[i64] = &[0, 0, 900, 600];
        let r = told(&[(1.0, "a", page), (1.2, "a", &[])]);
        assert!(r.rest_after(0.5, None, 0.0));
        assert!(!r.rest_after(1.1, None, 0.0), "the change was there before the line");
        // A caret in it is no change.
        assert!(told(&[(1.0, "a", page), (1.2, "caret", &[])]).rest_after(0.5, None, 0.0));
        // Nothing changed yet, or it changed again since.
        assert!(!told(&[(1.0, "caret", &[]), (1.2, "caret", &[])]).rest_after(0.5, None, 0.0));
        assert!(!told(&[(1.0, "a", page), (1.2, "a", &[]), (1.3, "b", page)]).rest_after(0.5, None, 0.0));
        let mut r = told(&[(1.0, "a", page), (1.2, "a", &[])]);
        r.push(frame(9, 1.3, b"b", true));
        assert!(!r.rest_after(0.5, None, 0.0), "nobody has said yet what the newest one shows");
        r.push(frame(10, 1.4, b"b", false));
        assert!(!r.rest_after(0.5, None, 0.0), "nor of this one");
    }

    /// After a line that may open something the highlight of its button is no
    /// effect yet; a page after it is.
    #[test]
    fn a_small_change_is_no_rest_when_a_large_one_may_follow() {
        let (button, page): (&[i64], &[i64]) = (&[600, 300, 80, 24], &[0, 0, 900, 600]);
        let small = [(1.0, "lit", button), (1.2, "lit", &[] as &[i64])];
        assert!(told(&small).rest_after(0.5, None, 0.0) && !told(&small).rest_after(0.5, None, 0.1));
        let r = told(&[small[0], small[1], (1.3, "page", page), (1.4, "tick", button), (1.6, "tick", &[])]);
        assert!(r.rest_after(0.5, None, 0.1));
        assert!(!r.rest_after(1.35, None, 0.1), "the page was there before the line");
        // It does not say how much changed.
        let mut r = told(&[(1.0, "a", page), (1.2, "a", &[])]);
        r.get_mut(2).unwrap().changed_rect = None;
        assert!(r.rest_after(0.5, None, 0.0) && !r.rest_after(0.5, None, 0.1));
    }

    #[test]
    fn only_the_frame_that_says_rest_borrows_the_elements_of_the_one_before() {
        let page: &[i64] = &[0, 0, 900, 600];
        let r = told(&[(1.0, "a", page), (1.2, "a", &[]), (2.2, "a", &[])]);
        assert_eq!([2, 3, 4, 99].map(|s| r.elements_seq(s)), [2, 2, 4, 99], "a usual heartbeat needs its own");
        assert_eq!(told(&[(1.0, "a", page), (2.0, "a", &[])]).elements_seq(3), 3, "a usual one right after the change");
        assert_eq!(told(&[(1.0, "a", page), (1.2, "one letter", &[])]).elements_seq(3), 3, "other pixels, too few to count");
        assert_eq!(told(&[(1.0, "a", page), (1.2, "a", &[]), (1.4, "a", &[])]).elements_seq(4), 4, "only the change lends them");
        // When it was captured decides, not when it came.
        let mut r = told(&[(1.0, "a", page), (1.2, "a", &[])]);
        (r.get_mut(2).unwrap().captured, r.get_mut(3).unwrap().captured) = (Some(5.0), Some(6.0));
        assert_eq!(r.elements_seq(3), 3);
    }

    #[test]
    fn an_area_that_moves_by_itself_is_known_and_bounded() {
        let spin: &[i64] = &[100, 100, 48, 48];
        let turns = [(1.0, "a", spin), (1.25, "b", spin), (1.5, "c", spin)];
        let r = told(&turns);
        let m = r.moving(0.5, 1.6).expect("a spinner");
        assert_eq!(m.area, [100, 100, 148, 148]);
        assert_eq!(r.moving(1.1, 1.6), None, "two changes may be an app that still draws");
        assert_eq!(r.moving(0.5, 2.6), None, "it stopped");
        // A dialog over it is no change of its own, nor is one inside the area of a ticker.
        let mut dialog = told(&[turns.as_slice(), &[(1.7, "d", &[300, 300, 90, 20]), (1.9, "e", &[95, 95, 58, 90])]].concat());
        assert_eq!(dialog.last_outside_t(&m, 1.6, None), Some(1.9));
        let tick: &[i64] = &[100, 100, 20, 20];
        let ticker = told(&[(1.0, "a", tick), (1.25, "b", &[280, 100, 20, 20]), (1.5, "c", tick)]).moving(0.5, 1.6).unwrap();
        dialog.get_mut(6).unwrap().changed_rect = Some(vec![100, 100, 200, 20]);
        assert_eq!(dialog.last_outside_t(&ticker, 1.6, None), Some(1.9));
        let falls = told(&[(1.0, "a", tick), (1.25, "b", &[100, 280, 20, 20]), (1.5, "c", tick)]).moving(0.5, 1.6).unwrap();
        dialog.get_mut(6).unwrap().changed_rect = Some(vec![100, 100, 20, 200]);
        assert_eq!(dialog.last_outside_t(&falls, 1.6, None), Some(1.9));
        // A panel of 400 x 300 is no spinner.
        let panel: &[i64] = &[300, 200, 400, 300];
        assert_eq!(told(&[(1.0, "a", panel), (1.25, "b", panel), (1.5, "c", panel)]).moving(0.5, 1.6), None);
        let video: &[i64] = &[0, 0, 1000, 600];
        assert_eq!(told(&[(1.0, "a", video), (1.25, "b", video), (1.5, "c", video)]).moving(0.5, 1.6), None);
        let far: &[i64] = &[1200, 650, 40, 40];
        assert_eq!(told(&[(1.0, "a", spin), (1.25, "b", far), (1.5, "c", spin)]).moving(0.5, 1.6), None);

        // A line at 1.6. What it did outside the area counts, and what moves in it since does not.
        let text: &[i64] = &[300, 300, 90, 20];
        let after = |more: &[(f64, &'static str, &'static [i64])]| {
            let mut all = turns.to_vec();
            all.extend(more);
            told(&all).last_outside_t(&m, 1.6, None)
        };
        const SPIN: &[i64] = &[100, 100, 48, 48];
        assert_eq!(after(&[(1.7, "d", SPIN), (1.8, "e", SPIN)]), None, "nothing seen of it yet");
        assert_eq!(after(&[(1.7, "d", &[300, 300, 90, 20]), (1.8, "e", SPIN), (1.9, "f", SPIN)]), Some(1.7));
        // One rect for both: what the line did is in it.
        assert_eq!(after(&[(1.7, "d", &[100, 100, 290, 220]), (1.8, "e", SPIN)]), Some(1.7));
        // A window came: it is another picture.
        let mut r = told(&[turns.as_slice(), &[(1.7, "d", text), (1.8, "e", spin)]].concat());
        r.get_mut(6).unwrap().windows = Some(2);
        assert_eq!(r.last_outside_t(&m, 1.6, None), Some(1.8));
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
