//! Background mode for raw lines (click X Y, type, press): window messages
//! posted to the bound target only, pure. The user's pointer never moves and
//! nothing goes to the foreground app: each message is posted to a window
//! the real backend has checked belongs to the target instance (for mouse
//! messages the target's control under the point, found among the target's
//! own windows even where another app covers them; for keys the
//! focused control of the window the last click landed in, else of the
//! target's topmost window).
//!
//! Element lines (press #N, type #N, focus #N) do not come here: they go
//! through UI Automation patterns ([`crate::uia`]), which is the preferred
//! path. Posted messages do not change the keyboard state, so shortcuts with
//! modifiers (ctrl+s) are refused here: they need drive mode.

use skynet_client_core::lines::Button;
use skynet_client_core::plan::PlannedEvent;

use crate::keys::{self, Vk};

pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_CHAR: u32 = 0x0102;
/// Never posted here (a modifier is refused, so Alt is): named so that
/// [`crate::secure::enters`] can count them as typing all the same.
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSCHAR: u32 = 0x0106;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_RBUTTONDBLCLK: u32 = 0x0206;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MBUTTONDBLCLK: u32 = 0x0209;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;
pub const MK_LBUTTON: usize = 0x0001;
pub const MK_RBUTTON: usize = 0x0002;
pub const MK_MBUTTON: usize = 0x0010;
const MK_BUTTONS: usize = MK_LBUTTON | MK_RBUTTON | MK_MBUTTON;

/// A drag posts this many mouse moves from where the button went down to
/// where it goes up (the last one at the end point): apps that follow the
/// pointer while a button is held see it travel, not jump.
pub const DRAG_STEPS: usize = 5;

/// One message to post. Mouse messages carry the global point; the backend
/// finds the window under it, checks its owner and converts to client
/// coordinates (wheel messages keep screen coordinates, as Windows does).
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Mouse { msg: u32, x: f64, y: f64, wparam: usize },
    Wheel { msg: u32, x: f64, y: f64, delta: i16 },
    Key { msg: u32, vk: u16 },
    Char { unit: u16 },
    Sleep { ms: u64 },
}

/// A message that finishes what the one before it began (a key coming up,
/// the second half of a character): it goes out even when the person stops
/// the line, so no key stays down in the target. (`release_all` lets go of a
/// held button.)
pub fn completes(m: &Msg) -> bool {
    match *m {
        Msg::Key { msg, .. } => msg == WM_KEYUP,
        Msg::Char { unit } => (0xDC00..0xE000).contains(&unit),
        _ => false,
    }
}

/// Down, up and double-click messages and the wParam bit of a button.
fn button_msgs(b: Button) -> (u32, u32, u32, usize) {
    match b {
        Button::Left => (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, MK_LBUTTON),
        Button::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK, MK_RBUTTON),
        Button::Middle => (WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MBUTTONDBLCLK, MK_MBUTTON),
    }
}

/// A double-click message as a plain press, for a window whose class does
/// not ask for double clicks (no CS_DBLCLKS): Windows sends those windows
/// a second press instead. Any other message is left as it is.
pub fn single_click(msg: u32) -> u32 {
    match msg {
        WM_LBUTTONDBLCLK => WM_LBUTTONDOWN,
        WM_RBUTTONDBLCLK => WM_RBUTTONDOWN,
        WM_MBUTTONDBLCLK => WM_MBUTTONDOWN,
        m => m,
    }
}

/// Where the background pointer is and which buttons it holds, kept from
/// one line to the next (`hold mouse`, `move`, `release mouse`). The real
/// pointer never moves; this is only what the posted messages say, so it
/// follows only messages that were posted ([`Pointer::posted`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pointer {
    pub at: Option<(f64, f64)>,
    /// MK_ bits of the buttons held down.
    pub buttons: usize,
    /// Where the first held button went down (a stop lets go there).
    pub pressed_at: Option<(f64, f64)>,
}

impl Pointer {
    /// One message went out: a mouse message moves the pointer to its point
    /// and holds the buttons its wParam names; any other leaves it as it is.
    pub fn posted(&mut self, m: &Msg) {
        if let Msg::Mouse { x, y, wparam, .. } = *m {
            let buttons = wparam & MK_BUTTONS;
            self.pressed_at = match (self.buttons, buttons) {
                (_, 0) => None,
                (0, _) => Some((x, y)),
                _ => self.pressed_at,
            };
            self.at = Some((x, y));
            self.buttons = buttons;
        }
    }
}

