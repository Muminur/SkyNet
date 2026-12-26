//! The user-input monitor: WH_KEYBOARD_LL and WH_MOUSE_LL on a thread of its
//! own with a message loop. Every event is passed on (CallNextHookEx); a copy
//! goes to the session through a channel, via [`crate::hooks`]. Esc twice
//! stops everything; other user input while the agent works takes over.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use skynet_client_core::safety::{EscHold, KillSwitch, UserEvent, UserEventKind};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT,
};

use crate::hooks::{self, Pumped};

static SINK: OnceLock<Mutex<Option<Sender<UserEvent>>>> = OnceLock::new();
/// Set when GetMessageW fails on the hook thread (the hooks are gone).
static LOST: AtomicBool = AtomicBool::new(false);
static CLOCK: OnceLock<Instant> = OnceLock::new();

fn now() -> f64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Key or button presses and scrolls by the user (not the agent's own
/// tagged input), counted on the hook thread. Drive mode reads it between
/// typed characters to stop a long line at once (`keys::TypingWatch`); the
/// events still go to the session, which decides Esc twice or a takeover.
static USER_INPUT: AtomicU64 = AtomicU64::new(0);

/// The user-input count; `u64::MAX` once the hooks are lost (Esc twice can
/// no longer be seen, so typing stops).
pub fn user_input_count() -> u64 {
    if LOST.load(Ordering::SeqCst) {
        return u64::MAX;
    }
    USER_INPUT.load(Ordering::SeqCst)
}

/// How often the user pressed Esc twice, counted on the hook thread like
/// `USER_INPUT`: a Background line looks at it between its messages, so it
/// ends at once and not when the session next reads the events.
static ESCAPES: AtomicU64 = AtomicU64::new(0);

/// `ESCAPES` when the session last took the events ([`Monitor::drain`]).
static TOLD: AtomicU64 = AtomicU64::new(0);

/// The user pressed Esc twice and the session has not been told yet; also
/// once the hooks are lost.
pub fn escaped() -> bool {
    LOST.load(Ordering::SeqCst) || ESCAPES.load(Ordering::SeqCst) != TOLD.load(Ordering::SeqCst)
}

/// The Esc key as the hook thread knows it. Kept for the whole process: a
/// session that starts while Esc is held must not take a repeat for a press.
static ESC: LazyLock<Mutex<(EscHold, KillSwitch)>> = LazyLock::new(|| Mutex::new((EscHold::default(), KillSwitch::new())));

/// A keyboard event with the repeats of a held Esc told apart from presses.
fn esc_presses(e: UserEvent, escape: bool) -> UserEvent {
    let mut esc = ESC.lock().unwrap_or_else(|e| e.into_inner());
    let e = esc.0.filter(e, escape);
    if e.kind == (UserEventKind::KeyDown { escape: true }) && hooks::counts_as_user_input(&e) && esc.1.on_escape(e.t) {
        ESCAPES.fetch_add(1, Ordering::SeqCst);
    }
    e
}

fn forward(e: Option<UserEvent>) {
    if let Some(e) = &e
        && hooks::counts_as_user_input(e)
    {
        USER_INPUT.fetch_add(1, Ordering::SeqCst);
    }
    if let (Some(e), Some(sink)) = (e, SINK.get())
        && let Ok(guard) = sink.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(e);
    }
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let e = hooks::keyboard(wparam.0 as u32, k.vkCode, k.dwExtraInfo, now());
        forward(e.map(|e| esc_presses(e, k.vkCode == hooks::VK_ESCAPE)));
    }
    // SAFETY: always pass the event on; the monitor never swallows input.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        forward(hooks::mouse(wparam.0 as u32, m.dwExtraInfo, now()));
    }
    // SAFETY: as above.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    thread: u32,
}

