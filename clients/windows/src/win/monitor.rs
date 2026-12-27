//! The user-input monitor: WH_KEYBOARD_LL and WH_MOUSE_LL on a thread of its
//! own with a message loop. Every event is passed on (CallNextHookEx); a copy
//! goes to the session through a channel, via [`crate::hooks`]. Esc twice
//! stops everything; other user input while the agent works takes over. The
//! hooks are put in anew every [`RENEW`] ([`hooks::Renewed`]).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use skynet_client_core::safety::{EscHold, KillSwitch, UserEvent, UserEventKind};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, HOOKPROC, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    PostThreadMessageW, SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WINDOWS_HOOK_ID, WM_QUIT, WM_TIMER,
};

use crate::hooks::{self, Once, Pumped, Renewed};

/// How often the hooks are put in anew: as often as the app's own
/// (`hotkey.rs`).
const RENEW: Duration = Duration::from_secs(15);

static SINK: OnceLock<Mutex<Option<Sender<UserEvent>>>> = OnceLock::new();
/// Set when GetMessageW fails on the hook thread, or the hooks cannot be
/// renewed (they are gone, or may be).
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

/// A keyboard event with the repeats of a held Esc told apart from presses,
/// and whether it is the second press of Esc twice.
fn esc_presses(e: UserEvent, escape: bool) -> (UserEvent, bool) {
    let mut esc = ESC.lock().unwrap_or_else(|e| e.into_inner());
    let e = esc.0.filter(e, escape);
    let press = e.kind == (UserEventKind::KeyDown { escape: true }) && hooks::counts_as_user_input(&e);
    (e, press && esc.1.on_escape(e.t))
}

/// One keyboard event, for the session and for whoever asks [`escaped`]. The
/// event goes first: a session that takes the events in between has then been
/// told of it. The other way round it would count as told (`TOLD`) while it is
/// still on its way, and the command that runs next would not see it.
fn on_key(e: UserEvent, escape: bool) {
    let (e, twice) = esc_presses(e, escape);
    forward(Some(e));
    if twice {
        ESCAPES.fetch_add(1, Ordering::SeqCst);
    }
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

/// What a mouse event says: its message, point and data, flags and time, tag.
type MouseEvent = (usize, [i32; 3], [u32; 2], usize);

thread_local! {
    /// The events that passed the hooks of this thread last.
    static KEYS: RefCell<Once<(usize, [u32; 4], usize)>> = const { RefCell::new(Once::new()) };
    static MOUSE: RefCell<Once<MouseEvent>> = const { RefCell::new(Once::new()) };
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: always pass the event on; the monitor never swallows input.
    let next = || unsafe { CallNextHookEx(None, code, wparam, lparam) };
    if code != HC_ACTION as i32 {
        return next();
    }
    // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
    let k = unsafe { *(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let event = (wparam.0, [k.vkCode, k.scanCode, k.flags.0, k.time], k.dwExtraInfo);
    if KEYS.with(|keys| keys.borrow_mut().is_new(event))
        && let Some(e) = hooks::keyboard(wparam.0 as u32, k.vkCode, k.dwExtraInfo, now())
    {
        on_key(e, k.vkCode == hooks::VK_ESCAPE);
    }
    next()
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: as above.
    let next = || unsafe { CallNextHookEx(None, code, wparam, lparam) };
    if code != HC_ACTION as i32 {
        return next();
    }
    // SAFETY: for HC_ACTION, lparam points to an MSLLHOOKSTRUCT.
    let m = unsafe { *(lparam.0 as *const MSLLHOOKSTRUCT) };
    let event = (wparam.0, [m.pt.x, m.pt.y, m.mouseData as i32], [m.flags, m.time], m.dwExtraInfo);
    if MOUSE.with(|mouse| mouse.borrow_mut().is_new(event)) {
        forward(hooks::mouse(wparam.0 as u32, m.dwExtraInfo, now()));
    }
    next()
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    thread: u32,
}

impl Monitor {
    /// Install both hooks. One monitor per process.
    pub fn start() -> Result<Monitor, String> {
        Monitor::renewing(RENEW)
    }

    /// [`Monitor::start`] with the hooks put in anew this often (for tests).
    pub fn renewing(every: Duration) -> Result<Monitor, String> {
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
                    let set = |id: WINDOWS_HOOK_ID, f: HOOKPROC| SetWindowsHookExW(id, f, module, 0).ok();
                    let (kb, ms) = (|| set(WH_KEYBOARD_LL, Some(keyboard)), || set(WH_MOUSE_LL, Some(mouse)));
                    let unset = |h: HHOOK| {
                        let _ = UnhookWindowsHookEx(h); // fails when Windows took it away
                    };
                    let (mut keys, mut pointer) = match (kb(), ms()) {
                        (Some(k), Some(m)) => (Renewed::new(k), Renewed::new(m)),
                        (k, m) => {
                            k.into_iter().chain(m).for_each(unset);
                            let _ = ready_tx.send(Err("monitor: cannot install the low-level hooks".into()));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(GetCurrentThreadId()));
                    let timer = SetTimer(None, 0, every.as_millis() as u32, None);
                    let mut msg = MSG::default();
                    loop {
                        match hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) {
                            Pumped::Message
                                if msg.message == WM_TIMER && msg.hwnd.is_invalid() && timer == msg.wParam.0 =>
                            {
                                if !(keys.renew(kb, unset) & pointer.renew(ms, unset)) {
                                    LOST.store(true, Ordering::SeqCst);
                                    break;
                                }
                            }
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
                    keys.end().chain(pointer.end()).for_each(unset);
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
            on_key(hooks::keyboard(wparam, vk, extra, t).unwrap(), vk == hooks::VK_ESCAPE);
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

        // However the session's read of the events and the second press meet:
        // the read has the press, or the next command still sees it.
        let (tx, rx) = channel();
        *SINK.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(tx);
        let monitor = Monitor { rx, thread: 0 };
        let turn = std::sync::Barrier::new(2);
        const ROUNDS: usize = 3000;
        let (mut missed, mut stale) = (0, 0); // told after the threads ended: neither waits for one that failed
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..ROUNDS {
                    let t = 100.0 + 10.0 * i as f64;
                    esc(hooks::WM_KEYDOWN, t);
                    esc(hooks::WM_KEYUP, t + 0.1);
                    turn.wait();
                    esc(hooks::WM_KEYDOWN, t + 0.2);
                    turn.wait();
                    turn.wait();
                    esc(hooks::WM_KEYUP, t + 0.3);
                }
            });
            for i in 0..ROUNDS {
                let second = 100.2 + 10.0 * i as f64;
                turn.wait();
                (0..i % 40).for_each(|_| std::hint::spin_loop());
                let told = monitor.drain().iter().any(|e| (e.t - second).abs() < 0.01);
                turn.wait();
                missed += usize::from(!told && !stopped());
                monitor.drain();
                stale += usize::from(stopped());
                turn.wait();
            }
        });
        *SINK.get().unwrap().lock().unwrap() = None;
        assert_eq!((missed, stale), (0, 0), "of {ROUNDS} times Esc twice");
    }
}
