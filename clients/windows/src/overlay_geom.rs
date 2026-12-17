//! The overlay's geometry, OS-neutral and tested anywhere: arrowheads, the
//! curve of an arrow, pen ink revealed at its pace, and the companion's
//! flight to where a command acts (`win::overlay` draws them).

/// Two points of an arrowhead at `(x2, y2)` coming from `(x1, y1)`.
pub fn arrow_head(x1: f64, y1: f64, x2: f64, y2: f64, size: f64) -> [(f64, f64); 2] {
    let a = (y2 - y1).atan2(x2 - x1);
    let spread = 0.5; // radians either side
    [
        (x2 - size * (a - spread).cos(), y2 - size * (a - spread).sin()),
        (x2 - size * (a + spread).cos(), y2 - size * (a + spread).sin()),
    ]
}

/// The control point of a gently curved arrow: off the middle, to the
/// left of the direction of travel, a fifth of its length.
pub fn arrow_bend(x1: f64, y1: f64, x2: f64, y2: f64) -> (f64, f64) {
    let (mx, my) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
    let (dx, dy) = (x2 - x1, y2 - y1);
    (mx + dy * 0.2, my - dx * 0.2)
}

/// The points of pen ink from `(x, y)` through relative moves, as far as
/// `pace` points per second has drawn after `t` seconds.
pub fn ink_points(x: f64, y: f64, moves: &[(f64, f64)], pace: f64, t: f64) -> Vec<(f64, f64)> {
    let mut out = vec![(x, y)];
    let mut budget = (pace * t).max(0.0);
    let (mut cx, mut cy) = (x, y);
    for (dx, dy) in moves {
        let len = (dx * dx + dy * dy).sqrt();
        if len <= budget {
            cx += dx;
            cy += dy;
            out.push((cx, cy));
            budget -= len;
        } else {
            let f = if len > 0.0 { budget / len } else { 0.0 };
            out.push((cx + dx * f, cy + dy * f));
            break;
        }
    }
    out
}

/// Ease out (cubic), 0..1.
pub fn ease_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Where the companion rests next to the pointer.
pub const REST: (f64, f64) = (24.0, 20.0);
pub const FLIGHT_S: f64 = 0.35;
pub const HOLD_S: f64 = 1.5;

/// The companion: it follows the pointer, flies to a target, holds there a
/// moment, then glides back.
#[derive(Debug, Clone, Default)]
pub struct Flight {
    from: (f64, f64),
    to: Option<(f64, f64)>,
    started: f64,
    pub at: (f64, f64),
}

impl Flight {
    /// Fly to `target` (screen point) starting now.
    pub fn go(&mut self, target: (f64, f64), now: f64) {
        self.from = self.at;
        self.to = Some(target);
        self.started = now;
    }

    /// Where the companion is at `now`, the pointer at `pointer`.
    pub fn step(&mut self, pointer: (f64, f64), now: f64) -> (f64, f64) {
        let rest = (pointer.0 + REST.0, pointer.1 + REST.1);
        let pos = match self.to {
            Some(t) => {
                let e = now - self.started;
                if e < FLIGHT_S {
                    let k = ease_out(e / FLIGHT_S);
                    (self.from.0 + (t.0 - self.from.0) * k, self.from.1 + (t.1 - self.from.1) * k)
                } else if e < FLIGHT_S + HOLD_S {
                    t
                } else {
                    // Back to the pointer.
                    self.to = None;
                    self.from = t;
                    self.started = now;
                    t
                }
            }
            None => {
                let e = now - self.started;
                if e < FLIGHT_S && self.started > 0.0 {
                    let k = ease_out(e / FLIGHT_S);
                    (self.from.0 + (rest.0 - self.from.0) * k, self.from.1 + (rest.1 - self.from.1) * k)
                } else {
                    rest
                }
            }
        };
        self.at = pos;
        pos
    }

    pub fn flying(&self) -> bool {
        self.to.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrowheads_point_back_along_the_shaft() {
        let [a, b] = arrow_head(0.0, 0.0, 100.0, 0.0, 10.0);
        assert!(a.0 < 100.0 && b.0 < 100.0);
        assert!((a.1 + b.1).abs() < 1e-9, "symmetric");
        let (cx, cy) = arrow_bend(0.0, 0.0, 100.0, 0.0);
        assert_eq!((cx, cy), (50.0, -20.0));
    }

    #[test]
    fn ink_appears_at_its_pace() {
        let moves = [(10.0, 0.0), (0.0, 10.0)];
        assert_eq!(ink_points(0.0, 0.0, &moves, 10.0, 0.5), vec![(0.0, 0.0), (5.0, 0.0)]);
        assert_eq!(ink_points(0.0, 0.0, &moves, 10.0, 1.5), vec![(0.0, 0.0), (10.0, 0.0), (10.0, 5.0)]);
        assert_eq!(ink_points(0.0, 0.0, &moves, 10.0, 9.0).len(), 3);
    }

    #[test]
    fn the_companion_flies_holds_and_returns() {
        let mut f = Flight::default();
        assert_eq!(f.step((100.0, 100.0), 0.0), (124.0, 120.0), "next to the pointer");
        f.go((500.0, 300.0), 1.0);
        let mid = f.step((100.0, 100.0), 1.0 + FLIGHT_S / 2.0);
        assert!(mid.0 > 124.0 && mid.0 < 500.0, "on its way: {mid:?}");
        assert_eq!(f.step((100.0, 100.0), 1.0 + FLIGHT_S + 0.5), (500.0, 300.0), "holds at the target");
        f.step((100.0, 100.0), 1.0 + FLIGHT_S + HOLD_S + 0.01);
        assert!(!f.flying());
        assert_eq!(f.step((100.0, 100.0), 10.0), (124.0, 120.0), "back by the pointer");
    }
}
