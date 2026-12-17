//! Pixels from JPEG frames, for what the Python brain does with Pillow:
//! `inspect` zoom crops (crop, bicubic enlargement, JPEG at quality 80),
//! `copy` crops (PNG) and the frame guard's lit-pixel count (`privacy.py`).
//!
//! Decoding is zune-jpeg (pure Rust). Encoding is a small baseline JPEG
//! encoder written here (standard Annex K tables, IJG quality scaling, 4:4:4
//! YCbCr): no further crate. Pixels are not bit-exact with Pillow's (another
//! IDCT, another encoder); sizes, crops and thresholds are.

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

/// An 8-bit RGB image, rows top to bottom.
#[derive(Debug, Clone, PartialEq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Decode a JPEG frame to RGB (at most `crate::jpeg::MAX_PIXELS`).
pub fn decode(jpeg: &[u8]) -> Result<Rgb, String> {
    let (w, h) = crate::jpeg::size(jpeg).map_err(str::to_string)?;
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(w as usize)
        .set_max_height(h as usize);
    let mut d = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let data = d.decode().map_err(|e| format!("cannot decode the JPEG frame ({e:?})"))?;
    let (w, h) = d.dimensions().ok_or("cannot decode the JPEG frame")?;
    if data.len() != w * h * 3 {
        return Err("cannot decode the JPEG frame (short pixel data)".into());
    }
    Ok(Rgb {
        width: w as u32,
        height: h as u32,
        data,
    })
}

impl Rgb {
    /// Pillow's `convert("L")`: L = R*299/1000 + G*587/1000 + B*114/1000.
    pub fn gray(&self) -> Vec<u8> {
        self.data
            .chunks_exact(3)
            .map(|p| ((p[0] as u32 * 19595 + p[1] as u32 * 38470 + p[2] as u32 * 7471 + 0x8000) >> 16) as u8)
            .collect()
    }

    /// `crop((left, top, right, bottom))`, the box inside the image.
    pub fn crop(&self, left: u32, top: u32, right: u32, bottom: u32) -> Rgb {
        let (right, bottom) = (right.min(self.width), bottom.min(self.height));
        let (w, h) = (right.saturating_sub(left), bottom.saturating_sub(top));
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in top..top + h {
            let start = ((y * self.width + left) * 3) as usize;
            data.extend_from_slice(&self.data[start..start + (w * 3) as usize]);
        }
        Rgb { width: w, height: h, data }
    }

    /// Pillow's `resize((w, h))` with its default bicubic filter (a = -0.5),
    /// separable, the support widened when shrinking.
    pub fn resize(&self, width: u32, height: u32) -> Rgb {
        let horizontal = resample_axis(&self.data, self.width, self.height, width, true);
        let data = resample_axis(&horizontal, width, self.height, height, false);
        Rgb { width, height, data }
    }
}

fn bicubic(x: f64) -> f64 {
    let a = -0.5;
    let x = x.abs();
    if x < 1.0 {
        ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0
    } else if x < 2.0 {
        (((x - 5.0) * x + 8.0) * x - 4.0) * a
    } else {
        0.0
    }
}

