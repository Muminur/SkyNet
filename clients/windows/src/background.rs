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

use std::time::{Duration, Instant};

use skynet_client_core::lines::Button;
use skynet_client_core::plan::PlannedEvent;
use skynet_client_core::protocol::{OFF_TARGET, OFF_TARGET_UNSENT};
use skynet_client_core::safety::STOPPED_BY_USER;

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
                let wheel = |msg, delta| Msg::Wheel { msg, x, y, delta };
                out.extend(keys::wheel_deltas(*dy).map(|d| wheel(WM_MOUSEWHEEL, d)));
                out.extend(keys::wheel_deltas(*dx).map(|d| wheel(WM_MOUSEHWHEEL, -d)));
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

/// How recent a click must be for the keys after it to wait for the target
/// to move its focus.
const JUST_CLICKED: Duration = Duration::from_secs(2);

/// The pause between two notches of one scroll: what a Stop part way leaves
/// unsent never reaches the app. (Messages already posted cannot be taken back.)
pub const WHEEL_GAP_MS: u64 = 2;

/// What the posted messages have left the target with, from one line to the
/// next.
#[derive(Debug, Default)]
pub struct Posted {
    pub pointer: Pointer,
    pub grab: Grab,
    /// The control the last click landed in (keys go there).
    pub clicked: Option<isize>,
    /// When that click went out, and whether keys wait for the focus only
    /// once after it ([`Desk::draws_itself`]).
    pressed: Option<(Instant, bool)>,
    /// The keys that went down and did not come up, each with the window it
    /// went down in, first one first.
    keys: Vec<(u16, isize)>,
}

impl Posted {
    /// A click went out moments ago, so the focus may still be moving. In a
    /// window that draws its controls itself the focus never leaves the
    /// window, which looks the same: there the wait is not made again.
    pub fn settle(&mut self) -> bool {
        let pressed = self.pressed;
        if let Some((_, true)) = pressed {
            self.pressed = None;
        }
        pressed.is_some_and(|(at, _)| at.elapsed() < JUST_CLICKED)
    }

    /// The names of what is held down, buttons first.
    pub fn held(&self) -> Vec<String> {
        let keys = self.keys.iter().map(|(vk, _)| keys::vk_name(*vk));
        let mut names: Vec<String> = Vec::new();
        for name in button_names(self.pointer.buttons).into_iter().map(String::from).chain(keys) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// Lets go of everything held: the button ups ([`release_messages`];
    /// `back` for a stop) to the window they went down in, then the key ups,
    /// last one first, each to its own. Only to windows that are still the
    /// target's (`owned`). Nothing counts as held after it, whether `post`
    /// (false: it failed) took it or not. The names, and whether all went out.
    pub fn let_go(
        &mut self,
        back: bool,
        owned: &dyn Fn(isize) -> bool,
        post: &mut dyn FnMut(isize, &Msg) -> bool,
    ) -> (Vec<String>, bool) {
        let names = self.held();
        let mut all = true;
        if let Some(h) = self.grab.held().filter(|h| owned(*h)) {
            for m in release_messages(&self.pointer, back) {
                if !post(h, &m) {
                    all = false;
                    break;
                }
                self.pointer.posted(&m);
            }
        }
        self.forget_buttons();
        for (vk, h) in std::mem::take(&mut self.keys).into_iter().rev() {
            all &= !owned(h) || post(h, &Msg::Key { msg: WM_KEYUP, vk });
        }
        (names, all)
    }

    fn forget_buttons(&mut self) {
        self.grab.clear();
        self.pointer.buttons = 0;
        self.pointer.pressed_at = None;
    }
}

/// What a line is posted through: the desktop, or a fake of it. Windows are
/// raw handles.
pub trait Desk {
    /// The person stopped it.
    fn stopped(&self) -> bool;
    fn sleep(&mut self, ms: u64);
    /// The control keys go to now. `settle`: a click just went out, the focus
    /// gets a moment to move.
    fn focus(&mut self, clicked: Option<isize>, settle: bool) -> Result<isize, String>;
    /// Whether the line's keys may go to `h` after `sent` characters of its
    /// text: the password-field floor, then whether what the line counts on
    /// still has the focus. The refusal.
    fn allow(&mut self, h: isize, sent: usize) -> Result<(), String>;
    /// [`Desk::focus`] and [`Desk::allow`] for the text after a Tab or line
    /// break, once the target had a moment to handle that.
    fn again(
        &mut self,
        clicked: Option<isize>,
        settle: bool,
        sent: usize,
    ) -> Result<(isize, Result<(), String>), String>;
    /// The target's control a click at this global point reaches.
    fn under(&mut self, x: f64, y: f64) -> Result<isize, String>;
    /// The target's control a wheel turns at this point.
    fn wheel_under(&mut self, x: f64, y: f64) -> Result<isize, String>;
    /// `h` can still take the next notch of a scroll that began in it. Quick.
    fn still_takes(&mut self, h: isize) -> Result<(), String>;
    /// `h` is still a window of the target.
    fn owned(&mut self, h: isize) -> bool;
    fn takes_double_clicks(&mut self, h: isize) -> bool;
    /// A browser engine draws `h`: no control in it is a window.
    fn draws_itself(&mut self, h: isize) -> bool;
    fn post(&mut self, h: isize, m: &Msg) -> Result<(), String>;
}

/// Why a line ended early.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub error: String,
    /// The password-field floor, or a focus that moved, refused it after this many characters of its text.
    pub typed: Option<usize>,
}

