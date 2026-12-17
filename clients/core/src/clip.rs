//! `copy X Y W H`: the brain cuts that region from the frame it planned on
//! and sends it with the command as a base64 PNG (`WireCommand.image`). The
//! client puts it on the clipboard as a picture. Here, OS-neutral and
//! tested: the base64 and PNG decoding (zlib inflate included, no crate)
//! and the device-independent bitmap that Windows apps paste. The OS side
//! is a [`Clipboard`] (the Windows client's, or a fake in tests).

/// Where pictures go: the OS clipboard.
pub trait Clipboard {
    /// Replace what is on the clipboard with this picture: `png` as it came
    /// (apps that read PNG get it unchanged) and `dib`, the same pixels as a
    /// BITMAPV5HEADER bitmap (`dibv5`, for every other app).
    fn put_picture(&mut self, png: &[u8], dib: &[u8]) -> Result<(), String>;
}

/// The largest picture accepted (a full frame as PNG is well under this).
pub const MAX_PNG: usize = 12 * 1024 * 1024;
/// The most pixels a picture may have once decoded.
const MAX_PIXELS: u64 = 40_000_000;
const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Standard base64 (padding optional, whitespace ignored).
pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut n) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return Err("not base64".into()),
        };
        acc = (acc << 6) | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
        }
    }
    Ok(out)
}

/// Bits of a deflate stream, least significant first.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    count: u32,
}

impl Bits<'_> {
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        while self.count < n {
            let b = *self.data.get(self.pos).ok_or("the picture's data ends early")?;
            self.pos += 1;
            self.acc |= (b as u64) << self.count;
            self.count += 8;
        }
        let v = (self.acc & ((1u64 << n) - 1)) as u32;
        self.acc >>= n;
        self.count -= n;
        Ok(v)
    }

    /// To the next whole byte (stored blocks).
    fn align(&mut self) {
        self.acc = 0;
        self.count = 0;
    }
}

/// A canonical Huffman code: how many codes of each length, and the
/// symbols in code order (as zlib's puff.c keeps them).
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Huffman, String> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut offs = [0u16; 16];
        for i in 1..15 {
            offs[i + 1] = offs[i] + counts[i];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Ok(Huffman { counts, symbols })
    }

    fn decode(&self, b: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return self.symbols.get((index + code - first) as usize).copied().ok_or_else(|| "bad code".into());
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("the picture's data is damaged".into())
    }
}

const LEN_BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// A zlib stream (RFC 1950 around RFC 1951 deflate), at most `limit` bytes out.
pub fn inflate_zlib(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let header = |i: usize| data.get(i).copied().unwrap_or(0) as u16;
    if data.len() < 2 || header(0) & 0x0F != 8 || (header(0) << 8 | header(1)) % 31 != 0 || header(1) & 0x20 != 0 {
        return Err("not a zlib stream".into());
    }
    let mut b = Bits { data: &data[2..], pos: 0, acc: 0, count: 0 };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = b.bits(1)? == 1;
        match b.bits(2)? {
            0 => {
                b.align();
                let at = b.pos;
                let head = b.data.get(at..at + 4).ok_or("the picture's data ends early")?;
                let len = u16::from_le_bytes([head[0], head[1]]);
                if len != !u16::from_le_bytes([head[2], head[3]]) {
                    return Err("the picture's data is damaged".into());
                }
                let block = b.data.get(at + 4..at + 4 + len as usize).ok_or("the picture's data ends early")?;
                out.extend_from_slice(block);
                b.pos = at + 4 + len as usize;
            }
            1 => {
                let mut lengths = [0u8; 288];
                lengths[..144].fill(8);
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                lengths[280..].fill(8);
                let lit = Huffman::new(&lengths)?;
                let dist = Huffman::new(&[5u8; 30])?;
                codes(&mut b, &mut out, &lit, &dist, limit)?;
            }
            2 => {
                let nlen = b.bits(5)? as usize + 257;
                let ndist = b.bits(5)? as usize + 1;
                let ncode = b.bits(4)? as usize + 4;
                if nlen > 286 || ndist > 30 {
                    return Err("the picture's data is damaged".into());
                }
                const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                let mut cl = [0u8; 19];
                for &i in &ORDER[..ncode] {
                    cl[i] = b.bits(3)? as u8;
                }
                let lencode = Huffman::new(&cl)?;
                let mut lengths = vec![0u8; nlen + ndist];
                let mut i = 0;
                while i < nlen + ndist {
                    let sym = lencode.decode(&mut b)?;
                    let (value, times) = match sym {
                        0..=15 => (sym as u8, 1),
                        16 => (*lengths.get(i.wrapping_sub(1)).ok_or("the picture's data is damaged")?, 3 + b.bits(2)?),
                        17 => (0, 3 + b.bits(3)?),
                        _ => (0, 11 + b.bits(7)?),
                    };
                    for _ in 0..times {
                        *lengths.get_mut(i).ok_or("the picture's data is damaged")? = value;
                        i += 1;
                    }
                }
                let lit = Huffman::new(&lengths[..nlen])?;
                let dist = Huffman::new(&lengths[nlen..])?;
                codes(&mut b, &mut out, &lit, &dist, limit)?;
            }
            _ => return Err("the picture's data is damaged".into()),
        }
        if out.len() > limit {
            return Err("the picture is too large".into());
        }
        if last {
            return Ok(out);
        }
    }
}

