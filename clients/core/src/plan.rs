//! Frame pixels to global points, and a parsed line to the OS-neutral events
//! an input backend posts. Dry-run reports these as `observed.planned`.

use std::fmt;

use crate::lines::{Button, Line, key_name};

/// How the pixels of one frame map to global points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mapping {
    /// Area the frame shows, `[x, y, w, h]` in global points.
    pub region: [f64; 4],
    /// `[width, height]` of the frame in pixels.
    pub frame: [u32; 2],
}

impl Mapping {
    /// Global points per frame pixel, across and down. The region may sit
    /// anywhere on the virtual desktop (negative origins included) and the
    /// frame may be scaled down from it; one linear map covers both.
    pub fn scale(&self) -> (f64, f64) {
        let [w, h] = self.frame;
        (self.region[2] / w.max(1) as f64, self.region[3] / h.max(1) as f64)
    }

    /// A frame position (pixel edges, any real number) in global points.
    /// Input and the overlay both map through here.
    pub fn point(&self, x: f64, y: f64) -> (f64, f64) {
        let (sx, sy) = self.scale();
        (self.region[0] + x * sx, self.region[1] + y * sy)
    }

    /// The center of frame pixel `(px, py)` in global points.
    pub fn to_global(&self, px: i64, py: i64) -> Result<(f64, f64), String> {
        let [w, h] = self.frame;
        if px < 0 || py < 0 || px >= w as i64 || py >= h as i64 {
            return Err("bad_command: point outside the frame".into());
        }
        Ok(self.point(px as f64 + 0.5, py as f64 + 0.5))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlannedEvent {
    MouseMove {
        x: f64,
        y: f64,
    },
    MouseDown {
        button: Button,
    },
    MouseUp {
        button: Button,
    },
    /// Wheel lines (not pixels) with CGEvent's signs: dy < 0 scrolls down,
    /// dx < 0 scrolls right. [`scroll_lines`] makes them.
    Scroll {
        dx: i64,
        dy: i64,
    },
    KeyDown {
        key: String,
    },
    KeyUp {
        key: String,
    },
    /// Text typed as Unicode (no clipboard, no layout dependence).
    Unicode {
        text: String,
    },
    Sleep {
        ms: u64,
    },
}

impl fmt::Display for PlannedEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = |b: &Button| match b {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        };
        match self {
            PlannedEvent::MouseMove { x, y } => write!(f, "mouse_move {x:.1} {y:.1}"),
            PlannedEvent::MouseDown { button } => write!(f, "mouse_down {}", b(button)),
            PlannedEvent::MouseUp { button } => write!(f, "mouse_up {}", b(button)),
            PlannedEvent::Scroll { dx, dy } => write!(f, "scroll {dx} {dy}"),
            PlannedEvent::KeyDown { key } => write!(f, "key_down {key}"),
            PlannedEvent::KeyUp { key } => write!(f, "key_up {key}"),
            PlannedEvent::Unicode { text } => write!(f, "unicode {} chars", text.chars().count()),
            PlannedEvent::Sleep { ms } => write!(f, "sleep {ms}"),
        }
    }
}

/// What the agent holds down after the events it posted (drive mode): keys
/// pressed and not released (`hold control`), and mouse buttons. Input
/// backends keep one, leave these out of the "user holds a modifier" check,
/// and let go of all of them on Esc twice, takeover, a failed post and exit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Held {
    /// As the line that pressed them named them; compared by [`key_name`].
    keys: Vec<String>,
    /// The OS key code each went down as (`went_down_as`), by [`key_name`]:
    /// a punctuation key sits elsewhere on another keyboard layout.
    codes: Vec<(String, u16)>,
    buttons: Vec<Button>,
    /// Where the last posted move went, and where the first held button went
    /// down (global points): a stop lets go there.
    pointer: Option<(f64, f64)>,
    pressed_at: Option<(f64, f64)>,
}

/// `hold mouse right` parses to the key `mouse_right`: that button.
pub fn mouse_button(key: &str) -> Option<Button> {
    match key {
        "mouse_left" => Some(Button::Left),
        "mouse_right" => Some(Button::Right),
        "mouse_middle" => Some(Button::Middle),
        _ => None,
    }
}

