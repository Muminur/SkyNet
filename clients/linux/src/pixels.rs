//! Pixels: X11 ZPixmap (or PipeWire BGRx/RGBx) rows to RGB, a black canvas
//! that only the target's windows are pasted on (Private mode), downscaling
//! and JPEG. Pure, so it is tested on any OS.

use skynet_client_core::backend::Frame;
use skynet_client_core::frame_gate::{COLS, FrameGate, ROWS};
use skynet_client_core::privacy::TargetBinding;

/// How one pixel is laid out in the source image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    /// 24 or 32 (X11 depth 24 and 32 visuals use 32; some servers pack 24).
    pub bits_per_pixel: u8,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    /// Image byte order: true for LSBFirst (little endian).
    pub lsb_first: bool,
}

impl PixelFormat {
    /// The common X11 TrueColor layout on little-endian machines (BGRX bytes).
    pub const BGRX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        red_mask: 0x00ff_0000,
        green_mask: 0x0000_ff00,
        blue_mask: 0x0000_00ff,
        lsb_first: true,
    };
    /// PipeWire `RGBx` / `RGBA` (bytes R, G, B, X).
    pub const RGBX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        red_mask: 0x0000_00ff,
        green_mask: 0x0000_ff00,
        blue_mask: 0x00ff_0000,
        lsb_first: true,
    };
}

fn channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let v = (pixel & mask) >> shift;
    if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        ((v * 255) / ((1 << bits) - 1)) as u8
    }
}

/// Rows of `stride` bytes to tightly packed RGB.
pub fn to_rgb(data: &[u8], width: u32, height: u32, stride: usize, f: PixelFormat) -> Result<Vec<u8>, String> {
    let bytes = match f.bits_per_pixel {
        32 => 4,
        24 => 3,
        other => return Err(format!("unsupported pixel size: {other} bits")),
    };
    let (w, h) = (width as usize, height as usize);
    if stride < w * bytes || data.len() < stride * h.saturating_sub(1) + w * bytes {
        return Err("short image".into());
    }
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &data[y * stride..y * stride + w * bytes];
        // The common X11 and PipeWire layouts already have byte-sized channels.
        // Drop the fourth byte without assembling a word and decoding three masks per pixel.
        if f == PixelFormat::BGRX {
            out.extend(row.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]));
            continue;
        }
        if f == PixelFormat::RGBX {
            out.extend(row.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]));
            continue;
        }
        for px in row.chunks_exact(bytes) {
            let mut v = 0u32;
            for (i, b) in px.iter().enumerate() {
                let shift = if f.lsb_first { 8 * i } else { 8 * (bytes - 1 - i) };
                v |= (*b as u32) << shift;
            }
            out.extend_from_slice(&[
                channel(v, f.red_mask),
                channel(v, f.green_mask),
                channel(v, f.blue_mask),
            ]);
        }
    }
    Ok(out)
}

/// X11 scanline length in bytes for a ZPixmap row.
pub fn x11_stride(width: u32, bits_per_pixel: u8, scanline_pad: u8) -> usize {
    let bits = width as usize * bits_per_pixel as usize;
    let pad = scanline_pad.max(8) as usize;
    bits.div_ceil(pad) * pad / 8
}

