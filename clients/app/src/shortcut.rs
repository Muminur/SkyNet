//! The global show/hide shortcut (default Ctrl+Alt+S): parsed from its
//! settings text, checked against SkyNet's own keys, registered with
//! RegisterHotKey on a thread of its own.

/// The default: Ctrl+Alt+S.
pub const DEFAULT: &str = "Ctrl+Alt+S";

pub const CTRL: u32 = 0x2;
pub const ALT: u32 = 0x1;
pub const SHIFT: u32 = 0x4;
pub const WIN: u32 = 0x8;

/// A combination: RegisterHotKey modifier bits and a virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Combo {
    pub mods: u32,
    pub vk: u32,
}

/// "Ctrl+Alt+S" (any case, spaces allowed) -> a combo. It needs at least one
/// of Ctrl or Alt and one letter, digit or F1-F12.
pub fn parse(text: &str) -> Result<Combo, String> {
    let (mut mods, mut vk) = (0u32, None);
    for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()).filter(|p| !p.is_empty()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= CTRL,
            "alt" => mods |= ALT,
            "shift" => mods |= SHIFT,
            "win" | "windows" => mods |= WIN,
            k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => {
                vk = Some(k.to_ascii_uppercase().chars().next().unwrap() as u32)
            }
            k if k.starts_with('f') && k[1..].parse::<u32>().is_ok_and(|n| (1..=12).contains(&n)) => {
                vk = Some(0x70 + k[1..].parse::<u32>().unwrap() - 1)
            }
            other => return Err(format!("\"{other}\" is not a key SkyNet can use here")),
        }
    }
    let vk = vk.ok_or("Add a letter, a digit or F1-F12, e.g. Ctrl+Alt+S")?;
    if mods & (CTRL | ALT) == 0 {
        return Err("Use Ctrl or Alt with it, e.g. Ctrl+Alt+S".into());
    }
    Ok(Combo { mods, vk })
}

/// SkyNet's own keys it must not take: Ctrl+Space (push to talk) and Esc.
pub fn clashes(c: Combo) -> Option<&'static str> {
    (c.vk == 0x20 && c.mods == CTRL).then_some("Ctrl+Space is push to talk")
}

#[cfg(windows)]
pub use win::start;

#[cfg(windows)]
mod win {
    use std::sync::mpsc::Sender;

    use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey};
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    use super::Combo;

    /// Register `c` on its own thread; each press sends () to `tx`. An error
    /// (another app owns the combo) comes back before this returns.
    pub fn start(c: Combo, tx: Sender<()>) -> Result<(), String> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("skynet-show-hotkey".into())
            .spawn(move || {
                // SAFETY: a thread hotkey (no window) and this thread's loop.
                unsafe {
                    if let Err(e) = RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(c.mods) | MOD_NOREPEAT, c.vk) {
                        let _ = ready_tx.send(Err(format!("Another app already uses this shortcut ({e})")));
                        return;
                    }
                    let _ = ready_tx.send(Ok(()));
                    let mut m = MSG::default();
                    while GetMessageW(&mut m, None, 0, 0).as_bool() {
                        if m.message == WM_HOTKEY && tx.send(()).is_err() {
                            return;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        ready_rx.recv().map_err(|_| "the shortcut did not start".to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_parse() {
        assert_eq!(parse(DEFAULT).unwrap(), Combo { mods: CTRL | ALT, vk: 'S' as u32 });
        assert_eq!(parse(" ctrl + shift + h ").unwrap(), Combo { mods: CTRL | SHIFT, vk: 'H' as u32 });
        assert_eq!(parse("Alt+F9").unwrap(), Combo { mods: ALT, vk: 0x78 });
        assert!(parse("S").is_err(), "a bare letter would fire while typing");
        assert!(parse("Ctrl+Alt").is_err());
        assert!(parse("Ctrl+Hyper+S").is_err());
    }

    #[test]
    fn the_default_does_not_clash() {
        assert!(clashes(parse(DEFAULT).unwrap()).is_none());
        assert!(clashes(Combo { mods: CTRL, vk: 0x20 }).is_some());
    }
}
