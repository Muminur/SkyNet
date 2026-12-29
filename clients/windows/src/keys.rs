//! Key names to Windows virtual-key codes, and planned events to SendInput
//! records. Pure: no Win32 calls, so it is tested on any OS.
//!
//! Ported from the Windows port in the aievolutionpl/Voice-control-agent fork
//! of SkyNet, file `src/skynet/act/windows.py`, MIT licensed
//! (<https://github.com/aievolutionpl/Voice-control-agent/blob/main/LICENSE>):
//! the virtual-key table, extended keys,
//! the 65536-unit absolute pointer mapping and Unicode typing as UTF-16 units.
//!
//! SendInput posts system input: it moves the user's pointer and goes to the
//! foreground window. SkyNet uses it only in drive mode. Background mode
//! acts through UI Automation patterns on the bound target instead.

use std::time::Duration;

use skynet_client_core::lines::{Button, key_name};
use skynet_client_core::plan::{Held, PlannedEvent, SCROLL_LINES_PER_NOTCH, scroll_notches};
use skynet_client_core::protocol::{KEY_NEEDS_LAYOUT, KEY_NEEDS_MODIFIER, KEY_NOT_ON_LAYOUT, OFF_TARGET};
use skynet_client_core::safety;

pub const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_UNICODE: u32 = 0x0004;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
pub const MOUSEEVENTF_WHEEL: u32 = 0x0800;
pub const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
pub const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
/// One wheel notch.
pub const WHEEL_DELTA: i16 = 120;

/// Left and right Shift, Ctrl, Alt and Windows keys: input must not start
/// while the user holds one, or plain input would become a different
/// shortcut. Side-specific codes, so a key the agent itself holds (left
/// Ctrl for `hold control`) is told apart from the other side.
pub const MODIFIER_VKS: [u16; 8] = [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C];

/// The keys by their one name ([`key_name`]); letters, digits, F1 to F12 and
/// punctuation are found in [`virtual_key`]. Tested against
/// `protocol/key-names.v1.json`.
const NAMED: &[(&str, u16)] = &[
    ("backspace", 0x08),
    ("tab", 0x09),
    ("return", 0x0D),
    ("capslock", 0x14),
    ("escape", 0x1B),
    ("space", 0x20),
    ("pageup", 0x21),
    ("pagedown", 0x22),
    ("end", 0x23),
    ("home", 0x24),
    ("left", 0x25),
    ("up", 0x26),
    ("right", 0x27),
    ("down", 0x28),
    ("forwarddelete", 0x2E),
    ("help", 0x2F),
    ("cmd", 0x5B),
    ("rightcmd", 0x5C),
    ("shift", 0xA0),
    ("rightshift", 0xA1),
    ("control", 0xA2),
    ("rightcontrol", 0xA3),
    ("option", 0xA4),
    ("rightoption", 0xA5),
    ("mute", 0xAD),
    ("volumedown", 0xAE),
    ("volumeup", 0xAF),
    (PLUS_KEY, 0xBB),
];

const EXTENDED: &[&str] = &[
    "pageup",
    "pagedown",
    "end",
    "home",
    "left",
    "up",
    "right",
    "down",
    "forwarddelete",
    "cmd",
    "rightcmd",
    "rightcontrol",
    "rightoption",
    "mute",
    "volumedown",
    "volumeup",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vk {
    Code(u16),
    /// Punctuation: the code depends on the target window's keyboard layout
    /// (VkKeyScanExW). The real backend resolves it and must refuse a key
    /// that would need extra modifiers.
    NeedsLayout(char),
}

/// VK_OEM_PLUS, "the '+' key" of any layout (`=` without Shift on a US
/// keyboard): `+` in a shortcut (`ctrl++`), see [`plus_in_shortcuts`]. A name
/// that no line has.
const PLUS_KEY: &str = "oem_plus";

pub fn virtual_key(key: &str) -> Result<Vk, String> {
    let k = key_name(key);
    if let Some((_, vk)) = NAMED.iter().find(|(n, _)| *n == k) {
        return Ok(Vk::Code(*vk));
    }
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u16>().ok())
        && (1..=12).contains(&n)
    {
        return Ok(Vk::Code(0x70 + n - 1));
    }
    let mut chars = k.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Ok(Vk::Code(c.to_ascii_uppercase() as u16)),
        (Some(c), None) => Ok(Vk::NeedsLayout(c)),
        // Never the name itself: a line that enters keys may be one typed
        // into a password field, and its error is kept.
        _ => Err(UNKNOWN_KEY.into()),
    }
}

/// The name of a virtual key that [`virtual_key`] gave.
pub fn vk_name(vk: u16) -> String {
    match (NAMED.iter().find(|(_, code)| *code == vk), vk) {
        (Some((name, _)), _) => name.to_string(),
        (_, 0x70..=0x7B) => format!("f{}", vk - 0x70 + 1),
        _ => char::from(vk as u8).to_ascii_lowercase().to_string(),
    }
}

/// A key name that is not a Windows key (no part of it echoed).
pub const UNKNOWN_KEY: &str = "bad_command: that key name is not a Windows key";

/// The virtual keys of [`EXTENDED`], for messages built from a code.
pub const EXTENDED_VKS: [u16; 16] = [
    0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2E, 0x5B, 0x5C, 0xA3, 0xA5, 0xAD, 0xAE, 0xAF,
];

pub fn is_extended(key: &str) -> bool {
    EXTENDED.contains(&key_name(key).as_str())
}

/// `+` pressed while Ctrl, Alt or Win is down names the key, not the character:
/// `ctrl++` is Ctrl and the key with the plus on it, though a US layout needs
/// Shift for the character. A lone `+` stays the character, which the layout
/// resolves or refuses.
fn plus_in_shortcuts(events: &[PlannedEvent], held: &Held) -> Vec<PlannedEvent> {
    const SHORTCUT: [&str; 6] = ["control", "rightcontrol", "option", "rightoption", "cmd", "rightcmd"];
    let mut down: Vec<String> = held.keys().iter().map(|k| key_name(k)).collect();
    let mut plus = down.iter().any(|k| k == PLUS_KEY);
    events
        .iter()
        .map(|e| match e {
            PlannedEvent::KeyDown { key } if key == "+" && down.iter().any(|k| SHORTCUT.contains(&k.as_str())) => {
                plus = true;
                PlannedEvent::KeyDown { key: PLUS_KEY.into() }
            }
            PlannedEvent::KeyUp { key } if key == "+" && plus => {
                plus = false;
                PlannedEvent::KeyUp { key: PLUS_KEY.into() }
            }
            PlannedEvent::KeyDown { key } => {
                down.push(key_name(key));
                e.clone()
            }
            PlannedEvent::KeyUp { key } => {
                down.retain(|k| *k != key_name(key));
                e.clone()
            }
            _ => e.clone(),
        })
        .collect()
}

/// A global pixel to SendInput's 0..65535 absolute space over the virtual
/// desktop (`origin`, `size` from SM_X/YVIRTUALSCREEN, SM_CX/CYVIRTUALSCREEN),
/// aiming inside the target pixel.
pub fn absolute(point: f64, origin: i32, size: i32) -> Result<i32, String> {
    let pixel = point.floor() as i64 - origin as i64;
    if !(0 < size && size <= 65536 && 0 <= pixel && pixel < size as i64) {
        return Err("pointer outside the addressable Windows desktop".into());
    }
    Ok((((pixel as f64 + 0.5) * 65536.0 / size as f64) - 0.5).ceil() as i32)
}

pub fn utf16_units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// One piece of typed text: a virtual key, or a UTF-16 unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typed {
    Key(u16),
    Unit(u16),
}

/// Typed text as Windows should receive it: line breaks as VK_RETURN (CRLF
/// is one) and tabs as VK_TAB, since most controls ignore a raw LF or TAB
/// unit; every other character as its UTF-16 units, surrogate pairs included.
pub fn typed(text: &str) -> Vec<Typed> {
    let mut out = Vec::new();
    let mut buf = [0u16; 2];
    for ch in text.replace("\r\n", "\n").chars() {
        match ch {
            '\n' | '\r' => out.push(Typed::Key(VK_RETURN)),
            '\t' => out.push(Typed::Key(VK_TAB)),
            _ => out.extend(ch.encode_utf16(&mut buf).iter().map(|&u| Typed::Unit(u))),
        }
    }
    out
}

/// Drive mode's pause between typed characters, in milliseconds (public
/// #939). One `SendInput` burst of KEYEVENTF_UNICODE records dropped and
/// repeated characters in Windows 11 Notepad while SendInput accepted every
/// record (a classic EDIT control took the same burst exactly). On the
/// reporter's machine, 1 character per call with a ~15 ms pause was exact in
/// 30 of 30 runs, 8-character batches in 14 of 30, one batch in 3 of 10.
pub const TYPE_GAP_MS: u64 = 15;
/// All the pauses of one typed line together stay within this budget, so a
/// line of the longest length the brain sends (`MAX_TYPE_CHARS`) ends well
/// inside the brain's 30 s wait for the command's result: lines over 801
/// characters get a shorter pause (6 ms at 2,000). Pauses under 15 ms are not
/// measured in Notepad yet.
pub const TYPE_BUDGET_MS: u64 = 12_000;

/// A drag in Drive: after the press and between its steps the target gets
/// this long, so that it sees a button go down, then a pointer that travels
/// (a drag that jumps to its end in one call is no drag to Explorer, a slider
/// or a canvas). The numbers of the Python brain (`act/events.py`).
const DRAG_PRESS_MS: u64 = 50;
const DRAG_GAP_MS: u64 = 12;
const DRAG_STEPS: usize = 8;

/// The most one line may take in all, from its first check to its last key:
/// the password check, the pauses and the checks again share it. The brain
/// waits 30 s for a line's result, and part of that may go before the line
/// starts (a read of the app's elements in progress, `win::ax`); a line that
/// outlasts the wait would be planned, and typed, a second time.
pub const LINE_LIMIT: Duration = Duration::from_secs(20);

/// The refusal of the rest of a line at [`LINE_LIMIT`].
pub const LINE_TOO_LONG: &str = "input: typing took too long and stopped part way; look at what was typed before \
                                 typing the rest";

/// The pause between the characters of a line of `chars` characters.
pub fn type_gap_ms(chars: usize) -> u64 {
    if chars < 2 {
        return TYPE_GAP_MS;
    }
    (TYPE_BUDGET_MS / (chars as u64 - 1)).clamp(1, TYPE_GAP_MS)
}

/// Drive mode types one character per SendInput call, with `type_gap_ms`
/// between characters: each `Unicode` event becomes one event per character
/// with a pause between them, and `drive` sends each run between pauses as
/// its own call. The flags say which sleeps are those pauses (`drive` checks
/// for a stop there). A character is never split (a surrogate pair stays in
/// one call), and CR LF stays one Return, as `typed` sends it. Grapheme
/// clusters of several characters (ZWJ emoji, flags, combining accents) do
/// go out over several calls.
pub fn pace_typing(events: &[PlannedEvent]) -> (Vec<PlannedEvent>, Vec<bool>) {
    let (out, gap, _) = pace_marked(events, &Held::default());
    (out, gap)
}

/// Every event of a line as Drive sends it, so that what is checked before the
/// first one (where a drag passes) is all of it.
pub fn steps(events: &[PlannedEvent], held: &Held) -> Vec<PlannedEvent> {
    pace_marked(events, held).0
}