/// An RGB image. Private-mode frames start black: only the target's pixels
/// are pasted in, so nothing else can show.
#[derive(Debug, Clone, PartialEq)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Canvas {
    pub fn black(width: u32, height: u32) -> Canvas {
        Canvas {
            width,
            height,
            rgb: vec![0; width as usize * height as usize * 3],
        }
    }

    /// Paste `src` (RGB, `sw` x `sh`) with its top-left at (`dx`, `dy`) in
    /// canvas pixels, writing only inside `clip` (`[x, y, w, h]`, canvas
    /// pixels). Returns the number of pixels written.
    pub fn paste(&mut self, src: &[u8], sw: u32, sh: u32, dx: i64, dy: i64, clip: [i64; 4]) -> usize {
        let x1 = dx.max(clip[0]).max(0);
        let y1 = dy.max(clip[1]).max(0);
        let x2 = (dx + sw as i64).min(clip[0] + clip[2]).min(self.width as i64);
        let y2 = (dy + sh as i64).min(clip[1] + clip[3]).min(self.height as i64);
        if x2 <= x1 || y2 <= y1 || src.len() < sw as usize * sh as usize * 3 {
            return 0;
        }
        let n = (x2 - x1) as usize;
        for y in y1..y2 {
            let s = (((y - dy) as usize) * sw as usize + (x1 - dx) as usize) * 3;
            let d = ((y as usize) * self.width as usize + x1 as usize) * 3;
            self.rgb[d..d + n * 3].copy_from_slice(&src[s..s + n * 3]);
        }
        n * (y2 - y1) as usize
    }

    /// Scale down to `max_w` wide when it is wider: each new pixel is the
    /// average of the area it covers, parts of pixels at its edges included.
    pub fn fit_width(self, max_w: u32) -> Canvas {
        if self.width <= max_w || max_w == 0 || self.height == 0 {
            return self;
        }
        let (sw, sh, w) = (self.width as usize, self.height as usize, max_w as usize);
        let h = ((sh * w + sw / 2) / sw).max(1);
        let (columns, rows) = (spans(sw, w), spans(sh, h));
        // One source row at the new width, 8.8 fixed point; the row where two
        // new rows meet is used by both.
        let mut line = vec![0u16; w * 3];
        let mut line_of = usize::MAX;
        let mut sums = vec![0u64; w * 3];
        let mut rgb = Vec::with_capacity(w * h * 3);
        for (first, shares) in &rows {
            sums.fill(0);
            for (i, &share) in shares.iter().enumerate() {
                let y = first + i;
                if line_of != y {
                    let source = &self.rgb[y * sw * 3..(y + 1) * sw * 3];
                    for (out, (first, shares)) in line.as_chunks_mut::<3>().0.iter_mut().zip(&columns) {
                        let mut sum = [0u64; 3];
                        for (px, &share) in source[first * 3..].as_chunks::<3>().0.iter().zip(shares) {
                            for (s, &v) in sum.iter_mut().zip(px) {
                                *s += v as u64 * share;
                            }
                        }
                        for (o, s) in out.iter_mut().zip(sum) {
                            *o = (s * 256 / sw as u64) as u16;
                        }
                    }
                    line_of = y;
                }
                for (sum, &v) in sums.iter_mut().zip(&line) {
                    *sum += v as u64 * share;
                }
            }
            let whole = sh as u64 * 256;
            rgb.extend(sums.iter().map(|s| ((s + whole / 2) / whole) as u8));
        }
        Canvas {
            width: max_w,
            height: h as u32,
            rgb,
        }
    }

    /// The luma samples the session's change gate compares (`FrameGate::grid`
    /// on this picture): an unchanged screen is not sent again and again.
    pub fn grid(&self) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        if w == 0 || h == 0 || self.rgb.len() < w * h * 3 {
            return Vec::new();
        }
        // The gate reads BGRA: give it just the points it would look at.
        let mut points = Vec::with_capacity(COLS * ROWS * 4);
        for r in 0..ROWS {
            let y = (h - 1).min((r * h + h / 2) / ROWS);
            for c in 0..COLS {
                let x = (w - 1).min((c * w + w / 2) / COLS);
                let p = (y * w + x) * 3;
                points.extend_from_slice(&[self.rgb[p + 2], self.rgb[p + 1], self.rgb[p], 0]);
            }
        }
        FrameGate::grid(&points, COLS, ROWS, COLS * 4)
    }
    pub fn jpeg(&self, quality: u8) -> Result<Vec<u8>, String> {
        let (w, h) = (u16::try_from(self.width), u16::try_from(self.height));
        let (Ok(w), Ok(h)) = (w, h) else {
            return Err("frame too large for JPEG".into());
        };
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, quality)
            .encode(&self.rgb, w, h, jpeg_encoder::ColorType::Rgb)
            .map_err(|e| format!("jpeg: {e}"))?;
        Ok(out)
    }
}

/// How `to` pixels share out `from` larger ones: for each, the first source
/// pixel it covers and its share of that and the following ones. The shares
/// of one pixel add up to `from`.
fn spans(from: usize, to: usize) -> Vec<(usize, Vec<u64>)> {
    (0..to)
        .map(|i| {
            // Every source pixel is `to` units long, every new one `from`.
            let (start, end) = (i * from, (i + 1) * from);
            let first = start / to;
            let shares = (first..end.div_ceil(to))
                .map(|p| (end.min((p + 1) * to) - start.max(p * to)) as u64)
                .collect();
            (first, shares)
        })
        .collect()
}

/// Canvases to frames. The screen is looked at four times a second and mostly
/// has not changed: the same picture is not compressed again.
#[derive(Default)]
pub struct Encoder {
    last: Option<(Canvas, Vec<u8>)>,
}