fn button_name(b: Button) -> &'static str {
    match b {
        Button::Left => "mouse_left",
        Button::Right => "mouse_right",
        Button::Middle => "mouse_middle",
    }
}

impl Held {
    /// One event that went out (all of its OS records were accepted).
    pub fn apply(&mut self, e: &PlannedEvent) {
        match e {
            PlannedEvent::KeyDown { key } if !self.keys.iter().any(|k| key_name(k) == key_name(key)) => {
                self.keys.push(key.clone())
            }
            PlannedEvent::KeyUp { key } => {
                let name = key_name(key);
                self.keys.retain(|k| key_name(k) != name);
                self.codes.retain(|(k, _)| *k != name);
            }
            PlannedEvent::MouseMove { x, y } => self.pointer = Some((*x, *y)),
            PlannedEvent::MouseDown { button } if !self.buttons.contains(button) => {
                if self.buttons.is_empty() {
                    self.pressed_at = self.pointer;
                }
                self.buttons.push(*button)
            }
            PlannedEvent::MouseUp { button } => {
                self.buttons.retain(|b| b != button);
                if self.buttons.is_empty() {
                    self.pressed_at = None;
                }
            }
            _ => {}
        }
    }
    /// The OS key code a held key went down as, so it comes up as the same one.
    pub fn went_down_as(&mut self, key: &str, code: u16) {
        let name = key_name(key);
        self.codes.retain(|(k, _)| *k != name);
        self.codes.push((name, code));
    }
    /// The code `key` went down as, while it is held.
    pub fn code(&self, key: &str) -> Option<u16> {
        let name = key_name(key);
        self.codes.iter().find(|(k, _)| *k == name).map(|(_, code)| *code)
    }
    /// Where the last posted move went.
    pub fn pointer(&self) -> Option<(f64, f64)> {
        self.pointer
    }
    pub fn holds_button(&self) -> bool {
        !self.buttons.is_empty()
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }
    pub fn keys(&self) -> &[String] {
        &self.keys
    }
    /// Names for `computer.input.nack` `released` and `client.state` `held`
    /// (the macOS client's names: keys, then mouse_left and friends).
    pub fn names(&self) -> Vec<String> {
        self.keys
            .iter()
            .cloned()
            .chain(self.buttons.iter().map(|b| button_name(*b).to_string()))
            .collect()
    }
    /// Events that let go of everything: buttons up first, then keys up in
    /// the reverse order they went down.
    pub fn release_events(&self) -> Vec<PlannedEvent> {
        self.buttons
            .iter()
            .map(|b| PlannedEvent::MouseUp { button: *b })
            .chain(self.keys.iter().rev().map(|k| PlannedEvent::KeyUp { key: k.clone() }))
            .collect()
    }
    /// What a stop (Esc twice, takeover, a failed post, exit) lets go with:
    /// a held button first moves back to where it went down, since a button
    /// fires where it is released, then everything goes up as in
    /// `release_events`. A `release all` line uses `release_events`: it ends
    /// a drag where the pointer is.
    pub fn let_go_events(&self) -> Vec<PlannedEvent> {
        let back = match self.pressed_at {
            Some((x, y)) if !self.buttons.is_empty() => Some(PlannedEvent::MouseMove { x, y }),
            _ => None,
        };
        back.into_iter().chain(self.release_events()).collect()
    }
    pub fn clear(&mut self) {
        self.keys.clear();
        self.codes.clear();
        self.buttons.clear();
        self.pressed_at = None;
    }
}

/// Pixels per wheel line, in the screenshot the model sees: the brain's own
/// planner and the macOS client use the same.
pub const SCROLL_PX_PER_LINE: i64 = 40;
/// Wheel lines per notch: Windows' default, taken for Linux too.
pub const SCROLL_LINES_PER_NOTCH: u64 = 3;
/// The most notches one command scrolls on each axis; a longer scroll is
/// cut to it.
pub const MAX_SCROLL_NOTCHES: i64 = 100;