/// [`pace_typing`], with the pointer paced as well: a move with a button down
/// (in this line, or `held` from an earlier one) goes in [`DRAG_STEPS`] steps,
/// a scroll one notch at a time. Each notch after the first, and the button up
/// after steps, goes with a move back to its point, in one call: a mouse that
/// was nudged meanwhile does not take it elsewhere. And for each paced event whether it begins a later part
/// of typed text ([`safety::segments`]: after a Tab or line break, which
/// may have moved the focus), with how many characters of the line's text
/// went before it (CR LF counts two, as the line holds it).
fn pace_marked(events: &[PlannedEvent], held: &Held) -> (Vec<PlannedEvent>, Vec<bool>, Vec<Option<usize>>) {
    let mut out = Vec::with_capacity(events.len());
    let mut gap = Vec::with_capacity(events.len());
    let mut marks = Vec::with_capacity(events.len());
    let mut typed = 0;
    let (mut at, mut down) = (held.pointer(), held.holds_button());
    let mut pressed = false; // the event before this one
    let mut stepped = false; // the pointer travelled in this line
    for e in events {
        let PlannedEvent::Unicode { text } = e else {
            let mut push = |e: PlannedEvent, pause: bool| {
                out.push(e);
                gap.push(pause);
                marks.push(None);
            };
            let to = if let PlannedEvent::MouseMove { x, y } = *e { Some((x, y)) } else { None };
            match (e, at, to) {
                (_, Some(from), Some(to)) if down && from != to => {
                    if pressed {
                        push(PlannedEvent::Sleep { ms: DRAG_PRESS_MS }, true);
                    }
                    stepped = true;
                    for i in 1..=DRAG_STEPS {
                        let f = i as f64 / DRAG_STEPS as f64;
                        let (x, y) = (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f);
                        let (x, y) = if i == DRAG_STEPS { to } else { (x, y) };
                        push(PlannedEvent::MouseMove { x, y }, false);
                        push(PlannedEvent::Sleep { ms: DRAG_GAP_MS }, true);
                    }
                }
                (PlannedEvent::Scroll { dx, dy }, ..) => {
                    let one = |lines: i64| lines.signum() * SCROLL_LINES_PER_NOTCH as i64;
                    let notches = |lines: i64| scroll_notches(lines).unsigned_abs() as usize;
                    let up_down = std::iter::repeat_n(PlannedEvent::Scroll { dx: 0, dy: one(*dy) }, notches(*dy));
                    let across = std::iter::repeat_n(PlannedEvent::Scroll { dx: one(*dx), dy: 0 }, notches(*dx));
                    for (i, notch) in up_down.chain(across).enumerate() {
                        if i > 0 {
                            push(PlannedEvent::Sleep { ms: crate::background::WHEEL_GAP_MS }, true);
                            if let Some((x, y)) = at {
                                push(PlannedEvent::MouseMove { x, y }, false);
                            }
                        }
                        push(notch, false);
                    }
                }
                (PlannedEvent::MouseUp { .. }, Some((x, y)), _) if std::mem::take(&mut stepped) => {
                    push(PlannedEvent::MouseMove { x, y }, false);
                    push(e.clone(), false);
                }
                _ => push(e.clone(), false),
            }
            at = to.or(at);
            pressed = matches!(e, PlannedEvent::MouseDown { .. });
            match e {
                PlannedEvent::MouseDown { .. } => down = true,
                PlannedEvent::MouseUp { .. } => down = false,
                _ => {}
            }
            continue;
        };
        pressed = false;
        let ms = type_gap_ms(text.replace("\r\n", "\n").chars().count());
        let mut first = true;
        for (k, part) in safety::segments(text).into_iter().enumerate() {
            let mut chars = part.chars().peekable();
            let mut at_start = true;
            while let Some(ch) = chars.next() {
                // CR LF is one Return, as typed() sends it.
                let crlf = ch == '\r' && chars.next_if_eq(&'\n').is_some();
                if !first {
                    out.push(PlannedEvent::Sleep { ms });
                    gap.push(true);
                    marks.push(None);
                }
                out.push(PlannedEvent::Unicode { text: if crlf { "\n".into() } else { ch.to_string() } });
                gap.push(false);
                marks.push((k > 0 && at_start).then_some(typed));
                typed += if crlf { 2 } else { 1 };
                first = false;
                at_start = false;
            }
        }
    }
    (out, gap, marks)
}

/// What comes after one of `drive`'s pauses between typed characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfterGap {
    /// The next character is one that presses what has the focus.
    pub presses: bool,
    /// The one before it was a Tab or line break, which may have moved the
    /// focus: what had it before says nothing here.
    pub moved: bool,
    /// How many characters of the line's text go before it.
    pub typed: usize,
    /// The pause, in milliseconds.
    pub ms: u64,
}

/// One for each pause between characters ([`pace_typing`]), in order.
pub fn after_gaps(events: &[PlannedEvent]) -> Vec<AfterGap> {
    let (paced, gaps, _) = pace_marked(events, &Held::default());
    let text = |e: &PlannedEvent| if let PlannedEvent::Unicode { text } = e { text.clone() } else { String::new() };
    let all: Vec<char> = events.iter().map(text).collect::<String>().chars().collect();
    let (mut out, mut typed) = (Vec::new(), 0);
    for (i, e) in paced.iter().enumerate() {
        match e {
            PlannedEvent::Sleep { ms } if gaps[i] => {
                let next = paced.get(i + 1).map(text).unwrap_or_default();
                let presses = next.contains(|c: char| c.is_whitespace() && c != '\t');
                let moved = typed > 0 && matches!(all.get(typed - 1), Some('\t' | '\r' | '\n'));
                out.push(AfterGap { presses, moved, typed, ms: *ms });
            }
            PlannedEvent::Unicode { text } => {
                // CR LF is one Return here and two characters of the line.
                let crlf = all.get(typed) == Some(&'\r') && all.get(typed + 1) == Some(&'\n');
                typed += if crlf { 2 } else { text.chars().count() };
            }
            _ => {}
        }
    }
    out
}

/// A line's events cut where its typed text is checked again
/// ([`safety::segments`]): each part with how many characters of the
/// line's text went before it. Events that are no text stay in the part
/// they are in; a line without text is one part.
pub fn typed_parts(events: &[PlannedEvent]) -> Vec<(usize, Vec<PlannedEvent>)> {
    let mut parts: Vec<(usize, Vec<PlannedEvent>)> = Vec::new();
    let mut current = Vec::new();
    let (mut typed, mut before) = (0, 0);
    for e in events {
        let PlannedEvent::Unicode { text } = e else {
            current.push(e.clone());
            continue;
        };
        for (k, part) in safety::segments(text).into_iter().enumerate() {
            if k > 0 {
                parts.push((before, std::mem::take(&mut current)));
                before = typed;
            }
            current.push(PlannedEvent::Unicode { text: part.into() });
            typed += part.chars().count();
        }
    }
    parts.push((before, current));
    parts
}

/// A line that may move the keyboard focus: a click, a Tab or Return key,
/// or typed text with a Tab or line break. The next question about the
/// focus gives the target a moment to handle it first.
pub fn moves_focus(events: &[PlannedEvent]) -> bool {
    events.iter().any(|e| match e {
        PlannedEvent::MouseDown { .. } => true,
        PlannedEvent::KeyDown { key } => matches!(key.to_ascii_lowercase().as_str(), "tab" | "return" | "enter"),
        PlannedEvent::Unicode { text } => text.contains(['\t', '\n', '\r']),
        _ => false,
    })
}

/// What drive mode checks before each typed character after the first
/// (#939 review): a 2,000-character line types for seconds, and Esc twice,
/// a takeover, held modifiers and the window in front are otherwise only
/// looked at between commands. Any change stops the line.
pub struct TypingWatch<'a> {
    /// A count of user input the hooks saw (key or button down, scroll);
    /// any change since the line began stops it, and so does `u64::MAX`,
    /// which the caller reports when the hooks are lost.
    pub user_input: &'a dyn Fn() -> u64,
    /// `modifier_guard` for the keys held now, given what the agent holds.
    pub modifiers: &'a dyn Fn(&Held) -> Result<(), String>,
    /// The window in front now.
    pub front: &'a dyn Fn() -> isize,
    /// Private mode: whether that window is the bound app's (always true otherwise).
    pub on_target: &'a dyn Fn(isize) -> bool,
    input_at_start: u64,
    window: Option<isize>,
}

impl<'a> TypingWatch<'a> {
    /// Takes the user-input count now: create it before the batch is sent.
    pub fn new(
        user_input: &'a dyn Fn() -> u64,
        modifiers: &'a dyn Fn(&Held) -> Result<(), String>,
        front: &'a dyn Fn() -> isize,
        on_target: &'a dyn Fn(isize) -> bool,
    ) -> Self {
        TypingWatch {
            user_input,
            modifiers,
            front,
            on_target,
            input_at_start: user_input(),
            window: None,
        }
    }

    /// The line's keys were checked against the window `front` (it is the
    /// bound app's, not SkyNet's own, its focus is no password field): from
    /// the first check on, only that window may be in front.
    pub fn from_window(mut self, front: isize) -> Self {
        self.window = Some(front);
        self
    }

    /// `slow` (the password check, which may take seconds), then [`Self::check`]
    /// at once: what changed meanwhile (another window in front, a held
    /// modifier, the user's own input) stops the line before its next key.
    pub fn check_after(
        &mut self,
        held: &Held,
        slow: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        slow()?;
        self.check(held)
    }

    /// Ok while typing may go on. Without [`Self::from_window`] the window in
    /// front is taken at the first check, after the line's first character,
    /// so a click earlier in the same batch may still bring a window forward.
    pub fn check(&mut self, held: &Held) -> Result<(), String> {
        self.check_hand("interrupted: user input while typing")?;
        (self.modifiers)(held)?;
        let now = (self.front)();
        if !(self.on_target)(now) {
            return Err("off_target_window: the target app is no longer in front".into());
        }
        match self.window {
            None => self.window = Some(now),
            Some(w) if w != now => {
                return Err("off_target_window: another window came to the front while typing".into());
            }
            Some(_) => {}
        }
        Ok(())
    }

    /// Ok while a drag or a scroll may go on: the user pressed nothing, and the
    /// window at its point (`held`'s) may still be acted on (`may`, its
    /// refusal). The window in front does not matter to it.
    pub fn check_pointer(&self, held: &Held, may: &dyn Fn(f64, f64) -> Result<(), String>) -> Result<(), String> {
        self.check_hand("interrupted: user input during a drag or a scroll")?;
        held.pointer().map_or(Ok(()), |(x, y)| may(x, y))
    }

    fn check_hand(&self, touched: &str) -> Result<(), String> {
        match (self.user_input)() {
            u64::MAX => Err("interrupted: the input hooks are lost".into()),
            n if n != self.input_at_start => Err(touched.into()),
            _ => Ok(()),
        }
    }
}

/// One SendInput INPUT record, before it becomes the Win32 struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Mouse { dx: i32, dy: i32, data: i32, flags: u32 },
    Key { vk: u16, scan: u16, flags: u32 },
    Sleep { ms: u64 },
}

/// The virtual desktop: `[x, y, width, height]` in physical pixels.
pub type VirtualScreen = [i32; 4];

fn buttons(b: Button) -> (u32, u32) {
    match b {
        Button::Left => (0x0002, 0x0004),
        Button::Right => (0x0008, 0x0010),
        Button::Middle => (0x0020, 0x0040),
    }
}

/// `dwExtraInfo` of every INPUT record the agent sends: the low-level hooks
/// see it and the arbiter ignores the agent's own input.
pub const EXTRA_INFO: usize = skynet_client_core::safety::EVENT_TAG as usize;