fn codes(b: &mut Bits, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman, limit: usize) -> Result<(), String> {
    loop {
        let sym = lit.decode(b)? as usize;
        match sym {
            0..=255 => out.push(sym as u8),
            256 => return Ok(()),
            257..=285 => {
                let i = sym - 257;
                let len = LEN_BASE[i] as usize + b.bits(LEN_EXTRA[i] as u32)? as usize;
                let d = dist.decode(b)? as usize;
                if d >= 30 {
                    return Err("the picture's data is damaged".into());
                }
                let back = DIST_BASE[d] as usize + b.bits(DIST_EXTRA[d] as u32)? as usize;
                if back > out.len() {
                    return Err("the picture's data is damaged".into());
                }
                let start = out.len() - back;
                for k in 0..len {
                    let v = out[start + k];
                    out.push(v);
                }
            }
            _ => return Err("the picture's data is damaged".into()),
        }
        if out.len() > limit {
            return Err("the picture is too large".into());
        }
    }
}

/// A PNG's pixels as RGBA, top row first: 8-bit grey, grey with alpha,
/// RGB or RGBA, not interlaced (what the brains send).
pub fn png_rgba(png: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if png.len() > MAX_PNG || !png.starts_with(&SIGNATURE) {
        return Err("not a PNG".into());
    }
    let (mut at, mut head, mut idat) = (8usize, None, Vec::new());
    while at + 8 <= png.len() {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let kind = &png[at + 4..at + 8];
        let body = png.get(at + 8..at + 8 + len).ok_or("the PNG ends early")?;
        match kind {
            b"IHDR" if body.len() == 13 => head = Some(body.to_vec()),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        at += 12 + len;
    }
    let h = head.ok_or("a PNG without its header")?;
    let (w, ht) = (u32::from_be_bytes(h[0..4].try_into().unwrap()), u32::from_be_bytes(h[4..8].try_into().unwrap()));
    let (depth, color, interlace) = (h[8], h[9], h[12]);
    let channels = match color {
        0 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err(format!("PNG colour type {color} is not supported")),
    };
    if depth != 8 || interlace != 0 {
        return Err("only 8-bit, not interlaced PNGs are supported".into());
    }
    if w == 0 || ht == 0 || w as u64 * ht as u64 > MAX_PIXELS {
        return Err("the picture's size is out of range".into());
    }
    let stride = w as usize * channels;
    let raw = inflate_zlib(&idat, (stride + 1) * ht as usize)?;
    if raw.len() < (stride + 1) * ht as usize {
        return Err("the PNG ends early".into());
    }
    let mut px = vec![0u8; stride * ht as usize];
    for y in 0..ht as usize {
        let filter = raw[y * (stride + 1)];
        let line = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        for x in 0..stride {
            let a = if x >= channels { px[y * stride + x - channels] as i32 } else { 0 };
            let b = if y > 0 { px[(y - 1) * stride + x] as i32 } else { 0 };
            let c = if x >= channels && y > 0 { px[(y - 1) * stride + x - channels] as i32 } else { 0 };
            let add = match filter {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                4 => {
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }
                }
                _ => return Err("the PNG is damaged".into()),
            };
            px[y * stride + x] = (line[x] as i32 + add) as u8;
        }
    }
    let rgba = match channels {
        4 => px,
        3 => px.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        2 => px.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        _ => px.iter().flat_map(|&g| [g, g, g, 255]).collect(),
    };
    Ok((w, ht, rgba))
}

