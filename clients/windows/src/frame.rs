//! Captured pixels to the frame that is sent, pure: D3D11 readback rows to a
//! packed BGRA image, the full-screen crop, the Private-mode composite (only
//! the target's own window captures on black, nothing else), downscaling,
//! and the 24-bit BGR rows the JPEG encoder takes. Also which picture of a
//! stream is the one to use ([`enough`]) and when a finished frame may be
//! used again ([`Key`]).

use std::time::Duration;

use skynet_client_core::privacy::TargetBinding;

/// Packed 8-bit BGRA, `width * 4` bytes per row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Frames wider than this are scaled down before encoding (the brain refuses
/// frames over 16 MP, and models see less detail than this anyway).
pub const MAX_WIDTH: u32 = 1920;

/// Whether a captured frame's content size has pixels to read. Windows
/// Graphics Capture sends 0x0 (or negative) sizes while a window is
/// minimized or being resized; such a frame is skipped.
pub fn has_pixels(width: i32, height: i32) -> bool {
    width > 0 && height > 0
}

/// What a capture stream does before its next frame is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// It works: a stream Windows sends nothing new for shows an unchanged screen.
    Keep,
    /// Close it and open another.
    Reopen,
    /// The graphics device is gone (a GPU reset, a driver update, sleep):
    /// a new device, and every stream opened again on it.
    NewDevice,
}

/// A stream nobody read for this long is opened again: the two frames
/// Windows queues are from back then, and across a sleep the stream may
/// have died without a word. A new stream starts with the screen as it is.
pub const UNREAD: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a stream can still be believed. "Nothing new" from a stream that
/// ended would leave the last picture standing for the screen for good.
/// `closed`: Windows closed its item; `failed`: asking it for a frame gave a
/// real error (`failure`); `unread`: since it was last read.
pub fn stream_state(device_lost: bool, closed: bool, failed: bool, unread: std::time::Duration) -> Stream {
    if device_lost {
        Stream::NewDevice
    } else if closed || failed || unread > UNREAD {
        Stream::Reopen
    } else {
        Stream::Keep
    }
}

/// How long a stream that was just opened may take for its first picture.
pub const FIRST_WAIT: Duration = Duration::from_secs(2);
/// The same for a window that gave none when it was waited for before.
pub const AGAIN_WAIT: Duration = Duration::from_millis(100);
/// How long a look waits for a picture made after it began, when the newest
/// one queued is older.
pub const FRESH_WAIT: Duration = Duration::from_millis(50);
/// How long it does so for all windows of an app together.
pub const FRESH_WAIT_ALL: Duration = Duration::from_millis(200);
/// How long it waits for a whole picture of a window that changed size.
pub const WHOLE_WAIT: Duration = Duration::from_millis(200);
/// A window that changed size and drew nothing since is, for this long, shown
/// as it was before that, and the frame says so. Then it is taken as it is.
pub const REDRAWS: Duration = Duration::from_secs(1);

/// The newest picture a look has from a stream so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Newest {
    /// It was taken before the look began, maybe before a click since the
    /// last look: what the click did may come any moment.
    pub older: bool,
    /// All of it fits the stream's buffer (not so right after a window grew).
    pub whole: bool,
    /// The window has another size than at the last look, and this picture
    /// still has the old one.
    pub old_size: bool,
}

/// How long a look has waited for one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waited {
    /// Since it asked the stream.
    pub here: Duration,
    /// How long it may wait there for a picture made after it began: at most
    /// [`FRESH_WAIT`], less when it waited for other windows before.
    pub fresh: Duration,
    /// Since the stream was opened.
    pub open: Duration,
}

/// Whether a look takes what it has of a stream (`newest`; None: nothing
/// new), or waits for a better picture. `seen`: there is a picture from a
/// look before; `resized`: the window has another size than then; `patient`:
/// the stream's first picture is worth waiting for (a window that gave none
/// before is not waited for again). Nothing new from a stream that has shown
/// something is an unchanged screen, which costs no wait.
pub fn enough(newest: Option<Newest>, seen: bool, resized: bool, patient: bool, waited: Waited) -> bool {
    match newest {
        Some(n) if !n.whole || n.old_size => waited.here >= WHOLE_WAIT,
        Some(n) if n.older => waited.here >= waited.fresh.min(FRESH_WAIT),
        Some(_) => true,
        None if !seen => waited.open >= if patient { FIRST_WAIT } else { AGAIN_WAIT },
        None if resized => waited.here >= WHOLE_WAIT,
        None => true,
    }
}

/// One picture in a frame: a window's (or the monitor's), where it is and
/// what of it is kept (global pixels).
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub hwnd: isize,
    pub rect: [f64; 4],
    pub keep: [f64; 4],
    /// Which picture: no two of the process have the same number. 0: the
    /// window could not be captured and is black.
    pub serial: u64,
    /// Its picture is laid over what is below it ([`Layer::see_through`]).
    pub see_through: bool,
}

/// Everything that decides the pixels of a frame. Two frames with equal keys
/// are the same frame, and only then is a finished one used again. The
/// checks of who owns each window come before this and run on every look.
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    /// Private mode's app instance; None: the whole screen.
    pub owner: Option<TargetBinding>,
    /// The monitor: its id, where it is, its DPI.
    pub display: u32,
    pub monitor: [i32; 4],
    pub dpi: u32,
    pub region: [f64; 4],
    /// Bottom first, as they are painted.
    pub parts: Vec<Part>,
}