impl Encoder {
    pub fn frame(&mut self, canvas: Canvas, owner: Option<TargetBinding>) -> Result<Frame, String> {
        let canvas = canvas.fit_width(MAX_FRAME_WIDTH);
        let jpeg = match &self.last {
            Some((last, jpeg)) if *last == canvas => jpeg.clone(),
            _ => canvas.jpeg(JPEG_QUALITY)?,
        };
        let frame = Frame {
            jpeg: jpeg.clone(),
            width: canvas.width,
            height: canvas.height,
            owner,
            grid: Some(canvas.grid()),
        };
        self.last = Some((canvas, jpeg));
        Ok(frame)
    }
}

/// Global points `[x, y, w, h]` to canvas pixels for a canvas showing `region`.
pub fn to_canvas(rect: [f64; 4], region: [f64; 4], size: [u32; 2]) -> [i64; 4] {
    let sx = size[0] as f64 / region[2];
    let sy = size[1] as f64 / region[3];
    let x = ((rect[0] - region[0]) * sx).round() as i64;
    let y = ((rect[1] - region[1]) * sy).round() as i64;
    [x, y, (rect[2] * sx).round() as i64, (rect[3] * sy).round() as i64]
}

/// Frames wider than this are scaled down before encoding.
pub const MAX_FRAME_WIDTH: u32 = 1920;
pub const JPEG_QUALITY: u8 = 70;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_layouts_ignore_alpha_and_padding_between_rows() {
        let data = [
            1, 2, 3, 91, 4, 5, 6, 92, 81, 82, 83, // two pixels and three padding bytes
            7, 8, 9, 93, 10, 11, 12, 94, // no padding after the last row
        ];
        for (format, expected) in [
            (PixelFormat::BGRX, [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]),
            (PixelFormat::RGBX, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]),
        ] {
            assert_eq!(to_rgb(&data, 2, 2, 11, format).unwrap(), expected);
            assert!(to_rgb(&data[..18], 2, 2, 11, format).is_err());
            assert!(to_rgb(&data, 2, 2, 7, format).is_err());
        }
    }

    #[test]
    fn packed_bgr_keeps_its_three_byte_pixels() {
        let bgr = PixelFormat {
            bits_per_pixel: 24,
            ..PixelFormat::BGRX
        };
        assert_eq!(to_rgb(&[1, 2, 3, 4, 5, 6], 2, 1, 6, bgr).unwrap(), [3, 2, 1, 6, 5, 4]);
    }

    #[test]
    fn converts_x11_and_pipewire_layouts() {
        // Two BGRX pixels: red, then blue; 4 bytes of row padding.
        let data = [0, 0, 255, 0, 255, 0, 0, 0, 9, 9, 9, 9];
        assert_eq!(
            to_rgb(&data, 2, 1, 12, PixelFormat::BGRX).unwrap(),
            vec![255, 0, 0, 0, 0, 255]
        );
        let rgbx = [10, 20, 30, 0];
        assert_eq!(to_rgb(&rgbx, 1, 1, 4, PixelFormat::RGBX).unwrap(), vec![10, 20, 30]);
        let msb = PixelFormat {
            lsb_first: false,
            ..PixelFormat::BGRX
        };
        assert_eq!(to_rgb(&[0, 1, 2, 3], 1, 1, 4, msb).unwrap(), vec![1, 2, 3]);
        let rgb565 = PixelFormat {
            bits_per_pixel: 32,
            red_mask: 0xf800,
            green_mask: 0x07e0,
            blue_mask: 0x1f,
            lsb_first: true,
        };
        assert_eq!(
            to_rgb(&[0xff, 0xff, 0, 0], 1, 1, 4, rgb565).unwrap(),
            vec![255, 255, 255]
        );
        assert!(
            to_rgb(&data, 4, 1, 12, PixelFormat::BGRX).is_err(),
            "row longer than the stride"
        );
        assert!(to_rgb(&data, 3, 2, 12, PixelFormat::BGRX).is_err(), "short image");
        assert!(
            to_rgb(
                &data,
                1,
                1,
                4,
                PixelFormat {
                    bits_per_pixel: 16,
                    ..PixelFormat::BGRX
                }
            )
            .is_err()
        );
        assert_eq!(x11_stride(3, 32, 32), 12);
        assert_eq!(x11_stride(3, 24, 32), 12);
    }

    #[test]
    fn paste_writes_only_inside_the_clip() {
        let mut c = Canvas::black(4, 4);
        let white = vec![255u8; 3 * 3 * 3];
        // A 3x3 window at (1,1), but only its top-left 2x2 is the target's.
        assert_eq!(c.paste(&white, 3, 3, 1, 1, [1, 1, 2, 2]), 4);
        let lit: Vec<usize> = (0..16).filter(|i| c.rgb[i * 3] == 255).collect();
        assert_eq!(lit, vec![5, 6, 9, 10]);
        assert_eq!(c.paste(&white, 3, 3, 10, 10, [0, 0, 4, 4]), 0, "outside the canvas");
        assert_eq!(c.paste(&white[..5], 3, 3, 0, 0, [0, 0, 4, 4]), 0, "short source");
    }

    #[test]
    fn a_wide_screen_keeps_the_full_frame_width() {
        // 2560 x 1440 became 1280 x 720 when only whole factors were used.
        let big = Canvas::black(2560, 1440).fit_width(MAX_FRAME_WIDTH);
        assert_eq!((big.width, big.height), (1920, 1080));
        assert_eq!(big.rgb.len(), 1920 * 1080 * 3);
        assert_eq!(Canvas::black(1920, 1200).fit_width(MAX_FRAME_WIDTH).height, 1200, "left as it is");
        // Three pixels on two: each takes one and a half.
        let row = |v: &[u8]| Canvas {
            width: v.len() as u32,
            height: 1,
            rgb: v.iter().flat_map(|v| [*v; 3]).collect(),
        };
        assert_eq!(row(&[0, 90, 240]).fit_width(2).rgb, [30, 30, 30, 190, 190, 190]);
        assert_eq!(row(&[255; 7]).fit_width(3).rgb, [255; 9], "white stays white");
        // Down a column too, and the colours stay apart.
        let tall = Canvas {
            width: 2,
            height: 4,
            rgb: [[10, 0, 200]; 4].iter().chain(&[[30, 0, 100]; 4]).flatten().copied().collect(),
        };
        let small = tall.fit_width(1);
        assert_eq!((small.width, small.height), (1, 2));
        assert_eq!(small.rgb, [10, 0, 200, 30, 0, 100]);
        for (from, to) in [(2560, 1920), (3840, 1920), (1921, 1920), (7, 3)] {
            let spans = spans(from, to);
            assert_eq!(spans.len(), to);
            assert!(spans.iter().all(|(_, s)| s.iter().sum::<u64>() == from as u64), "{from} on {to}");
            let (first, shares) = spans.last().unwrap();
            assert_eq!(first + shares.len(), from, "to the last pixel, not past it");
        }
    }

    #[test]
    fn frames_carry_the_samples_the_change_gate_compares() {
        let mut canvas = Canvas::black(872, 576);
        canvas.rgb.fill(240);
        // The same samples as the core takes from the BGRA pixels.
        for (i, p) in canvas.rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            p[0] = (i % 251) as u8;
            p[2] = (i % 13) as u8;
        }
        let bgra: Vec<u8> = canvas.rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0], 0]).collect();
        assert_eq!(canvas.grid(), FrameGate::grid(&bgra, 872, 576, 872 * 4));
        assert!(Canvas::black(0, 0).grid().is_empty());

        let mut encoder = Encoder::default();
        let mut gate = FrameGate::default();
        let a = encoder.frame(canvas.clone(), None).unwrap();
        let b = encoder.frame(canvas.clone(), None).unwrap();
        assert_eq!(a.jpeg, b.jpeg);
        assert!(gate.feed(a.grid.as_deref().unwrap(), 872, 576).is_some());
        assert_eq!(gate.feed(b.grid.as_deref().unwrap(), 872, 576), None, "unchanged");
        for y in 100..140 {
            canvas.rgb[(y * 872 + 100) * 3..(y * 872 + 160) * 3].fill(0);
        }
        let c = encoder.frame(canvas, None).unwrap();
        assert_ne!(c.jpeg, a.jpeg, "a new picture is compressed anew");
        assert!(gate.feed(c.grid.as_deref().unwrap(), 872, 576).is_some());
    }

    #[test]
    fn downscales_and_encodes_jpeg() {
        let mut c = Canvas::black(8, 4);
        c.rgb.iter_mut().step_by(3).for_each(|r| *r = 200);
        let small = c.fit_width(4);
        assert_eq!((small.width, small.height, small.rgb[0]), (4, 2, 200));
        let jpeg = small.jpeg(JPEG_QUALITY).unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        assert_eq!(
            to_canvas([110.0, 120.0, 50.0, 40.0], [100.0, 100.0, 200.0, 100.0], [400, 200]),
            [20, 40, 100, 80]
        );
    }
}