/// The picture as a CF_DIBV5 bitmap: a BITMAPV5HEADER (32-bit BGRA with
/// alpha, sRGB), then the rows bottom-up.
pub fn dibv5(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut d = Vec::with_capacity(124 + rgba.len());
    let u32le = |d: &mut Vec<u8>, v: u32| d.extend_from_slice(&v.to_le_bytes());
    u32le(&mut d, 124); // bV5Size
    u32le(&mut d, w);
    u32le(&mut d, h); // positive: bottom-up
    d.extend_from_slice(&1u16.to_le_bytes()); // planes
    d.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    u32le(&mut d, 3); // BI_BITFIELDS
    u32le(&mut d, w * h * 4);
    u32le(&mut d, 3780); // 96 dpi
    u32le(&mut d, 3780);
    u32le(&mut d, 0);
    u32le(&mut d, 0);
    for mask in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
        u32le(&mut d, mask);
    }
    u32le(&mut d, 0x7352_4742); // LCS_sRGB
    d.extend_from_slice(&[0u8; 36 + 12]); // endpoints, gamma
    u32le(&mut d, 4); // LCS_GM_IMAGES
    u32le(&mut d, 0);
    u32le(&mut d, 0);
    u32le(&mut d, 0);
    let row = w as usize * 4;
    for y in (0..h as usize).rev() {
        for p in rgba[y * row..(y + 1) * row].chunks_exact(4) {
            d.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x2 RGB PNG of one stored block (as the Rust brain writes them).
    #[test]
    fn decodes_pngs_from_both_brains() {
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode("aGk").unwrap(), b"hi");
        assert!(base64_decode("a$").is_err());

        // A stored block: zlib header, BFINAL+stored, LEN, NLEN, the bytes.
        let raw = [0u8, 255, 0, 0, 0, 255, 0, /* row 2 */ 0, 0, 0, 255, 255, 255, 255];
        let mut z = vec![0x78, 0x01, 0x01];
        z.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
        z.extend_from_slice(&raw);
        z.extend_from_slice(&[0, 0, 0, 0]); // adler (not checked)
        let png = png_with(2, 2, 2, &z);
        let (w, h, rgba) = png_rgba(&png).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba, [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
        let dib = dibv5(w, h, &rgba);
        assert_eq!(dib.len(), 124 + 16);
        assert_eq!(&dib[..4], &124u32.to_le_bytes());
        // Bottom-up BGRA: the bottom-left blue pixel first.
        assert_eq!(&dib[124..128], &[255, 0, 0, 255]);
        assert_eq!(&dib[132..136], &[0, 0, 255, 255], "then the top-left red one");
    }

    #[test]
    fn inflates_fixed_and_dynamic_huffman() {
        // zlib.compress(b"abcabcabcabcabcabc", 9): fixed Huffman with a back reference.
        let fixed = [120, 218, 75, 76, 74, 78, 68, 69, 0, 65, 124, 6, 229];
        assert_eq!(inflate_zlib(&fixed, 1000).unwrap(), b"abcabcabcabcabcabc");
        assert!(inflate_zlib(&fixed, 4).is_err(), "over the limit");
        assert!(inflate_zlib(&fixed[..5], 1000).is_err(), "cut short");
        assert!(inflate_zlib(b"no", 10).is_err());
        // 400 random letters through zlib at level 9: dynamic Huffman codes.
        let dynamic = base64_decode(DYNAMIC_Z).unwrap();
        assert_eq!((dynamic[2] >> 1) & 3, 2, "a dynamic block");
        assert_eq!(inflate_zlib(&dynamic, 10_000).unwrap(), base64_decode(DYNAMIC_TEXT).unwrap());
    }

    const DYNAMIC_Z: &str = "eNoVjlmSxTAIA6/iqwmCExwHvL4spx8Pf6pCrd45DcBJG1yAfEJQMipJ7w21pf9M8WSnGstkarVvSuWHii42PX/71S6NEnh+ghrdjjvHBvKT34PtxMBbatiPqc1auIDVW6P3jKPOHH86FJdyJ4N8kR5JycA5FaFc5HfqVGEwyxBYY4ng07XXnab3MR9c3wwlrSPrCRskMx3LAHVpa1+DfeFFmxqRXWaLQM/xLA92iCtPx+txYP4H/cT986NLD+HdgqQnyOamNxDEZJtNc7hVISS2HWK9w4aGgUEafu9mnEM/EO50pQc3M4HbFQb3tv64FFqke5A/lDeBSHR52y5+/gEE1KHk";
    const DYNAMIC_TEXT: &str = "Z2NqdGFhb2JpcmFvZWFhbGthZWFwbGFxYmVzc3JhcXJqYWVhcGJma2NvYnFmcHVjYnJxc2RpYnB2YXFhc2VudW9semdtcm1pZmUgY3V6ZWFxZm9uaHdsZnJhYm9rY3loY25rYXRheXBxIGdodWlybnIgbWFhZW51dGFhd3VmdHF1bGZ2aXRpYW1pY3NibmFlemZieGVqam5hY2xqcGVibHBldmtpdWllY2FjY2V0ZWFucmNlZmFja29pc3FnYnVvc3R1eGFtenUgcGpqampibnNqYWRhZWxjYmhyYWJhcWNvYmlzYWFlc2ljc2VpcmluYmJubW5uZmFjYnhoeGVudWNvYWVvaWN1b2F5b2Z0YXVlb2ljaXplb296b2hzZXMgIHlkIGVqeCBlZG9uaXdhYSBlbmVkdXJpbCB3aWlhZWJlbmRoZW5zc2FudGkgdGF0YmkgdnlkbmNsIHNoYSB3am1qeGF3Y2NiYWNybSB0Y3NybnRpY3BwYmFhIHd0Ym94YmxkZWFlZWZvZXlyZ2Vvaw==";

    #[test]
    fn unfilters_rows() {
        // Grey with alpha: row 1 Sub, row 2 Up, row 3 Average, row 4 Paeth.
        let raw = [1u8, 10, 20, 5, 5, 2, 1, 1, 1, 1, 3, 2, 2, 2, 2, 4, 1, 1, 1, 1];
        let mut z = vec![0x78, 0x01, 0x01];
        z.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
        z.extend_from_slice(&raw);
        let (_, _, rgba) = png_rgba(&png_with(2, 4, 4, &z)).unwrap();
        let grey: Vec<(u8, u8)> = rgba.chunks(4).map(|p| (p[0], p[3])).collect();
        // Sub: 10,20 then +10,20 = 15,25. Up: +1 each. Average: (left + up) / 2 + 2. Paeth: +1 with the predictor.
        assert_eq!(&grey[..4], &[(10, 20), (15, 25), (11, 21), (16, 26)]);
        assert_eq!(grey[4], (5 + 2, 10 + 2), "(0 + 11) / 2 + 2, (0 + 21) / 2 + 2");
        assert_eq!(grey[5], ((7 + 16) / 2 + 2, (12 + 26) / 2 + 2));
        assert_eq!(grey[6], (8, 13), "Paeth picks up (7, 12) at the left edge, +1");
    }

    /// A PNG around a zlib stream of filtered rows.
    fn png_with(w: u32, h: u32, color: u8, z: &[u8]) -> Vec<u8> {
        let mut p = SIGNATURE.to_vec();
        let mut chunk = |kind: &[u8], body: &[u8]| {
            p.extend_from_slice(&(body.len() as u32).to_be_bytes());
            p.extend_from_slice(kind);
            p.extend_from_slice(body);
            p.extend_from_slice(&[0, 0, 0, 0]); // crc (not checked)
        };
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, color, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", z);
        chunk(b"IEND", &[]);
        p
    }

    #[test]
    fn refuses_what_is_not_a_picture() {
        assert!(png_rgba(b"GIF89a").is_err());
        assert!(png_rgba(&png_with(0, 2, 2, &[0x78, 0x01])).is_err(), "no width");
        assert!(png_rgba(&png_with(2, 2, 3, &[0x78, 0x01])).is_err(), "palette");
    }
}
