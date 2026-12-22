//! Push to talk: hold Ctrl+Space anywhere (the Mac's ⌃Space). A low-level
//! keyboard hook on a thread of its own sees the keys before any app; the
//! Space it uses is swallowed, so no app types a space. Release ends the
//! recording. Other keys pass through untouched. When the release cannot be
//! seen (Win+L or a UAC prompt took the keyboard) or never comes, the
//! recording is dropped instead ([`Hold`]): what was heard after it was not
//! meant for SkyNet.

/// What the hotkey reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Talk {
    Down,
    Up,
    /// The recording ends and nothing of it is a request: the keyboard went
    /// to another desktop, or the keys were down for `MAX_HOLD_S`.
    Cancel,
}

/// What the popover says after a `Talk::Cancel`.
pub const CUT_OFF: &str = "Talking was cut off: the screen was locked or asked for permission, or two minutes passed. \
    Nothing was sent. Hold Ctrl+Space and say it again.";

/// The longest push to talk: the brain transcribes at most 120 s at a time.
pub const MAX_HOLD_S: f64 = 120.0;

/// A held Space repeats sooner than this; a key-down later is a new press.
const REPEAT_S: f64 = 1.2;

/// The talk keys over time, OS-neutral (`t` in seconds).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Hold {
    #[default]
    Idle,
    /// Recording, since then.
    Talking(f64),
    /// Cut off while Space may still be down (last seen so then): its
    /// repeats neither type nor start a new recording.
    Spent(f64),
}

impl Hold {
    pub const fn new() -> Hold {
        Hold::Idle
    }

    /// One key event: (report, swallow).
    pub fn key(&mut self, ctrl_held: bool, space: bool, down: bool, t: f64) -> (Option<Talk>, bool) {
        if let (Hold::Spent(last), true) = (*self, space) {
            if !down {
                *self = Hold::Idle;
                return (None, true);
            }
            if t - last <= REPEAT_S {
                *self = Hold::Spent(t);
                return (None, true);
            }
            *self = Hold::Idle; // it came up unseen: this is a new press
        }
        let r = decide(ctrl_held, space, down, matches!(self, Hold::Talking(_)));
        match r.0 {
            Some(Talk::Down) => *self = Hold::Talking(t),
            Some(_) => *self = Hold::Idle,
            None => {}
        }
        r
    }

    /// Called every moment while recording. `away`: another desktop (the
    /// lock screen, a UAC prompt) has the keyboard, so the release will not
    /// be seen here.
    pub fn tick(&mut self, away: bool, t: f64) -> Option<Talk> {
        match *self {
            Hold::Talking(since) if away || t - since >= MAX_HOLD_S => {
                *self = Hold::Spent(t);
                Some(Talk::Cancel)
            }
            _ => None,
        }
    }
}

/// The decision for one key event, OS-neutral: (report, swallow).
pub fn decide(ctrl_held: bool, space: bool, down: bool, talking: bool) -> (Option<Talk>, bool) {
    if !space {
        return (None, false);
    }
    match (down, talking) {
        (true, false) if ctrl_held => (Some(Talk::Down), true),
        (true, true) => (None, true), // auto-repeat while held
        (false, true) => (Some(Talk::Up), true),
        _ => (None, false),
    }
}

#[cfg(windows)]
pub use win::start;