/// Drive mode never starts while the user holds Shift, Ctrl, Alt or Win:
/// plain agent input would combine with it into another shortcut.
/// `is_down` answers GetAsyncKeyState's high bit for a virtual key, which
/// also reports keys the agent injected; `agent_holds` are those
/// ([`held_vks`]) and are left out.
pub fn modifier_guard(is_down: &dyn Fn(u16) -> bool, agent_holds: &[u16]) -> Result<(), String> {
    if MODIFIER_VKS.iter().any(|vk| !agent_holds.contains(vk) && is_down(*vk)) {
        return Err("bad_command: release Shift, Ctrl, Alt and Win before SkyNet types".into());
    }
    Ok(())
}

/// The virtual keys of the keys the agent holds.
pub fn held_vks(held: &Held) -> Vec<u16> {
    held.keys()
        .iter()
        .filter_map(|k| match virtual_key(k) {
            Ok(Vk::Code(vk)) => Some(vk),
            _ => held.code(k),
        })
        .collect()
}

/// Private mode in drive: every point the pointer moves to, presses or
/// scrolls at must be on the bound app's own window (`on_target`, from
/// WindowFromPoint), and keys go out only while that app is in front
/// (`keys_on_target`). Checked for the whole batch before anything is sent.
/// Releasing (key up, button up) is always allowed. `cursor` is where the
/// pointer is now.
pub fn require_on_target(
    events: &[PlannedEvent],
    cursor: (f64, f64),
    on_target: &dyn Fn(f64, f64) -> bool,
    keys_on_target: bool,
) -> Result<(), String> {
    let mut at = cursor;
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => {
                at = (*x, *y);
                if !on_target(*x, *y) {
                    return Err("off_target_window".into());
                }
            }
            PlannedEvent::MouseDown { .. } | PlannedEvent::Scroll { .. } if !on_target(at.0, at.1) => {
                return Err("off_target_window".into());
            }
            PlannedEvent::KeyDown { .. } | PlannedEvent::Unicode { .. } if !keys_on_target => {
                return Err("off_target_window: the target app is not in front".into());
            }
            _ => {}
        }
    }
    Ok(())
}

/// The refusal of keys while one of SkyNet's own windows is in front, and of
/// a press on one. `off_target_window` is the code the brain knows.
pub const OWN_WINDOW_IN_FRONT: &str = "off_target_window: SkyNet's own window is in front";
pub const OWN_WINDOW_THERE: &str = "off_target_window: SkyNet's own window covers that point";

/// Drive mode never acts on SkyNet itself (its popover, Settings, the
/// confirm pill): no key goes out while one of its windows is in front
/// (`own_front`), and no button is pressed, held or scrolled over one
/// (`own_at`), unless the line first clicks another window, which brings that
/// one forward. Checked for the whole batch before anything is sent.
/// Letting go, and moving with no button down, are always allowed. `cursor`
/// is where the pointer is now, `held` whether a button is down already.
pub fn refuse_own_windows(
    events: &[PlannedEvent],
    cursor: (f64, f64),
    held: bool,
    own_at: &dyn Fn(f64, f64) -> bool,
    own_front: bool,
) -> Result<(), String> {
    let (mut at, mut held, mut front) = (cursor, held, own_front);
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => {
                at = (*x, *y);
                if held && own_at(*x, *y) {
                    return Err(OWN_WINDOW_THERE.into());
                }
            }
            PlannedEvent::MouseDown { .. } => {
                if own_at(at.0, at.1) {
                    return Err(OWN_WINDOW_THERE.into());
                }
                (held, front) = (true, false);
            }
            PlannedEvent::MouseUp { .. } => held = false,
            PlannedEvent::Scroll { .. } if own_at(at.0, at.1) => return Err(OWN_WINDOW_THERE.into()),
            PlannedEvent::KeyDown { .. } | PlannedEvent::Unicode { .. } if front => {
                return Err(OWN_WINDOW_IN_FRONT.into());
            }
            _ => {}
        }
    }
    Ok(())
}

/// The refusal of a line for a window Windows shuts this process out of.
pub const SHUT_OUT: &str = "input: that window belongs to an app that runs as administrator, and Windows lets no \
                            other app click or type there; nothing was sent. Do this step by hand, or start that \
                            app without administrator rights";

/// Windows drops input for a window of a higher integrity level (UIPI), and
/// SendInput does not tell (its documentation: neither the return value nor
/// GetLastError says so). So it is asked before anything is sent: `shut_at`
/// for the window under a point that is pressed or scrolled at, `shut_front`
/// for the one in front, which gets the keys unless the line clicks first.
pub fn refuse_shut_out(
    events: &[PlannedEvent],
    cursor: (f64, f64),
    shut_at: &dyn Fn(f64, f64) -> bool,
    shut_front: &dyn Fn() -> bool,
) -> Result<(), String> {
    let (mut at, mut asked) = (cursor, false);
    for e in events {
        let shut = match e {
            PlannedEvent::MouseMove { x, y } => {
                at = (*x, *y);
                false
            }
            PlannedEvent::MouseDown { .. } => {
                asked = true;
                shut_at(at.0, at.1)
            }
            PlannedEvent::Scroll { .. } => shut_at(at.0, at.1),
            PlannedEvent::KeyDown { .. } | PlannedEvent::Unicode { .. } => {
                !std::mem::replace(&mut asked, true) && shut_front()
            }
            _ => false,
        };
        if shut {
            return Err(SHUT_OUT.into());
        }
    }
    Ok(())
}

/// Drive mode, pure. Plans every event's records first (an unknown key
/// refuses the whole batch before anything is sent), then sends them in
/// SendInput batches split at sleeps. `send` returns how many records
/// Windows accepted. `held` follows each event whose records all went out.
/// When Windows cuts a batch short (UIPI, a secure desktop), it lets go of
/// everything the agent holds, including a key left down in the middle of
/// an event (a Unicode character), and returns an error; what Windows does
/// not let go either stays in `held` ([`let_go`]). Typed text goes one
/// character per call (`pace_typing`, public #939), a drag in steps and a scroll
/// one notch per call (`pace_marked`). Each pause between those goes through
/// `pause`, which sleeps and then checks that the line may go on
/// (`TypingWatch`); when it says no, everything held is let go as a stop does
/// (a held button first goes back to where it went down, so what it was
/// dragged onto gets nothing) and the error is returned, so a stop lands
/// within one pause.
pub fn drive(
    events: &[PlannedEvent],
    screen: VirtualScreen,
    layout: &dyn Fn(char) -> Option<i16>,
    held: &mut Held,
    send: &mut dyn FnMut(&[Record]) -> usize,
    sleep: &mut dyn FnMut(u64),
    pause: &mut dyn FnMut(u64, &Held) -> Result<(), String>,
) -> Result<(), String> {
    drive_checked(events, screen, layout, held, send, sleep, pause, &mut |_, _| Ok(()))
}

/// [`drive`], with the password-field floor checked again before each
/// later part of typed text (after a Tab or line break, which may have
/// moved the focus to another field: [`safety::segments`]): `check` gets
/// how many characters of the line's text went out before that part. When
/// it says no, nothing of the part goes out, everything held is let go and
/// its error is returned. The first part is checked by the caller, before
/// anything is sent.
#[allow(clippy::too_many_arguments)]
pub fn drive_checked(
    events: &[PlannedEvent],
    screen: VirtualScreen,
    layout: &dyn Fn(char) -> Option<i16>,
    held: &mut Held,
    send: &mut dyn FnMut(&[Record]) -> usize,
    sleep: &mut dyn FnMut(u64),
    pause: &mut dyn FnMut(u64, &Held) -> Result<(), String>,
    check: &mut dyn FnMut(usize, &Held) -> Result<(), String>,
) -> Result<(), String> {
    let (paced, gaps, marks) = pace_marked(&plus_in_shortcuts(events, held), held);
    let events = &paced[..];
    let per_event: Vec<Vec<Record>> = events
        .iter()
        .map(|e| event_records(e, held, screen, layout))
        .collect::<Result<_, _>>()?;
    let mut i = 0;
    while i < events.len() {
        if let PlannedEvent::Sleep { ms } = events[i] {
            if !gaps[i] {
                sleep(ms);
            } else if let Err(e) = pause(ms, held) {
                let_go(held, Vec::new(), true, screen, layout, send);
                return Err(part_way(e, events, i));
            }
            i += 1;
            continue;
        }
        if let Some(typed) = marks[i]
            && let Err(e) = check(typed, held)
        {
            let_go(held, Vec::new(), true, screen, layout, send);
            return Err(part_way(e, events, i));
        }
        let end = (i..events.len())
            .find(|&k| matches!(events[k], PlannedEvent::Sleep { .. }))
            .unwrap_or(events.len());
        let batch: Vec<Record> = per_event[i..end].iter().flatten().cloned().collect();
        let sent = if batch.is_empty() {
            0
        } else {
            send(&batch).min(batch.len())
        };
        let mut left = sent;
        let mut dangling = Vec::new();
        for k in i..end {
            let n = per_event[k].len();
            if left >= n {
                held.apply(&events[k]);
                if let (PlannedEvent::KeyDown { key }, [Record::Key { vk, .. }]) = (&events[k], &per_event[k][..]) {
                    held.went_down_as(key, *vk);
                }
                left -= n;
            } else {
                dangling = ups_for(&per_event[k][..left]);
                break;
            }
        }
        if sent < batch.len() {
            return Err(if let_go(held, dangling, true, screen, layout, send) {
                "input: SendInput was blocked part way (UIPI or a secure desktop); held keys released".into()
            } else {
                "input: SendInput was blocked part way (UIPI or a secure desktop); what is held is let go of as soon \
                 as Windows allows it"
                    .into()
            });
        }
        i = end;
    }
    Ok(())
}

/// An error that ended a line before event `i` of `events`, all before it sent.
/// `off_target_window` alone would say that nothing was: another window came
/// under the drag or scroll, or to the front of the typed text. As Background
/// says it (`background::post_line`); any other error stays as it is.
fn part_way(error: String, events: &[PlannedEvent], i: usize) -> String {
    let Some(why) = error.strip_prefix(OFF_TARGET) else { return error };
    let why = why.strip_prefix(": ").unwrap_or("another window is there now");
    let notches = |e: &[PlannedEvent]| e.iter().filter(|e| matches!(e, PlannedEvent::Scroll { .. })).count();
    let part = match notches(events) {
        0 if safety::enters_keys(events) => "only part of the text went out".to_string(),
        0 => "only part of the drag went out".to_string(),
        all => format!("only part of the scroll went out, {} of {all} notches", notches(&events[..i])),
    };
    format!("input: post: {part}: {why}")
}

/// One event's records. A key the agent holds comes up as the key that went
/// down: on another keyboard layout its name may sit on another key.
fn event_records(
    e: &PlannedEvent,
    held: &Held,
    screen: VirtualScreen,
    layout: &dyn Fn(char) -> Option<i16>,
) -> Result<Vec<Record>, String> {
    if let PlannedEvent::KeyUp { key } = e
        && let Some(vk) = held.code(key)
    {
        let extended = if is_extended(key) { KEYEVENTF_EXTENDEDKEY } else { 0 };
        return Ok(vec![Record::Key {
            vk,
            scan: 0,
            flags: extended | KEYEVENTF_KEYUP,
        }]);
    }
    records_with(std::slice::from_ref(e), screen, layout)
}

