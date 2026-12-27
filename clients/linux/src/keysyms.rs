//! Key names (the brain's `press` grammar) to X keysyms, and pointer buttons
//! to X button numbers and evdev codes. Pure, so it is tested on any OS.
//!
//! XTest (X11 drive mode) needs a keycode: the backend looks the keysym up
//! in the keyboard map. The RemoteDesktop portal (Wayland drive mode) takes
//! the keysym itself.

use skynet_client_core::lines::{Button, key_name};
use skynet_client_core::plan::scroll_notches;

/// The keys by their one name ([`key_name`]); F1 to F12 and characters are
/// found in [`keysym`]. Tested against `protocol/key-names.v1.json`.
const NAMED: &[(&str, u32)] = &[
    ("backspace", 0xff08),
    ("tab", 0xff09),
    ("return", 0xff0d),
    ("escape", 0xff1b),
    ("forwarddelete", 0xffff),
    ("home", 0xff50),
    ("left", 0xff51),
    ("up", 0xff52),
    ("right", 0xff53),
    ("down", 0xff54),
    ("pageup", 0xff55),
    ("pagedown", 0xff56),
    ("end", 0xff57),
    ("help", 0xff6a),
    ("space", 0x0020),
    ("capslock", 0xffe5),
    ("shift", 0xffe1),
    ("rightshift", 0xffe2),
    ("control", 0xffe3),
    ("rightcontrol", 0xffe4),
    ("option", 0xffe9),
    ("rightoption", 0xffea),
    // cmd is the Super key, as on Windows. With `platform: "linux"` the brain
    // plans ctrl shortcuts instead.
    ("cmd", 0xffeb),
    ("rightcmd", 0xffec),
    ("mute", 0x1008ff12),
    ("volumedown", 0x1008ff11),
    ("volumeup", 0x1008ff13),
];

pub const ESCAPE: u32 = 0xff1b;

/// Modifier keysyms: drive input must not start while the user holds one.
pub const MODIFIERS: [u32; 8] = [0xffe1, 0xffe2, 0xffe3, 0xffe4, 0xffe9, 0xffea, 0xffeb, 0xffec];

/// A keysym for one character: Latin-1 maps to itself, the rest of Unicode
/// to 0x0100_0000 + code point (the X convention).
pub fn char_keysym(c: char) -> Option<u32> {
    let cp = c as u32;
    match c {
        '\n' => Some(0xff0d),
        '\t' => Some(0xff09),
        _ if c.is_control() => None,
        _ if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) => Some(cp),
        _ => Some(0x0100_0000 + cp),
    }
}

/// A key name that is not a Linux key (no part of it echoed: the line may be
/// one typed into a password field).
pub const UNKNOWN_KEY: &str = "bad_command: that key name is not a Linux key";

pub fn keysym(key: &str) -> Result<u32, String> {
    let k = key_name(key);
    if let Some((_, sym)) = NAMED.iter().find(|(n, _)| *n == k) {
        return Ok(*sym);
    }
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=12).contains(&n)
    {
        return Ok(0xffbe + n - 1);
    }
    let mut chars = k.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => char_keysym(c).ok_or(UNKNOWN_KEY.into()),
        _ => Err(UNKNOWN_KEY.into()),
    }
}

/// X core pointer button numbers. Scroll is 4/5 (vertical) and 6/7 (horizontal).
pub fn x_button(b: Button) -> u8 {
    match b {
        Button::Left => 1,
        Button::Middle => 2,
        Button::Right => 3,
    }
}

/// Scroll clicks as X buttons, from planned wheel lines (`PlannedEvent::Scroll`:
/// dy < 0 is down, dx < 0 is right): one press and release per notch
/// ([`scroll_notches`]).
pub fn scroll_buttons(dx: i64, dy: i64) -> Vec<(u8, u32)> {
    let mut out = Vec::new();
    if dy != 0 {
        out.push((if dy < 0 { 5 } else { 4 }, scroll_notches(dy).unsigned_abs() as u32));
    }
    if dx != 0 {
        out.push((if dx < 0 { 7 } else { 6 }, scroll_notches(dx).unsigned_abs() as u32));
    }
    out
}

/// linux/input-event-codes.h BTN_LEFT, BTN_RIGHT, BTN_MIDDLE (the RemoteDesktop portal).
pub fn evdev_button(b: Button) -> i32 {
    match b {
        Button::Left => 0x110,
        Button::Right => 0x111,
        Button::Middle => 0x112,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every name the brain accepts presses the key of the shared list, or is
    /// refused because Linux has no such key.
    #[test]
    fn every_key_name_of_the_shared_list_presses_its_key() {
        let list: serde_json::Value =
            serde_json::from_str(include_str!("../../../protocol/key-names.v1.json")).unwrap();
        let keys = list["keys"].as_object().unwrap();
        for (key, entry) in keys {
            let aliases = entry["aliases"].as_array().unwrap().iter().map(|a| a.as_str().unwrap());
            for name in aliases.chain([key.as_str()]) {
                let want = entry["linux"].as_u64().map(|s| s as u32).ok_or(UNKNOWN_KEY.to_string());
                assert_eq!(keysym(name), want, "{name}");
            }
        }
        for (name, _) in NAMED {
            assert!(keys.contains_key(*name), "{name}: not in the shared list");
        }
    }

    #[test]
    fn names_chars_and_buttons() {
        assert_eq!(keysym("Return"), Ok(0xff0d));
        assert_eq!(keysym("delete"), Ok(0xffff), "forward delete, as on every system");
        assert_eq!(keysym("backspace"), Ok(0xff08));
        assert_eq!(keysym("forwarddelete"), Ok(0xffff));
        assert_eq!(keysym("cmd"), Ok(0xffeb));
        assert_eq!(keysym("f12"), Ok(0xffc9));
        assert_eq!(keysym("a"), Ok(0x61));
        assert_eq!(keysym("/"), Ok(0x2f));
        assert!(keysym("f13").is_err());
        assert!(keysym("hyper").is_err());
        assert_eq!(char_keysym('é'), Some(0xe9));
        assert_eq!(char_keysym('€'), Some(0x0100_20ac));
        assert_eq!(char_keysym('\u{7}'), None);
        // Wheel lines as the core plans them (negative is down and right),
        // three to a click.
        assert_eq!(scroll_buttons(0, -9), vec![(5, 3)]);
        assert_eq!(scroll_buttons(6, 1), vec![(4, 1), (6, 2)]);
        assert_eq!(scroll_buttons(-6, 0), vec![(7, 2)]);
        assert_eq!(scroll_buttons(0, 0), vec![]);
        assert_eq!(scroll_buttons(i64::MAX, i64::MIN), vec![(5, 100), (6, 100)]);
        assert_eq!(x_button(Button::Right), 3);
        assert_eq!(evdev_button(Button::Left), 0x110);
        assert!(MODIFIERS.contains(&keysym("ctrl").unwrap()));
    }
}