#[cfg(windows)]
mod win {
    use std::sync::mpsc::Sender;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_SWITCHDESKTOP, OpenInputDesktop,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SPACE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer, MSG, SetTimer,
        SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    };

    use super::{Hold, Talk};

    static OUT: Mutex<Option<Sender<Talk>>> = Mutex::new(None);
    /// The keys, and the timer that watches them while recording (0: none).
    /// Used on the hook thread only (the hook and its message loop).
    static HOLD: Mutex<(Hold, usize)> = Mutex::new((Hold::new(), 0));
    static CLOCK: OnceLock<Instant> = OnceLock::new();
    /// How often the watch looks while recording.
    const WATCH_MS: u32 = 250;

    fn now() -> f64 {
        CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
    }

    fn report(t: Talk) {
        if let Some(tx) = OUT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(t);
        }
    }

    /// Another desktop has the keyboard: the lock screen and a UAC prompt
    /// have their own, which this process may not open.
    fn away() -> bool {
        // SAFETY: opens the desktop that takes input; closed right away.
        unsafe {
            match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_SWITCHDESKTOP) {
                Ok(d) => {
                    let _ = CloseDesktop(d);
                    false
                }
                Err(_) => true,
            }
        }
    }

    /// A key event on the hook thread; true: swallow it.
    fn on_key(ctrl: bool, space: bool, down: bool) -> bool {
        let mut hold = HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let (said, swallow) = hold.0.key(ctrl, space, down, now());
        if let Some(t) = said {
            // SAFETY: a thread timer of this thread, whose loop gets WM_TIMER.
            unsafe {
                if hold.1 != 0 {
                    let _ = KillTimer(None, hold.1);
                }
                hold.1 = if t == Talk::Down { SetTimer(None, 0, WATCH_MS, None) } else { 0 };
            }
            report(t);
        }
        swallow
    }

    /// The watch's timer.
    fn on_watch() {
        let away = away();
        let mut hold = HOLD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = hold.0.tick(away, now()) {
            // SAFETY: as in `on_key`.
            let _ = unsafe { KillTimer(None, hold.1) };
            hold.1 = 0;
            report(t);
        }
    }

    extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            // SAFETY: for WH_KEYBOARD_LL, lParam points at a KBDLLHOOKSTRUCT.
            let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
            let msg = wp.0 as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            if down || up {
                // SAFETY: reads the key state.
                let ctrl = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
                if on_key(ctrl, k.vkCode == VK_SPACE.0 as u32, down) {
                    return LRESULT(1);
                }
            }
        }
        // SAFETY: pass everything else on.
        unsafe { CallNextHookEx(None, code, wp, lp) }
    }

    /// Install the hook on its own thread; reports go to `tx`.
    pub fn start(tx: Sender<Talk>) -> Result<(), String> {
        *OUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("skynet-hotkey".into())
            .spawn(move || {
                // SAFETY: a hook with a message loop on this thread.
                unsafe {
                    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0) {
                        Ok(_h) => {
                            let _ = ready_tx.send(Ok(()));
                            let mut m = MSG::default();
                            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                                if m.message == WM_TIMER && m.hwnd.is_invalid() {
                                    on_watch();
                                    continue;
                                }
                                let _ = TranslateMessage(&m);
                                DispatchMessageW(&m);
                            }
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e.to_string()));
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        ready_rx.recv().map_err(|_| "the talk shortcut did not start".to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_that_is_never_seen_ends_the_recording_unsent() {
        // Win+L or a UAC prompt while the keys are down.
        let mut h = Hold::default();
        assert_eq!(h.key(true, true, true, 0.0), (Some(Talk::Down), true));
        assert_eq!(h.key(true, true, true, 0.5), (None, true), "repeat");
        assert_eq!(h.tick(false, 1.0), None);
        assert_eq!(h.tick(true, 1.2), Some(Talk::Cancel));
        assert_eq!(h.tick(true, 1.4), None, "once");
        // Back at the desktop, much later: a new press talks again.
        assert_eq!(h.key(true, true, true, 60.0), (Some(Talk::Down), true));
        assert_eq!(h.key(true, true, false, 61.0), (Some(Talk::Up), true));

        // Held too long: the repeats that go on type nothing and start nothing.
        let mut h = Hold::default();
        h.key(true, true, true, 0.0);
        assert_eq!(h.tick(false, MAX_HOLD_S - 0.1), None);
        assert_eq!(h.tick(false, MAX_HOLD_S), Some(Talk::Cancel));
        for i in 1..100 {
            assert_eq!(h.key(true, true, true, MAX_HOLD_S + 0.03 * f64::from(i)), (None, true));
        }
        assert_eq!(h.key(true, false, true, MAX_HOLD_S + 3.0), (None, false), "other keys pass");
        assert_eq!(h.key(true, true, false, MAX_HOLD_S + 3.0), (None, true), "let go at last");
        assert_eq!(h, Hold::Idle);
        assert_eq!(h.key(true, true, true, MAX_HOLD_S + 3.1), (Some(Talk::Down), true));
    }

    #[test]
    fn ctrl_space_holds_to_talk() {
        assert_eq!(decide(true, true, true, false), (Some(Talk::Down), true));
        assert_eq!(decide(true, true, true, true), (None, true), "repeat while held");
        assert_eq!(decide(false, true, false, true), (Some(Talk::Up), true), "release ends it, Ctrl or not");
        assert_eq!(decide(false, true, true, false), (None, false), "a plain space types");
        assert_eq!(decide(true, false, true, false), (None, false), "other keys pass");
    }
}