/// Where the frame of `now` is black in place of a window that was there at
/// the look before (`before`) and cannot be captured: no change of the screen.
/// Not where another window of the app is painted over it, and not a window
/// that is new: that one is a change, captured or not.
pub fn blind(before: &[Part], now: &[Part]) -> Vec<[f64; 4]> {
    let mut out = Vec::new();
    for (i, p) in now.iter().enumerate().filter(|(_, p)| p.serial == 0) {
        if before.iter().any(|b| b.hwnd == p.hwnd) {
            let mut left = vec![p.keep];
            for above in now[i + 1..].iter().filter(|a| a.hwnd != p.hwnd) {
                left = left.into_iter().flat_map(|r| without(r, above.keep)).collect();
            }
            out.extend(left);
        }
    }
    out
}

/// `parts` with the windows that lost their picture and are left out of the
/// frame ([`left_out`]) put back in their places (each with how many parts
/// are below it), for [`looked`].
fn with_lost(parts: &[Part], lost: &[(usize, Part)]) -> Vec<Part> {
    let mut all = parts.to_vec();
    for (below, part) in lost.iter().rev() {
        all.insert((*below).min(parts.len()), part.clone());
    }
    all
}

/// A look whose frame is made of `parts`, without the windows `lost`, after
/// the look `before`: what of it is no change of the screen ([`blind`]), and
/// what the next look comes after. A window that is lost now is unknown at
/// this look only: the frame shows the app where it was, so from the next one
/// on what happens there is a change like any other.
pub fn looked(before: &[Part], parts: &[Part], lost: &[(usize, Part)]) -> (Vec<[f64; 4]>, Vec<Part>) {
    (blind(before, &with_lost(parts, lost)), parts.to_vec())
}

/// Whether the window `hwnd`, which has no picture now, is left out of the
/// frame, so that what is below it shows. Else it is black there. `layered`:
/// it can be seen through. `before`: the look before, where it was painted
/// solid or not at all, or laid over what is below it ([`Part::see_through`]):
/// only the first stays black. What it drew is missing from the frame then.
pub fn left_out(hwnd: isize, layered: bool, before: &[Part]) -> bool {
    layered && !before.iter().any(|p| p.hwnd == hwnd && !p.see_through)
}

/// The parts of `r` outside `cut`, both `[x, y, w, h]`.
fn without(r: [f64; 4], cut: [f64; 4]) -> Vec<[f64; 4]> {
    let [l, t, rr, b] = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    let (cl, ct) = (cut[0].max(l), cut[1].max(t));
    let (cr, cb) = ((cut[0] + cut[2]).min(rr), (cut[1] + cut[3]).min(b));
    if cl >= cr || ct >= cb {
        return vec![r];
    }
    [[l, t, rr, ct], [l, cb, rr, b], [l, ct, cl, cb], [cr, ct, rr, cb]]
        .into_iter()
        .filter(|p| p[0] < p[2] && p[1] < p[3])
        .map(|p| [p[0], p[1], p[2] - p[0], p[3] - p[1]])
        .collect()
}

/// Whether an answer of TryGetNextFrame is a failure: no frame queued is
/// a null result, which the bindings turn into an error whose code is S_OK
/// (or, in the next version, E_POINTER); a failure has another negative code.
pub fn failure(code: i32) -> bool {
    const E_POINTER: i32 = 0x8000_4003_u32 as i32;
    code < 0 && code != E_POINTER
}

impl Bgra {
    pub fn black(width: u32, height: u32) -> Bgra {
        let mut data = vec![0u8; width as usize * height as usize * 4];
        for px in data.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Bgra { width, height, data }
    }

    /// Rows of a mapped staging texture (`row_pitch` bytes apart, padded).
    pub fn from_rows(width: u32, height: u32, row_pitch: usize, src: &[u8]) -> Result<Bgra, String> {
        let row = width as usize * 4;
        if row_pitch < row || src.len() < row_pitch * (height as usize).saturating_sub(1) + row {
            return Err("capture: short texture readback".into());
        }
        let mut data = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            data.extend_from_slice(&src[y * row_pitch..y * row_pitch + row]);
        }
        Ok(Bgra { width, height, data })
    }

    fn px(&self, x: u32, y: u32) -> &[u8] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        &self.data[i..i + 4]
    }
}

fn clamp_rect(r: [f64; 4], w: u32, h: u32) -> Option<[u32; 4]> {
    let x0 = r[0].floor().max(0.0) as i64;
    let y0 = r[1].floor().max(0.0) as i64;
    let x1 = ((r[0] + r[2]).ceil() as i64).min(w as i64);
    let y1 = ((r[1] + r[3]).ceil() as i64).min(h as i64);
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
}

/// The part of `src` (whose top-left pixel is at global `origin`) inside
/// `region` (global pixels).
pub fn crop(src: &Bgra, origin: [f64; 2], region: [f64; 4]) -> Result<Bgra, String> {
    let local = [region[0] - origin[0], region[1] - origin[1], region[2], region[3]];
    let [x, y, w, h] = clamp_rect(local, src.width, src.height).ok_or("capture: region outside the display")?;
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let start = (row as usize * src.width as usize + x as usize) * 4;
        data.extend_from_slice(&src.data[start..start + w as usize * 4]);
    }
    Ok(Bgra {
        width: w,
        height: h,
        data,
    })
}

/// One captured window of the target: its pixels and where they sit
/// (global pixels, top-left), and the parts of it the plan keeps.
pub struct Layer<'a> {
    pub image: &'a Bgra,
    pub origin: [f64; 2],
    pub keep: [f64; 4],
    /// A see-through window with an alpha of its own, as
    /// Windows.Graphics.Capture gives it: each pixel says how much of the
    /// window is there (its alpha; the colours are multiplied by it already),
    /// and nothing of the window is where it has drawn nothing. Such a picture
    /// is laid over the windows below, as Windows does on the screen. Any
    /// other picture is solid, whatever its alpha says.
    pub see_through: bool,
}

