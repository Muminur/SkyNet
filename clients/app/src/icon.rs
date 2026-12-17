//! The SkyNet drop, drawn into RGBA for the tray and window icons: a tip at
//! the top left, a round body at the bottom right, the canopy gradient and a
//! soft highlight (`assets/skynet-logo-*.png`). Edges are antialiased.

/// `size` x `size` RGBA pixels.
pub fn drop_rgba(size: u32) -> Vec<u8> {
    let s = size as f32;
    let (tip, center, r) = ((0.06 * s, 0.06 * s), (0.6 * s, 0.6 * s), 0.36 * s);
    let reach = ((center.0 - tip.0).powi(2) + (center.1 - tip.1).powi(2)).sqrt();
    let half = (r / reach).asin(); // the cone from the tip that touches the body
    let inside = |x: f32, y: f32| -> f32 {
        // Signed distance, roughly: positive inside.
        let d_body = r - ((x - center.0).powi(2) + (y - center.1).powi(2)).sqrt();
        let (vx, vy) = (x - tip.0, y - tip.1);
        let len = (vx * vx + vy * vy).sqrt().max(1e-3);
        let axis = ((center.0 - tip.0) / reach, (center.1 - tip.1) / reach);
        let ang = ((vx * axis.0 + vy * axis.1) / len).clamp(-1.0, 1.0).acos();
        let along = vx * axis.0 + vy * axis.1;
        let d_cone = if along > 0.0 && along < reach { (half - ang) * len } else { -1.0 };
        d_body.max(d_cone)
    };
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
            let a = (inside(x, y) + 0.5).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            // #FF8F61 at the top left to #E34A1C at the bottom right.
            let t = ((x + y) / (2.0 * s)).clamp(0.0, 1.0);
            let mix = |a: f32, b: f32| (a + (b - a) * t) as u8;
            let (mut rr, mut gg, mut bb) = (mix(255.0, 227.0), mix(143.0, 74.0), mix(97.0, 28.0));
            // The highlight: a small light ellipse on the body's upper left.
            let (hx, hy) = ((x - 0.42 * s) / (0.11 * s), (y - 0.44 * s) / (0.07 * s));
            if hx * hx + hy * hy < 1.0 {
                rr = rr.saturating_add(40);
                gg = gg.saturating_add(70);
                bb = bb.saturating_add(70);
            }
            let i = ((py * size + px) * 4) as usize;
            out[i..i + 4].copy_from_slice(&[rr, gg, bb, (a * 255.0) as u8]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_drop_with_a_tip_and_a_body() {
        let n = 32;
        let px = super::drop_rgba(n);
        let alpha = |x: u32, y: u32| px[((y * n + x) * 4 + 3) as usize];
        assert_eq!(alpha(19, 19), 255, "the body");
        assert!(alpha(3, 3) > 0, "the tip");
        assert_eq!(alpha(30, 2), 0, "outside, top right");
        assert_eq!(alpha(2, 30), 0, "outside, bottom left");
    }
}