/// The names `held` reports for MK_ bits (as drive mode names them).
pub fn button_names(buttons: usize) -> Vec<&'static str> {
    [
        (MK_LBUTTON, "mouse_left"),
        (MK_RBUTTON, "mouse_right"),
        (MK_MBUTTON, "mouse_middle"),
    ]
    .into_iter()
    .filter(|(mk, _)| buttons & mk != 0)
    .map(|(_, name)| name)
    .collect()
}

/// The messages that let go of every button the pointer holds, for the
/// window they went down in: a button up each, where the pointer is, or
/// for a stop (`back`) first a move back to where the first went down, as
/// drive mode does (so the control it was dragged onto does not fire).
/// Nothing when no button is held or there is no point.
pub fn release_messages(pointer: &Pointer, back: bool) -> Vec<Msg> {
    let Some(at) = pointer.at else {
        return Vec::new();
    };
    let mut buttons = pointer.buttons & MK_BUTTONS;
    if buttons == 0 {
        return Vec::new();
    }
    let (x, y) = if back { pointer.pressed_at.unwrap_or(at) } else { at };
    let mut out = Vec::new();
    if (x, y) != at {
        out.push(Msg::Mouse {
            msg: WM_MOUSEMOVE,
            x,
            y,
            wparam: buttons,
        });
    }
    for b in [Button::Left, Button::Right, Button::Middle] {
        let (_, up, _, mk) = button_msgs(b);
        if buttons & mk != 0 {
            buttons &= !mk;
            out.push(Msg::Mouse {
                msg: up,
                x,
                y,
                wparam: buttons,
            });
        }
    }
    out
}

/// Which window mouse messages go to, as Windows' mouse capture does it:
/// the window under the point, except that from a press until the last
/// button is released every message goes to the window pressed, wherever
/// the point is (so a drag ends in the window it started in).
#[derive(Debug, Clone, Default)]
pub struct Grab {
    window: Option<isize>,
}

impl Grab {
    /// The window for one mouse message whose wParam (the buttons held
    /// after it) is `wparam`. `under` finds the window under the point; it
    /// is only asked while nothing is grabbed.
    pub fn window(&mut self, wparam: usize, under: impl FnOnce() -> Result<isize, String>) -> Result<isize, String> {
        let h = match self.window {
            Some(h) => h,
            None => under()?,
        };
        self.window = (wparam & MK_BUTTONS != 0).then_some(h);
        Ok(h)
    }

    /// The window a held button went down in, if any.
    pub fn held(&self) -> Option<isize> {
        self.window
    }

    /// Forget the grabbed window (its buttons are let go or it is gone).
    pub fn clear(&mut self) {
        self.window = None;
    }
}

/// A point in a window's client area (physical pixels, as this process,
/// per-monitor aware, reads it) in the window's own coordinates. Windows
/// does not scale posted messages: a window that is not per-monitor aware
/// works in its own DPI (96 when DPI-unaware, the system DPI when system
/// aware) while the monitor shows it at `monitor_dpi`. Unknown DPIs (0)
/// leave the point as it is.
pub fn client_point(x: i32, y: i32, window_dpi: u32, monitor_dpi: u32, per_monitor_aware: bool) -> (i32, i32) {
    if per_monitor_aware || window_dpi == 0 || monitor_dpi == 0 || window_dpi == monitor_dpi {
        return (x, y);
    }
    let scale = |v: i32| (v as f64 * window_dpi as f64 / monitor_dpi as f64).floor() as i32;
    (scale(x), scale(y))
}

/// The refusal of a point a posted click cannot reach ([`in_client`]).
pub const OUTSIDE_CLIENT: &str = "input: post: that point is on the window's frame (its title bar, border, menu bar or \
                                  scroll bar), where a click posted in Background does nothing; use its numbered \
                                  elements instead";

/// Whether a point, in client coordinates, is in a client area of this size.
/// Posted mouse messages speak of the client area only: at a point of the
/// title bar, a menu bar or a scroll bar the app does nothing with them.
pub fn in_client((x, y): (i32, i32), (width, height): (i32, i32)) -> bool {
    (0..width).contains(&x) && (0..height).contains(&y)
}

