//! Push to talk: hold Ctrl+Space anywhere (the Mac's ⌃Space). A low-level
//! keyboard hook on a thread of its own sees the keys before any app; the
//! Space it uses is swallowed, so no app types a space. Release ends the
//! recording. Other keys pass through untouched.

/// What the hotkey reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Talk {
    Down,
    Up,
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
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;

    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SPACE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, SetWindowsHookExW,
        TranslateMessage, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    use super::{Talk, decide};

    static OUT: Mutex<Option<Sender<Talk>>> = Mutex::new(None);
    static TALKING: AtomicBool = AtomicBool::new(false);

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
                let (report, swallow) = decide(ctrl, k.vkCode == VK_SPACE.0 as u32, down, TALKING.load(Ordering::SeqCst));
                if let Some(t) = report {
                    TALKING.store(t == Talk::Down, Ordering::SeqCst);
                    if let Some(tx) = OUT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        let _ = tx.send(t);
                    }
                }
                if swallow {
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
    fn ctrl_space_holds_to_talk() {
        assert_eq!(decide(true, true, true, false), (Some(Talk::Down), true));
        assert_eq!(decide(true, true, true, true), (None, true), "repeat while held");
        assert_eq!(decide(false, true, false, true), (Some(Talk::Up), true), "release ends it, Ctrl or not");
        assert_eq!(decide(false, true, true, false), (None, false), "a plain space types");
        assert_eq!(decide(true, false, true, false), (None, false), "other keys pass");
    }
}