/// A `scroll` line's pixels (positive: down or right) as wheel lines with
/// CGEvent's signs (negative: down or right), rounded half to even like
/// Python's `round`. A non-zero amount is at least one line.
pub fn scroll_lines(px: i64) -> i64 {
    match (px as f64 / SCROLL_PX_PER_LINE as f64).round_ties_even() as i64 {
        0 => -px.signum(),
        n => -n,
    }
}

/// Wheel lines ([`PlannedEvent::Scroll`]) as whole wheel notches of the same
/// sign, to the nearest: at least one for a non-zero amount, at most
/// [`MAX_SCROLL_NOTCHES`]. The Windows and Linux backends scroll in these.
pub fn scroll_notches(lines: i64) -> i64 {
    // Thirds have no ties, so adding one before dividing rounds to the nearest.
    let n = (lines.unsigned_abs() + 1) / SCROLL_LINES_PER_NOTCH;
    lines.signum() * n.clamp(1, MAX_SCROLL_NOTCHES as u64) as i64
}

/// The pixels of a `scroll` line, across and down, that one command does not
/// scroll ([`MAX_SCROLL_NOTCHES`]); None when it scrolls all of them.
pub fn scroll_left(dx: i64, dy: i64) -> Option<[i64; 2]> {
    const MOST: i64 = MAX_SCROLL_NOTCHES * SCROLL_LINES_PER_NOTCH as i64 * SCROLL_PX_PER_LINE;
    let left = [dx, dy].map(|px| {
        let cut = (scroll_lines(px).unsigned_abs() + 1) / SCROLL_LINES_PER_NOTCH > MAX_SCROLL_NOTCHES as u64;
        if cut { px - px.signum() * MOST } else { 0 }
    });
    (left != [0, 0]).then_some(left)
}