const MODIFIER_NAMES: [&str; 12] = [
    "cmd",
    "win",
    "rightcmd",
    "shift",
    "rightshift",
    "control",
    "ctrl",
    "rightcontrol",
    "option",
    "alt",
    "rightoption",
    "fn",
];

/// The messages for planned events, from a pointer that holds nothing and
/// has no point yet. See [`messages_with`].
pub fn messages(events: &[PlannedEvent]) -> Result<Vec<Msg>, String> {
    messages_with(events, &Pointer::default())
}

/// The messages for planned events. Mouse events need a point first (every
/// planned click starts with a move); modifier keys are refused. Every move
/// is a WM_MOUSEMOVE; a move while a button is held is [`DRAG_STEPS`] moves
/// along the way. A second press of the same button at the same point
/// right after a release is a double click (down, up, dblclk, up), as
/// Windows makes it from a real mouse; a third press starts over.
/// `pointer` is where the earlier lines left the point and the held
/// buttons; it is not changed here: the caller applies each message it
/// posted ([`Pointer::posted`]), so a line refused part way leaves the
/// pointer as the target saw it.
pub fn messages_with(events: &[PlannedEvent], pointer: &Pointer) -> Result<Vec<Msg>, String> {
    let mut out = Vec::new();
    let Pointer {
        mut at, mut buttons, ..
    } = pointer.clone();
    // The button last released and where, and whether that click was the
    // second of a double click; a move elsewhere forgets it.
    let mut released: Option<(Button, (f64, f64), bool)> = None;
    let mut double_down = false;
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => {
                let to = (*x, *y);
                match at {
                    Some(from) if buttons != 0 && from != to => {
                        for i in 1..=DRAG_STEPS {
                            let f = i as f64 / DRAG_STEPS as f64;
                            let (x, y) = if i == DRAG_STEPS {
                                to
                            } else {
                                (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f)
                            };
                            out.push(Msg::Mouse {
                                msg: WM_MOUSEMOVE,
                                x,
                                y,
                                wparam: buttons,
                            });
                        }
                    }
                    _ => out.push(Msg::Mouse {
                        msg: WM_MOUSEMOVE,
                        x: to.0,
                        y: to.1,
                        wparam: buttons,
                    }),
                }
                if at != Some(to) {
                    released = None;
                }
                at = Some(to);
            }
            PlannedEvent::MouseDown { button } | PlannedEvent::MouseUp { button } => {
                let (x, y) = at.ok_or("bad_command: no point for the click")?;
                let (down, up, double, mk) = button_msgs(*button);
                let msg = if matches!(e, PlannedEvent::MouseDown { .. }) {
                    buttons |= mk;
                    double_down = released.take() == Some((*button, (x, y), false));
                    if double_down { double } else { down }
                } else {
                    buttons &= !mk;
                    released = Some((*button, (x, y), std::mem::take(&mut double_down)));
                    up
                };
                out.push(Msg::Mouse {
                    msg,
                    x,
                    y,
                    wparam: buttons,
                });
            }
            PlannedEvent::Scroll { dx, dy } => {
                let (x, y) = at.ok_or("bad_command: no point for the scroll")?;
                // Same signs as drive mode's SendInput records (keys::records).
                for (msg, lines) in [(WM_MOUSEWHEEL, *dy), (WM_MOUSEHWHEEL, -*dx)] {
                    if lines == 0 {
                        continue;
                    }
                    let delta = lines * keys::WHEEL_DELTA;
                    let delta = i16::try_from(delta).map_err(|_| "scroll distance exceeds the Windows wheel range")?;
                    out.push(Msg::Wheel { msg, x, y, delta });
                }
            }
            PlannedEvent::KeyDown { key } | PlannedEvent::KeyUp { key } => {
                if MODIFIER_NAMES.contains(&key.to_ascii_lowercase().as_str()) {
                    return Err("bad_command: shortcuts with modifiers need drive mode on Windows".into());
                }
                let vk = match keys::virtual_key(key)? {
                    Vk::Code(vk) => vk,
                    Vk::NeedsLayout(c) => {
                        // A punctuation key in background: its character, typed.
                        if matches!(e, PlannedEvent::KeyDown { .. }) {
                            out.extend(
                                keys::utf16_units(&c.to_string())
                                    .into_iter()
                                    .map(|unit| Msg::Char { unit }),
                            );
                        }
                        continue;
                    }
                };
                let msg = if matches!(e, PlannedEvent::KeyDown { .. }) {
                    WM_KEYDOWN
                } else {
                    WM_KEYUP
                };
                out.push(Msg::Key { msg, vk });
            }
            PlannedEvent::Unicode { text } => {
                for piece in keys::typed(text) {
                    match piece {
                        keys::Typed::Key(vk) => {
                            out.push(Msg::Key { msg: WM_KEYDOWN, vk });
                            out.push(Msg::Key { msg: WM_KEYUP, vk });
                        }
                        keys::Typed::Unit(unit) => out.push(Msg::Char { unit }),
                    }
                }
            }
            PlannedEvent::Sleep { ms } => out.push(Msg::Sleep { ms: *ms }),
        }
    }
    Ok(out)
}

