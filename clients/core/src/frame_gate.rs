//! Cheap change detection for screen frames, ported from the macOS client
//! (`FrameGate.swift`): a dense 256 x 160 luma sample grid per frame (one
//! point every ~5 px of a 1280 px frame); a frame counts as changed when any
//! point moves by more than `threshold`. Returns the changed region in frame
//! pixels. Pure, tested on any OS.
//!
//! The session sends a frame when the gate reports a change, and otherwise
//! only as a heartbeat (an empty `changed_rect`): an unchanged screen is not
//! sent again and again.

/// Sample grid columns and rows.
pub const COLS: usize = 256;
pub const ROWS: usize = 160;

/// The default threshold (luma steps, 0..255), as on macOS.
pub const THRESHOLD: i32 = 6;

#[derive(Debug, Clone)]
pub struct FrameGate {
    pub threshold: i32,
    last: Option<Vec<u8>>,
}

impl Default for FrameGate {
    fn default() -> Self {
        FrameGate::new(THRESHOLD)
    }
}

impl FrameGate {
    pub fn new(threshold: i32) -> Self {
        FrameGate { threshold, last: None }
    }

    /// The baseline grid changes are measured against.
    pub fn last(&self) -> Option<&[u8]> {
        self.last.as_deref()
    }

    /// Sample a luma grid from 32-bit BGRA pixels, `bytes_per_row` apart.
    /// Points sit at cell centers, so a cell's point is not always its
    /// first pixel. An image too small for its size gives an empty grid.
    pub fn grid(bytes: &[u8], width: usize, height: usize, bytes_per_row: usize) -> Vec<u8> {
        if width == 0 || height == 0 || bytes_per_row < width * 4 || bytes.len() < bytes_per_row * (height - 1) + width * 4 {
            return Vec::new();
        }
        let mut out = vec![0u8; COLS * ROWS];
        let xs: Vec<usize> = (0..COLS).map(|c| (width - 1).min((c * width + width / 2) / COLS) * 4).collect();
        for r in 0..ROWS {
            let row = (height - 1).min((r * height + height / 2) / ROWS) * bytes_per_row;
            for (c, &o) in xs.iter().enumerate() {
                let p = &bytes[row + o..row + o + 3];
                out[r * COLS + c] = ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8;
            }
        }
        out
    }

    /// Feed a grid; None when unchanged, else the changed rect `[x, y, w, h]`
    /// in a `width` x `height` frame. The first grid (or one of another
    /// size) is the whole frame.
    pub fn feed(&mut self, grid: &[u8], width: u32, height: u32) -> Option<[i64; 4]> {
        let Some(prev) = self.last.as_ref().filter(|p| p.len() == grid.len()) else {
            self.last = Some(grid.to_vec());
            return Some([0, 0, width as i64, height as i64]);
        };
        let (mut min_c, mut min_r, mut max_c, mut max_r) = (usize::MAX, usize::MAX, None::<usize>, 0usize);
        for (i, (&now, &was)) in grid.iter().zip(prev.iter()).enumerate() {
            if (now as i32 - was as i32).abs() > self.threshold {
                let (r, c) = (i / COLS, i % COLS);
                min_c = min_c.min(c);
                max_c = Some(max_c.map_or(c, |m| m.max(c)));
                min_r = min_r.min(r);
                max_r = max_r.max(r);
            }
        }
        let max_c = max_c?;
        // Keep the baseline until a change is reported so successive small
        // updates can accumulate instead of disappearing into heartbeats.
        self.last = Some(grid.to_vec());
        let cw = width as f64 / COLS as f64;
        let rh = height as f64 / ROWS as f64;
        let x = (min_c as f64 * cw) as i64;
        let y = (min_r as f64 * rh) as i64;
        Some([
            x,
            y,
            ((max_c + 1) as f64 * cw) as i64 - x,
            ((max_r + 1) as f64 * rh) as i64 - y,
        ])
    }