/// Records that let go of everything in `held`.
pub fn release_records(held: &Held, screen: VirtualScreen, layout: &dyn Fn(char) -> Option<i16>) -> Vec<Record> {
    held.release_events()
        .iter()
        .filter_map(|e| event_records(e, held, screen, layout).ok())
        .flatten()
        .collect()
}

/// Lets go of everything in `held`, after `dangling` (the ups of an event
/// that was cut in the middle). `back`, for a stop: a held button moves back
/// to where it went down first (`Held::let_go_events`). Whether Windows took
/// all of it: what it did not take is still down, so it stays in `held` (a
/// Return or Tab of `dangling` too), for the next try.
pub fn let_go(
    held: &mut Held,
    dangling: Vec<Record>,
    back: bool,
    screen: VirtualScreen,
    layout: &dyn Fn(char) -> Option<i16>,
    send: &mut dyn FnMut(&[Record]) -> usize,
) -> bool {
    let events = if back { held.let_go_events() } else { held.release_events() };
    let mut batch = dangling;
    let loose = batch.len();
    // Each event with how many records of the batch it needs sent.
    let mut steps = Vec::new();
    for e in events {
        batch.extend(event_records(&e, held, screen, layout).unwrap_or_default());
        steps.push((batch.len(), e));
    }
    let sent = if batch.is_empty() {
        0
    } else {
        send(&batch).min(batch.len())
    };
    if sent == batch.len() {
        held.clear();
        return true;
    }
    for (_, e) in steps.iter().filter(|(end, _)| *end <= sent) {
        held.apply(e);
    }
    for r in &batch[sent.min(loose)..loose] {
        let name = match r {
            Record::Key { vk: VK_RETURN, .. } => "return",
            Record::Key { vk: VK_TAB, .. } => "tab",
            _ => continue, // a character's packet key: nothing stays down with it
        };
        held.apply(&PlannedEvent::KeyDown { key: name.into() });
    }
    false
}

/// Key-up and button-up records for what a cut-short prefix left down.
fn ups_for(prefix: &[Record]) -> Vec<Record> {
    let mut down: Vec<Record> = Vec::new();
    for r in prefix {
        match *r {
            Record::Key { vk, scan, flags } if flags & KEYEVENTF_KEYUP == 0 => {
                down.push(Record::Key { vk, scan, flags })
            }
            Record::Key { vk, scan, .. } => {
                down.retain(|d| !matches!(*d, Record::Key { vk: v, scan: s, .. } if v == vk && s == scan))
            }
            Record::Mouse { flags, .. } => {
                for (dn, up) in [(0x0002, 0x0004), (0x0008, 0x0010), (0x0020, 0x0040)] {
                    if flags & dn != 0 {
                        down.push(Record::Mouse {
                            dx: 0,
                            dy: 0,
                            data: 0,
                            flags: up,
                        });
                    }
                    if flags & up != 0 {
                        down.retain(|d| !matches!(*d, Record::Mouse { flags: f, .. } if f == up));
                    }
                }
            }
            Record::Sleep { .. } => {}
        }
    }
    down.into_iter()
        .rev()
        .map(|r| match r {
            Record::Key { vk, scan, flags } => Record::Key {
                vk,
                scan,
                flags: flags | KEYEVENTF_KEYUP,
            },
            other => other,
        })
        .collect()
}

/// A VkKeyScanExW result for `c` (low byte the virtual key, high byte the
/// shift state; -1 when the layout has no key for it) to a virtual key.
/// Keys that need Shift, Ctrl or Alt on this layout are refused: the plan
/// presses exactly the keys it names.
/// The refusals are fixed sentences ([`KEY_NOT_ON_LAYOUT`],
/// [`KEY_NEEDS_MODIFIER`]): the key is never echoed.
pub fn layout_vk(_c: char, scan: i16) -> Result<u16, String> {
    if scan == -1 {
        return Err(KEY_NOT_ON_LAYOUT.into());
    }
    let [vk, shift] = (scan as u16).to_le_bytes();
    if shift & 0x07 != 0 {
        return Err(KEY_NEEDS_MODIFIER.into());
    }
    Ok(vk as u16)
}

/// The wheel deltas for planned wheel lines, in Drive and Background: one of
/// a single notch each time, as a real wheel sends them. (A classic edit
/// control scrolls up at most about a page for one message, however large.)
pub fn wheel_deltas(lines: i64) -> impl Iterator<Item = i16> {
    let n = scroll_notches(lines);
    (0..n.abs()).map(move |_| n.signum() as i16 * WHEEL_DELTA)
}

/// Planned events to SendInput records. Keys that need the target's layout
/// are refused here; the real backend resolves them first.
pub fn records(events: &[PlannedEvent], screen: VirtualScreen) -> Result<Vec<Record>, String> {
    records_with(events, screen, &|_| None)
}