/// lParam of a WM_KEYDOWN or WM_KEYUP: repeat count 1, the scan code, and
/// for key up the previous-state and transition bits.
pub fn key_lparam(msg: u32, scan: u32, extended: bool) -> isize {
    let mut l = 1u32 | ((scan & 0xFF) << 16);
    if extended {
        l |= 1 << 24;
    }
    if msg == WM_KEYUP {
        l |= (1 << 30) | (1 << 31);
    }
    l as i32 as isize
}

/// lParam with a point: x in the low word, y in the high word, both signed.
pub fn point_lparam(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as i32 as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_line_leaves_no_key_down_and_no_half_character() {
        let events = [
            PlannedEvent::KeyDown { key: "return".into() },
            PlannedEvent::KeyUp { key: "return".into() },
            PlannedEvent::Unicode { text: "a😀".into() },
        ];
        let done: Vec<bool> = messages(&events).unwrap().iter().map(completes).collect();
        assert_eq!(done, [false, true, false, false, true], "return down, up, a, and the two halves");
    }

    fn mouse(msg: u32, x: f64, y: f64, wparam: usize) -> Msg {
        Msg::Mouse { msg, x, y, wparam }
    }

    #[test]
    fn a_click_is_down_and_up_at_the_planned_point() {
        let ev = [
            PlannedEvent::MouseMove { x: 120.5, y: 40.5 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        assert_eq!(
            messages(&ev).unwrap(),
            vec![
                mouse(WM_MOUSEMOVE, 120.5, 40.5, 0),
                Msg::Mouse {
                    msg: WM_LBUTTONDOWN,
                    x: 120.5,
                    y: 40.5,
                    wparam: MK_LBUTTON
                },
                Msg::Mouse {
                    msg: WM_LBUTTONUP,
                    x: 120.5,
                    y: 40.5,
                    wparam: 0
                },
            ]
        );
        assert!(
            messages(&[PlannedEvent::MouseDown { button: Button::Left }]).is_err(),
            "no point"
        );
    }

    #[test]
    fn text_is_chars_and_named_keys_are_key_messages() {
        let ev = [
            PlannedEvent::Unicode { text: "é😀".into() },
            PlannedEvent::KeyDown { key: "return".into() },
            PlannedEvent::KeyUp { key: "return".into() },
            PlannedEvent::KeyDown { key: ";".into() },
            PlannedEvent::KeyUp { key: ";".into() },
        ];
        let m = messages(&ev).unwrap();
        assert_eq!(m.len(), 3 + 2 + 1);
        assert_eq!(
            m[3],
            Msg::Key {
                msg: WM_KEYDOWN,
                vk: 0x0D
            }
        );
        assert_eq!(m[5], Msg::Char { unit: ';' as u16 });
    }

    #[test]
    fn modifier_shortcuts_are_refused_in_background() {
        let ev = [
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::KeyDown { key: "s".into() },
        ];
        assert!(messages(&ev).unwrap_err().contains("drive mode"));
    }

    #[test]
    fn wheel_deltas_match_drive_mode() {
        let ev = [
            PlannedEvent::MouseMove { x: 1.0, y: 2.0 },
            PlannedEvent::Scroll { dx: 1, dy: -2 },
        ];
        assert_eq!(
            messages(&ev).unwrap(),
            vec![
                mouse(WM_MOUSEMOVE, 1.0, 2.0, 0),
                Msg::Wheel {
                    msg: WM_MOUSEWHEEL,
                    x: 1.0,
                    y: 2.0,
                    delta: -240
                },
                Msg::Wheel {
                    msg: WM_MOUSEHWHEEL,
                    x: 1.0,
                    y: 2.0,
                    delta: -120
                },
            ]
        );
        // The same numbers drive mode sends through SendInput.
        let drive = keys::records(&ev, [0, 0, 100, 100]).unwrap();
        assert_eq!(
            drive[1],
            keys::Record::Mouse {
                dx: 0,
                dy: 0,
                data: -240,
                flags: keys::MOUSEEVENTF_WHEEL
            }
        );
        assert_eq!(
            drive[2],
            keys::Record::Mouse {
                dx: 0,
                dy: 0,
                data: -120,
                flags: keys::MOUSEEVENTF_HWHEEL
            }
        );
    }

    #[test]
    fn a_move_is_a_mouse_move_message() {
        assert_eq!(
            messages(&[PlannedEvent::MouseMove { x: 5.0, y: 6.0 }]).unwrap(),
            vec![mouse(WM_MOUSEMOVE, 5.0, 6.0, 0)]
        );
    }

    #[test]
    fn a_drag_moves_with_the_button_held_between_down_and_up() {
        let ev = [
            PlannedEvent::MouseMove { x: 0.0, y: 0.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseMove { x: 100.0, y: 50.0 },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        let m = messages(&ev).unwrap();
        assert_eq!(m.len(), 2 + DRAG_STEPS + 1);
        assert_eq!(m[1], mouse(WM_LBUTTONDOWN, 0.0, 0.0, MK_LBUTTON));
        assert_eq!(m[2], mouse(WM_MOUSEMOVE, 20.0, 10.0, MK_LBUTTON), "the first step");
        assert_eq!(
            m[1 + DRAG_STEPS],
            mouse(WM_MOUSEMOVE, 100.0, 50.0, MK_LBUTTON),
            "the last step is the end point"
        );
        assert!(m[2..2 + DRAG_STEPS].iter().all(|m| matches!(
            m,
            Msg::Mouse {
                msg: WM_MOUSEMOVE,
                wparam: MK_LBUTTON,
                ..
            }
        )));
        assert_eq!(m[2 + DRAG_STEPS], mouse(WM_LBUTTONUP, 100.0, 50.0, 0));
    }

    #[test]
    fn a_double_click_is_down_up_dblclk_up() {
        let ev = [
            PlannedEvent::MouseMove { x: 3.0, y: 4.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        let msgs: Vec<u32> = messages(&ev)
            .unwrap()
            .iter()
            .map(|m| match m {
                Msg::Mouse { msg, .. } => *msg,
                _ => 0,
            })
            .collect();
        assert_eq!(
            msgs,
            [
                WM_MOUSEMOVE,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_LBUTTONDBLCLK,
                WM_LBUTTONUP,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP
            ],
            "a third click starts over, as Windows does"
        );
        // Clicks at two points are two single clicks.
        let ev = [
            PlannedEvent::MouseMove { x: 3.0, y: 4.0 },
            PlannedEvent::MouseDown { button: Button::Right },
            PlannedEvent::MouseUp { button: Button::Right },
            PlannedEvent::MouseMove { x: 30.0, y: 4.0 },
            PlannedEvent::MouseDown { button: Button::Right },
        ];
        assert_eq!(messages(&ev).unwrap()[4], mouse(WM_RBUTTONDOWN, 30.0, 4.0, MK_RBUTTON));
        // A window whose class takes no double clicks gets a plain press.
        assert_eq!(single_click(WM_LBUTTONDBLCLK), WM_LBUTTONDOWN);
        assert_eq!(single_click(WM_RBUTTONDBLCLK), WM_RBUTTONDOWN);
        assert_eq!(single_click(WM_MBUTTONDBLCLK), WM_MBUTTONDOWN);
        assert_eq!(single_click(WM_LBUTTONUP), WM_LBUTTONUP);
    }

    /// One line, every message posted: the pointer after it.
    fn line(events: &[PlannedEvent], p: &mut Pointer) -> Vec<Msg> {
        let m = messages_with(events, p).unwrap();
        m.iter().for_each(|m| p.posted(m));
        m
    }

    #[test]
    fn a_button_held_by_an_earlier_line_stays_held() {
        // `move 1 1`, `hold mouse`, `move 9 1`, `release mouse`: one line each.
        let mut p = Pointer::default();
        line(&[PlannedEvent::MouseMove { x: 1.0, y: 1.0 }], &mut p);
        let m = line(&[PlannedEvent::MouseDown { button: Button::Left }], &mut p);
        assert_eq!(m, vec![mouse(WM_LBUTTONDOWN, 1.0, 1.0, MK_LBUTTON)]);
        let m = line(&[PlannedEvent::MouseMove { x: 9.0, y: 1.0 }], &mut p);
        assert_eq!(m.len(), DRAG_STEPS, "dragged");
        let m = line(&[PlannedEvent::MouseUp { button: Button::Left }], &mut p);
        assert_eq!(
            m,
            vec![mouse(WM_LBUTTONUP, 9.0, 1.0, 0)],
            "released where the pointer is"
        );
        assert_eq!(p.buttons, 0);
    }

    #[test]
    fn the_pointer_changes_only_with_messages_posted() {
        let mut p = Pointer::default();
        line(&[PlannedEvent::MouseMove { x: 1.0, y: 1.0 }], &mut p);
        let before = p.clone();
        // `hold mouse` refused (its press could not be posted): nothing held.
        let m = messages_with(&[PlannedEvent::MouseDown { button: Button::Left }], &p).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(p, before, "planning alone changes nothing");
        let m = messages_with(&[PlannedEvent::MouseMove { x: 5.0, y: 1.0 }], &p).unwrap();
        assert_eq!(m, vec![mouse(WM_MOUSEMOVE, 5.0, 1.0, 0)], "a later move holds no button");
        // A click whose press went out but whose release did not: the button
        // stays held, so a stop lets go of it where it went down.
        let m = messages_with(
            &[
                PlannedEvent::MouseMove { x: 3.0, y: 4.0 },
                PlannedEvent::MouseDown { button: Button::Left },
                PlannedEvent::MouseUp { button: Button::Left },
            ],
            &p,
        )
        .unwrap();
        p.posted(&m[0]);
        p.posted(&m[1]);
        assert_eq!(p.at, Some((3.0, 4.0)));
        assert_eq!(p.buttons, MK_LBUTTON);
        assert_eq!(p.pressed_at, Some((3.0, 4.0)));
        p.posted(&m[2]);
        assert_eq!((p.buttons, p.pressed_at), (0, None));
        // Keys, characters, waits and wheels leave the pointer as it is.
        let still = p.clone();
        p.posted(&Msg::Key { msg: WM_KEYDOWN, vk: 0x41 });
        p.posted(&Msg::Sleep { ms: 1 });
        p.posted(&Msg::Wheel {
            msg: WM_MOUSEWHEEL,
            x: 0.0,
            y: 0.0,
            delta: 120,
        });
        assert_eq!(p, still);
    }

    #[test]
    fn a_stop_lets_go_of_the_buttons_the_background_pointer_holds() {
        let held = Pointer {
            at: Some((9.0, 1.0)),
            buttons: MK_LBUTTON | MK_RBUTTON,
            pressed_at: Some((1.0, 1.0)),
        };
        assert_eq!(button_names(held.buttons), vec!["mouse_left", "mouse_right"]);
        assert_eq!(button_names(MK_MBUTTON), vec!["mouse_middle"]);
        assert!(button_names(0).is_empty());
        // `release all`: up where the pointer is, one button after the other.
        assert_eq!(
            release_messages(&held, false),
            vec![
                mouse(WM_LBUTTONUP, 9.0, 1.0, MK_RBUTTON),
                mouse(WM_RBUTTONUP, 9.0, 1.0, 0),
            ]
        );
        // A stop (Esc twice, takeover): back to where it went down first, as
        // drive mode does, so the control it was dragged onto does not fire.
        assert_eq!(
            release_messages(&held, true),
            vec![
                mouse(WM_MOUSEMOVE, 1.0, 1.0, MK_LBUTTON | MK_RBUTTON),
                mouse(WM_LBUTTONUP, 1.0, 1.0, MK_RBUTTON),
                mouse(WM_RBUTTONUP, 1.0, 1.0, 0),
            ]
        );
        let mut p = held.clone();
        release_messages(&held, true).iter().for_each(|m| p.posted(m));
        assert_eq!((p.at, p.buttons, p.pressed_at), (Some((1.0, 1.0)), 0, None));
        // Nothing held, or no point: nothing to post.
        assert!(release_messages(&Pointer::default(), true).is_empty());
        let nowhere = Pointer {
            buttons: MK_LBUTTON,
            ..Default::default()
        };
        assert!(release_messages(&nowhere, false).is_empty());
        // The grab names the window the ups go to.
        let mut grab = Grab::default();
        assert_eq!(grab.held(), None);
        grab.window(MK_LBUTTON, || Ok(7)).unwrap();
        assert_eq!(grab.held(), Some(7));
    }

    #[test]
    fn mouse_messages_stay_with_the_window_pressed_until_release() {
        let mut grab = Grab::default();
        let at = |h: isize| move || Ok::<isize, String>(h);
        assert_eq!(
            grab.window(0, at(1)).unwrap(),
            1,
            "a plain move: the window under the point"
        );
        assert_eq!(grab.window(MK_LBUTTON, at(2)).unwrap(), 2, "pressed here");
        assert_eq!(
            grab.window(MK_LBUTTON, at(3)).unwrap(),
            2,
            "dragged over another window"
        );
        assert_eq!(
            grab.window(0, at(3)).unwrap(),
            2,
            "released over it: still the pressed window"
        );
        assert_eq!(grab.window(0, at(3)).unwrap(), 3, "then free again");
        assert!(grab.window(MK_LBUTTON, || Err("off_target_window".into())).is_err());
        assert_eq!(grab.window(0, at(4)).unwrap(), 4, "a failed press grabs nothing");
    }

    #[test]
    fn client_points_follow_the_window_dpi() {
        // Per-monitor aware windows take physical pixels at any scale.
        for dpi in [96, 144, 192] {
            assert_eq!(client_point(300, 150, dpi, dpi, true), (300, 150));
        }
        // DPI-unaware (96) at 100 %, 150 %, 200 %.
        assert_eq!(client_point(300, 150, 96, 96, false), (300, 150));
        assert_eq!(client_point(300, 150, 96, 144, false), (200, 100));
        assert_eq!(client_point(300, 150, 96, 192, false), (150, 75));
        assert_eq!(
            client_point(-3, 0, 96, 192, false),
            (-2, 0),
            "rounds down, also left of the window"
        );
        // System aware at 150 % on a 200 % monitor.
        assert_eq!(client_point(300, 150, 144, 192, false), (225, 112));
        // Unknown DPI: left as it is.
        assert_eq!(client_point(300, 150, 0, 144, false), (300, 150));
        assert_eq!(client_point(300, 150, 96, 0, false), (300, 150));
    }

    #[test]
    fn lparams_pack_like_win32() {
        assert_eq!(point_lparam(10, 20), 0x0014_000A);
        assert_eq!(point_lparam(-1, 0), 0x0000_FFFF);
        assert_eq!(key_lparam(WM_KEYDOWN, 0x1C, false), 0x001C_0001);
        assert_eq!(key_lparam(WM_KEYUP, 0x1C, false) as u32, 0xC01C_0001);
    }

    #[test]
    fn unicode_newlines_and_tabs_emit_key_messages() {
        let got = messages(&[PlannedEvent::Unicode {
            text: "a\r\nb\tc".into(),
        }])
        .unwrap();
        let key = |msg, vk| Msg::Key { msg, vk };
        assert_eq!(
            got,
            vec![
                Msg::Char { unit: b'a' as u16 },
                key(WM_KEYDOWN, keys::VK_RETURN),
                key(WM_KEYUP, keys::VK_RETURN),
                Msg::Char { unit: b'b' as u16 },
                key(WM_KEYDOWN, keys::VK_TAB),
                key(WM_KEYUP, keys::VK_TAB),
                Msg::Char { unit: b'c' as u16 },
            ]
        );
    }

    #[test]
    fn a_click_on_the_frame_is_refused_not_reported_as_done() {
        let size = (400, 300);
        for at in [(0, 0), (399, 299), (200, 10)] {
            assert!(in_client(at, size), "{at:?}");
        }
        // The title bar and the borders; a window with no client area.
        for at in [(200, -12), (-1, 50), (400, 50), (50, 300)] {
            assert!(!in_client(at, size), "{at:?}");
        }
        assert!(!in_client((0, 0), (0, 0)));
        assert!(OUTSIDE_CLIENT.starts_with("input: post:"), "the brain tries another way after this one");
        assert!(OUTSIDE_CLIENT.contains("numbered"));
    }
}