/// Posts a line's messages, each with how many characters of the line's text
/// went before it when it begins a later part of it (after a Tab or line
/// break: the focus is found and checked again there).
///
/// `state` follows each message as it is posted, never ahead of it: a line
/// refused part way leaves it as the target saw it (a press that went out
/// stays held, so [`Posted::let_go`] lets go of it; one that did not go out
/// holds nothing). The person's stop is looked at right before every post,
/// after all that is asked of the target for it; only what finishes the
/// message before it ([`completes`]) still goes out then. An error after a
/// part of the line went out says so.
pub fn post_line(msgs: &[(Msg, Option<usize>)], state: &mut Posted, desk: &mut dyn Desk) -> Result<(), Refused> {
    let mut out = Out::default();
    let error = match post_all(msgs, state, desk, &mut out) {
        Ok(()) => return Ok(()),
        Err(Ended::Refused(refused)) => return Err(refused),
        Err(Ended::Failed(error)) => error,
    };
    let error = if out.posts == 0 {
        if error == OFF_TARGET { OFF_TARGET_UNSENT.into() } else { error }
    } else {
        let notches = msgs.iter().filter(|(m, _)| matches!(m, Msg::Wheel { .. })).count();
        let part = if notches == 0 {
            "only part of the line reached the app".to_string()
        } else {
            format!("the scroll went {} of {notches} notches", out.notches)
        };
        let why = if error == OFF_TARGET {
            "the app's window there went away"
        } else {
            error.strip_prefix("input: post: ").unwrap_or(&error)
        };
        format!("input: post: {part}: {why}")
    };
    Err(Refused { error, typed: None })
}

/// What went out of a line so far.
#[derive(Default)]
struct Out {
    posts: usize,
    notches: usize,
}

enum Ended {
    /// A stop, the password-field floor or the focus: told as it is.
    Refused(Refused),
    Failed(String),
}

impl From<String> for Ended {
    fn from(error: String) -> Ended {
        Ended::Failed(error)
    }
}