    /// Take `grid` as the baseline inside `rects`, in the coordinates of
    /// `region`, the area the frame shows: what is different there now is no
    /// change ([`crate::backend::Look::sight`]). Everything else is still
    /// measured against the baseline it had.
    pub fn overlook(&mut self, grid: &[u8], region: [f64; 4], rects: &[[f64; 4]]) {
        let Some(last) = self.last.as_mut().filter(|l| l.len() == grid.len() && l.len() == COLS * ROWS) else {
            return;
        };
        // The cells a span touches, its edges included.
        let cells = |at: f64, len: f64, all: f64, n: usize| {
            let cell = |v: f64| (v / all * n as f64).clamp(0.0, n as f64);
            cell(at).floor() as usize..cell(at + len).ceil() as usize
        };
        for r in rects {
            for row in cells(r[1] - region[1], r[3], region[3], ROWS) {
                for col in cells(r[0] - region[0], r[2], region[2], COLS) {
                    last[row * COLS + col] = grid[row * COLS + col];
                }
            }
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // FrameGateDriftTests.swift
    #[test]
    fn reports_gradual_changes_against_the_last_changed_frame() {
        let mut gate = FrameGate::new(6);
        let mut grid = vec![80u8; COLS * ROWS];
        let changed_cell = 10 * COLS + 9;
        assert_eq!(gate.feed(&grid, 1280, 800), Some([0, 0, 1280, 800]));

        grid[changed_cell] = 84;
        assert_eq!(gate.feed(&grid, 1280, 800), None);
        grid[changed_cell] = 88;
        assert_eq!(gate.feed(&grid, 1280, 800), Some([45, 50, 5, 5]));
        assert_eq!(gate.feed(&grid, 1280, 800), None);
    }

    #[test]
    fn what_is_overlooked_is_no_change_and_the_rest_still_is() {
        let mut gate = FrameGate::new(6);
        let was = vec![80u8; COLS * ROWS];
        let _ = gate.feed(&was, 1280, 800);
        // The left half of a 1280 x 800 area at (100, 200) went black.
        let region = [100.0, 200.0, 1280.0, 800.0];
        let mut now = was.clone();
        for row in now.chunks_exact_mut(COLS) {
            row[..COLS / 2].fill(0);
        }
        let left = [100.0, 200.0, 640.0, 800.0];
        gate.overlook(&now, region, &[left]);
        assert_eq!(gate.feed(&now, 1280, 800), None);
        // A change beside it at the same time is one.
        let mut both = was.clone();
        both[10 * COLS + 200] = 200;
        gate.overlook(&both, region, &[left]);
        assert_eq!(gate.feed(&both, 1280, 800), Some([1000, 50, 5, 5]));
        // Nothing to compare with yet, and a rect outside the area: no panic.
        let mut fresh = FrameGate::default();
        fresh.overlook(&was, region, &[left]);
        assert_eq!(fresh.last(), None);
        gate.overlook(&was, region, &[[-500.0, 0.0, 100.0, 100.0], [5000.0, 5000.0, 10.0, 10.0]]);
        assert_eq!(gate.last(), Some(&both[..]));
    }

    fn paint(pixels: &mut [u8], w: usize, xs: std::ops::Range<usize>, ys: std::ops::Range<usize>, v: u8) {
        for y in ys {
            for x in xs.clone() {
                let o = (y * w + x) * 4;
                pixels[o..o + 3].copy_from_slice(&[v, v, v]);
            }
        }
    }

    // ClientTests.swift: frameGate
    #[test]
    fn the_first_frame_is_all_then_only_changes_count() {
        let mut gate = FrameGate::default();
        let (w, h) = (64, 40);
        let mut pixels = vec![128u8; w * h * 4];
        let grid = |p: &[u8]| FrameGate::grid(p, w, h, w * 4);
        assert_eq!(gate.feed(&grid(&pixels), 1280, 800), Some([0, 0, 1280, 800]), "first frame: all");
        assert_eq!(gate.feed(&grid(&pixels), 1280, 800), None, "unchanged");
        // The bottom-right quarter turns white.
        paint(&mut pixels, w, 32..64, 20..40, 255);
        let r = gate.feed(&grid(&pixels), 1280, 800).expect("a change");
        assert!(r[0] >= 600 && r[1] >= 380, "{r:?}");
    }

    // ClientTests.swift: frameGateSeesAFewTypedCharacters
    #[test]
    fn the_gate_sees_a_few_typed_characters() {
        // An 872 x 576 crop; three dark 2 px strokes (about one typed word in
        // a field) must register, and only near where they were drawn.
        let (w, h) = (872, 576);
        let mut gate = FrameGate::default();
        let mut pixels = vec![240u8; w * h * 4];
        let grid = |p: &[u8]| FrameGate::grid(p, w, h, w * 4);
        let _ = gate.feed(&grid(&pixels), w as u32, h as u32);
        assert_eq!(gate.feed(&grid(&pixels), w as u32, h as u32), None);
        for stroke in 0..3 {
            paint(&mut pixels, w, (60 + stroke * 8)..(62 + stroke * 8), 130..150, 20);
        }
        let r = gate.feed(&grid(&pixels), w as u32, h as u32).expect("a change");
        // Overlaps the strokes (some 2 px strokes fall between sample points) and stays small.
        assert!(
            r[0] <= 78 && r[0] + r[2] >= 60 && r[1] <= 150 && r[1] + r[3] >= 130 && r[2] < 60 && r[3] < 40,
            "{r:?}"
        );
    }

    #[test]
    fn the_grid_reads_padded_rows_and_weights_bgra_as_luma() {
        // 2 x 2, rows padded to 12 bytes: blue, green / red, white.
        let mut rows = vec![0u8; 24];
        rows[0..4].copy_from_slice(&[255, 0, 0, 255]);
        rows[4..8].copy_from_slice(&[0, 255, 0, 255]);
        rows[12..16].copy_from_slice(&[0, 0, 255, 255]);
        rows[16..20].copy_from_slice(&[255, 255, 255, 255]);
        let g = FrameGate::grid(&rows, 2, 2, 12);
        assert_eq!(g.len(), COLS * ROWS);
        assert_eq!((g[0], g[COLS - 1]), (28, 149), "blue then green, top row");
        assert_eq!((g[(ROWS - 1) * COLS], g[ROWS * COLS - 1]), (76, 255), "red then white, bottom row");
        assert!(FrameGate::grid(&rows, 2, 3, 12).is_empty(), "short buffer");
    }

    #[test]
    fn reset_and_a_new_size_start_over() {
        let mut gate = FrameGate::default();
        let grid = vec![1u8; COLS * ROWS];
        let _ = gate.feed(&grid, 100, 100);
        assert_eq!(gate.feed(&grid, 100, 100), None);
        gate.reset();
        assert_eq!(gate.feed(&grid, 100, 100), Some([0, 0, 100, 100]));
        assert_eq!(gate.feed(&[1u8; 4], 100, 100), Some([0, 0, 100, 100]), "another grid size");
    }
}
