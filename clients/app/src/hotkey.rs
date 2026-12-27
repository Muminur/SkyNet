//! Push to talk: hold Ctrl+Space anywhere (the Mac's ⌃Space). A low-level
//! keyboard hook on a thread of its own sees the keys before any app; the
//! Space it uses is swallowed, so no app types a space. Release ends the
//! recording. Other keys pass through untouched. When the release cannot be
//! seen (Win+L or a UAC prompt took the keyboard) or never comes, the
//! recording is dropped instead ([`Hold`]): what was heard after it was not
//! meant for SkyNet.

use std::sync::Mutex;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use skynet_client_core::safety::{EscHold, KillSwitch, UserEvent, UserEventKind};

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

    /// One key event as the hook gets it. `own`: SkyNet sent it (`EVENT_TAG`).
    /// It goes to the app it is meant for and is nobody's talk key: a Space
    /// SkyNet types neither starts nor ends a talk.
    pub fn event(&mut self, own: bool, ctrl_held: bool, space: bool, down: bool, t: f64) -> (Option<Talk>, bool) {
        if own { (None, false) } else { self.key(ctrl_held, space, down, t) }
    }

    /// One key event of the person's: (report, swallow).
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

/// How often the person pressed Esc twice since the app started. This hook is
/// there all the time; a session's own (`win::monitor`) goes with it, so this
/// one also sees a stop while a session opens or the brain starts. The count
/// as it was `ago`.
pub fn escapes(ago: Duration) -> u64 {
    ESCAPES.lock().unwrap_or_else(|e| e.into_inner()).count(Instant::now(), ago)
}

static ESCAPES: Mutex<Escapes> = Mutex::new(Escapes { count: 0, last: None });

/// How often, and when last.
pub struct Escapes {
    count: u64,
    last: Option<Instant>,
}

impl Escapes {
    pub fn add(&mut self, now: Instant) {
        (self.count, self.last) = (self.count + 1, Some(now));
    }

    /// (Two of them are never as close as the times asked for.)
    pub fn count(&self, now: Instant, ago: Duration) -> u64 {
        let since = self.last.is_some_and(|t| now.saturating_duration_since(t) < ago);
        self.count - u64::from(since)
    }
}

/// The Esc key over time, as a session tells Esc twice.
#[derive(Default)]
pub struct Esc(Option<(EscHold, KillSwitch)>);

impl Esc {
    pub const fn new() -> Esc {
        Esc(None)
    }