fn post_all(
    msgs: &[(Msg, Option<usize>)],
    state: &mut Posted,
    desk: &mut dyn Desk,
    out: &mut Out,
) -> Result<(), Ended> {
    let going = |desk: &dyn Desk, m: &Msg| {
        if desk.stopped() && !completes(m) {
            return Err(Ended::Refused(Refused { error: STOPPED_BY_USER.into(), typed: None }));
        }
        Ok(())
    };
    let refused = |error, typed| Ended::Refused(Refused { error, typed: Some(typed) });
    // Where keys go, and whether that was checked for a password field (again
    // after every click: it may move the focus inside a window).
    let mut focus: Option<isize> = None;
    let mut checked = false;
    // Characters of the line's text sent before the part being posted.
    let mut sent = 0;
    // Where the scroll in progress goes: every notch to the same control.
    let mut wheel: Option<((f64, f64), isize)> = None;
    for (m, part) in msgs {
        going(desk, m)?;
        if let Some(before) = part {
            // The Tab or line break just posted may have moved the focus.
            sent = *before;
            let found = desk.again(state.clicked, state.settle(), sent);
            going(desk, m)?; // a stop ends the check early: it is no refusal
            let (h, allowed) = found?;
            allowed.map_err(|e| refused(e, sent))?;
            (focus, checked) = (Some(h), true);
        }
        match *m {
            Msg::Mouse { msg, x, y, wparam } => {
                // While a button is held, the window it went down in (mouse
                // capture), else the target's control under the point.
                let mut grab = state.grab.clone();
                let h = grab.window(wparam, || desk.under(x, y))?;
                if !desk.owned(h) {
                    // The window the buttons went down in is gone: no one is
                    // left to let go of them.
                    state.forget_buttons();
                    return Err(Ended::Failed(OFF_TARGET.into()));
                }
                let single = single_click(msg);
                let msg = if single != msg && !desk.takes_double_clicks(h) { single } else { msg };
                going(desk, m)?;
                desk.post(h, &Msg::Mouse { msg, x, y, wparam })?;
                state.grab = grab;
                state.pointer.posted(m);
                if is_press(msg) {
                    // Keys typed next go to the window clicked.
                    state.clicked = Some(h);
                    state.pressed = Some((Instant::now(), desk.draws_itself(h)));
                    (focus, checked) = (None, false);
                }
            }
            Msg::Wheel { x, y, .. } => {
                let h = match wheel {
                    Some((at, h)) if at == (x, y) => {
                        desk.sleep(WHEEL_GAP_MS);
                        desk.still_takes(h)?;
                        h
                    }
                    _ => desk.wheel_under(x, y)?,
                };
                wheel = Some(((x, y), h));
                going(desk, m)?;
                desk.post(h, m)?;
                out.notches += 1;
            }
            Msg::Key { msg: WM_KEYUP, vk } if state.keys.iter().any(|(k, _)| *k == vk) => {
                // Up where it went down, wherever the focus is by now. A
                // window that is gone (the key closed it) needs no key up.
                let i = state.keys.iter().rposition(|(k, _)| *k == vk).unwrap_or_default();
                let h = state.keys[i].1;
                if desk.owned(h) {
                    desk.post(h, m)?;
                }
                state.keys.remove(i);
            }
            Msg::Key { .. } | Msg::Char { .. } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(desk.focus(state.clicked, state.settle())?),
                };
                if crate::secure::enters(m) && !checked {
                    // Before anything is typed there: never into a password
                    // field the user did not confirm this line for.
                    let allowed = desk.allow(h, sent);
                    going(desk, m)?;
                    allowed.map_err(|e| refused(e, sent))?;
                    checked = true;
                }
                going(desk, m)?;
                desk.post(h, m)?;
                if let Msg::Key { msg: WM_KEYDOWN, vk } = *m
                    && !state.keys.contains(&(vk, h))
                {
                    state.keys.push((vk, h));
                }
            }
            Msg::Sleep { ms } => {
                desk.sleep(ms);
                continue;
            }
        }
        out.posts += 1;
    }
    Ok(())
}

