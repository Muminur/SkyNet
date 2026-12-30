//! Cheap change detection for screen frames, ported from the macOS client
//! (`FrameGate.swift`): a dense 256 x 160 luma sample grid per frame (one
//! point every ~5 px of a 1280 px frame); a frame counts as changed when any
//! point moves by more than `threshold`. Returns the changed region in frame
//! pixels. Pure, tested on any OS.
//!
//! The session sends a frame when the gate reports a change, and otherwise
//! only as a heartbeat (an empty `changed_rect`): an unchanged screen is not
//! sent again and again.
//!
//! One point every few pixels misses a thin tick in a small checkbox more
//! often than not. A backend that has all the pixels at hand gives a
//! [`FrameGate::fine_grid`]: with each point the darkest, the lightest and the
//! mean of its cell. A cell that differs in one of these changed too, except
//! one that keeps changing (a blinking caret): see [`RESTLESS`].

/// Sample grid columns and rows.
pub const COLS: usize = 256;
pub const ROWS: usize = 160;

/// The default threshold (luma steps, 0..255), as on macOS.
pub const THRESHOLD: i32 = 6;

/// What only the fine grid sees counts at once in a cell that was still for
/// this long (s) and [`STILL_LOOKS`] looks before, and for the first
/// [`QUICK_CHANGES`] after that. Then the cell is taken for a caret or a
/// spinner, and counts again once it has been still that long. A caret blinks
/// about every half second (1.2 s at the slowest setting of Windows), and a
/// look sees that up to a look later.
pub const RESTLESS: f64 = 2.0;
/// With slow looks a blink is not seen for as many looks as this.
pub const STILL_LOOKS: u32 = 3;
/// Enough for a tick that is drawn in steps.
pub const QUICK_CHANGES: u8 = 2;

/// The darkest, the lightest and the mean luma of a cell.
type Detail = [u8; 3];

/// What the gate knows of a cell of a fine grid.
#[derive(Debug, Clone)]
struct Cell {
    /// As it was in the last change reported.
    base: Detail,
    /// As it is, since when, and how many changes led here without a rest.
    now: Detail,
    since: f64,
    looks: u32,
    quick: u8,
}

impl Cell {
    fn still(&self, at: f64) -> bool {
        at - self.since >= RESTLESS && self.looks >= STILL_LOOKS
    }
}

#[derive(Debug, Clone)]
pub struct FrameGate {
    pub threshold: i32,
    last: Option<Vec<u8>>,
    /// Empty without a fine grid.
    cells: Vec<Cell>,
}

impl Default for FrameGate {
    fn default() -> Self {
        FrameGate::new(THRESHOLD)
    }
}