    /// One event of the Esc key: whether it is the second press.
    pub fn key(&mut self, own: bool, down: bool, t: f64) -> bool {
        if own {
            return false;
        }
        let (hold, twice) = self.0.get_or_insert_with(|| (EscHold::default(), KillSwitch::new()));
        let kind = if down { UserEventKind::KeyDown { escape: true } } else { UserEventKind::KeyUp };
        let e = hold.filter(UserEvent { kind, tag: 0, t }, true);
        e.kind == (UserEventKind::KeyDown { escape: true }) && twice.on_escape(t)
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

/// Where the reports go, and who is told that one is there: whoever takes
/// them need not look every moment.
pub struct Reports {
    out: Sender<Talk>,
    wake: Box<dyn Fn() + Send>,
}

impl Reports {
    pub fn new(out: Sender<Talk>, wake: impl Fn() + Send + 'static) -> Reports {
        Reports { out, wake: Box::new(wake) }
    }

    /// Called on the hook's thread, which Windows waits for: `wake` only
    /// passes the word on.
    pub fn say(&self, t: Talk) {
        let _ = self.out.send(t);
        (self.wake)();
    }
}

#[cfg(windows)]
pub use win::start;

#[cfg(windows)]
mod win {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_SWITCHDESKTOP, OpenInputDesktop,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_SPACE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer, MSG, SetTimer,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
        WM_SYSKEYUP, WM_TIMER,
    };

    use skynet_client_core::safety::EVENT_TAG;
    use skynet_windows::hooks::{Once, RENEW, Renewed};

    use super::{ESCAPES, Esc, Hold, Reports, Talk};

    static OUT: Mutex<Option<Reports>> = Mutex::new(None);
    /// The keys, and the timer that watches them while recording (0: none).
    /// Used on the hook thread only (the hook and its message loop).
    static HOLD: Mutex<(Hold, usize)> = Mutex::new((Hold::new(), 0));
    /// Used on the hook thread only.
    static ESC: Mutex<Esc> = Mutex::new(Esc::new());
    static CLOCK: OnceLock<Instant> = OnceLock::new();
    /// How often the watch looks while recording.
    const WATCH_MS: u32 = 250;
    /// The keys the hook saw last, and whether it swallowed them: it is put in
    /// anew every so often with the one before still in ([`Renewed`]), so a
    /// key may pass twice. It counts once, and is answered the same.
    /// Used on the hook thread only.
    static SEEN: Mutex<Once<(usize, [u32; 4], usize), bool>> = Mutex::new(Once::new());

    fn now() -> f64 {
        CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
    }

    fn report(t: Talk) {
        if let Some(out) = OUT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            out.say(t);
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
    fn on_key(own: bool, ctrl: bool, space: bool, down: bool) -> bool {
        let mut hold = HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let (said, swallow) = hold.0.event(own, ctrl, space, down, now());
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
            let event = (wp.0, [k.vkCode, k.scanCode, k.flags.0, k.time], k.dwExtraInfo);
            let seen = || SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let answer = seen().answer(&event);
            if answer == Some(true) {
                return LRESULT(1);
            }
            if (down || up) && answer.is_none() {
                // SAFETY: reads the key state.
                let ctrl = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
                let own = k.dwExtraInfo as i64 == EVENT_TAG;
                if k.vkCode == VK_ESCAPE.0 as u32 && ESC.lock().unwrap_or_else(|e| e.into_inner()).key(own, down, now()) {
                    ESCAPES.lock().unwrap_or_else(|e| e.into_inner()).add(Instant::now());
                }
                let swallow = on_key(own, ctrl, k.vkCode == VK_SPACE.0 as u32, down);
                seen().answered(event, swallow);
                if swallow {
                    return LRESULT(1);
                }
            }
        }
        // SAFETY: pass everything else on.
        unsafe { CallNextHookEx(None, code, wp, lp) }
    }

    /// Install the hook on its own thread.
    pub fn start(to: Reports) -> Result<(), String> {
        *OUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(to);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("skynet-hotkey".into())
            .spawn(move || {
                // SAFETY: a hook with a message loop on this thread.
                unsafe {
                    let set = || SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0);
                    match set() {
                        Ok(h) => {
                            let _ = ready_tx.send(Ok(()));
                            let mut h = Renewed::new(h);
                            let renew = SetTimer(None, 0, RENEW.as_millis() as u32, None);
                            let mut m = MSG::default();
                            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                                if m.message == WM_TIMER && m.hwnd.is_invalid() {
                                    if renew == 0 || m.wParam.0 != renew {
                                        on_watch();
                                    } else {
                                        // (One that cannot be renewed stays as it is.)
                                        h.renew(|| set().ok(), |old| {
                                            let _ = UnhookWindowsHookEx(old); // fails when it was taken away
                                        });
                                    }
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

    /// The person holds Ctrl+Space and talks while SkyNet types "a b", or
    /// SkyNet holds Ctrl and presses Space: its own keys reach the app and
    /// change nothing about the talk.
    #[test]
    fn skynets_own_keys_are_not_the_talk_keys() {
        let mut h = Hold::default();
        assert_eq!(h.event(true, true, true, true, 0.0), (None, false), "SkyNet's Ctrl+Space");
        assert_eq!(h.event(true, true, true, false, 0.1), (None, false));
        assert_eq!(h, Hold::Idle);
        assert_eq!(h.event(false, true, true, true, 1.0), (Some(Talk::Down), true));
        assert_eq!(h.event(true, true, true, true, 1.1), (None, false), "the app gets the typed space");
        assert_eq!(h.event(true, true, true, false, 1.2), (None, false), "and it does not end the talk");
        assert_eq!(h, Hold::Talking(1.0));
        assert_eq!(h.event(false, true, true, false, 2.0), (Some(Talk::Up), true));
        // Cut off, with Space still down.
        h.event(false, true, true, true, 3.0);
        h.tick(true, 3.1);
        assert_eq!(h.event(true, false, true, false, 3.2), (None, false));
        assert_eq!(h, Hold::Spent(3.1), "still the person's to let go of");
    }

    #[test]
    fn esc_twice_is_two_presses_of_the_persons() {
        let mut e = Esc::new();
        assert!(!(0..40).any(|i| e.key(false, true, 1.0 + 0.03 * f64::from(i))), "held down");
        assert!(!e.key(false, false, 2.3));
        assert!(!e.key(true, true, 10.0) && !e.key(true, false, 10.1) && !e.key(true, true, 10.2), "SkyNet's own");
        assert!(!e.key(false, true, 20.0) && !e.key(false, false, 20.1));
        assert!(e.key(false, true, 20.3));
        assert!(!e.key(false, false, 20.4) && !e.key(false, true, 20.6), "a third is the first of the next");
        assert!(!e.key(false, false, 20.7) && !e.key(false, true, 25.0), "too late");
    }

    /// Injected key events, a reader that only looks when it is woken (the
    /// UI's event loop) and a fake microphone: no hook, no tray.
    #[test]
    fn letting_go_ends_the_request_without_waiting_for_a_look() {
        use crate::session::Cmd;
        use crate::voice::{Listening, MIN_HOLD};
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};

        let ((out, talks), (wake, woken), (cmds, sent), (listens, listening)) = (channel(), channel(), channel(), channel());
        let reports = Reports::new(out, move || wake.send(()).unwrap_or_default());
        let ui = std::thread::spawn(move || {
            let mut talking = None;
            while woken.recv().is_ok() {
                while let Ok(t) = talks.try_recv() {
                    match t {
                        Talk::Down => {
                            let (mic, chunks) = channel();
                            mic.send(vec![1, 0]).unwrap();
                            talking = Some((mic, Listening::start(chunks, cmds.clone(), true).unwrap()));
                            listens.send(()).unwrap();
                        }
                        Talk::Up => assert!(talking.take().is_some_and(|(_mic, l)| l.finish())),
                        Talk::Cancel => {}
                    }
                }
            }
        });
        let mut hold = Hold::default();
        let mut key = |down: bool, t: f64| {
            if let (Some(said), _) = hold.key(true, true, down, t) {
                reports.say(said);
            }
        };
        key(true, 0.0);
        assert!(listening.recv_timeout(Duration::from_secs(5)).is_ok(), "nobody took the keys going down");
        // Well past a tap, whenever the listening thread got to start its clock.
        std::thread::sleep(MIN_HOLD + Duration::from_millis(500));
        let t0 = Instant::now();
        key(false, 1.0);
        assert!(matches!(sent.recv_timeout(Duration::from_secs(5)), Ok(Cmd::At(_, c)) if matches!(*c, Cmd::Talk(_))), "a new talk");
        assert!(matches!(sent.recv_timeout(Duration::from_secs(5)), Ok(Cmd::Said(..))), "what was heard comes first");
        assert!(matches!(sent.recv_timeout(Duration::from_secs(5)), Ok(Cmd::AudioEnd(_))), "then the end");
        assert!(t0.elapsed() < Duration::from_millis(200), "{:?}", t0.elapsed());
        drop(reports);
        ui.join().unwrap();
    }

    #[test]
    fn ctrl_space_holds_to_talk() {
        assert_eq!(decide(true, true, true, false), (Some(Talk::Down), true));
        assert_eq!(decide(true, true, true, true), (None, true), "repeat while held");
        assert_eq!(decide(false, true, false, true), (Some(Talk::Up), true), "release ends it, Ctrl or not");
        assert_eq!(decide(false, true, true, false), (None, false), "a plain space types");
        assert_eq!(decide(true, false, true, false), (None, false), "other keys pass");
    }

    #[test]
    fn the_count_of_esc_twice_a_moment_ago_leaves_out_the_newest() {
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let mut e = Escapes { count: 0, last: None };
        assert_eq!(e.count(t, ms(100)), 0);
        e.add(t);
        assert_eq!((e.count(t, ms(0)), e.count(t, ms(100)), e.count(t + ms(99), ms(100))), (1, 0, 0));
        assert_eq!(e.count(t + ms(100), ms(100)), 1);
    }
}