pub fn is_press(msg: u32) -> bool {
    matches!(
        msg,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK
    )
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
            PlannedEvent::Scroll { dx: 1, dy: -3 },
        ];
        assert_eq!(
            messages(&ev).unwrap(),
            vec![
                mouse(WM_MOUSEMOVE, 1.0, 2.0, 0),
                Msg::Wheel {
                    msg: WM_MOUSEWHEEL,
                    x: 1.0,
                    y: 2.0,
                    delta: -120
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
                data: -120,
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

    /// A target app of two windows, 1 and 2, whose controls are 10 and 20.
    /// What is posted is kept; `stop_in` names the question during which the
    /// person stops.
    struct Fake {
        log: Vec<(isize, Msg)>,
        asked: Vec<&'static str>,
        stop: bool,
        stop_in: &'static str,
        /// The person stops once this many messages went out.
        stop_after: usize,
        /// The target's windows go away once this many went out.
        gone_after: usize,
        focus: isize,
        /// The floor's answers: at first, and after a Tab or line break.
        allow: (Result<(), String>, Result<(), String>),
        settled: Vec<bool>,
        web: bool,
    }

    fn fake() -> Fake {
        Fake {
            log: vec![],
            asked: vec![],
            stop: false,
            stop_in: "",
            stop_after: usize::MAX,
            gone_after: usize::MAX,
            focus: 10,
            allow: (Ok(()), Ok(())),
            settled: vec![],
            web: false,
        }
    }

    impl Fake {
        fn ask(&mut self, what: &'static str) {
            self.asked.push(what);
            self.stop |= self.stop_in == what;
        }
        fn here(&self) -> bool {
            self.log.len() < self.gone_after
        }
        fn found(&self, h: isize) -> Result<isize, String> {
            if self.here() { Ok(h) } else { Err(OFF_TARGET.into()) }
        }
        fn count(&self, what: &str) -> usize {
            self.asked.iter().filter(|a| **a == what).count()
        }
        fn run(&mut self, state: &mut Posted, events: &[PlannedEvent]) -> Result<(), Refused> {
            let mut msgs = Vec::new();
            for (before, part) in keys::typed_parts(events) {
                let new = messages_with(&part, &state.pointer).unwrap();
                msgs.extend(new.into_iter().enumerate().map(|(i, m)| (m, (i == 0 && before > 0).then_some(before))));
            }
            post_line(&msgs, state, self)
        }
    }

    impl Desk for Fake {
        fn stopped(&self) -> bool {
            self.stop || self.log.len() >= self.stop_after
        }
        fn sleep(&mut self, _ms: u64) {
            self.ask("sleep");
        }
        fn focus(&mut self, _clicked: Option<isize>, settle: bool) -> Result<isize, String> {
            self.ask("focus");
            self.settled.push(settle);
            self.found(self.focus)
        }
        fn allow(&mut self, _h: isize, _sent: usize) -> Result<(), String> {
            self.ask("allow");
            self.allow.0.clone()
        }
        fn again(
            &mut self,
            _clicked: Option<isize>,
            settle: bool,
            _sent: usize,
        ) -> Result<(isize, Result<(), String>), String> {
            self.ask("again");
            self.settled.push(settle);
            Ok((self.found(self.focus)?, self.allow.1.clone()))
        }
        fn under(&mut self, _x: f64, _y: f64) -> Result<isize, String> {
            self.ask("under");
            self.found(10)
        }
        fn wheel_under(&mut self, _x: f64, _y: f64) -> Result<isize, String> {
            self.ask("wheel_under");
            self.found(10)
        }
        fn still_takes(&mut self, h: isize) -> Result<(), String> {
            self.ask("still_takes");
            self.found(h).map(|_| ())
        }
        fn owned(&mut self, _h: isize) -> bool {
            self.ask("owned");
            self.here()
        }
        fn takes_double_clicks(&mut self, _h: isize) -> bool {
            self.ask("double");
            true
        }
        fn draws_itself(&mut self, _h: isize) -> bool {
            self.web
        }
        fn post(&mut self, h: isize, m: &Msg) -> Result<(), String> {
            self.log.push((h, m.clone()));
            Ok(())
        }
    }

    fn line_events(line: &str) -> Vec<PlannedEvent> {
        use skynet_client_core::{lines, plan};
        let map = plan::Mapping { region: [0.0, 0.0, 1000.0, 1000.0], frame: [1000, 1000] };
        plan::plan(&lines::parse(line).unwrap(), &map).unwrap()
    }

    fn stopped() -> Result<(), Refused> {
        Err(Refused { error: STOPPED_BY_USER.into(), typed: None })
    }

    /// Whatever the target is asked before a message, a stop during it comes
    /// before the message.
    #[test]
    fn a_stop_while_the_target_is_asked_something_posts_nothing_more() {
        for (line, question, posted) in [
            ("press return", "focus", 0),
            ("press return", "allow", 0),
            ("type \"abc\"", "focus", 0),
            ("type \"abc\"", "allow", 0),
            // "a", and the Tab down and up.
            ("type \"a\tb\"", "again", 3),
            ("click 5 5", "under", 0),
            ("click 5 5", "owned", 0),
            // The move, down and up, then the second press.
            ("double 5 5", "double", 3),
            ("scroll 5 5 0 600", "wheel_under", 1),
            ("scroll 5 5 0 600", "sleep", 2),
            ("scroll 5 5 0 600", "still_takes", 2),
        ] {
            let events = match line.strip_prefix("type ") {
                Some(text) => vec![PlannedEvent::Unicode { text: text.trim_matches('"').into() }],
                None => line_events(line),
            };
            let mut desk = Fake { stop_in: question, ..fake() };
            assert_eq!(desk.run(&mut Posted::default(), &events), stopped(), "{line}: {question}");
            assert_eq!(desk.log.len(), posted, "{line}: {question}: {:?}", desk.log);
        }
        // The up of a key that went down still goes out, so it is not left down.
        let (mut desk, mut state) = (Fake { stop_after: 1, ..fake() }, Posted::default());
        assert_eq!(desk.run(&mut state, &line_events("press return")), Ok(()));
        assert_eq!(desk.log.len(), 2);
        assert!(state.held().is_empty());
    }

    #[test]
    fn a_line_that_ended_part_way_says_so_and_one_that_sent_nothing_says_that() {
        let text = |t: &str| vec![PlannedEvent::Unicode { text: t.into() }];
        for (events, gone_after, says) in [
            (line_events("click 5 5"), 0, OFF_TARGET_UNSENT),
            (line_events("press return"), 0, OFF_TARGET_UNSENT),
            (line_events("scroll 5 5 0 600"), 0, OFF_TARGET_UNSENT),
            // The first press closed the window.
            (line_events("double 5 5"), 2, "input: post: only part of the line reached the app: "),
            (text("a\nb"), 3, "input: post: only part of the line reached the app: "),
            // Five notches after the move.
            (line_events("scroll 5 5 0 600"), 3, "input: post: the scroll went 2 of 5 notches: "),
        ] {
            let mut desk = Fake { gone_after, ..fake() };
            let r = desk.run(&mut Posted::default(), &events).unwrap_err();
            assert!(r.error.starts_with(says), "{events:?}: {r:?}");
            assert_eq!((desk.log.len(), r.typed), (gone_after, None), "{events:?}");
        }
        // A refusal by the floor is told as it is, with what was typed before it.
        let no = || Err("bad_command: secure".to_string());
        let mut desk = Fake { allow: (Ok(()), no()), ..fake() };
        let r = desk.run(&mut Posted::default(), &text("user\tpw"));
        assert_eq!(r, Err(Refused { error: "bad_command: secure".into(), typed: Some(5) }));
        assert_eq!(desk.log.len(), 6, "user, and the Tab down and up");
        let mut desk = Fake { allow: (no(), Ok(())), ..fake() };
        let r = desk.run(&mut Posted::default(), &text("pw"));
        assert_eq!((r.unwrap_err().typed, desk.log.len()), (Some(0), 0));
    }

    #[test]
    fn a_key_held_in_background_is_told_and_let_go_of_where_it_went_down() {
        let key = |msg, vk| Msg::Key { msg, vk };
        let hold = || {
            let (mut desk, mut state) = (fake(), Posted::default());
            desk.run(&mut state, &line_events("hold w")).unwrap();
            desk.focus = 20;
            desk.run(&mut state, &line_events("hold up")).unwrap();
            assert_eq!(state.held(), ["w", "up"]);
            desk.log.clear();
            (desk, state)
        };
        // A stop, `release all` and exit: the last one first, each in its window.
        let (_, mut state) = hold();
        let mut ups = Vec::new();
        let let_go = |state: &mut Posted, ups: &mut Vec<(isize, Msg)>, owned: &dyn Fn(isize) -> bool| {
            state.let_go(true, owned, &mut |h, m| {
                ups.push((h, m.clone()));
                true
            })
        };
        assert_eq!(let_go(&mut state, &mut ups, &|_| true), (vec!["w".to_string(), "up".into()], true));
        assert_eq!(ups, [(20, key(WM_KEYUP, 0x26)), (10, key(WM_KEYUP, 0x57))]);
        assert!(state.held().is_empty());
        assert_eq!(let_go(&mut state, &mut ups, &|_| true), (vec![], true));
        // A window that is gone, or not the target's any more, gets nothing.
        let (_, mut state) = hold();
        ups.clear();
        let_go(&mut state, &mut ups, &|h| h == 10);
        assert_eq!(ups, [(10, key(WM_KEYUP, 0x57))]);
        assert!(state.held().is_empty());
        // One that Windows would not take is told.
        let (_, mut state) = hold();
        assert!(!state.let_go(false, &|_| true, &mut |_, _| false).1);
        // `release w`: up where it went down, not where the focus is now.
        let (mut desk, mut state) = hold();
        desk.run(&mut state, &line_events("release w")).unwrap();
        assert_eq!(desk.log, [(10, key(WM_KEYUP, 0x57))]);
        assert_eq!(state.held(), ["up"]);
        // Held twice, or pressed meanwhile: one name, and it comes up.
        desk.run(&mut state, &line_events("hold up")).unwrap();
        assert_eq!(state.held(), ["up"]);
        desk.run(&mut state, &line_events("release up")).unwrap();
        assert!(state.held().is_empty());
    }

    /// Return on "OK" closes the dialog that got it: the line did its work.
    #[test]
    fn a_key_whose_window_closed_needs_no_key_up() {
        let (mut desk, mut state) = (Fake { gone_after: 1, ..fake() }, Posted::default());
        assert_eq!(desk.run(&mut state, &line_events("press return")), Ok(()));
        assert_eq!(desk.log, [(10, Msg::Key { msg: WM_KEYDOWN, vk: keys::VK_RETURN })]);
        assert!(state.held().is_empty());
    }

    #[test]
    fn a_scroll_looks_for_its_window_once_and_stays_in_it() {
        let mut desk = fake();
        desk.run(&mut Posted::default(), &line_events("scroll 5 5 0 12000")).unwrap();
        assert_eq!(desk.log.len(), 1 + 100, "the move and every notch");
        assert_eq!((desk.count("wheel_under"), desk.count("still_takes"), desk.count("sleep")), (1, 99, 99));
        // Stopped part way: nothing after it, and it is a stop.
        let mut desk = Fake { stop_after: 7, ..fake() };
        assert_eq!(desk.run(&mut Posted::default(), &line_events("scroll 5 5 0 12000")), stopped());
        assert_eq!(desk.log.len(), 7);
    }

    #[test]
    fn the_focus_is_waited_for_after_a_click_and_only_once_in_a_browser() {
        for (web, settled) in [(false, [false, true, true, true]), (true, [false, true, false, false])] {
            let (mut desk, mut state) = (Fake { web, ..fake() }, Posted::default());
            desk.run(&mut state, &line_events("press a")).unwrap();
            desk.run(&mut state, &line_events("click 5 5")).unwrap();
            desk.run(&mut state, &line_events("press a")).unwrap();
            desk.run(&mut state, &[PlannedEvent::Unicode { text: "a\tb".into() }]).unwrap();
            assert_eq!(desk.settled, settled, "a browser {web}");
            desk.run(&mut state, &line_events("click 5 5")).unwrap();
            assert!(state.settle(), "the next click is waited for again");
        }
    }
}