impl FrameGate {
    pub fn new(threshold: i32) -> Self {
        FrameGate { threshold, last: None, cells: Vec::new() }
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

    /// [`FrameGate::grid`], followed by the [`Detail`] of each cell. Reads
    /// every pixel, so it is for a picture that is new.
    pub fn fine_grid(bytes: &[u8], width: usize, height: usize, bytes_per_row: usize) -> Vec<u8> {
        let mut out = FrameGate::grid(bytes, width, height, bytes_per_row);
        if out.is_empty() {
            return out;
        }
        out.reserve_exact(COLS * ROWS * 3);
        // At least one pixel each: cells share pixels in a picture smaller than the grid.
        let span = |i: usize, n: usize, len: usize| {
            let from = i * len / n;
            from..((i + 1) * len / n).max(from + 1)
        };
        for r in 0..ROWS {
            let ys = span(r, ROWS, height);
            for c in 0..COLS {
                let xs = span(c, COLS, width);
                let (mut low, mut high, mut sum) = (u32::MAX, 0, 0);
                for y in ys.clone() {
                    let row = y * bytes_per_row;
                    for p in bytes[row + xs.start * 4..row + xs.end * 4].chunks_exact(4) {
                        let luma = (p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8;
                        low = low.min(luma);
                        high = high.max(luma);
                        sum += luma;
                    }
                }
                let mean = sum / (ys.len() * xs.len()) as u32;
                out.extend_from_slice(&[low as u8, high as u8, mean as u8]);
            }
        }
        out
    }

    /// [`FrameGate::feed_at`] where time does not matter (a plain grid) and
    /// all of it can be seen.
    pub fn feed(&mut self, grid: &[u8], width: u32, height: u32) -> Option<[i64; 4]> {
        self.feed_at(grid, width, height, 0.0, &[])
    }

    /// Feed a grid seen at `at` (s, any clock that only goes forward); None
    /// when unchanged, else the changed rect `[x, y, w, h]` in a `width` x
    /// `height` frame. The first grid (or one of another size) is the whole
    /// frame. `blind` ([`FrameGate::cells_in`]): cells that show nothing now.
    /// They are not compared, and keep what they are compared with later.
    pub fn feed_at(&mut self, grid: &[u8], width: u32, height: u32, at: f64, blind: &[bool]) -> Option<[i64; 4]> {
        let (grid, fine) = split(grid);
        let cells = fine.len() / 3;
        let same_kind = |p: &&Vec<u8>| p.len() == grid.len() && self.cells.len() == cells;
        let Some(prev) = self.last.as_ref().filter(same_kind) else {
            self.last = Some(grid.to_vec());
            let first = |d: Detail| Cell { base: d, now: d, since: at, looks: 1, quick: 0 };
            self.cells = details(fine).map(first).collect();
            return Some([0, 0, width as i64, height as i64]);
        };
        let near = |a: Detail, b: Detail| (0..3).all(|i| (a[i] as i32 - b[i] as i32).abs() <= self.threshold);
        let hidden = |i: usize| blind.get(i) == Some(&true);
        let mut finer = vec![false; cells];
        for (i, (cell, now)) in self.cells.iter_mut().zip(details(fine)).enumerate() {
            if hidden(i) {
                continue;
            }
            if near(now, cell.now) {
                cell.looks = cell.looks.saturating_add(1);
            } else {
                cell.quick = if cell.still(at) { 0 } else { cell.quick.saturating_add(1) };
                (cell.now, cell.since, cell.looks) = (now, at, 1);
            }
            finer[i] = !near(now, cell.base) && (cell.quick <= QUICK_CHANGES || cell.still(at));
        }
        let (mut min_c, mut min_r, mut max_c, mut max_r) = (usize::MAX, usize::MAX, None::<usize>, 0usize);
        for (i, (&now, &was)) in grid.iter().zip(prev.iter()).enumerate() {
            if !hidden(i) && ((now as i32 - was as i32).abs() > self.threshold || finer.get(i) == Some(&true)) {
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
        let seen = |i: &usize| !hidden(*i);
        let mut base = prev.clone();
        (0..grid.len()).filter(seen).for_each(|i| base[i] = grid[i]);
        self.last = Some(base);
        for (_, (cell, now)) in self.cells.iter_mut().zip(details(fine)).enumerate().filter(|(i, _)| seen(i)) {
            cell.base = now;
        }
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

    /// Which cells the `rects` touch, in the coordinates of `region`, the area
    /// the frame shows: for `blind` of [`FrameGate::feed_at`]. Empty without any.
    pub fn cells_in(region: [f64; 4], rects: &[[f64; 4]]) -> Vec<bool> {
        if rects.is_empty() {
            return Vec::new();
        }
        let mut out = vec![false; COLS * ROWS];
        let cells = |at: f64, len: f64, all: f64, n: usize| {
            let cell = |v: f64| (v / all * n as f64).clamp(0.0, n as f64);
            cell(at).floor() as usize..cell(at + len).ceil() as usize
        };
        for r in rects {
            for row in cells(r[1] - region[1], r[3], region[3], ROWS) {
                for col in cells(r[0] - region[0], r[2], region[2], COLS) {
                    out[row * COLS + col] = true;
                }
            }
        }
        out
    }

    pub fn reset(&mut self) {
        self.last = None;
        self.cells.clear();
    }
}

/// The points of a grid, and the details behind them in a fine one.
fn split(grid: &[u8]) -> (&[u8], &[u8]) {
    grid.split_at(if grid.len() == COLS * ROWS * 4 { COLS * ROWS } else { grid.len() })
}

fn details(fine: &[u8]) -> impl Iterator<Item = Detail> + '_ {
    fine.chunks_exact(3).map(|d| [d[0], d[1], d[2]])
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
    fn a_blind_area_is_no_change_and_is_compared_with_what_it_was_once_it_is_seen() {
        let mut gate = FrameGate::new(6);
        let was = vec![80u8; COLS * ROWS];
        let _ = gate.feed(&was, 1280, 800);
        // The left half of a 1280 x 800 area at (100, 200) went black.
        let region = [100.0, 200.0, 1280.0, 800.0];
        let blind = FrameGate::cells_in(region, &[[100.0, 200.0, 640.0, 800.0]]);
        let mut now = was.clone();
        for row in now.chunks_exact_mut(COLS) {
            row[..COLS / 2].fill(0);
        }
        assert_eq!(gate.feed_at(&now, 1280, 800, 1.0, &blind), None);
        // A change beside it at the same time is one.
        now[10 * COLS + 200] = 200;
        assert_eq!(gate.feed_at(&now, 1280, 800, 2.0, &blind), Some([1000, 50, 5, 5]));
        assert_eq!(gate.feed_at(&now, 1280, 800, 3.0, &blind), None);
        // It is seen again, as it was: no change. Something new in it is one.
        let mut again = was.clone();
        again[10 * COLS + 200] = 200;
        assert_eq!(gate.feed_at(&again, 1280, 800, 4.0, &[]), None);
        again[10 * COLS + 9] = 200;
        assert_eq!(gate.feed_at(&again, 1280, 800, 5.0, &[]), Some([45, 50, 5, 5]));
        // Rects outside the area, and none.
        let out = FrameGate::cells_in(region, &[[-500.0, 0.0, 100.0, 100.0], [5000.0, 5000.0, 10.0, 10.0]]);
        assert!(out.iter().all(|b| !b));
        assert!(FrameGate::cells_in(region, &[]).is_empty());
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

    const W: usize = 1280;
    const H: usize = 800;

    fn white() -> Vec<u8> {
        vec![255u8; W * H * 4]
    }

    /// A tick of 1 px strokes, `size` wide, with its left end at (x, y).
    fn tick(pixels: &mut [u8], x: usize, y: usize, size: usize) {
        let down = size / 3;
        for i in 0..size {
            let dy = if i <= down { i } else { (2 * down).wrapping_sub(i) };
            let row = (y + size / 2).wrapping_add(dy);
            paint(pixels, W, x + i..x + i + 1, row..row + 1, 40);
        }
    }

    #[test]
    fn a_thin_tick_in_a_small_checkbox_is_a_change_wherever_it_is() {
        let (mut all, mut points_missed) = (0, 0);
        let before = white();
        let (coarse, fine) = (FrameGate::grid(&before, W, H, W * 4), FrameGate::fine_grid(&before, W, H, W * 4));
        for size in [7, 10, 14] {
            for (x, y) in (0..5).flat_map(|x| (0..5).map(move |y| (600 + x, 400 + y))) {
                let mut now = before.clone();
                tick(&mut now, x, y, size);
                all += 1;
                let mut gate = FrameGate::default();
                gate.feed(&coarse, W as u32, H as u32);
                points_missed += u32::from(gate.feed(&FrameGate::grid(&now, W, H, W * 4), W as u32, H as u32).is_none());
                let mut gate = FrameGate::default();
                gate.feed_at(&fine, W as u32, H as u32, 0.0, &[]);
                let r = gate
                    .feed_at(&FrameGate::fine_grid(&now, W, H, W * 4), W as u32, H as u32, 0.25, &[])
                    .unwrap_or_else(|| panic!("a {size} px tick at ({x}, {y}) is missed"));
                assert!(r[0] >= 595 && r[1] >= 395 && r[0] + r[2] <= 625 && r[1] + r[3] <= 430, "{r:?}");
            }
        }
        eprintln!("a thin tick: the points alone miss {points_missed} of {all}, the fine grid none");
        assert!(points_missed > 0, "the test draws nothing thin");
    }

    /// The changes reported in 60 s of a look every `every` s at a caret, 1 px
    /// by 16, that blinks every `blink` s, `x` px into a cell.
    fn caret_changes(x: usize, every: f64, blink: f64, grid: impl Fn(&[u8]) -> Vec<u8>) -> usize {
        let off = white();
        let mut on = off.clone();
        paint(&mut on, W, 600 + x..601 + x, 400..416, 0);
        let (off, on) = (grid(&off), grid(&on));
        let mut gate = FrameGate::default();
        gate.feed_at(&off, W as u32, H as u32, 0.0, &[]);
        let look = |i: usize| i as f64 * every;
        (1..=(60.0 / every) as usize).filter(|i| {
            let now = if (look(*i) / blink) as usize % 2 == 1 { &on } else { &off };
            gate.feed_at(now, W as u32, H as u32, look(*i), &[]).is_some()
        }).count()
    }

    #[test]
    fn a_blinking_caret_does_not_flood_the_brain() {
        // The usual pace, looks an app slow to read makes slow, and the slowest caret of Windows.
        for (every, blink) in [(0.25, 0.53), (0.26, 0.53), (0.4, 0.53), (0.8, 0.53), (0.25, 1.2), (0.26, 1.2), (0.8, 1.2)] {
            let points: Vec<usize> =
                (0..5).map(|x| caret_changes(x, every, blink, |p| FrameGate::grid(p, W, H, W * 4))).collect();
            let fine: Vec<usize> =
                (0..5).map(|x| caret_changes(x, every, blink, |p| FrameGate::fine_grid(p, W, H, W * 4))).collect();
            eprintln!(
                "a caret of {blink} s for 60 s, a look every {every} s, at 5 places in a cell: {points:?} changes with \
                 the points alone, {fine:?} with all"
            );
            for (p, f) in points.iter().zip(&fine) {
                // Slow looks can meet the caret in the same state for a while.
                assert!(*f <= p + 6, "{points:?} -> {fine:?}");
            }
        }
    }

    #[test]
    fn a_tick_that_comes_and_goes_is_told_each_time_and_none_is_lost() {
        let off = FrameGate::fine_grid(&white(), W, H, W * 4);
        let on = {
            let mut p = white();
            tick(&mut p, 601, 403, 10);
            FrameGate::fine_grid(&p, W, H, W * 4)
        };
        let mut gate = FrameGate::default();
        let mut told = |g: &[u8], at: f64| gate.feed_at(g, W as u32, H as u32, at, &[]).is_some();
        assert!(told(&off, 0.0));
        assert!(told(&on, 1.0));
        assert!(!told(&on, 1.25) && !told(&on, 1.5));
        assert!(told(&off, 3.0), "a while later");
        // Clicked again and again: the first ones at once, then when it rests.
        assert!(told(&on, 3.25) && told(&off, 3.5));
        assert!(!told(&on, 3.75), "it may be a caret");
        assert!(!told(&on, 4.75));
        assert!(told(&on, 5.75), "it stays");
        assert!(!told(&on, 9.0));
        // The points and the fine grid keep the same baseline.
        let mut big = white();
        paint(&mut big, W, 0..W, 0..200, 0);
        tick(&mut big, 601, 403, 10);
        let big = FrameGate::fine_grid(&big, W, H, W * 4);
        assert!(told(&big, 10.0) && !told(&big, 10.25));
        // A plain grid after a fine one starts over.
        assert!(told(&FrameGate::grid(&white(), W, H, W * 4), 11.0));
    }

    #[test]
    fn a_blind_area_is_blind_in_the_fine_grid_too() {
        let mut p = white();
        let before = FrameGate::fine_grid(&p, W, H, W * 4);
        tick(&mut p, 601, 403, 10);
        let now = FrameGate::fine_grid(&p, W, H, W * 4);
        let blind = FrameGate::cells_in([0.0, 0.0, W as f64, H as f64], &[[500.0, 300.0, 300.0, 300.0]]);
        let mut gate = FrameGate::default();
        gate.feed_at(&before, W as u32, H as u32, 0.0, &[]);
        assert_eq!(gate.feed_at(&now, W as u32, H as u32, 1.0, &blind), None);
        assert_eq!(gate.feed_at(&before, W as u32, H as u32, 2.0, &[]), None);
        assert!(gate.feed_at(&now, W as u32, H as u32, 3.0, &[]).is_some());
    }

    #[test]
    fn a_fine_grid_of_any_picture_has_every_cell() {
        for (w, h) in [(1, 1), (64, 40), (255, 161), (872, 576)] {
            let g = FrameGate::fine_grid(&vec![90u8; w * h * 4], w, h, w * 4);
            assert!(g.len() == COLS * ROWS * 4 && g.iter().all(|v| *v == 90), "{w}x{h}");
        }
        assert!(FrameGate::fine_grid(&[], 0, 0, 0).is_empty());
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