/// One pass of Pillow's `ImagingResample` along x (`horizontal`) or y.
fn resample_axis(src: &[u8], w: u32, h: u32, out: u32, horizontal: bool) -> Vec<u8> {
    let (inn, other) = if horizontal { (w, h) } else { (h, w) };
    let scale = inn as f64 / out.max(1) as f64;
    let filterscale = scale.max(1.0);
    let support = 2.0 * filterscale;
    // Per output position: first input index and normalized weights.
    let taps: Vec<(usize, Vec<f64>)> = (0..out)
        .map(|i| {
            let center = (i as f64 + 0.5) * scale;
            let xmin = ((center - support + 0.5).floor().max(0.0)) as usize;
            let xmax = ((center + support + 0.5).floor().min(inn as f64)) as usize;
            let mut ws: Vec<f64> =
                (xmin..xmax).map(|j| bicubic((j as f64 - center + 0.5) / filterscale)).collect();
            let total: f64 = ws.iter().sum();
            if total != 0.0 {
                ws.iter_mut().for_each(|v| *v /= total);
            }
            (xmin, ws)
        })
        .collect();
    let (ow, oh) = if horizontal { (out, h) } else { (w, out) };
    let mut dst = vec![0u8; (ow * oh * 3) as usize];
    for o in 0..other {
        for (i, (start, ws)) in taps.iter().enumerate() {
            let mut acc = [0.0f64; 3];
            for (k, wgt) in ws.iter().enumerate() {
                let j = start + k;
                let idx = if horizontal { (o as usize * w as usize + j) * 3 } else { (j * w as usize + o as usize) * 3 };
                for c in 0..3 {
                    acc[c] += src[idx + c] as f64 * wgt;
                }
            }
            let didx = if horizontal { (o as usize * ow as usize + i) * 3 } else { (i * ow as usize + o as usize) * 3 };
            for c in 0..3 {
                dst[didx + c] = acc[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

// ------------------------------------------------------------------ JPEG encoder

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61,
    54, 47, 55, 62, 63,
];

const LUMA_Q: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29,
    51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121,
    120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

const CHROMA_Q: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14,
    0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09,
    0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a,
    0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65,
    0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88,
    0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9,
    0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
    0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
    0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];
const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32,
    0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16,
    0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39,
    0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64,
    0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86,
    0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8,
    0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9,
    0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

/// (code, length) per symbol, from a table's code counts and symbols.
fn huffman_codes(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut out = [(0u16, 0u8); 256];
    let (mut code, mut k) = (0u16, 0);
    for (len, &count) in bits.iter().enumerate() {
        for _ in 0..count {
            out[vals[k] as usize] = (code, len as u8 + 1);
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    out
}

/// IJG quality scaling of a base table.
fn scaled(base: &[u16; 64], quality: u8) -> [u16; 64] {
    let q = quality.clamp(1, 100) as u32;
    let s = if q < 50 { 5000 / q } else { 200 - 2 * q };
    base.map(|b| ((b as u32 * s + 50) / 100).clamp(1, 255) as u16)
}

struct Bits {
    out: Vec<u8>,
    acc: u32,
    n: u8,
}

impl Bits {
    fn put(&mut self, code: u16, len: u8) {
        for i in (0..len).rev() {
            self.acc = (self.acc << 1) | ((code >> i) & 1) as u32;
            self.n += 1;
            if self.n == 8 {
                let b = self.acc as u8;
                self.out.push(b);
                if b == 0xFF {
                    self.out.push(0); // byte stuffing
                }
                self.acc = 0;
                self.n = 0;
            }
        }
    }

    fn flush(&mut self) {
        while self.n != 0 {
            self.put(1, 1); // pad with ones
        }
    }
}

/// The magnitude category and its bits (JPEG's VLI coding).
fn category(v: i32) -> (u8, u16) {
    let a = v.unsigned_abs();
    let size = (32 - a.leading_zeros()) as u8;
    let bits = if v < 0 { (v - 1) as u16 & ((1u32 << size) - 1) as u16 } else { v as u16 };
    (size, bits)
}

fn fdct(block: &mut [f64; 64]) {
    let mut tmp = [0.0f64; 64];
    let c = |u: usize| if u == 0 { std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
    static COS: std::sync::OnceLock<[f64; 64]> = std::sync::OnceLock::new();
    let cos = COS.get_or_init(|| {
        std::array::from_fn(|i| (((2 * (i / 8) + 1) * (i % 8)) as f64 * std::f64::consts::PI / 16.0).cos())
    });
    for y in 0..8 {
        for u in 0..8 {
            let s: f64 = (0..8).map(|x| block[y * 8 + x] * cos[x * 8 + u]).sum();
            tmp[y * 8 + u] = s * c(u) / 2.0;
        }
    }
    for u in 0..8 {
        for v in 0..8 {
            let s: f64 = (0..8).map(|y| tmp[y * 8 + u] * cos[y * 8 + v]).sum();
            block[v * 8 + u] = s * c(v) / 2.0;
        }
    }
}

/// A baseline JPEG (JFIF, 4:4:4 YCbCr) of `img` at IJG `quality`.
pub fn encode(img: &Rgb, quality: u8) -> Vec<u8> {
    let (w, h) = (img.width.max(1) as usize, img.height.max(1) as usize);
    let (lq, cq) = (scaled(&LUMA_Q, quality), scaled(&CHROMA_Q, quality));
    let mut out = vec![0xFF, 0xD8];
    // APP0 JFIF 1.01, no density.
    out.extend([0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]);
    for (id, q) in [(0u8, &lq), (1u8, &cq)] {
        out.extend([0xFF, 0xDB, 0, 67, id]);
        out.extend(ZIGZAG.iter().map(|&z| q[z] as u8));
    }
    out.extend([0xFF, 0xC0, 0, 17, 8, (h >> 8) as u8, h as u8, (w >> 8) as u8, w as u8, 3]);
    out.extend([1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    for (class_id, bits, vals) in [
        (0x00u8, &DC_LUMA_BITS, &DC_VALS[..]),
        (0x10, &AC_LUMA_BITS, &AC_LUMA_VALS[..]),
        (0x01, &DC_CHROMA_BITS, &DC_VALS[..]),
        (0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS[..]),
    ] {
        let len = 2 + 1 + 16 + vals.len();
        out.extend([0xFF, 0xC4, (len >> 8) as u8, len as u8, class_id]);
        out.extend(bits.iter());
        out.extend(vals.iter());
    }
    out.extend([0xFF, 0xDA, 0, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
    let dc = [huffman_codes(&DC_LUMA_BITS, &DC_VALS), huffman_codes(&DC_CHROMA_BITS, &DC_VALS)];
    let ac = [huffman_codes(&AC_LUMA_BITS, &AC_LUMA_VALS), huffman_codes(&AC_CHROMA_BITS, &AC_CHROMA_VALS)];
    let mut bits = Bits { out: vec![], acc: 0, n: 0 };
    let mut pred = [0i32; 3];
    let pixel = |x: usize, y: usize| {
        let i = (y.min(h - 1) * img.width as usize + x.min(w - 1)) * 3;
        if img.data.len() < i + 3 {
            return (0.0, 0.0, 0.0);
        }
        let (r, g, b) = (img.data[i] as f64, img.data[i + 1] as f64, img.data[i + 2] as f64);
        (
            0.299 * r + 0.587 * g + 0.114 * b,
            -0.168_735_9 * r - 0.331_264_1 * g + 0.5 * b + 128.0,
            0.5 * r - 0.418_687_6 * g - 0.081_312_4 * b + 128.0,
        )
    };
    for by in (0..h).step_by(8) {
        for bx in (0..w).step_by(8) {
            let mut blocks = [[0.0f64; 64]; 3];
            for y in 0..8 {
                for x in 0..8 {
                    let (yy, cb, cr) = pixel(bx + x, by + y);
                    blocks[0][y * 8 + x] = yy - 128.0;
                    blocks[1][y * 8 + x] = cb - 128.0;
                    blocks[2][y * 8 + x] = cr - 128.0;
                }
            }
            for (comp, block) in blocks.iter_mut().enumerate() {
                fdct(block);
                let (q, t) = if comp == 0 { (&lq, 0) } else { (&cq, 1) };
                let coef: Vec<i32> = ZIGZAG.iter().map(|&z| (block[z] / q[z] as f64).round() as i32).collect();
                let (size, v) = category(coef[0] - pred[comp]);
                pred[comp] = coef[0];
                let (code, len) = dc[t][size as usize];
                bits.put(code, len);
                bits.put(v, size);
                let mut run = 0;
                for &c in &coef[1..] {
                    if c == 0 {
                        run += 1;
                        continue;
                    }
                    while run > 15 {
                        let (code, len) = ac[t][0xF0];
                        bits.put(code, len);
                        run -= 16;
                    }
                    let (size, v) = category(c);
                    let (code, len) = ac[t][(run << 4 | size as usize) & 0xFF];
                    bits.put(code, len);
                    bits.put(v, size);
                    run = 0;
                }
                if run > 0 {
                    let (code, len) = ac[t][0x00];
                    bits.put(code, len);
                }
            }
        }
    }
    bits.flush();
    out.extend(bits.out);
    out.extend([0xFF, 0xD9]);
    out
}

/// A PNG of `img` (8-bit RGB, no filter, stored deflate blocks), for
/// `copy`: the client decodes it, so size matters less than no new crate.
pub fn png(img: &Rgb) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend(kind);
        out.extend(data);
        let crc = crc32(&out[start..]);
        out.extend(crc.to_be_bytes());
    }
    let row = img.width as usize * 3;
    let mut raw = Vec::with_capacity((row + 1) * img.height as usize);
    for y in 0..img.height as usize {
        raw.push(0); // filter: none
        raw.extend_from_slice(&img.data[y * row..(y + 1) * row]);
    }
    // zlib: no compression, then stored blocks of at most 65535 bytes.
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = if raw.is_empty() { vec![&[]] } else { raw.chunks(65535).collect() };
    for (i, b) in blocks.iter().enumerate() {
        z.push((i + 1 == blocks.len()) as u8);
        z.extend((b.len() as u16).to_le_bytes());
        z.extend((!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &v in &raw {
        a = (a + v as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend(((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = vec![];
    ihdr.extend(img.width.to_be_bytes());
    ihdr.extend(img.height.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &v in data {
        c ^= v as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// `_inspect`'s zoom: the box (left, top, right, bottom) of the frame,
/// enlarged up to 4x so its longer side is at most 640 px, as JPEG at
/// quality 80. Returns (jpeg, width, height).
pub fn zoom(frame_jpeg: &[u8], left: u32, top: u32, right: u32, bottom: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let img = decode(frame_jpeg)?;
    let mut crop = img.crop(left, top, right, bottom);
    let scale = (640.0 / crop.width.max(crop.height).max(1) as f64).min(4.0);
    if scale > 1.0 {
        // Pillow: int(width * scale).
        let (w, h) = ((crop.width as f64 * scale) as u32, (crop.height as f64 * scale) as u32);
        crop = crop.resize(w, h);
    }
    Ok((encode(&crop, 80), crop.width, crop.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(w: u32, h: u32) -> Rgb {
        let mut data = vec![];
        for y in 0..h {
            for x in 0..w {
                data.extend([(x * 255 / w) as u8, (y * 255 / h) as u8, if (x / 8 + y / 8) % 2 == 0 { 40 } else { 220 }]);
            }
        }
        Rgb { width: w, height: h, data }
    }

    #[test]
    fn tables_are_complete() {
        assert_eq!(AC_LUMA_BITS.iter().map(|&b| b as usize).sum::<usize>(), AC_LUMA_VALS.len());
        assert_eq!(AC_CHROMA_BITS.iter().map(|&b| b as usize).sum::<usize>(), AC_CHROMA_VALS.len());
        assert_eq!(DC_LUMA_BITS.iter().map(|&b| b as usize).sum::<usize>(), DC_VALS.len());
        assert_eq!(DC_CHROMA_BITS.iter().map(|&b| b as usize).sum::<usize>(), DC_VALS.len());
        assert_eq!(category(-3), (2, 0b00));
        assert_eq!(category(5), (3, 0b101));
    }

    #[test]
    fn encode_then_decode_round_trips() {
        for (w, h) in [(37, 21), (64, 64), (1, 1), (130, 9)] {
            let img = pattern(w, h);
            let jpeg = encode(&img, 90);
            assert_eq!(crate::jpeg::size(&jpeg), Ok((w, h)));
            let back = decode(&jpeg).unwrap();
            assert_eq!((back.width, back.height), (w, h));
            let err: f64 = img.data.iter().zip(&back.data).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>()
                / img.data.len() as f64;
            assert!(err < 6.0, "{w}x{h}: mean error {err}");
        }
    }

    #[test]
    fn png_matches_zlib_stored_blocks() {
        // Python: zlib.compress(rows, 0) in IDAT; Pillow reads it back.
        let img = Rgb { width: 2, height: 2, data: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 10, 20, 30] };
        let want = "89504e470d0a1a0a0000000d4948445200000002000000020802000000fdd49a73\
                    00000019494441547801010e00f1ff00ff000000ff00000000ff0a141e1a58033acd98db4b\
                    0000000049454e44ae426082";
        let got: String = png(&img).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(got, want);
        // More than one stored block.
        let big = pattern(300, 100);
        let p = png(&big);
        assert_eq!(&p[16..24], &[0, 0, 1, 44, 0, 0, 0, 100]);
        assert_eq!(&p[p.len() - 12..], &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]);
    }

    #[test]
    fn zoom_crops_and_enlarges_like_pillow() {
        let frame = encode(&pattern(400, 300), 95);
        let (jpeg, w, h) = zoom(&frame, 10, 20, 110, 70).unwrap();
        // 100x50 -> scale min(4, 640/100) = 4 -> 400x200.
        assert_eq!((w, h), (400, 200));
        assert_eq!(crate::jpeg::size(&jpeg), Ok((400, 200)));
        let (_, w, h) = zoom(&frame, 0, 0, 400, 300).unwrap();
        assert_eq!((w, h), (640, 480));
        let (_, w, h) = zoom(&frame, 0, 0, 400, 300).map(|z| (z.0, z.1, z.2)).unwrap();
        assert_eq!((w, h), (640, 480));
        let big = encode(&pattern(800, 100), 80);
        assert_eq!(zoom(&big, 0, 0, 800, 100).map(|z| (z.1, z.2)), Ok((800, 100)), "never shrunk");
        // A flat colour stays that colour through the bicubic enlargement.
        let flat = Rgb { width: 4, height: 4, data: [200u8, 100, 50].repeat(16) };
        assert!(flat.resize(16, 16).data.chunks(3).all(|p| p == [200, 100, 50]));
    }
}