/// Private mode: a black frame of `region`, with each layer's own pixels
/// painted inside its `keep` rect, bottom layer first, and a see-through
/// layer laid over what is there ([`Layer::see_through`]). Pixels from
/// anything but these per-window captures never enter it.
pub fn composite(region: [f64; 4], layers: &[Layer]) -> Bgra {
    let w = region[2].round().max(1.0) as u32;
    let h = region[3].round().max(1.0) as u32;
    let mut out = Bgra::black(w, h);
    // The frame's pixels the see-through picture at hand lies over already.
    // A window that lies over another is in two rects of the plan, which
    // overlap: it comes as layers that follow each other, with one picture
    // at one place, and is laid over each pixel once.
    let mut laid: Vec<[f64; 4]> = Vec::new();
    let mut before: Option<&Layer> = None;
    for l in layers {
        let again = |b: &Layer| b.see_through && l.see_through && std::ptr::eq(b.image, l.image) && b.origin == l.origin;
        if !before.is_some_and(again) {
            laid.clear();
        }
        before = Some(l);
        let local = [l.keep[0] - region[0], l.keep[1] - region[1], l.keep[2], l.keep[3]];
        let Some(kept) = clamp_rect(local, w, h) else {
            continue;
        };
        // Whole numbers from here on: `without` is exact.
        let kept = kept.map(f64::from);
        let mut rects = vec![kept];
        for done in &laid {
            rects = rects.into_iter().flat_map(|r| without(r, *done)).collect();
        }
        if l.see_through {
            laid.push(kept);
        }
        for [x, y, kw, kh] in rects.into_iter().map(|r| r.map(|v| v as u32)) {
            // Find contiguous source columns, then reuse each span across rows.
            let src_x = |ox: u32| region[0] + ox as f64 - l.origin[0];
            let mut ox = x;
            while ox < x + kw {
                let gx = src_x(ox);
                if !(0.0..l.image.width as f64).contains(&gx) {
                    ox += 1;
                    continue;
                }
                let sx = gx as u32;
                // Usually one run. With fractional origins the global-to-window
                // calculation can repeat or skip a column at a rounding boundary.
                let limit = (x + kw - ox).min(l.image.width - sx);
                let len = (1..limit).find(|&i| src_x(ox + i) as u32 != sx + i).unwrap_or(limit);
                let bytes = len as usize * 4;
                for oy in y..y + kh {
                    let gy = region[1] + oy as f64 - l.origin[1];
                    if !(0.0..l.image.height as f64).contains(&gy) {
                        continue;
                    }
                    let s = (gy as usize * l.image.width as usize + sx as usize) * 4;
                    let d = (oy as usize * w as usize + ox as usize) * 4;
                    let src = &l.image.data[s..s + bytes];
                    let dst = &mut out.data[d..d + bytes];
                    let pixels = dst.chunks_exact_mut(4).zip(src.chunks_exact(4));
                    if l.see_through {
                        pixels.for_each(|(to, from)| lay_over(to, from));
                    } else {
                        pixels.for_each(|(to, from)| to[..3].copy_from_slice(&from[..3])); // keep the frame opaque
                    }
                }
                ox += len;
            }
        }
    }
    out
}

/// A pixel of a see-through window (`from`, BGRA) over what the frame has
/// there (`to`): as much of `to` stays as the alpha of `from` leaves. The
/// colours of `from` are multiplied by its alpha already, so they are added,
/// and the sum is capped in case a picture's are not. `to` stays opaque.
fn lay_over(to: &mut [u8], from: &[u8]) {
    let rest = 255 - from[3] as u32;
    for (below, over) in to.iter_mut().zip(&from[..3]) {
        *below = (*over as u32 + (*below as u32 * rest + 127) / 255).min(255) as u8;
    }
}

/// Scale down to at most `max_width` wide (box filter), keeping the aspect.
pub fn downscale(src: Bgra, max_width: u32) -> Bgra {
    if src.width <= max_width {
        return src;
    }
    let w = max_width;
    let h = ((src.height as u64 * w as u64) / src.width as u64).max(1) as u32;
    let mut data = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        let y0 = y as u64 * src.height as u64 / h as u64;
        let y1 = ((y as u64 + 1) * src.height as u64 / h as u64).max(y0 + 1);
        for x in 0..w {
            let x0 = x as u64 * src.width as u64 / w as u64;
            let x1 = ((x as u64 + 1) * src.width as u64 / w as u64).max(x0 + 1);
            let mut acc = [0u64; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = src.px(sx as u32, sy as u32);
                    for c in 0..4 {
                        acc[c] += p[c] as u64;
                    }
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let i = (y as usize * w as usize + x as usize) * 4;
            for c in 0..4 {
                data[i + c] = (acc[c] / n) as u8;
            }
        }
    }
    Bgra {
        width: w,
        height: h,
        data,
    }
}

