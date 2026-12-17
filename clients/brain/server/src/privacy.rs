//! Frame privacy guard for tests and benchmarks against one target app
//! (`privacy.py`).
//!
//! In Private mode the client must send only the target app's windows at
//! their screen positions, everything else black. `lit_outside` measures how
//! much of a frame is lit outside a box around the app, so a run can refuse
//! to continue when capture is not limited to the target. A heuristic check
//! on observed frames, not proof: the enforcement is the client's window
//! mask. `FrameGuard` is the per-frame check a session can carry
//! (`Session::set_frame_guard`); with none set nothing changes.

use std::collections::HashMap;
use std::time::Instant;

use crate::image::decode;

/// Gray level above which a pixel counts as content.
pub const LIT: u8 = 24;
pub const MAX_LIT_OUTSIDE: f64 = 0.02;

/// Pixels of `gray` (w x h) not covered by `keep_out`, and how many of them
/// are lit. `keep_out(x, y)`: inside a kept-out area.
fn count(gray: &[u8], w: u32, h: u32, keep_out: impl Fn(i64, i64) -> bool) -> (u64, u64) {
    let (mut outside, mut lit) = (0u64, 0u64);
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            if keep_out(x, y) {
                continue;
            }
            outside += 1;
            if gray[(y * w as i64 + x) as usize] > LIT {
                lit += 1;
            }
        }
    }
    (outside, lit)
}

/// `lit_outside`: share of lit pixels outside `bbox` (x0, y0, x1, y1,
/// inclusive) in frame pixels.
pub fn lit_outside(jpeg: &[u8], bbox: (i64, i64, i64, i64)) -> Result<f64, String> {
    let img = decode(jpeg)?;
    let g = img.gray();
    let (x0, y0, x1, y1) = bbox;
    let (_, lit) = count(&g, img.width, img.height, |x, y| x >= x0 && x <= x1 && y >= y0 && y <= y1);
    let (w, h) = (img.width as i64, img.height as i64);
    let inside = (x1.min(w - 1) - x0.max(0) + 1).max(0) * (y1.min(h - 1) - y0.max(0) + 1).max(0);
    Ok(lit as f64 / (w * h - inside).max(1) as f64)
}

/// `box_around`: a box around element rects (x, y, w, h) plus margins for
/// window chrome.
pub fn box_around(points: &[(i64, i64, i64, i64)], margin_x: i64, margin_y: i64) -> (i64, i64, i64, i64) {
    (
        points.iter().map(|p| p.0).min().unwrap_or(0) - margin_x,
        points.iter().map(|p| p.1).min().unwrap_or(0) - margin_y,
        points.iter().map(|p| p.0 + p.2).max().unwrap_or(0) + margin_x,
        points.iter().map(|p| p.1 + p.3).max().unwrap_or(0) + margin_y,
    )
}

fn outside_rects(gray: &[u8], w: u32, h: u32, rects: &[[i64; 4]], pad: i64) -> f64 {
    let (outside, lit) = count(gray, w, h, |x, y| {
        rects.iter().any(|&[rx, ry, rw, rh]| x >= rx - pad && x <= rx + rw + pad && y >= ry - pad && y <= ry + rh + pad)
    });
    lit as f64 / outside.max(1) as f64
}

/// `lit_outside_rects`: share of lit pixels outside the union of window
/// rects [x, y, w, h], each grown by `pad` px for JPEG bleed at the edge.
pub fn lit_outside_rects(jpeg: &[u8], rects: &[[i64; 4]], pad: i64) -> Result<f64, String> {
    let img = decode(jpeg)?;
    Ok(outside_rects(&img.gray(), img.width, img.height, rects, pad))
}

/// `check`: an error when the frame shows content outside the target app.
pub fn check(jpeg: &[u8], bbox: (i64, i64, i64, i64), limit: f64) -> Result<(), String> {
    let frac = lit_outside(jpeg, bbox)?;
    if frac > limit {
        return Err(format!(
            "frame shows content outside the target app ({:.1}% lit); refusing to continue",
            frac * 100.0
        ));
    }
    Ok(())
}

fn usable(rects: &[[i64; 4]]) -> Vec<[i64; 4]> {
    rects.iter().copied().filter(|r| r[2] > 0 && r[3] > 0).collect()
}

/// `FrameGuard`: a frame passes only when it shows nothing lit outside the
/// target's window rects, which the client's AX answer gives in the pixels
/// of one frame size. Rects are kept per frame size; a frame of a size not
/// learned yet is held back (dropped, `unknown` set so the session can ask
/// again); held frames for more than `max_held_s` in a row trip the guard.
/// A frame that fails the check against known rects trips it: it and every
/// later frame are refused. Fails closed: no rects means nothing passes.
#[derive(Debug, Clone)]
pub struct FrameGuard {
    pub by_size: HashMap<(u32, u32), Vec<[i64; 4]>>,
    pub unknown: Option<(u32, u32)>,
    /// Rects valid for every size (tests).
    pub any_size: Vec<[i64; 4]>,
    pub limit: f64,
    pub passed: u32,
    pub blocked: u32,
    pub held: u32,
    pub held_since: Option<Instant>,
    pub max_held_s: f64,
    pub tripped: Option<String>,
    pub worst: f64,
    /// (w, h, lit outside, passed), the first 64 frames.
    pub log: Vec<(u32, u32, f64, bool)>,
}

