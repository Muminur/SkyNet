//! The size of a JPEG frame from its SOF header. The Python brain decodes
//! every new frame with Pillow; B1 only reads the header, which is all the
//! planner needs (no model looks at the pixels yet).

/// The most pixels a frame may have (as in `Session.media`).
pub const MAX_PIXELS: u64 = 16_000_000;

/// (width, height), or an error for anything that is not a baseline or
/// progressive JPEG of a sane size.
pub fn size(data: &[u8]) -> Result<(u32, u32), &'static str> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err("not a JPEG");
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return Err("bad JPEG marker");
        }
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1; // fill byte
            continue;
        }
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 || i + 2 + len > data.len() {
            return Err("truncated JPEG");
        }
        let sof = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if sof {
            if len < 7 {
                return Err("truncated JPEG");
            }
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            if w == 0 || h == 0 {
                return Err("empty JPEG");
            }
            if w as u64 * h as u64 > MAX_PIXELS {
                return Err("frame too large");
            }
            return Ok((w, h));
        }
        if marker == 0xD9 || marker == 0xDA {
            break; // end of image or scan data before any frame header
        }
        i += 2 + len;
    }
    Err("no JPEG frame header")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SOI, an APP0 segment, SOF0 for 1280x720, EOI.
    pub fn tiny(w: u16, h: u16) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x4A, 0x46];
        v.extend([0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        v.extend(h.to_be_bytes());
        v.extend(w.to_be_bytes());
        v.extend([0x01, 0x01, 0x11, 0x00]);
        v.extend([0xFF, 0xD9]);
        v
    }

    #[test]
    fn reads_the_frame_header() {
        assert_eq!(size(&tiny(1280, 720)), Ok((1280, 720)));
        assert!(size(b"\x89PNG....").is_err());
        assert!(size(&tiny(0, 720)).is_err());
        assert_eq!(size(&tiny(65535, 65535)), Err("frame too large"));
        assert!(size(&tiny(1280, 720)[..10]).is_err());
    }

    #[test]
    fn reads_the_client_fixture() {
        let f = include_bytes!("../../../core/fixtures/frame.jpg");
        let (w, h) = size(f).unwrap();
        assert!(w > 0 && h > 0);
    }
}