/// [`records`] with a keyboard layout: `layout` answers VkKeyScanExW for a
/// punctuation key on the target's layout (None: no layout, refuse).
pub fn records_with(
    events: &[PlannedEvent],
    screen: VirtualScreen,
    layout: &dyn Fn(char) -> Option<i16>,
) -> Result<Vec<Record>, String> {
    let mut out = Vec::new();
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => out.push(Record::Mouse {
                dx: absolute(*x, screen[0], screen[2])?,
                dy: absolute(*y, screen[1], screen[3])?,
                data: 0,
                flags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            }),
            PlannedEvent::MouseDown { button } => out.push(Record::Mouse {
                dx: 0,
                dy: 0,
                data: 0,
                flags: buttons(*button).0,
            }),
            PlannedEvent::MouseUp { button } => out.push(Record::Mouse {
                dx: 0,
                dy: 0,
                data: 0,
                flags: buttons(*button).1,
            }),
            PlannedEvent::Scroll { dx, dy } => {
                // Positive wheel deltas scroll up or right.
                let wheel = |flags, delta: i16| Record::Mouse {
                    dx: 0,
                    dy: 0,
                    data: delta.into(),
                    flags,
                };
                out.extend(wheel_deltas(*dy).map(|d| wheel(MOUSEEVENTF_WHEEL, d)));
                out.extend(wheel_deltas(*dx).map(|d| wheel(MOUSEEVENTF_HWHEEL, -d)));
            }
            PlannedEvent::KeyDown { key } | PlannedEvent::KeyUp { key } => {
                let vk = match virtual_key(key)? {
                    Vk::Code(vk) => vk,
                    Vk::NeedsLayout(c) => match layout(c) {
                        Some(scan) => layout_vk(c, scan)?,
                        None => return Err(KEY_NEEDS_LAYOUT.into()),
                    },
                };
                let mut flags = if is_extended(key) { KEYEVENTF_EXTENDEDKEY } else { 0 };
                if matches!(e, PlannedEvent::KeyUp { .. }) {
                    flags |= KEYEVENTF_KEYUP;
                }
                out.push(Record::Key { vk, scan: 0, flags });
            }
            PlannedEvent::Unicode { text } => {
                // UTF-16 units straight to the window: the clipboard and the
                // user's layout stay untouched; surrogate pairs included.
                // Line breaks and tabs go as Return and Tab keys (keys::typed).
                for piece in typed(text) {
                    let (vk, scan, flags) = match piece {
                        Typed::Key(vk) => (vk, 0, 0),
                        Typed::Unit(unit) => (0, unit, KEYEVENTF_UNICODE),
                    };
                    out.push(Record::Key { vk, scan, flags });
                    out.push(Record::Key {
                        vk,
                        scan,
                        flags: flags | KEYEVENTF_KEYUP,
                    });
                }
            }
            PlannedEvent::Sleep { ms } => out.push(Record::Sleep { ms: *ms }),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_after_each_pause_is_known() {
        let gaps = |text: &str| -> Vec<(bool, bool, usize)> {
            let events = [PlannedEvent::Unicode { text: text.into() }];
            after_gaps(&events).into_iter().map(|g| (g.presses, g.moved, g.typed)).collect()
        };
        assert_eq!(gaps("a"), []);
        assert_eq!(gaps("a b"), [(true, false, 1), (false, false, 2)]);
        // After a Tab nothing is compared, up to the next part's own check.
        assert_eq!(gaps("a\t\tb"), [(false, false, 1), (false, true, 2), (false, true, 3)]);
        // CR LF is one key and two characters; an emoji is one character.
        assert_eq!(gaps("a\r\nb"), [(true, false, 1), (false, true, 3)]);
        assert_eq!(gaps("\u{1f600} b"), [(true, false, 1), (false, false, 2)]);
        // One for each pause `drive` makes.
        let events = [PlannedEvent::Unicode { text: "one\ttwo\r\n three".into() }];
        assert_eq!(after_gaps(&events).len(), pace_typing(&events).1.iter().filter(|g| **g).count());
    }

    #[test]
    fn named_letters_function_and_layout_keys() {
        assert_eq!(virtual_key("return").unwrap(), Vk::Code(0x0D));
        assert_eq!(virtual_key("cmd").unwrap(), Vk::Code(0x5B));
        assert_eq!(virtual_key("a").unwrap(), Vk::Code(0x41));
        assert_eq!(virtual_key("7").unwrap(), Vk::Code(0x37));
        assert_eq!(virtual_key("F12").unwrap(), Vk::Code(0x7B));
        assert_eq!(virtual_key(";").unwrap(), Vk::NeedsLayout(';'));
        assert!(virtual_key("f13").is_err());
        assert!(virtual_key("hyper").is_err());
        assert!(is_extended("left") && !is_extended("a"));
        for k in EXTENDED {
            let Vk::Code(vk) = virtual_key(k).unwrap() else {
                panic!("{k}")
            };
            assert!(EXTENDED_VKS.contains(&vk), "{k} {vk:#x}");
        }
    }

    /// Every name the brain accepts presses the key of the shared list, or is
    /// refused because Windows has no such key; no name presses another key.
    #[test]
    fn every_key_name_of_the_shared_list_presses_its_key() {
        let list: serde_json::Value =
            serde_json::from_str(include_str!("../../../protocol/key-names.v1.json")).unwrap();
        let keys = list["keys"].as_object().unwrap();
        let mut absent = Vec::new();
        for (key, entry) in keys {
            let aliases = entry["aliases"].as_array().unwrap().iter().map(|a| a.as_str().unwrap());
            for name in aliases.chain([key.as_str()]) {
                let got = virtual_key(name);
                match &entry["windows"] {
                    serde_json::Value::Null => {
                        assert_eq!(got, Err(UNKNOWN_KEY.into()), "{name}");
                        absent.push(name);
                    }
                    code if code == "layout" => {
                        assert_eq!(got, Ok(Vk::NeedsLayout(key.chars().next().unwrap())), "{name}")
                    }
                    code => assert_eq!(got, Ok(Vk::Code(code.as_u64().unwrap() as u16)), "{name}"),
                }
                assert_eq!(is_extended(name), is_extended(key), "{name}");
            }
        }
        assert_eq!(absent, ["fn"]);
        for (name, _) in NAMED {
            assert!(keys.contains_key(*name) || *name == PLUS_KEY, "{name}: not in the shared list");
        }
        // The names that failed or pressed another key before there was a list.
        for (name, vk) in [("del", 0x2E), ("delete", 0x2E), ("bksp", 0x08), ("pgdn", 0x22), ("page_down", 0x22),
            ("arrowdown", 0x28), ("spacebar", 0x20), ("super", 0x5B)] {
            assert_eq!(virtual_key(name), Ok(Vk::Code(vk)), "{name}");
        }
        assert!(is_extended("delete") && !is_extended("backspace"));
    }

    /// `ctrl++` zooms in on every layout; a lone `+` is the character.
    #[test]
    fn plus_in_a_shortcut_is_the_plus_key() {
        use skynet_client_core::plan::{Mapping, plan};
        let map = Mapping { region: [0.0, 0.0, 1920.0, 1080.0], frame: [1920, 1080] };
        let us = |c: char| (c == '+').then_some(0x01BBi16);
        let press = |lines: &[&str]| {
            let (mut held, mut sent) = (Held::default(), Vec::new());
            for line in lines {
                let events = plan(&skynet_client_core::lines::parse(line).unwrap(), &map).unwrap();
                let mut send = |b: &[Record]| {
                    sent.extend(b.iter().filter_map(|r| match r {
                        Record::Key { vk, flags, .. } => Some((*vk, flags & KEYEVENTF_KEYUP != 0)),
                        _ => None,
                    }));
                    b.len()
                };
                drive(&events, SCREEN, &us, &mut held, &mut send, &mut |_| {}, &mut |_, _| Ok(()))?;
            }
            assert!(held.is_empty());
            Ok::<_, String>(sent)
        };
        let chord = vec![(0xA2, false), (0xBB, false), (0xBB, true), (0xA2, true)];
        assert_eq!(press(&["press ctrl++"]), Ok(chord.clone()));
        assert_eq!(press(&["press ctrl+plus"]), Ok(chord.clone()));
        assert_eq!(press(&["hold ctrl", "press plus", "release ctrl"]), Ok(chord));
        assert_eq!(press(&["press plus"]), Err(KEY_NEEDS_MODIFIER.into()));
    }

    #[test]
    fn absolute_mapping_hits_the_pixel_and_refuses_outside() {
        assert_eq!(absolute(0.0, 0, 1920).unwrap(), 17);
        assert_eq!(absolute(1919.9, 0, 1920).unwrap(), 65519);
        assert_eq!(absolute(-1920.0, -1920, 3840).unwrap(), 9);
        assert!(absolute(1920.0, 0, 1920).is_err());
        assert!(absolute(-1.0, 0, 1920).is_err());
        assert!(absolute(0.0, 0, 70000).is_err());
    }

    #[test]
    fn window_control_combos_in_drive() {
        // Minimize, maximize and close the front window without new verbs:
        // press win+down, win+up and alt+f4 (the gate asks before alt+f4).
        use skynet_client_core::plan::{Mapping, plan};
        let map = Mapping { region: [0.0, 0.0, 1920.0, 1080.0], frame: [1920, 1080] };
        let keys = |line: &str| {
            let events = plan(&skynet_client_core::lines::parse(line).unwrap(), &map).unwrap();
            records(&events, [0, 0, 1920, 1080])
                .unwrap()
                .into_iter()
                .filter_map(|r| match r {
                    Record::Key { vk, flags, .. } => Some((vk, flags & KEYEVENTF_KEYUP != 0)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(keys("press win+down"), [(0x5B, false), (0x28, false), (0x28, true), (0x5B, true)]);
        assert_eq!(keys("press win+up"), [(0x5B, false), (0x26, false), (0x26, true), (0x5B, true)]);
        assert_eq!(keys("press alt+f4"), [(0xA4, false), (0x73, false), (0x73, true), (0xA4, true)]);
    }

    #[test]
    fn records_for_a_click_a_combo_text_and_scroll() {
        let screen = [0, 0, 1920, 1080];
        let ev = |e| vec![e];
        let r = records(&ev(PlannedEvent::MouseMove { x: 960.0, y: 540.0 }), screen).unwrap();
        assert_eq!(
            r,
            vec![Record::Mouse {
                dx: 32785,
                dy: 32798,
                data: 0,
                flags: 0xC001
            }]
        );
        let r = records(
            &[
                PlannedEvent::KeyDown { key: "control".into() },
                PlannedEvent::KeyUp { key: "right".into() },
            ],
            screen,
        )
        .unwrap();
        assert_eq!(
            r,
            vec![
                Record::Key {
                    vk: 0xA2,
                    scan: 0,
                    flags: 0
                },
                Record::Key {
                    vk: 0x27,
                    scan: 0,
                    flags: 3
                }
            ]
        );
        let r = records(&ev(PlannedEvent::Unicode { text: "é😀".into() }), screen).unwrap();
        assert_eq!(r.len(), 6, "one BMP unit plus a surrogate pair, down and up each");
        let r = records(&ev(PlannedEvent::Scroll { dx: 1, dy: -3 }), screen).unwrap();
        assert_eq!(
            r,
            vec![
                Record::Mouse {
                    dx: 0,
                    dy: 0,
                    data: -120,
                    flags: MOUSEEVENTF_WHEEL
                },
                Record::Mouse {
                    dx: 0,
                    dy: 0,
                    data: -120,
                    flags: MOUSEEVENTF_HWHEEL
                },
            ]
        );
        assert!(records(&ev(PlannedEvent::KeyDown { key: ";".into() }), screen).is_err());
    }

    /// A line as the brain sends it ("scroll down" is `0 360`), all the way
    /// to the Drive records and the Background messages: one of a single
    /// notch for every three lines, as a real wheel sends them, at least one
    /// and at most a hundred.
    #[test]
    fn a_scroll_line_goes_the_way_and_the_distance_it_names() {
        use crate::background::{Msg, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, messages};
        use skynet_client_core::plan::{Mapping, plan};
        let map = Mapping { region: [0.0, 0.0, 1920.0, 1080.0], frame: [1920, 1080] };
        for (amount, vertical, data, count) in [
            ("0 360", true, -120, 3),
            ("0 -240", true, 120, 2),
            ("0 5", true, -120, 1),
            ("200 0", false, 120, 2),
            ("-200 0", false, -120, 2),
            ("0 -2760", true, 120, 23),
            // The ends of the parser's range.
            ("0 2147483647", true, -120, 100),
            ("0 -2147483648", true, 120, 100),
            ("2147483647 0", false, 120, 100),
            ("-2147483648 0", false, -120, 100),
            ("0 0", true, 0, 0),
        ] {
            let line = skynet_client_core::lines::parse(&format!("scroll 960 540 {amount}")).unwrap();
            let events = plan(&line, &map).unwrap();
            let (flags, msg) =
                if vertical { (MOUSEEVENTF_WHEEL, WM_MOUSEWHEEL) } else { (MOUSEEVENTF_HWHEEL, WM_MOUSEHWHEEL) };
            assert_eq!(
                records(&events, SCREEN).map(|r| r[1..].to_vec()),
                Ok(vec![Record::Mouse { dx: 0, dy: 0, data, flags }; count]),
                "{amount}"
            );
            assert_eq!(
                messages(&events).map(|m| m[1..].to_vec()),
                Ok(vec![Msg::Wheel { msg, x: 960.5, y: 540.5, delta: data as i16 }; count]),
                "{amount}"
            );
        }
        // Whatever is planned, no amount overflows.
        for lines in [i64::MIN, i64::MAX] {
            assert_eq!(records(&[PlannedEvent::Scroll { dx: lines, dy: lines }], SCREEN).unwrap().len(), 200);
        }
    }

    #[test]
    fn layout_keys_resolve_without_extra_modifiers() {
        // US layout: ';' is VK_OEM_1 (0xBA) unshifted; ':' needs Shift (0x01BA).
        assert_eq!(layout_vk(';', 0x00BA).unwrap(), 0xBA);
        assert!(layout_vk(':', 0x01BA).is_err());
        assert!(layout_vk('@', 0x0632).is_err(), "AltGr (ctrl+alt) refused");
        assert!(layout_vk('§', -1).is_err());
        let screen = [0, 0, 1920, 1080];
        let us = |c: char| Some(if c == ';' { 0x00BA } else { 0x01BA });
        let r = records_with(&[PlannedEvent::KeyDown { key: ";".into() }], screen, &us).unwrap();
        assert_eq!(
            r,
            vec![Record::Key {
                vk: 0xBA,
                scan: 0,
                flags: 0
            }]
        );
        assert!(records_with(&[PlannedEvent::KeyDown { key: ":".into() }], screen, &us).is_err());
    }

    /// A key's refusal is a fixed sentence: the key itself (one character
    /// of a password typed key by key, or a word) is never echoed, so no
    /// error kept for a masked line gives it away.
    #[test]
    fn a_refused_key_is_never_echoed() {
        use skynet_client_core::protocol::{KEY_NEEDS_LAYOUT, KEY_NEEDS_MODIFIER, KEY_NOT_ON_LAYOUT};
        assert_eq!(layout_vk('§', -1), Err(KEY_NOT_ON_LAYOUT.to_string()));
        assert_eq!(layout_vk('!', 0x0131), Err(KEY_NEEDS_MODIFIER.to_string()));
        let screen = [0, 0, 1920, 1080];
        let none = |_: char| None;
        assert_eq!(
            records_with(&[PlannedEvent::KeyDown { key: "!".into() }], screen, &none),
            Err(KEY_NEEDS_LAYOUT.to_string())
        );
        // Every line that enters keys, through the Drive records (with no
        // layout, one without the key, one where it needs Shift) and the
        // Background messages: no error holds the key.
        use skynet_client_core::plan::{Mapping, plan};
        let map = Mapping { region: [0.0, 0.0, 1920.0, 1080.0], frame: [1920, 1080] };
        let layouts: [&dyn Fn(char) -> Option<i16>; 3] = [&|_| None, &|_| Some(-1), &|_| Some(0x0131)];
        for secret in ["ZQXJ9", "!", "§"] {
            for line in [format!("type \"{secret}\""), format!("press {secret}"), format!("hold {secret}")] {
                let Ok(parsed) = skynet_client_core::lines::parse(&line) else { continue };
                let events = plan(&parsed, &map).unwrap();
                let mut errors = Vec::new();
                for layout in layouts {
                    errors.extend(records_with(&events, screen, layout).err());
                }
                errors.extend(crate::background::messages(&events).err());
                for e in errors {
                    assert!(
                        !e.to_lowercase().contains(&secret.to_lowercase()),
                        "{line}: {e}"
                    );
                }
            }
        }
    }

    /// The floor checks typed text again before each part that follows a
    /// Tab or line break (`safety::segments`), with how many characters of
    /// the line went out before it; a refusal there stops the line, and
    /// nothing of that part goes out.
    #[test]
    fn typed_text_is_checked_again_after_each_tab_or_line_break() {
        let mut held = Held::default();
        let calls = std::cell::Cell::new(0);
        let mut checks = Vec::new();
        drive_checked(
            &[PlannedEvent::Unicode { text: "user\tpw\r\nx".into() }],
            SCREEN,
            &no_layout,
            &mut held,
            &mut |b| {
                calls.set(calls.get() + 1);
                b.len()
            },
            &mut |_| {},
            &mut |_, _| Ok(()),
            &mut |n, _| {
                checks.push((n, calls.get()));
                Ok(())
            },
        )
        .unwrap();
        // "user\t" is 5 characters (5 calls), "pw\r\n" 4 (3 calls: CR LF is one Return).
        assert_eq!(checks, [(5, 5), (9, 8)]);
        assert_eq!(calls.get(), 9);

        // Refused before the password: "user" and the Tab went out, nothing after.
        let mut sent: Vec<Vec<Record>> = Vec::new();
        let r = drive_checked(
            &[PlannedEvent::Unicode { text: "user\tpassword".into() }],
            SCREEN,
            &no_layout,
            &mut held,
            &mut |b| {
                sent.push(b.to_vec());
                b.len()
            },
            &mut |_| {},
            &mut |_, _| Ok(()),
            &mut |n, _| Err(format!("refused after {n}")),
        );
        assert_eq!(r, Err("refused after 5".into()));
        assert_eq!(sent.len(), 5);
        assert_eq!(sent[4][0], Record::Key { vk: VK_TAB, scan: 0, flags: 0 });
        assert!(held.is_empty());
        // Text with no Tab or line break, keys and the pointer: never checked again.
        for events in [
            vec![PlannedEvent::Unicode { text: "hunter2".into() }],
            vec![PlannedEvent::Unicode { text: "a\n".into() }],
            vec![PlannedEvent::KeyDown { key: "tab".into() }, PlannedEvent::KeyUp { key: "tab".into() }],
        ] {
            drive_checked(&events, SCREEN, &no_layout, &mut held, &mut |b| b.len(), &mut |_| {}, &mut |_, _| Ok(()), &mut |_, _| {
                panic!("{events:?}: one part only")
            })
            .unwrap();
        }
    }

    /// The parts of a line's text, with how many characters went before
    /// each (`typed` of a refusal), the same in both modes.
    #[test]
    fn typed_parts_count_the_characters_before_them() {
        let parts = typed_parts(&[PlannedEvent::Unicode { text: "user\tpw\r\nx".into() }]);
        assert_eq!(
            parts,
            vec![
                (0, vec![PlannedEvent::Unicode { text: "user\t".into() }]),
                (5, vec![PlannedEvent::Unicode { text: "pw\r\n".into() }]),
                (9, vec![PlannedEvent::Unicode { text: "x".into() }]),
            ]
        );
        let keys = vec![PlannedEvent::KeyDown { key: "tab".into() }, PlannedEvent::KeyUp { key: "tab".into() }];
        assert_eq!(typed_parts(&keys), vec![(0, keys.clone())]);
        assert_eq!(typed_parts(&[]), vec![(0, vec![])]);
    }

    /// What may move the focus, so the next focus question waits for it.
    #[test]
    fn clicks_tabs_and_line_breaks_move_the_focus() {
        let down = |k: &str| PlannedEvent::KeyDown { key: k.into() };
        let text = |t: &str| PlannedEvent::Unicode { text: t.into() };
        assert!(moves_focus(&[PlannedEvent::MouseDown { button: Button::Left }]));
        for k in ["tab", "return", "enter", "TAB"] {
            assert!(moves_focus(&[down(k)]), "{k}");
        }
        assert!(moves_focus(&[text("a\tb")]) && moves_focus(&[text("a\n")]) && moves_focus(&[text("\r")]));
        assert!(!moves_focus(&[text("abc"), down("a"), PlannedEvent::KeyUp { key: "tab".into() }]));
        assert!(!moves_focus(&[PlannedEvent::MouseMove { x: 1.0, y: 1.0 }]));
    }

    #[test]
    fn modifier_guard_refuses_while_the_user_holds_one() {
        assert!(modifier_guard(&|_| false, &[]).is_ok());
        assert!(modifier_guard(&|vk| vk == 0xA2, &[]).is_err(), "left ctrl held");
        assert!(modifier_guard(&|vk| vk == 0xA3, &[]).is_err(), "right ctrl held");
        assert!(modifier_guard(&|vk| vk == 0x5C, &[]).is_err(), "right win held");
        assert!(
            modifier_guard(&|vk| vk == 0x41, &[]).is_ok(),
            "a letter is not a modifier"
        );
        assert_eq!(EXTRA_INFO as i64, skynet_client_core::safety::EVENT_TAG);
    }

    #[test]
    fn keys_the_agent_holds_are_left_out_of_the_guard() {
        // `hold control` went out: GetAsyncKeyState now reports left ctrl down.
        let mut held = Held::default();
        held.apply(&PlannedEvent::KeyDown { key: "control".into() });
        let agent = held_vks(&held);
        assert_eq!(agent, vec![0xA2]);
        let left_ctrl_down = |vk: u16| vk == 0xA2;
        assert!(
            modifier_guard(&left_ctrl_down, &agent).is_ok(),
            "the agent's own hold does not block it"
        );
        // The user holding the other ctrl, or shift, still blocks.
        assert!(modifier_guard(&|vk| vk == 0xA2 || vk == 0xA3, &agent).is_err());
        assert!(modifier_guard(&|vk| vk == 0xA2 || vk == 0xA0, &agent).is_err());
    }

    const SCREEN: VirtualScreen = [0, 0, 1920, 1080];

    fn no_layout(_: char) -> Option<i16> {
        None
    }

    #[test]
    fn drive_tracks_holds_and_sleeps_between_batches() {
        let mut held = Held::default();
        let mut sent: Vec<Vec<Record>> = Vec::new();
        let mut slept = Vec::new();
        let events = [
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::Sleep { ms: 5 },
            PlannedEvent::MouseMove { x: 10.0, y: 10.0 },
            PlannedEvent::MouseDown { button: Button::Left },
        ];
        drive(
            &events,
            SCREEN,
            &no_layout,
            &mut held,
            &mut |b| {
                sent.push(b.to_vec());
                b.len()
            },
            &mut |ms| slept.push(ms),
            &mut |_, _| panic!("no typed text, so no typing pause"),
        )
        .unwrap();
        assert_eq!(sent.len(), 2, "split at the sleep");
        assert_eq!(slept, vec![5]);
        assert_eq!(held.names(), ["control", "mouse_left"]);
        // Release: button up, then ctrl up.
        let release = release_records(&held, SCREEN, &no_layout);
        assert_eq!(
            release,
            vec![
                Record::Mouse {
                    dx: 0,
                    dy: 0,
                    data: 0,
                    flags: 0x0004
                },
                Record::Key {
                    vk: 0xA2,
                    scan: 0,
                    flags: KEYEVENTF_KEYUP
                },
            ]
        );
    }

    /// Every call to SendInput, every pause, and how the line ended; it is
    /// stopped at pause number `stop_at`.
    fn paced(held: &mut Held, events: &[PlannedEvent], stop_at: usize) -> (Vec<Vec<Record>>, Vec<u64>, Result<(), String>) {
        let (mut sent, mut pauses) = (Vec::new(), Vec::new());
        let r = drive(
            events,
            SCREEN,
            &no_layout,
            held,
            &mut |b| {
                sent.push(b.to_vec());
                b.len()
            },
            &mut |_| panic!("not the plan's own sleep"),
            &mut |ms, _| {
                pauses.push(ms);
                if pauses.len() == stop_at { Err("stopped".into()) } else { Ok(()) }
            },
        );
        (sent, pauses, r)
    }

    /// The points of the moves among these records, in pixels.
    fn moves(sent: &[Vec<Record>]) -> Vec<(i32, i32)> {
        let px = |v: i32, size: i64| (i64::from(v) * size / 65536) as i32;
        sent.iter()
            .flatten()
            .filter_map(|r| match r {
                Record::Mouse { dx, dy, flags, .. } if flags & MOUSEEVENTF_MOVE != 0 => {
                    Some((px(*dx, SCREEN[2].into()), px(*dy, SCREEN[3].into())))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_drive_drag_travels_in_steps_and_a_stop_takes_it_back() {
        let to = |x, y| PlannedEvent::MouseMove { x, y };
        let (down, up) = (PlannedEvent::MouseDown { button: Button::Left }, PlannedEvent::MouseUp { button: Button::Left });
        let drag = [to(100.0, 100.0), down.clone(), to(260.0, 180.0), up.clone()];
        let mut held = Held::default();
        let (sent, pauses, r) = paced(&mut held, &drag, 0);
        assert_eq!((r, held.is_empty()), (Ok(()), true));
        assert_eq!(pauses, [&[50][..], &[12; 8]].concat());
        assert_eq!(sent.len(), 10, "the press, eight steps, the release: a call each");
        let steps: Vec<_> = (0..=8).map(|i| (100 + 20 * i, 100 + 10 * i)).collect();
        let there = [&steps[..], &[(260, 180)]].concat();
        assert_eq!(moves(&sent), there, "and the end once more, in one call with the button up");
        assert_eq!(sent[9][1..], [Record::Mouse { dx: 0, dy: 0, data: 0, flags: 0x0004 }]);
        // What is checked before anything goes out is the whole way.
        let way: Vec<_> = super::steps(&drag, &held).into_iter().filter(|e| matches!(e, PlannedEvent::MouseMove { .. })).collect();
        assert_eq!(way.len(), there.len());

        // Stopped half way: back to where it went down, then up.
        let (sent, _, r) = paced(&mut held, &drag, 5);
        assert_eq!((r, held.is_empty()), (Err("stopped".into()), true));
        assert_eq!(moves(&sent).last(), Some(&(100, 100)));
        assert_eq!(sent.last().unwrap().last(), Some(&Record::Mouse { dx: 0, dy: 0, data: 0, flags: 0x0004 }));

        // A button held by an earlier line; and a move without one goes at once.
        paced(&mut held, &[to(0.0, 0.0), down], 0).2.unwrap();
        let (sent, pauses, _) = paced(&mut held, &[to(80.0, 0.0)], 0);
        assert_eq!((moves(&sent).len(), pauses), (8, vec![12; 8]));
        paced(&mut held, &[up], 0).2.unwrap();
        let (sent, pauses, _) = paced(&mut held, &[to(0.0, 0.0)], 0);
        assert_eq!((moves(&sent).len(), pauses.len()), (1, 0));
    }

    #[test]
    fn a_drive_scroll_goes_one_notch_at_a_time_and_can_be_stopped() {
        let scroll = [PlannedEvent::MouseMove { x: 5.0, y: 5.0 }, PlannedEvent::Scroll { dx: 6, dy: -900 }];
        let mut held = Held::default();
        let (sent, pauses, r) = paced(&mut held, &scroll, 0);
        assert_eq!((sent.len(), pauses.len(), r), (102, 101, Ok(())));
        let wheels = |r: &[Record]| r.iter().filter(|r| matches!(r, Record::Mouse { data, .. } if *data != 0)).cloned().collect::<Vec<_>>();
        assert_eq!(wheels(&sent.concat()), wheels(&records(&scroll, SCREEN).unwrap()), "the same notches as in one call");
        assert!(sent.iter().all(|b| b.len() == 2), "each with its point");
        assert_eq!(moves(&sent), vec![(5, 5); 102]);
        let (sent, _, r) = paced(&mut held, &scroll, 10);
        assert_eq!((sent.len(), r), (10, Err("stopped".into())));
    }

    /// Never `off_target_window`, which the app and the brain take for "nothing was done".
    #[test]
    fn a_drive_line_that_another_window_ends_part_way_says_so() {
        let to = |x| PlannedEvent::MouseMove { x, y: 5.0 };
        let (down, up) = (PlannedEvent::MouseDown { button: Button::Left }, PlannedEvent::MouseUp { button: Button::Left });
        let scroll = vec![to(5.0), PlannedEvent::Scroll { dx: 0, dy: -30 }];
        let text = vec![PlannedEvent::Unicode { text: "a\tb".into() }];
        let end = |events: &[PlannedEvent], error: &str| {
            let mut pauses = 0;
            let mut pause = |_, _: &Held| {
                pauses += 1;
                if pauses == 3 { Err(error.to_string()) } else { Ok(()) }
            };
            let mut check = |_, _: &Held| Err(error.to_string());
            drive_checked(events, SCREEN, &no_layout, &mut Held::default(), &mut |b| b.len(), &mut |_| {}, &mut pause, &mut check)
                .unwrap_err()
        };
        assert_eq!(
            end(&scroll, OFF_TARGET),
            "input: post: only part of the scroll went out, 3 of 10 notches: another window is there now"
        );
        assert_eq!(
            end(&[to(5.0), down, to(500.0), up], OWN_WINDOW_THERE),
            "input: post: only part of the drag went out: SkyNet's own window covers that point"
        );
        let front = "off_target_window: another window came to the front while typing";
        assert_eq!(
            end(&text, front),
            "input: post: only part of the text went out: another window came to the front while typing"
        );
        for other in ["interrupted: x", safety::STOPPED_BY_USER, LINE_TOO_LONG] {
            assert_eq!(end(&scroll, other), other);
        }
    }

    #[test]
    fn a_window_windows_shuts_us_out_of_is_refused_before_anything_is_sent() {
        let elevated = |x: f64, _: f64| x >= 500.0;
        let to = |x| PlannedEvent::MouseMove { x, y: 1.0 };
        let (down, up) = (PlannedEvent::MouseDown { button: Button::Left }, PlannedEvent::MouseUp { button: Button::Left });
        let text = PlannedEvent::Unicode { text: "x".into() };
        let ask = |events: &[PlannedEvent], front: bool| refuse_shut_out(events, (900.0, 0.0), &elevated, &|| front);
        let no = || Err(SHUT_OUT.to_string());
        assert_eq!(ask(&[to(600.0), down.clone(), up.clone()], false), no());
        assert_eq!(ask(std::slice::from_ref(&down), false), no(), "where the pointer is");
        assert_eq!(ask(&[to(600.0), PlannedEvent::Scroll { dx: 0, dy: 3 }], false), no());
        assert_eq!(ask(std::slice::from_ref(&text), true), no());
        assert_eq!(ask(&[PlannedEvent::KeyDown { key: "a".into() }], true), no());
        assert!(ask(std::slice::from_ref(&text), false).is_ok());
        assert!(ask(&[to(100.0), down, up.clone(), text], true).is_ok(), "the click brings its window forward");
        assert!(ask(&[to(600.0), up, PlannedEvent::KeyUp { key: "a".into() }], true).is_ok(), "letting go");
    }

    #[test]
    fn a_virtual_key_has_the_name_it_was_pressed_by() {
        for name in ["w", "7", "return", "up", "f1", "f12", "forwarddelete", "space"] {
            let Ok(Vk::Code(vk)) = virtual_key(name) else { panic!("{name}") };
            assert_eq!(vk_name(vk), name);
        }
    }

    #[test]
    fn typing_is_split_into_one_character_per_event() {
        let events = [
            PlannedEvent::KeyDown { key: "shift".into() },
            PlannedEvent::Unicode {
                text: "a😀\r\nb".into(),
            },
            PlannedEvent::Unicode { text: String::new() },
            PlannedEvent::Sleep { ms: 5 },
        ];
        let gap = PlannedEvent::Sleep { ms: TYPE_GAP_MS };
        let ch = |s: &str| PlannedEvent::Unicode { text: s.into() };
        let (paced, gaps) = pace_typing(&events);
        assert_eq!(
            gaps,
            [false, false, true, false, true, false, true, false, false],
            "only the pauses between characters are typing pauses, not the plan's own sleep"
        );
        assert_eq!(
            paced,
            vec![
                PlannedEvent::KeyDown { key: "shift".into() },
                ch("a"),
                gap.clone(),
                ch("😀"), // a surrogate pair stays one character
                gap.clone(),
                ch("\n"), // CR LF is one Return, as typed() sends it
                gap.clone(),
                ch("b"),
                PlannedEvent::Sleep { ms: 5 },
            ]
        );
    }

    #[test]
    fn drive_types_one_character_per_sendinput_call() {
        // Public #939: one SendInput burst of the whole text dropped and
        // repeated characters in Windows 11 Notepad.
        let mut held = Held::default();
        let mut sent: Vec<Vec<Record>> = Vec::new();
        let mut paused = Vec::new();
        drive(
            &[PlannedEvent::Unicode {
                text: "hi😀\r\n".into(),
            }],
            SCREEN,
            &no_layout,
            &mut held,
            &mut |b| {
                sent.push(b.to_vec());
                b.len()
            },
            &mut |_| panic!("typing pauses go through pause"),
            &mut |ms, _| {
                paused.push(ms);
                Ok(())
            },
        )
        .unwrap();
        let sizes: Vec<usize> = sent.iter().map(Vec::len).collect();
        assert_eq!(sizes, vec![2, 2, 4, 2], "h, i, the surrogate pair, one Return");
        assert_eq!(paused, vec![TYPE_GAP_MS; 3]);
        assert_eq!(
            sent[3],
            vec![
                Record::Key {
                    vk: VK_RETURN,
                    scan: 0,
                    flags: 0
                },
                Record::Key {
                    vk: VK_RETURN,
                    scan: 0,
                    flags: KEYEVENTF_KEYUP
                },
            ]
        );
        assert!(held.is_empty());
    }

    #[test]
    fn a_stop_mid_line_ends_typing_within_one_pause_and_releases_held_keys() {
        // #939 review: Esc twice, a takeover or the brain's stop must not
        // wait for the whole line.
        let mut held = Held::default();
        let mut sent: Vec<Vec<Record>> = Vec::new();
        let stop = std::cell::Cell::new(false);
        let mut pauses = 0;
        let r = drive(
            &[
                PlannedEvent::KeyDown { key: "shift".into() },
                PlannedEvent::Unicode { text: "abcdef".into() },
            ],
            SCREEN,
            &no_layout,
            &mut held,
            &mut |b| {
                sent.push(b.to_vec());
                if sent.len() == 2 {
                    stop.set(true); // the user presses Esc while 'b' goes out
                }
                b.len()
            },
            &mut |_| {},
            &mut |_, h| {
                pauses += 1;
                assert_eq!(h.names(), ["shift"], "the pause sees what the agent holds");
                if stop.get() {
                    Err("interrupted: user input while typing".into())
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(r.unwrap_err(), "interrupted: user input while typing");
        assert_eq!(pauses, 2, "stopped at the first pause after the stop");
        assert_eq!(
            sent.len(),
            3,
            "shift + a, then b, then the release; c to f never go out"
        );
        assert_eq!(
            sent[2],
            vec![Record::Key {
                vk: 0xA0,
                scan: 0,
                flags: KEYEVENTF_KEYUP
            }],
            "shift is let go"
        );
        assert!(held.is_empty());
    }

    #[test]
    fn typing_watch_stops_on_input_modifiers_hooks_lost_and_window_changes() {
        use std::cell::Cell;
        let input = Cell::new(7u64);
        let modifier_down = Cell::new(false);
        let front = Cell::new(100isize);
        let target_windows = [100isize, 101];
        let user_input = || input.get();
        let modifiers = |_: &Held| {
            if modifier_down.get() {
                Err("bad_command: release Shift".to_string())
            } else {
                Ok(())
            }
        };
        let front_now = || front.get();
        let on_target = |w: isize| target_windows.contains(&w);
        let held = Held::default();
        let reset = || {
            input.set(7);
            modifier_down.set(false);
            front.set(100);
        };
        let watch = || TypingWatch::new(&user_input, &modifiers, &front_now, &on_target);

        let mut w = watch();
        assert!(w.check(&held).is_ok());
        assert!(w.check(&held).is_ok(), "nothing changed");
        input.set(8); // a key or button press, or a scroll, by the user
        assert!(w.check(&held).unwrap_err().starts_with("interrupted"));

        reset();
        let w = watch();
        front.set(200); // a drag or a scroll does not go by the window in front
        let mut at = Held::default();
        at.apply(&PlannedEvent::MouseMove { x: 3.0, y: 4.0 });
        // A window that came under its point stops it.
        let may = |x: f64, y: f64| if (x, y) == (3.0, 4.0) { Err("off".to_string()) } else { Ok(()) };
        assert_eq!(w.check_pointer(&at, &may), Err("off".into()));
        assert!(w.check_pointer(&at, &|_, _| Ok(())).is_ok() && w.check_pointer(&held, &may).is_ok());
        input.set(8);
        assert!(w.check_pointer(&held, &may).unwrap_err().starts_with("interrupted"));

        reset();
        let mut w = watch();
        input.set(u64::MAX); // the hooks are lost
        assert!(w.check_pointer(&held, &may).unwrap_err().contains("hooks are lost"));
        assert!(w.check(&held).unwrap_err().contains("hooks are lost"));

        reset();
        let mut w = watch();
        assert!(w.check(&held).is_ok());
        modifier_down.set(true);
        assert!(w.check(&held).unwrap_err().contains("Shift"));

        reset();
        let mut w = watch();
        assert!(w.check(&held).is_ok());
        front.set(200); // Private mode: the user switched to another app
        assert!(w.check(&held).unwrap_err().contains("no longer in front"));

        reset();
        let mut w = watch();
        assert!(w.check(&held).is_ok());
        front.set(101); // still the target app, but another of its windows
        assert!(w.check(&held).unwrap_err().contains("another window"));
    }

    #[test]
    fn a_target_change_mid_line_stops_typing_in_drive() {
        use std::cell::Cell;
        let front = Cell::new(1isize);
        let (user_input, modifiers) = (|| 0u64, |_: &Held| Ok(()));
        let front_now = || front.get();
        let on_target = |w: isize| w == 1;
        let mut watch = TypingWatch::new(&user_input, &modifiers, &front_now, &on_target);
        let mut held = Held::default();
        let mut typed = 0;
        let r = drive(
            &[PlannedEvent::Unicode { text: "hello".into() }],
            SCREEN,
            &no_layout,
            &mut held,
            &mut |b| {
                typed += 1;
                if typed == 3 {
                    front.set(2); // another app comes to the front after 'l'
                }
                b.len()
            },
            &mut |_| {},
            &mut |_, h| watch.check(h),
        );
        let e = r.unwrap_err();
        assert_eq!(e, "input: post: only part of the text went out: the target app is no longer in front");
        assert_eq!(typed, 3, "h, e, l; the rest never goes to the other app");
    }

    #[test]
    fn the_longest_line_types_well_inside_the_brain_wait() {
        // The brain waits 30 s for a command's result. All the pauses of a
        // line of the longest length it sends stay within the budget.
        use skynet_client_core::lines::MAX_TYPE_CHARS;
        let total = |n: usize| -> u64 {
            let (paced, gaps) = pace_typing(&[PlannedEvent::Unicode { text: "a".repeat(n) }]);
            paced
                .iter()
                .zip(gaps)
                .filter_map(|(e, g)| match e {
                    PlannedEvent::Sleep { ms } if g => Some(*ms),
                    _ => None,
                })
                .sum()
        };
        assert!(total(MAX_TYPE_CHARS) <= TYPE_BUDGET_MS);
        const { assert!(TYPE_BUDGET_MS <= 15_000, "half the brain's 30 s wait, at most") };
        assert_eq!(type_gap_ms(MAX_TYPE_CHARS), 6);
        // Short lines keep the measured 15 ms; the gap only shrinks, never to 0.
        assert_eq!(type_gap_ms(2), TYPE_GAP_MS);
        assert_eq!(type_gap_ms(801), TYPE_GAP_MS);
        assert_eq!(type_gap_ms(802), 14);
        assert_eq!(type_gap_ms(1_000_000), 1);
        for n in [2, 100, 801, 802, 1500, MAX_TYPE_CHARS] {
            assert!(total(n) <= TYPE_BUDGET_MS, "{n} characters");
        }
    }

    #[test]
    fn a_cut_short_batch_releases_everything_held_and_the_half_typed_key() {
        let mut held = Held::default();
        held.apply(&PlannedEvent::KeyDown { key: "shift".into() }); // from an earlier post
        let events = [
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::Unicode { text: "ab".into() },
        ];
        let mut sent: Vec<Vec<Record>> = Vec::new();
        // Windows takes ctrl down and 'a' down, then blocks (3 of 5 records).
        let mut first = true;
        let r = drive(
            &events,
            SCREEN,
            &no_layout,
            &mut held,
            &mut |b| {
                sent.push(b.to_vec());
                if std::mem::take(&mut first) { 2 } else { b.len() }
            },
            &mut |_| {},
            &mut |_, _| Ok(()),
        );
        assert!(r.unwrap_err().contains("released"));
        assert!(held.is_empty());
        let release = &sent[1];
        assert_eq!(
            release,
            &vec![
                Record::Key {
                    vk: 0,
                    scan: 'a' as u16,
                    flags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                },
                Record::Key {
                    vk: 0xA2,
                    scan: 0,
                    flags: KEYEVENTF_KEYUP
                },
                Record::Key {
                    vk: 0xA0,
                    scan: 0,
                    flags: KEYEVENTF_KEYUP
                },
            ],
            "the half-typed 'a', then ctrl and shift in reverse order"
        );
        // A batch with an unknown key is refused before anything is sent.
        let mut calls = 0;
        assert!(
            drive(
                &[PlannedEvent::KeyDown { key: "hyper".into() }],
                SCREEN,
                &no_layout,
                &mut held,
                &mut |_| {
                    calls += 1;
                    0
                },
                &mut |_| {},
                &mut |_, _| Ok(())
            )
            .is_err()
        );
        assert_eq!(calls, 0);
    }

    #[test]
    fn drive_never_acts_on_skynets_own_windows() {
        let own = |x: f64, _y: f64| x >= 500.0; // the popover covers x >= 500
        let button = Button::Left;
        let (down, up) = (PlannedEvent::MouseDown { button }, PlannedEvent::MouseUp { button });
        let to = |x| PlannedEvent::MouseMove { x, y: 10.0 };
        let text = PlannedEvent::Unicode { text: "hi".into() };
        let key = PlannedEvent::KeyDown { key: "return".into() };
        let check = |events: &[PlannedEvent], held, front| refuse_own_windows(events, (900.0, 0.0), held, &own, front);
        for e in [&text, &key] {
            assert_eq!(check(std::slice::from_ref(e), false, true), Err(OWN_WINDOW_IN_FRONT.into()));
            assert!(check(std::slice::from_ref(e), false, false).is_ok());
        }
        assert_eq!(check(&[to(800.0), down.clone(), up.clone()], false, false), Err(OWN_WINDOW_THERE.into()));
        assert_eq!(check(std::slice::from_ref(&down), false, false), Err(OWN_WINDOW_THERE.into()), "where the pointer already is");
        assert_eq!(check(&[PlannedEvent::Scroll { dx: 0, dy: 3 }], false, false), Err(OWN_WINDOW_THERE.into()));
        // A click elsewhere is fine, and brings its window forward for the keys after it.
        assert!(check(&[to(100.0), down.clone(), up.clone(), text], false, true).is_ok());
        // A drag dropped on SkyNet, in one line or with a button held before.
        assert!(check(&[to(100.0), down, to(800.0), up.clone()], false, false).is_err());
        assert!(check(&[to(800.0)], true, false).is_err());
        assert!(check(&[to(800.0)], false, false).is_ok(), "only moving");
        assert!(check(&[up, PlannedEvent::KeyUp { key: "shift".into() }], true, true).is_ok(), "letting go");
    }

    #[test]
    fn private_mode_drive_stays_on_the_target() {
        let on = |x: f64, _y: f64| x < 500.0; // the target's window covers x < 500
        let click = |x| {
            [
                PlannedEvent::MouseMove { x, y: 10.0 },
                PlannedEvent::MouseDown { button: Button::Left },
                PlannedEvent::MouseUp { button: Button::Left },
            ]
        };
        assert!(require_on_target(&click(100.0), (900.0, 0.0), &on, true).is_ok());
        assert_eq!(
            require_on_target(&click(800.0), (100.0, 0.0), &on, true),
            Err("off_target_window".into())
        );
        // A press where the pointer already is: checked at the cursor.
        assert!(
            require_on_target(
                &[PlannedEvent::MouseDown { button: Button::Left }],
                (900.0, 0.0),
                &on,
                true
            )
            .is_err()
        );
        assert!(require_on_target(&[PlannedEvent::Scroll { dx: 0, dy: 1 }], (100.0, 0.0), &on, true).is_ok());
        // A drag that leaves the window is refused as a whole.
        let drag = [
            PlannedEvent::MouseMove { x: 100.0, y: 10.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseMove { x: 700.0, y: 10.0 },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        assert!(require_on_target(&drag, (0.0, 0.0), &on, true).is_err());
        // Keys only while the target is in front; letting go always works.
        let typing = [PlannedEvent::Unicode { text: "hi".into() }];
        assert!(require_on_target(&typing, (0.0, 0.0), &on, false).is_err());
        assert!(
            require_on_target(
                &[
                    PlannedEvent::KeyUp { key: "control".into() },
                    PlannedEvent::MouseUp { button: Button::Left }
                ],
                (900.0, 0.0),
                &on,
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn unicode_newlines_and_tabs_emit_virtual_keys() {
        let got = records(
            &[PlannedEvent::Unicode {
                text: "a\r\nb\tc".into(),
            }],
            [0, 0, 1920, 1080],
        )
        .unwrap();
        let key = |vk, flags| Record::Key { vk, scan: 0, flags };
        let unit = |c: u8, flags| Record::Key {
            vk: 0,
            scan: c as u16,
            flags: KEYEVENTF_UNICODE | flags,
        };
        assert_eq!(
            got,
            vec![
                unit(b'a', 0),
                unit(b'a', KEYEVENTF_KEYUP),
                key(VK_RETURN, 0),
                key(VK_RETURN, KEYEVENTF_KEYUP),
                unit(b'b', 0),
                unit(b'b', KEYEVENTF_KEYUP),
                key(VK_TAB, 0),
                key(VK_TAB, KEYEVENTF_KEYUP),
                unit(b'c', 0),
                unit(b'c', KEYEVENTF_KEYUP),
            ]
        );
    }

    /// The password check can take seconds: what changed during it stops the
    /// line before its first key, not after it.
    #[test]
    fn what_changed_while_the_focus_was_checked_stops_the_line_before_its_first_key() {
        use std::cell::Cell;
        let (input, front, ctrl) = (Cell::new(0u64), Cell::new(1isize), Cell::new(false));
        let user_input = || input.get();
        let modifiers = |_: &Held| if ctrl.get() { Err("bad_command: release Ctrl".to_string()) } else { Ok(()) };
        let front_now = || front.get();
        let on_target = |_: isize| true; // full screen: any window but SkyNet's own
        let held = Held::default();
        let run = |change: &dyn Fn()| {
            input.set(0);
            front.set(1);
            ctrl.set(false);
            let mut watch =
                TypingWatch::new(&user_input, &modifiers, &front_now, &on_target).from_window(front.get());
            watch.check_after(&held, || {
                change();
                Ok(())
            })
        };
        assert!(run(&|| ()).is_ok());
        assert!(run(&|| front.set(2)).unwrap_err().starts_with("off_target_window"));
        assert!(run(&|| input.set(1)).unwrap_err().starts_with("interrupted"));
        assert!(run(&|| ctrl.set(true)).unwrap_err().contains("Ctrl"));
        // The password refusal itself comes first, as it is.
        let mut watch = TypingWatch::new(&user_input, &modifiers, &front_now, &on_target).from_window(9);
        assert_eq!(watch.check_after(&held, || Err("password".into())), Err("password".into()));
    }

    /// A secure desktop (UAC) takes no input at all: a held key that could
    /// not be let go of is still down, so it is not forgotten.
    #[test]
    fn a_key_up_that_windows_blocks_stays_held_for_the_next_try() {
        let mut held = Held::default();
        let events = [
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::KeyDown { key: "shift".into() },
            PlannedEvent::KeyDown { key: "a".into() },
        ];
        let mut calls = 0;
        // Ctrl and Shift went down, then nothing more, the release included.
        let r = drive(&events, SCREEN, &no_layout, &mut held, &mut |_| { calls += 1; if calls == 1 { 2 } else { 0 } }, &mut |_| {}, &mut |_, _| Ok(()));
        assert!(!r.unwrap_err().contains("released"), "nothing was released");
        assert_eq!(held.names(), ["control", "shift"]);
        // Part of it: Shift comes up, Ctrl is still down.
        assert!(!let_go(&mut held, Vec::new(), true, SCREEN, &no_layout, &mut |_| 1));
        assert_eq!(held.names(), ["control"]);
        let mut sent = Vec::new();
        assert!(let_go(&mut held, Vec::new(), true, SCREEN, &no_layout, &mut |b| {
            sent.extend_from_slice(b);
            b.len()
        }));
        assert_eq!(sent, [Record::Key { vk: 0xA2, scan: 0, flags: KEYEVENTF_KEYUP }]);
        assert!(held.is_empty());
        // A Return cut between down and up, and its up blocked too.
        let mut first = true;
        let enter = [PlannedEvent::Unicode { text: "\n".into() }];
        let r = drive(&enter, SCREEN, &no_layout, &mut held, &mut |_| usize::from(std::mem::take(&mut first)), &mut |_| {}, &mut |_, _| Ok(()));
        assert!(r.is_err());
        assert_eq!(held.names(), ["return"]);
    }

    /// `hold [` on one layout, let go of on another: the same key comes up.
    #[test]
    fn a_held_punctuation_key_comes_up_as_the_key_that_went_down() {
        let us = |c: char| (c == '[').then_some(0x00DBi16);
        let other = |c: char| (c == '[').then_some(0x0037i16);
        let up = Record::Key { vk: 0xDB, scan: 0, flags: KEYEVENTF_KEYUP };
        let press = |held: &mut Held| {
            let down = [PlannedEvent::KeyDown { key: "[".into() }];
            drive(&down, SCREEN, &us, held, &mut |b| b.len(), &mut |_| {}, &mut |_, _| Ok(())).unwrap();
        };
        let mut held = Held::default();
        press(&mut held);
        assert_eq!(release_records(&held, SCREEN, &other), std::slice::from_ref(&up));
        assert_eq!(release_records(&held, SCREEN, &no_layout), std::slice::from_ref(&up), "a layout without that key");
        // The line `release [` too.
        let mut sent = Vec::new();
        let events = [PlannedEvent::KeyUp { key: "[".into() }];
        drive(&events, SCREEN, &other, &mut held, &mut |b| { sent.extend_from_slice(b); b.len() }, &mut |_| {}, &mut |_, _| Ok(())).unwrap();
        assert_eq!(sent, [up]);
        assert!(held.is_empty() && held.code("[").is_none());
    }

    #[test]
    fn a_whole_line_ends_inside_the_brain_wait() {
        // 30 s, less a read of the app's elements that was in progress (win::ax).
        const { assert!(LINE_LIMIT.as_secs() + 8 < 30) };
        assert!(Duration::from_millis(TYPE_BUDGET_MS) < LINE_LIMIT, "the longest line still fits");
        assert_eq!(skynet_client_core::protocol::safe_key_error(LINE_TOO_LONG), LINE_TOO_LONG, "told as it is");
    }
}