/// Events for a pixel line, its keys by their one name ([`key_name`]).
/// Element lines go through accessibility instead.
pub fn plan(line: &Line, map: &Mapping) -> Result<Vec<PlannedEvent>, String> {
    use PlannedEvent::*;
    let at = |x, y| map.to_global(x, y).map(|(x, y)| MouseMove { x, y });
    let click = |button: Button, n: u32| (0..n).flat_map(move |_| [MouseDown { button }, MouseUp { button }]);
    Ok(match line {
        Line::Move { x, y } => vec![at(*x, *y)?],
        Line::Click { x, y, button, count } => std::iter::once(at(*x, *y)?).chain(click(*button, *count)).collect(),
        Line::Double { x, y } => std::iter::once(at(*x, *y)?).chain(click(Button::Left, 2)).collect(),
        Line::Drag { x1, y1, x2, y2 } => vec![
            at(*x1, *y1)?,
            MouseDown { button: Button::Left },
            at(*x2, *y2)?,
            MouseUp { button: Button::Left },
        ],
        Line::Scroll { x, y, dx, dy } => vec![at(*x, *y)?, Scroll { dx: scroll_lines(*dx), dy: scroll_lines(*dy) }],
        Line::Type { text } => vec![Unicode { text: text.clone() }],
        Line::Press { keys } => keys
            .iter()
            .map(|k| KeyDown { key: key_name(k) })
            .chain(keys.iter().rev().map(|k| KeyUp { key: key_name(k) }))
            .collect(),
        Line::Hold { key } => vec![match mouse_button(key) {
            Some(button) => MouseDown { button },
            None => KeyDown { key: key_name(key) },
        }],
        // `release all` lets go of what the input backend holds (session).
        Line::Release { key } if key == "all" => vec![],
        Line::Release { key } => vec![match mouse_button(key) {
            Some(button) => MouseUp { button },
            None => KeyUp { key: key_name(key) },
        }],
        Line::Wait { ms } => vec![Sleep { ms: *ms }],
        Line::PressElement { .. }
        | Line::TypeElement { .. }
        | Line::FocusElement { .. }
        | Line::Open { .. }
        | Line::Copy { .. }
        | Line::NoInput { .. } => vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::parse;

    const MAP: Mapping = Mapping {
        region: [100.0, 50.0, 640.0, 400.0],
        frame: [1280, 800],
    };

    #[test]
    fn maps_frame_pixels_into_the_region() {
        assert_eq!(MAP.to_global(0, 0).unwrap(), (100.25, 50.25));
        assert_eq!(MAP.to_global(1279, 799).unwrap(), (739.75, 449.75));
        assert!(MAP.to_global(1280, 0).is_err());
        assert!(MAP.to_global(-1, 0).is_err());
    }

    #[test]
    fn a_downscaled_frame_of_a_monitor_left_of_the_primary_maps_back() {
        // A 3840 x 2160 monitor at (-3840, -300) (150 % on a 100 % primary:
        // physical pixels either way), sent as 1920 x 1080.
        let m = Mapping {
            region: [-3840.0, -300.0, 3840.0, 2160.0],
            frame: [1920, 1080],
        };
        assert_eq!(m.scale(), (2.0, 2.0));
        assert_eq!(m.to_global(0, 0).unwrap(), (-3839.0, -299.0));
        assert_eq!(m.to_global(1919, 1079).unwrap(), (-1.0, 1859.0), "the last pixel ends at the primary's edge");
        assert_eq!(m.point(960.0, 540.0), (-1920.0, 780.0));
    }

    #[test]
    fn a_stop_lets_go_where_the_button_went_down() {
        let mut h = Held::default();
        for line in ["move 10 72", "hold mouse", "move 70 74"] {
            for e in plan(&parse(line).unwrap(), &MAP).unwrap() {
                h.apply(&e);
            }
        }
        let back = MAP.to_global(10, 72).unwrap();
        assert_eq!(
            h.let_go_events(),
            [
                PlannedEvent::MouseMove { x: back.0, y: back.1 },
                PlannedEvent::MouseUp { button: Button::Left }
            ]
        );
        // A `release all` line ends the drag where the pointer is.
        assert_eq!(h.release_events(), [PlannedEvent::MouseUp { button: Button::Left }]);
        h.apply(&PlannedEvent::MouseUp { button: Button::Left });
        assert!(h.let_go_events().is_empty());
    }

    #[test]
    fn plans_clicks_combos_and_text() {
        let click = plan(&parse("click 640 360").unwrap(), &MAP).unwrap();
        assert_eq!(
            click.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["mouse_move 420.2 230.2", "mouse_down left", "mouse_up left"]
        );
        let combo = plan(&parse("press cmd+shift+t").unwrap(), &MAP).unwrap();
        assert_eq!(
            combo.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [
                "key_down cmd",
                "key_down shift",
                "key_down t",
                "key_up t",
                "key_up shift",
                "key_up cmd"
            ]
        );
        let named = plan(&parse("press Ctrl+PgDn").unwrap(), &MAP).unwrap();
        assert_eq!(named[..2], [PlannedEvent::KeyDown { key: "control".into() }, PlannedEvent::KeyDown { key: "pagedown".into() }]);
        // The plan never carries typed text into logs, only its length.
        let typed = plan(&parse(r#"type "secret words""#).unwrap(), &MAP).unwrap();
        assert_eq!(typed[0].to_string(), "unicode 12 chars");
        assert!(plan(&parse("click 5000 5").unwrap(), &MAP).is_err());
    }

    /// Pixels in the grammar (dy > 0 down), wheel lines with CGEvent signs
    /// in the plan (dy < 0 down): the numbers the brain's own planner gives
    /// (`clients/brain/lines/src/events.rs`, `src/skynet/act/events.py`).
    #[test]
    fn a_scroll_in_pixels_is_planned_in_wheel_lines() {
        for (px, lines) in [
            (0, 0),
            (1, -1),
            (20, -1),
            (60, -2),
            (100, -2),
            (360, -9),
            (612, -15),
            (i32::MAX as i64, -53_687_091),
        ] {
            for (px, lines) in [(px, lines), (-px, -lines)] {
                assert_eq!(scroll_lines(px), lines, "{px}");
                let down = plan(&parse(&format!("scroll 640 360 0 {px}")).unwrap(), &MAP).unwrap();
                assert_eq!(down[1], PlannedEvent::Scroll { dx: 0, dy: lines }, "dy {px}");
                let across = plan(&parse(&format!("scroll 640 360 {px} 0")).unwrap(), &MAP).unwrap();
                assert_eq!(across[1], PlannedEvent::Scroll { dx: lines, dy: 0 }, "dx {px}");
            }
        }
        // What a dry run reports.
        let e = plan(&parse("scroll 640 360 0 360").unwrap(), &MAP).unwrap();
        assert_eq!(e.iter().map(ToString::to_string).collect::<Vec<_>>(), ["mouse_move 420.2 230.2", "scroll 0 -9"]);
    }

    #[test]
    fn wheel_lines_become_whole_notches_up_to_one_commands_limit() {
        assert_eq!(scroll_notches(0), 0);
        for (lines, notches) in
            [(1, 1), (2, 1), (4, 1), (5, 2), (9, 3), (15, 5), (69, 23), (298, 99), (299, 100), (302, 100), (i64::MAX, 100)]
        {
            assert_eq!(scroll_notches(lines), notches, "{lines}");
            assert_eq!(scroll_notches(-lines), -notches, "-{lines}");
        }
        assert_eq!(scroll_notches(i64::MIN), -MAX_SCROLL_NOTCHES);
    }

    #[test]
    fn what_one_scroll_does_not_reach_is_told() {
        for px in [0, 1, -120, 12_000, -12_000] {
            assert_eq!(scroll_left(px, px), None, "{px}");
        }
        assert_eq!(scroll_left(0, 12_120), Some([0, 120]));
        assert_eq!(scroll_left(-20_000, 5), Some([-8_000, 0]));
        assert_eq!(scroll_left(0, i32::MIN.into()), Some([0, i64::from(i32::MIN) + 12_000]));
    }

    #[test]
    fn held_tracks_holds_and_releases_in_reverse() {
        let mut h = Held::default();
        for line in [
            "hold control",
            "hold shift",
            "press a",
            "hold mouse",
            "hold mouse right",
            "release mouse right",
        ] {
            for e in plan(&parse(line).unwrap(), &MAP).unwrap() {
                h.apply(&e);
            }
        }
        assert_eq!(h.names(), ["control", "shift", "mouse_left"]);
        assert!(
            plan(&parse("release all").unwrap(), &MAP).unwrap().is_empty(),
            "the session releases all"
        );
        assert_eq!(
            h.release_events(),
            vec![
                PlannedEvent::MouseUp { button: Button::Left },
                PlannedEvent::KeyUp { key: "shift".into() },
                PlannedEvent::KeyUp { key: "control".into() },
            ]
        );
        h.apply(&PlannedEvent::KeyUp { key: "control".into() });
        assert_eq!(h.keys(), ["shift"]);
        h.clear();
        assert!(h.is_empty() && h.release_events().is_empty());
    }

    #[test]
    fn a_key_held_under_one_name_is_let_go_of_under_another() {
        let down = |k: &str| PlannedEvent::KeyDown { key: k.into() };
        let up = |k: &str| PlannedEvent::KeyUp { key: k.into() };
        for (held, released) in [
            ("ctrl", "control"),
            ("control", "Ctrl"),
            ("alt", "option"),
            ("win", "cmd"),
            ("enter", "return"),
            ("esc", "escape"),
            ("backspace", "bksp"),
            ("delete", "forwarddelete"),
            ("pgdn", "page_down"),
            ("A", "a"),
        ] {
            let mut h = Held::default();
            h.apply(&down(held));
            h.went_down_as(held, 7);
            h.apply(&down(released));
            assert_eq!(h.names(), [held], "one key, by the name it was held under");
            assert_eq!(h.code(released), Some(7));
            h.apply(&up(released));
            assert!(h.is_empty(), "hold {held}, release {released}");
            assert_eq!(h.code(held), None);
        }
        // Different keys stay apart.
        let mut h = Held::default();
        h.apply(&down("control"));
        for other in ["rightcontrol", "shift", "forwarddelete", "backspace"] {
            h.apply(&up(other));
        }
        assert_eq!(h.names(), ["control"]);
    }
}
