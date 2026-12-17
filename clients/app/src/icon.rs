//! The SkyNet mark for the tray, the windows and the installer: a white
//! pointer with two voice arcs on an orange tile. Every picture is rendered
//! from `assets/brand/skynet-mark.svg` (and `skynet-mark-small.svg` for 16
//! to 24 px) by `packaging/brand/build-brand.ps1`; nothing is drawn here.

/// The icon resource `build.rs` puts in skynet.exe (and skynet-brain.exe):
/// what Explorer and the taskbar show, and what the tray loads at the size
/// Windows asks for.
pub const RESOURCE_ID: u16 = 1;

/// The sizes in `skynet.ico`: the Start menu, the taskbar, the tray,
/// Explorer and Apps & features, at 100% to 250% scaling. 16 to 24 px are
/// the small mark, the rest the full one.
pub const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

/// `skynet.ico` for the installer (shortcut and Apps & features) and the
/// exe's icon resource: PNG images, one per `ICO_SIZES`.
pub fn ico() -> &'static [u8] {
    include_bytes!("../../../assets/brand/skynet.ico")
}

/// Side of `tray_rgba`.
pub const TRAY_SIDE: u32 = 32;

/// The tray icon when the exe has no icon resource (a build without a
/// resource compiler): the small mark, `TRAY_SIDE` square, straight RGBA.
pub fn tray_rgba() -> &'static [u8] {
    include_bytes!("../../../assets/brand/skynet-tray-32.rgba")
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_ico_of_pngs() {
        let ico = super::ico();
        let u16_at = |i: usize| u16::from_le_bytes([ico[i], ico[i + 1]]) as usize;
        let u32_at = |i: usize| u32::from_le_bytes([ico[i], ico[i + 1], ico[i + 2], ico[i + 3]]) as usize;
        assert_eq!(&ico[..4], &[0, 0, 1, 0]);
        assert_eq!(u16_at(4), super::ICO_SIZES.len());
        let mut end = 6 + 16 * super::ICO_SIZES.len();
        for (k, &n) in super::ICO_SIZES.iter().enumerate() {
            let e = 6 + 16 * k;
            let side = if n == 256 { 0 } else { n as u8 };
            assert_eq!(&ico[e..e + 2], &[side, side], "{n}");
            assert_eq!((u16_at(e + 4), u16_at(e + 6)), (1, 32));
            let (len, at) = (u32_at(e + 8), u32_at(e + 12));
            assert_eq!(at, end, "images follow each other");
            assert_eq!(&ico[at..at + 8], b"\x89PNG\r\n\x1a\n");
            let png_w = u32::from_be_bytes([ico[at + 16], ico[at + 17], ico[at + 18], ico[at + 19]]);
            let png_h = u32::from_be_bytes([ico[at + 20], ico[at + 21], ico[at + 22], ico[at + 23]]);
            assert_eq!((png_w, png_h), (n, n));
            // 8-bit RGBA, so the rounded corners are transparent.
            assert_eq!((ico[at + 24], ico[at + 25]), (8, 6), "{n}: RGBA");
            end = at + len;
        }
        assert_eq!(end, ico.len());
    }

    /// The tray fallback: an orange tile with rounded corners and a white
    /// pointer in its upper left, readable on light and dark taskbars.
    #[test]
    fn a_tray_tile_with_a_white_pointer() {
        let n = super::TRAY_SIDE;
        let px = super::tray_rgba();
        assert_eq!(px.len(), (n * n * 4) as usize);
        let at = |x: u32, y: u32| {
            let i = ((y * n + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        assert_eq!(at(0, 0)[3], 0, "rounded corner, top left");
        assert_eq!(at(n - 1, n - 1)[3], 0, "rounded corner, bottom right");
        let orange = |p: [u8; 4]| p[3] == 255 && p[0] > 200 && p[1] > 40 && p[1] < 170 && p[2] < 90;
        let white = |p: [u8; 4]| p[3] == 255 && p.iter().all(|&c| c > 225);
        assert!(orange(at(n - 4, n / 2 + 6)), "the tile, right: {:?}", at(n - 4, n / 2 + 6));
        assert!(orange(at(n / 2, 3)), "the tile, top: {:?}", at(n / 2, 3));
        assert!(white(at(9, 12)), "the pointer: {:?}", at(9, 12));
        let whites = px.chunks_exact(4).filter(|p| white([p[0], p[1], p[2], p[3]])).count();
        let share = whites as f32 / (n * n) as f32;
        assert!((0.12..0.4).contains(&share), "pointer and arc cover {share}");
    }
}