/// 24-bit BGR rows (GUID_WICPixelFormat24bppBGR), each padded to 4 bytes.
/// Returns the stride and the buffer.
pub fn to_bgr24(src: &Bgra) -> (u32, Vec<u8>) {
    let stride = (src.width as usize * 3).div_ceil(4) * 4;
    let mut out = vec![0u8; stride * src.height as usize];
    for y in 0..src.height as usize {
        for x in 0..src.width as usize {
            let s = (y * src.width as usize + x) * 4;
            let d = y * stride + x * 3;
            out[d..d + 3].copy_from_slice(&src.data[s..s + 3]);
        }
    }
    (stride as u32, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_capture_frames_have_no_pixels() {
        assert!(!has_pixels(0, 720));
        assert!(!has_pixels(1280, 0));
        assert!(!has_pixels(-1, -1));
        assert!(has_pixels(1280, 720));
    }

    fn waited(look_ms: u64) -> Waited {
        Waited {
            here: Duration::from_millis(look_ms),
            fresh: FRESH_WAIT,
            open: Duration::from_secs(60),
        }
    }

    #[test]
    fn a_picture_from_before_the_look_waits_for_a_newer_one() {
        let older = Newest { older: true, whole: true, old_size: false };
        assert!(!enough(Some(older), true, false, true, waited(0)));
        assert!(!enough(Some(older), true, false, true, waited(49)));
        assert!(enough(Some(older), true, false, true, waited(50)), "nothing newer came: the screen is still");
        let fresh = Newest { older: false, ..older };
        assert!(enough(Some(fresh), true, false, true, waited(0)));
        assert!(enough(None, true, false, true, waited(0)), "an unchanged screen costs no wait");
        let spent = Waited { fresh: Duration::ZERO, ..waited(0) };
        assert!(enough(Some(older), true, false, true, spent), "it waited for enough other windows");
    }

    #[test]
    fn a_window_that_grew_is_waited_for_until_it_is_whole() {
        let cut = Newest { older: false, whole: false, old_size: false };
        assert!(!enough(Some(cut), true, true, true, waited(199)));
        assert!(enough(Some(cut), true, true, true, waited(200)));
        let whole = Newest { whole: true, ..cut };
        assert!(enough(Some(whole), true, true, true, waited(0)));
        let before_it_grew = Newest { old_size: true, ..whole };
        assert!(!enough(Some(before_it_grew), true, true, true, waited(199)));
        assert!(!enough(None, true, true, true, waited(199)), "nothing drawn at the new size yet");
        assert!(enough(None, true, true, true, waited(200)));
    }

    #[test]
    fn only_the_first_picture_of_a_window_is_waited_for_and_only_once() {
        let at = |open_ms| Waited { here: Duration::from_secs(9), fresh: FRESH_WAIT, open: Duration::from_millis(open_ms) };
        assert!(!enough(None, false, false, true, at(1999)));
        assert!(enough(None, false, false, true, at(2000)));
        assert!(!enough(None, false, false, false, at(99)), "its stream was just opened again");
        assert!(enough(None, false, false, false, at(100)), "it gave none before");
    }

    fn app(pid: u32) -> TargetBinding {
        TargetBinding { pid, start_time: pid as u64 * 10 }
    }

    /// The frame of `target` on a desktop of (hwnd, pid, rect, serial),
    /// topmost first, as `win::capture` puts it together.
    fn key(target: TargetBinding, desk: &[(isize, u32, [f64; 4], u64)]) -> Key {
        use skynet_client_core::privacy::{CaptureScope, WindowInfo, plan_capture};
        let windows: Vec<(isize, WindowInfo)> = desk
            .iter()
            .map(|(h, pid, rect, _)| (*h, WindowInfo { owner: app(*pid), rect: *rect, on_screen: true }))
            .collect();
        let infos: Vec<WindowInfo> = windows.iter().map(|(_, w)| w.clone()).collect();
        let scope = CaptureScope::Private { display: 1, binding: target, name: "app".into() };
        let plan = plan_capture(&scope, [0.0, 0.0, 1920.0, 1080.0], &infos).unwrap();
        let parts = crate::winlist::paint_order(&windows, target)
            .into_iter()
            .map(|(hwnd, rect)| Part {
                hwnd,
                rect,
                keep: rect,
                serial: desk.iter().find(|w| w.0 == hwnd).unwrap().3,
                see_through: false,
            })
            .collect();
        Key {
            owner: Some(target),
            display: 1,
            monitor: [0, 0, 1920, 1080],
            dpi: 96,
            region: plan.region,
            parts,
        }
    }

    const AT: [f64; 4] = [100.0, 100.0, 400.0, 300.0];

    #[test]
    fn a_frame_is_used_again_only_while_everything_in_it_is_the_same() {
        let was = key(app(7), &[(1, 7, AT, 5)]);
        assert_eq!(was, key(app(7), &[(1, 7, AT, 5)]));
        let over = [120.0, 120.0, 200.0, 200.0];
        // Another app's window moves over the target: it is in no part of the
        // frame, which holds the target's own windows only.
        let covered = key(app(7), &[(9, 8, over, 77), (1, 7, AT, 5)]);
        assert_eq!(was, covered);
        assert!(covered.parts.iter().all(|p| p.hwnd == 1));
        for (what, now) in [
            ("a new picture", key(app(7), &[(1, 7, AT, 6)])),
            ("it moves", key(app(7), &[(1, 7, [101.0, 100.0, 400.0, 300.0], 5)])),
            ("it grows", key(app(7), &[(1, 7, [100.0, 100.0, 400.0, 301.0], 5)])),
            ("a second window opens", key(app(7), &[(2, 7, over, 6), (1, 7, AT, 5)])),
            ("it cannot be captured", key(app(7), &[(1, 7, AT, 0)])),
        ] {
            assert_ne!(was, now, "{what}");
        }
        let two = key(app(7), &[(2, 7, over, 6), (1, 7, AT, 5)]);
        assert_ne!(two, key(app(7), &[(1, 7, AT, 5), (2, 7, over, 6)]), "the other one comes to the top");
        // The same picture, laid over the window below and no longer painted solid.
        let mut through = two.clone();
        through.parts[1].see_through = true;
        assert_ne!(two, through, "the upper one became see-through");
    }

    #[test]
    fn a_window_handle_used_again_by_another_process_never_gets_the_old_frame() {
        let was = key(app(7), &[(1, 7, AT, 5)]);
        // Window 1 is another app's now, and this session's app has window 3.
        let now = key(app(7), &[(1, 8, AT, 5), (3, 7, AT, 9)]);
        assert_ne!(was, now);
        assert!(now.parts.iter().all(|p| p.hwnd == 3));
        // Bound to the new process, the same handle and place: still another frame.
        assert_ne!(was, key(app(8), &[(1, 8, AT, 5)]));
    }

    #[test]
    fn a_frame_does_not_outlive_its_mode_monitor_scale_or_region() {
        let was = key(app(7), &[(1, 7, AT, 5)]);
        type Change = fn(&mut Key);
        let changed: [(&str, Change); 6] = [
            ("the whole screen", |k| k.owner = None),
            ("the app started again", |k| k.owner = Some(TargetBinding { pid: 7, start_time: 71 })),
            ("another monitor", |k| k.display = 2),
            ("the monitor moved", |k| k.monitor = [1920, 0, 3840, 1080]),
            ("another scale", |k| k.dpi = 144),
            ("another region", |k| k.region[2] += 1.0),
        ];
        for (what, change) in changed {
            let mut now = was.clone();
            change(&mut now);
            assert_ne!(was, now, "{what}");
        }
    }

    #[test]
    fn a_window_going_black_is_no_change_of_the_screen_but_a_new_one_is() {
        let part = |hwnd, serial| Part { hwnd, rect: AT, keep: AT, serial, see_through: false };
        assert!(blind(&[part(1, 5)], &[part(1, 6)]).is_empty(), "a new picture is a change");
        assert_eq!(blind(&[part(1, 5)], &[part(1, 0)]), [AT], "lost");
        assert_eq!(blind(&[part(1, 0)], &[part(1, 0)]), [AT], "still");
        assert!(blind(&[part(1, 0)], &[part(1, 6)]).is_empty(), "seen again: compared with what it was");
        assert!(blind(&[part(1, 5)], &[part(1, 5), part(2, 0)]).is_empty(), "a window opened");
        // A dialog opens over the window in the same look: it is a change.
        let over = [200.0, 150.0, 100.0, 100.0];
        let dialog = Part { hwnd: 2, rect: over, keep: over, serial: 9, see_through: false };
        let around = blind(&[part(1, 5)], &[part(1, 0), dialog]);
        let area = |r: &[f64; 4]| r[2] * r[3];
        assert_eq!(around.iter().map(area).sum::<f64>(), area(&AT) - area(&over));
        assert!(around.iter().all(|r| without(*r, over) == [*r]), "{around:?}");
    }

    /// Windows 11 has a picture of a see-through window that never painted,
    /// with nothing in it: black in its place would hide the app.
    #[test]
    fn a_see_through_window_that_loses_its_picture_is_left_out_and_not_black() {
        let part = |hwnd, see_through| Part { hwnd, rect: AT, keep: AT, serial: 5, see_through };
        assert!(left_out(2, true, &[part(1, false)]), "it never had a picture");
        assert!(left_out(2, true, &[part(1, false), part(2, true)]), "it had one that was laid over the app");
        // One that was painted solid (Windows itself fades it) covers what is below.
        assert!(!left_out(2, true, &[part(1, false), part(2, false)]));
        // An ordinary window is black, whatever was there before.
        for before in [vec![], vec![part(2, false)], vec![part(2, true)]] {
            assert!(!left_out(2, false, &before), "{before:?}");
        }
    }

    /// The app below comes into view where it was: nothing the person sees.
    #[test]
    fn a_window_that_is_left_out_is_no_change_of_the_screen_at_the_look_it_is_lost_at_only() {
        let part = |hwnd, serial, keep, see_through| Part { hwnd, rect: keep, keep, serial, see_through };
        let over = [200.0, 150.0, 100.0, 100.0];
        let (app, above) = (part(1, 5, AT, false), part(3, 7, [200.0, 150.0, 100.0, 40.0], false));
        let lost = [(1, part(2, 0, over, true))];
        let shown = [app.clone(), above.clone()];
        let in_place = with_lost(&shown, &lost);
        assert_eq!(in_place.iter().map(|p| p.hwnd).collect::<Vec<_>>(), [1, 2, 3], "in its place");
        let was = [app.clone(), part(2, 6, over, true), above.clone()];
        let (unknown, next) = looked(&was, &shown, &lost);
        assert_eq!(unknown, [[200.0, 190.0, 100.0, 60.0]], "but for what another window covers");
        assert!(left_out(2, true, &next), "at the next look it is still left out, not black");
        let (unknown, next) = looked(&next, &shown, &lost);
        assert!(unknown.is_empty(), "still lost: the app is seen there");
        assert!(looked(&next, &was, &[]).0.is_empty(), "seen again");
        assert!(looked(std::slice::from_ref(&app), &shown, &lost).0.is_empty(), "it never had a picture");
        assert_eq!(with_lost(std::slice::from_ref(&app), &[]), [app]);
    }

    /// An empty see-through window covers the whole app and its capture keeps
    /// failing: what the app does meanwhile is told.
    #[test]
    fn a_change_of_the_app_below_a_window_that_stays_lost_is_reported() {
        use skynet_client_core::frame_gate::{COLS, FrameGate, ROWS};
        let part = |hwnd, serial, see_through| Part { hwnd, rect: AT, keep: AT, serial, see_through };
        let mut gate = FrameGate::new(6);
        let page = |luma: u8| vec![luma; COLS * ROWS];
        let feed = |gate: &mut FrameGate, at: f64, grid: &[u8], unknown: &[[f64; 4]]| {
            gate.feed_at(grid, 400, 300, at, &FrameGate::cells_in(AT, unknown))
        };
        let (app, lost) = (part(1, 5, false), [(1, part(2, 0, true))]);
        let shown = [app.clone(), part(2, 6, true)];
        assert!(feed(&mut gate, 0.0, &page(80), &[]).is_some(), "the first frame");
        let (unknown, shown) = looked(&shown, &[app], &lost);
        assert_eq!(unknown, [AT]);
        assert_eq!(feed(&mut gate, 1.0, &page(80), &unknown), None, "lost: no change");
        let (unknown, shown) = looked(&shown, &[part(1, 6, false)], &lost);
        assert_eq!(feed(&mut gate, 2.0, &page(80), &unknown), None, "nothing happened");
        // A page opens below it.
        let (unknown, _) = looked(&shown, &[part(1, 7, false)], &lost);
        assert_eq!(feed(&mut gate, 3.0, &page(200), &unknown), Some([0, 0, 400, 300]), "a change");
    }

    #[test]
    fn a_stream_that_ended_is_never_taken_for_an_unchanged_screen() {
        use std::time::Duration;
        let ms = Duration::from_millis;
        assert_eq!(stream_state(false, false, false, ms(250)), Stream::Keep, "nothing changed on screen");
        assert_eq!(stream_state(false, true, false, ms(250)), Stream::Reopen, "Windows closed it");
        assert_eq!(stream_state(false, false, true, ms(250)), Stream::Reopen, "it fails");
        assert_eq!(stream_state(false, false, false, ms(6000)), Stream::Reopen, "idle, or asleep, since");
        for closed in [false, true] {
            assert_eq!(stream_state(true, closed, true, ms(0)), Stream::NewDevice, "the GPU was reset");
        }
        assert!(!failure(0), "no frame queued");
        for code in [0x887A_0005_u32, 0x887A_0007, 0x8000_0013, 0x8000_4005] {
            assert!(failure(code as i32), "{code:#x}"); // device removed, reset, RO_E_CLOSED, E_FAIL
        }
    }

    fn solid(w: u32, h: u32, bgr: [u8; 3]) -> Bgra {
        let mut b = Bgra::black(w, h);
        for px in b.data.chunks_exact_mut(4) {
            px[..3].copy_from_slice(&bgr);
        }
        b
    }

    #[test]
    fn readback_strips_row_padding() {
        let mut rows = vec![0u8; 2 * 16];
        rows[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        rows[16..24].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        let b = Bgra::from_rows(2, 2, 16, &rows).unwrap();
        assert_eq!(b.data, (1..=16).collect::<Vec<u8>>());
        assert!(Bgra::from_rows(2, 2, 4, &rows).is_err());
        assert!(Bgra::from_rows(2, 3, 16, &rows).is_err());
    }

    #[test]
    fn crop_takes_the_region_from_a_display_with_an_origin() {
        let mut d = solid(4, 2, [0, 0, 0]);
        let (x, y, width) = (3, 1, 4);
        d.data[(y * width + x) * 4] = 77; // pixel (3, 1)
        let c = crop(&d, [-4.0, 0.0], [-1.0, 1.0, 1.0, 1.0]).unwrap();
        assert_eq!((c.width, c.height, c.data[0]), (1, 1, 77));
        assert!(crop(&d, [0.0, 0.0], [10.0, 10.0, 5.0, 5.0]).is_err());
    }

    #[test]
    fn composite_holds_only_the_target_windows_on_black() {
        let red = solid(4, 4, [0, 0, 255]);
        let blue = solid(4, 4, [255, 0, 0]);
        // Region 10x6 at (100, 100). Red window at (101, 101), blue at (104, 102) on top of it.
        let layers = [
            Layer {
                image: &red,
                origin: [101.0, 101.0],
                keep: [101.0, 101.0, 4.0, 4.0],
                see_through: false,
            },
            Layer {
                image: &blue,
                origin: [104.0, 102.0],
                keep: [104.0, 102.0, 4.0, 4.0],
                see_through: false,
            },
        ];
        let out = composite([100.0, 100.0, 10.0, 6.0], &layers);
        let at = |x: usize, y: usize| out.data[(y * 10 + x) * 4..(y * 10 + x) * 4 + 3].to_vec();
        assert_eq!((out.width, out.height), (10, 6));
        assert_eq!(at(0, 0), vec![0, 0, 0], "padding is black");
        assert_eq!(at(1, 1), vec![0, 0, 255]);
        assert_eq!(at(4, 2), vec![255, 0, 0], "upper window wins");
        assert_eq!(at(9, 0), vec![0, 0, 0]);
        // A keep rect larger than the capture: the uncaptured part stays black.
        let small = solid(1, 1, [9, 9, 9]);
        let out = composite(
            [0.0, 0.0, 3.0, 1.0],
            &[Layer {
                image: &small,
                origin: [0.0, 0.0],
                keep: [0.0, 0.0, 3.0, 1.0],
                see_through: false,
            }],
        );
        assert_eq!(&out.data[..3], &[9, 9, 9]);
        assert_eq!(&out.data[4..7], &[0, 0, 0]);
    }

    #[test]
    fn composite_keeps_lower_pixels_outside_the_upper_capture() {
        let region = [-3.0, -1.0, 5.0, 3.0];
        let lower = solid(5, 3, [9, 7, 8]);
        let mut upper = solid(3, 2, [0, 7, 8]);
        for (i, pixel) in upper.data.chunks_exact_mut(4).enumerate() {
            pixel[0] = i as u8 + 1;
            pixel[3] = 0;
        }
        // The upper window's keep rect is larger than its captured pixels.
        let layers = [
            Layer {
                image: &lower,
                origin: [-3.0, -1.0],
                keep: region,
                see_through: false,
            },
            Layer {
                image: &upper,
                origin: [-2.0, -1.0],
                keep: region,
                see_through: false,
            },
        ];
        let out = composite(region, &layers);
        let expected = [9, 1, 2, 3, 9, 9, 4, 5, 6, 9, 9, 9, 9, 9, 9];
        let pixels: Vec<_> = expected.into_iter().flat_map(|blue| [blue, 7, 8, 255]).collect();
        assert_eq!(out.data, pixels);
    }

    /// The pictures are Windows 11's (build 26300) of a layered window that
    /// never painted: [0, 0, 0, 0] all over, and the pointer Windows draws
    /// into it. The edge of that pointer was [11, 1, 0, 189] and
    /// [12, 0, 0, 231], which Windows itself showed as [77, 67, 66] and
    /// [36, 24, 24] once the window below them was white.
    #[test]
    fn composite_lays_a_see_through_window_over_the_windows_below() {
        let region = [0.0, 0.0, 7.0, 1.0];
        let white = solid(5, 1, [255, 255, 255]);
        // From x = 1: nothing, the pointer's edge twice, a solid pixel, then
        // beside the window below: the pointer's edge and nothing.
        let upper = Bgra {
            width: 6,
            height: 1,
            data: [[0, 0, 0, 0], [11, 1, 0, 189], [12, 0, 0, 231], [30, 20, 10, 255], [11, 1, 0, 189], [0, 0, 0, 0]].concat(),
        };
        let frame = |see_through: bool| {
            let layers = [
                Layer { image: &white, origin: [0.0, 0.0], keep: region, see_through: false },
                Layer { image: &upper, origin: [1.0, 0.0], keep: region, see_through },
            ];
            let out = composite(region, &layers);
            assert!(out.data.chunks_exact(4).all(|p| p[3] == 255), "the frame is solid");
            out.data.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect::<Vec<_>>()
        };
        const WHITE: [u8; 3] = [255, 255, 255];
        assert_eq!(
            frame(true),
            [WHITE, WHITE, [77, 67, 66], [36, 24, 24], [30, 20, 10], [11, 1, 0], [0, 0, 0]],
            "as on the screen: the window below shows where the upper one has drawn nothing"
        );
        // A picture whose alpha says nothing (a printed window, a window
        // that is not see-through) covers what is below it.
        assert_eq!(frame(false), [WHITE, [0, 0, 0], [11, 1, 0], [12, 0, 0], [30, 20, 10], [11, 1, 0], [0, 0, 0]]);

        // Colours brighter than their alpha allows never wrap around to dark.
        let odd = Bgra { width: 1, height: 1, data: vec![200, 100, 0, 0] };
        let layers = [
            Layer { image: &white, origin: [0.0, 0.0], keep: region, see_through: false },
            Layer { image: &odd, origin: [0.0, 0.0], keep: region, see_through: true },
        ];
        assert_eq!(composite(region, &layers).data[..4], [255, 255, 255, 255]);
    }

    /// A window that lies over another is in two rects of the plan, its own
    /// and the other's, so it comes as two layers that overlap.
    #[test]
    fn a_see_through_window_is_laid_over_once_where_rects_of_the_plan_meet() {
        const EDGE: [u8; 4] = [11, 1, 0, 189];
        let white = solid(8, 2, [255, 255, 255]);
        let upper = Bgra { width: 8, height: 2, data: EDGE.repeat(16) };
        // Whole pixels, as on Windows, and rects that meet inside a pixel.
        for (first, second) in [
            ([2.0, 0.0, 3.0, 2.0], [0.0, 0.0, 8.0, 2.0]),
            ([0.0, 0.0, 8.0, 2.0], [2.0, 0.0, 3.0, 1.0]),
            ([0.0, 0.0, 4.5, 2.0], [4.5, 0.0, 3.5, 2.0]),
            ([0.25, 0.0, 4.5, 1.5], [3.75, 0.5, 4.25, 1.5]),
        ] {
            for origin in [[0.0, 0.0], [0.1, 0.0]] {
                let region = [origin[0], origin[1], 8.0, 2.0];
                let layer = |keep| Layer { image: &upper, origin, keep, see_through: true };
                let layers =
                    [Layer { image: &white, origin, keep: region, see_through: false }, layer(first), layer(second)];
                let out = composite(region, &layers);
                assert!(
                    out.data.chunks_exact(4).all(|p| p == [77, 67, 66, 255]),
                    "{first:?} and {second:?} at {origin:?}: {:?}",
                    out.data
                );
            }
        }
        // Another window with a picture that looks the same is laid over it once more.
        let other = upper.clone();
        let region = [0.0, 0.0, 8.0, 2.0];
        let layer = |image| Layer { image, origin: [0.0, 0.0], keep: region, see_through: true };
        let layers =
            [Layer { image: &white, origin: [0.0, 0.0], keep: region, see_through: false }, layer(&upper), layer(&other)];
        assert_eq!(composite(region, &layers).data[..4], [31, 18, 17, 255]);
    }

    #[test]
    fn composite_keeps_the_pixel_mapping_at_fractional_origins() {
        let mut image = solid(7, 1, [0, 0, 0]);
        for (i, pixel) in image.data.chunks_exact_mut(4).enumerate() {
            pixel[0] = i as u8 + 1;
        }
        let layer = Layer {
            image: &image,
            origin: [0.1, 0.0],
            keep: [1.1, 0.0, 5.0, 1.0],
            see_through: false,
        };
        // At x=4, (0.1 + 4) - 0.1 rounds just below 4, repeating column 3.
        let out = composite([0.1, 0.0, 7.0, 1.0], &[layer]);
        let blue: Vec<_> = out.data.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(blue, [0, 2, 3, 4, 4, 6, 0]);
    }

    /// The per-pixel compositor `composite` replaced: one window lookup per
    /// pixel. The column runs must give the same bytes, also where a
    /// see-through window is laid over another, once for each pixel.
    fn composite_per_pixel(region: [f64; 4], layers: &[Layer]) -> Bgra {
        let w = region[2].round().max(1.0) as u32;
        let h = region[3].round().max(1.0) as u32;
        let mut out = Bgra::black(w, h);
        // The pixels the see-through picture at hand was laid over already.
        let mut laid = vec![false; w as usize * h as usize];
        let mut before: Option<&Layer> = None;
        for l in layers {
            let again = |b: &Layer| b.see_through && l.see_through && std::ptr::eq(b.image, l.image) && b.origin == l.origin;
            if !before.is_some_and(again) {
                laid.fill(false);
            }
            before = Some(l);
            let local = [l.keep[0] - region[0], l.keep[1] - region[1], l.keep[2], l.keep[3]];
            let Some([x, y, kw, kh]) = clamp_rect(local, w, h) else {
                continue;
            };
            for oy in y..y + kh {
                for ox in x..x + kw {
                    let gx = region[0] + ox as f64 - l.origin[0];
                    let gy = region[1] + oy as f64 - l.origin[1];
                    if gx < 0.0 || gy < 0.0 || gx >= l.image.width as f64 || gy >= l.image.height as f64 {
                        continue;
                    }
                    let src = l.image.px(gx as u32, gy as u32);
                    let i = (oy as usize * w as usize + ox as usize) * 4;
                    if l.see_through && std::mem::replace(&mut laid[i / 4], true) {
                        continue;
                    }
                    for c in 0..3 {
                        let below = if l.see_through { out.data[i + c] as u32 * (255 - src[3] as u32) } else { 0 };
                        out.data[i + c] = (src[c] as u32 + (below + 127) / 255).min(255) as u8;
                    }
                }
            }
        }
        out
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A whole number in [-span, span] plus a fraction. Region and
        /// origins share these fractions, so global-to-window positions land
        /// just below or above whole columns as often as they do on screen.
        fn coord(&mut self, span: u64) -> f64 {
            const FRACTIONS: [f64; 8] = [0.0, 0.0, 0.1, 0.2, 0.25, 0.3, 0.7, 0.9];
            let whole = (self.next() % (2 * span + 1)) as f64 - span as f64;
            whole + FRACTIONS[(self.next() % 8) as usize]
        }
    }

    #[test]
    fn composite_matches_the_per_pixel_mapping_on_random_layouts() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let mut overlaps = 0;
        for round in 0..4_000 {
            // The second half: all close together, so the windows lie over each other.
            let near = |span: u64| if round < 2_000 { span } else { span / 8 };
            let region = [
                r.coord(near(50)),
                r.coord(near(50)),
                r.coord(30).abs() + 1.0,
                r.coord(20).abs() + 1.0,
            ];
            let images: Vec<Bgra> = (0..1 + r.next() % 3)
                .map(|_| {
                    let (w, h) = (1 + r.next() % 40, 1 + r.next() % 30);
                    let data = (0..w * h * 4).map(|_| r.next() as u8).collect();
                    Bgra {
                        width: w as u32,
                        height: h as u32,
                        data,
                    }
                })
                .collect();
            let mut layers: Vec<Layer> = Vec::new();
            for image in &images {
                let (origin, see_through) = ([r.coord(near(60)), r.coord(near(60))], r.next() % 3 == 0);
                // Often in two rects of the plan, as a window that lies over another is.
                for _ in 0..1 + r.next() % 2 {
                    let keep = [r.coord(near(60)), r.coord(near(60)), r.coord(45).abs(), r.coord(45).abs()];
                    layers.push(Layer { image, origin, keep, see_through });
                }
            }
            let made = composite(region, &layers);
            assert_eq!(made.data, composite_per_pixel(region, &layers).data, "region {region:?}");
            let solid: Vec<Layer> =
                layers.iter().map(|l| Layer { image: l.image, origin: l.origin, keep: l.keep, see_through: false }).collect();
            overlaps += u32::from(made != composite(region, &solid));
        }
        assert!(overlaps > 100, "a see-through window lay over another in {overlaps} rounds only");
    }

    #[test]
    fn downscale_keeps_aspect_and_averages() {
        let mut b = solid(4, 2, [0, 0, 0]);
        b.data[0] = 200; // (0,0) blue 200
        let d = downscale(b.clone(), 2);
        assert_eq!((d.width, d.height), (2, 1));
        assert_eq!(d.data[0], 50, "four pixels averaged");
        assert_eq!(downscale(b.clone(), 1920), b, "small frames untouched");
    }

    #[test]
    fn bgr24_rows_are_padded_to_four_bytes() {
        let (stride, buf) = to_bgr24(&solid(3, 2, [1, 2, 3]));
        assert_eq!(stride, 12);
        assert_eq!(&buf[..9], &[1, 2, 3, 1, 2, 3, 1, 2, 3]);
        assert_eq!(buf.len(), 24);
    }
}