impl Monitor {
    /// Install both hooks. One monitor per process.
    pub fn start() -> Result<Monitor, String> {
        let (tx, rx) = channel();
        let sink = SINK.get_or_init(|| Mutex::new(None));
        *sink.lock().map_err(|_| "monitor: poisoned")? = Some(tx);
        now();
        TOLD.store(ESCAPES.load(Ordering::SeqCst), Ordering::SeqCst); // those before are not this session's
        let (ready_tx, ready_rx) = channel::<Result<u32, String>>();
        std::thread::Builder::new()
            .name("skynet-input-monitor".into())
            .spawn(move || {
                // SAFETY: hooks are installed and removed on this thread, which
                // runs the message loop they need.
                unsafe {
                    let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                    let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0);
                    let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0);
                    let (kb, ms) = match (kb, ms) {
                        (Ok(kb), Ok(ms)) => (kb, ms),
                        (kb, ms) => {
                            if let Ok(h) = kb {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            if let Ok(h) = ms {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            let _ = ready_tx.send(Err("monitor: cannot install the low-level hooks".into()));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(GetCurrentThreadId()));
                    let mut msg = MSG::default();
                    loop {
                        match hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) {
                            Pumped::Message => {
                                let _ = TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                            Pumped::Quit => break,
                            Pumped::Failed => {
                                // Never spin on -1: end the loop and stop the session.
                                LOST.store(true, Ordering::SeqCst);
                                break;
                            }
                        }
                    }
                    let _ = UnhookWindowsHookEx(kb);
                    let _ = UnhookWindowsHookEx(ms);
                }
            })
            .map_err(|e| format!("monitor: {e}"))?;
        let thread = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "monitor: hook thread did not start")??;
        Ok(Monitor { rx, thread })
    }

    /// Everything the user did since the last call. If the hook thread died,
    /// Esc twice can no longer be seen: report it as pressed (fail-safe).
    pub fn drain(&self) -> Vec<UserEvent> {
        TOLD.store(ESCAPES.load(Ordering::SeqCst), Ordering::SeqCst); // before the events: one that comes now still counts
        let mut events: Vec<UserEvent> = self.rx.try_iter().collect();
        if LOST.swap(false, Ordering::SeqCst) {
            events.extend(hooks::hooks_lost(now()));
        }
        events
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(sink) = SINK.get()
            && let Ok(mut g) = sink.lock()
        {
            *g = None;
        }
        // SAFETY: ends the hook thread's message loop; it unhooks itself.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skynet_client_core::safety::EVENT_TAG;

    /// The one test of `ESC` and `ESCAPES`, which are shared by the process.
    #[test]
    fn only_two_presses_of_esc_end_a_background_line() {
        let _turn = crate::win::ax::tests::turn(); // tests that wait on a window would stop
        let key = |vk, wparam, extra, t| {
            esc_presses(hooks::keyboard(wparam, vk, extra, t).unwrap(), vk == hooks::VK_ESCAPE);
            ESCAPES.load(Ordering::SeqCst)
        };
        let esc = |wparam, t| key(hooks::VK_ESCAPE, wparam, 0, t);
        let start = ESCAPES.load(Ordering::SeqCst);
        for i in 0..40 {
            assert_eq!(esc(hooks::WM_KEYDOWN, 1.0 + f64::from(i) * 0.03), start, "held down");
        }
        esc(hooks::WM_KEYUP, 2.3);
        for t in [10.0, 10.1] {
            key(hooks::VK_ESCAPE, hooks::WM_KEYDOWN, EVENT_TAG as usize, t);
        }
        assert_eq!(ESCAPES.load(Ordering::SeqCst), start, "the agent's own Esc");
        // A wait that begins after Esc twice ends at once, until the session
        // has taken the events.
        let monitor = Monitor { rx: channel().1, thread: 0 };
        let stopped = || super::super::stop_watch(Default::default())();
        assert!(!stopped());
        esc(hooks::WM_KEYDOWN, 20.0);
        esc(hooks::WM_KEYUP, 20.1);
        let count = esc(hooks::WM_KEYDOWN, 20.3);
        let before = stopped();
        monitor.drain();
        assert_eq!((count, before, stopped()), (start + 1, true, false));
        esc(hooks::WM_KEYUP, 20.4);
    }
}