impl FrameGuard {
    /// `size` None: `rects` hold for every frame size.
    pub fn new(rects: &[[i64; 4]], size: Option<(u32, u32)>, limit: f64) -> FrameGuard {
        let mut g = FrameGuard {
            by_size: HashMap::new(),
            unknown: None,
            any_size: if size.is_none() { usable(rects) } else { vec![] },
            limit,
            passed: 0,
            blocked: 0,
            held: 0,
            held_since: None,
            max_held_s: 2.0,
            tripped: None,
            worst: 0.0,
            log: vec![],
        };
        if let Some(s) = size {
            g.learn(s, rects);
        }
        g
    }

    /// Trip if the current run of held frames is older than the limit, even
    /// when no new frame has arrived to notice it.
    pub fn held_too_long(&mut self) -> bool {
        if self.tripped.is_none()
            && let Some(since) = self.held_since
            && since.elapsed().as_secs_f64() > self.max_held_s
        {
            self.tripped = Some(format!("frames held (unknown size) for over {} s", self.max_held_s));
        }
        self.tripped.is_some()
    }

    pub fn learn(&mut self, size: (u32, u32), rects: &[[i64; 4]]) {
        let r = usable(rects);
        if !r.is_empty() {
            self.by_size.insert(size, r);
            if self.unknown == Some(size) {
                self.unknown = None;
            }
        }
    }

    /// Whether this frame may be used. Undecodable frames never pass.
    pub fn check(&mut self, jpeg: &[u8]) -> bool {
        if self.tripped.is_some() {
            self.blocked += 1;
            return false;
        }
        let Ok(img) = decode(jpeg) else {
            self.blocked += 1;
            self.tripped = Some("a frame could not be decoded".into());
            return false;
        };
        let size = (img.width, img.height);
        let rects = self.by_size.get(&size).cloned().unwrap_or_else(|| self.any_size.clone());
        let frac = if rects.is_empty() { 1.0 } else { outside_rects(&img.gray(), img.width, img.height, &rects, 6) };
        let ok = !rects.is_empty() && frac <= self.limit;
        if self.log.len() < 64 {
            self.log.push((size.0, size.1, (frac * 10_000.0).round() / 10_000.0, ok));
        }
        if rects.is_empty() {
            self.unknown = Some(size);
            self.held += 1;
            match self.held_since {
                None => self.held_since = Some(Instant::now()),
                Some(since) if since.elapsed().as_secs_f64() > self.max_held_s => {
                    self.tripped = Some(format!(
                        "frames held (unknown size {}x{}) for over {} s",
                        size.0, size.1, self.max_held_s
                    ));
                }
                Some(_) => {}
            }
            return false;
        }
        self.held_since = None;
        self.worst = self.worst.max(frac);
        if ok {
            self.passed += 1;
        } else {
            self.blocked += 1;
            self.tripped = Some(format!(
                "{}x{} frame {:.2}% lit outside the target's windows",
                size.0,
                size.1,
                frac * 100.0
            ));
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Rgb, encode};

    /// A black frame with a white window at (x, y, w, h), and one lit stray box.
    fn frame(w: u32, h: u32, win: [u32; 4], stray: Option<[u32; 4]>) -> Vec<u8> {
        let mut data = vec![0u8; (w * h * 3) as usize];
        for r in std::iter::once(win).chain(stray) {
            for y in r[1]..r[1] + r[3] {
                for x in r[0]..r[0] + r[2] {
                    let i = ((y * w + x) * 3) as usize;
                    data[i..i + 3].copy_from_slice(&[230, 230, 230]);
                }
            }
        }
        encode(&Rgb { width: w, height: h, data }, 90)
    }

    #[test]
    fn lit_outside_a_box() {
        let clean = frame(200, 100, [40, 20, 80, 50], None);
        assert!(lit_outside(&clean, (34, 14, 126, 76)).unwrap() < 0.001);
        let leaky = frame(200, 100, [40, 20, 80, 50], Some([150, 70, 40, 20]));
        let f = lit_outside(&leaky, (34, 14, 126, 76)).unwrap();
        assert!(f > 0.05, "{f}");
        assert!(check(&clean, (34, 14, 126, 76), MAX_LIT_OUTSIDE).is_ok());
        assert!(check(&leaky, (34, 14, 126, 76), MAX_LIT_OUTSIDE).unwrap_err().contains("refusing to continue"));
        assert_eq!(box_around(&[(10, 10, 5, 5), (40, 30, 10, 10)], 60, 80), (-50, -70, 110, 120));
    }

    #[test]
    fn the_frame_guard_holds_unknown_sizes_and_trips_on_light_outside() {
        let clean = frame(200, 100, [40, 20, 80, 50], None);
        let leaky = frame(200, 100, [40, 20, 80, 50], Some([150, 70, 40, 20]));
        let mut g = FrameGuard::new(&[], None, 0.005);
        assert!(!g.check(&clean), "no rects: nothing passes");
        assert_eq!((g.unknown, g.held), (Some((200, 100)), 1));
        g.learn((200, 100), &[[40, 20, 80, 50]]);
        assert_eq!(g.unknown, None);
        assert!(g.check(&clean) && g.passed == 1);
        assert!(lit_outside_rects(&leaky, &[[40, 20, 80, 50]], 6).unwrap() > 0.005);
        assert!(!g.check(&leaky));
        assert!(g.tripped.as_deref().unwrap().contains("lit outside the target's windows"));
        assert!(!g.check(&clean), "tripped: every later frame is refused");
        assert_eq!(g.blocked, 2);
        let mut held = FrameGuard::new(&[], None, 0.005);
        held.max_held_s = 0.0;
        held.check(&clean);
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(held.held_too_long());
        assert!(!FrameGuard::new(&[[0, 0, 10, 10]], None, 0.005).check(b"not a jpeg"));
    }
}
