//! Tells when this PC is locked, left or goes to sleep, and when somebody is
//! back (`away::Away` decides). A hidden window on a thread of its own gets
//! the messages; it must be a real top-level window, since a message-only
//! one hears nothing of sleep.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, SetTimer, WM_CLOSE, WM_DESTROY, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::w;

use crate::away::Away;

static AWAY: AtomicBool = AtomicBool::new(false);

/// Is the PC locked, left or asleep now? False while no `LockWatch` runs.
pub fn away() -> bool {
    AWAY.load(Ordering::SeqCst)
}

type Told = Box<dyn FnMut(bool)>;

/// Windows cannot tell of a lock before its Remote Desktop Services run
/// (WTSRegisterSessionNotification's documentation), which may be a while
/// after sign-in: asked again this often, for a minute.
const RETRY: Duration = Duration::from_secs(2);
const RETRIES: u32 = 30;

thread_local! {
    /// The window's state; its messages come on its own thread.
    static STATE: RefCell<Option<(Away, Told)>> = const { RefCell::new(None) };
}

/// Watches while it lives.
pub struct LockWatch {
    hwnd: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LockWatch {
    /// `told(true)` when the PC is locked, left or goes to sleep,
    /// `told(false)` when somebody is back. It runs on the watch's thread and
    /// must be quick: Windows waits for it before it sleeps.
    /// `failed` when Windows does not tell of a lock after all (it still
    /// tells of sleep).
    pub fn start(
        told: impl FnMut(bool) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Result<LockWatch, String> {
        // SAFETY: the watch's own window, on its thread.
        let register = |h| unsafe { WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION) };
        LockWatch::with(told, failed, register, RETRY)
    }

    fn with(
        told: impl FnMut(bool) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
        mut register: impl FnMut(HWND) -> windows::core::Result<()> + Send + 'static,
        retry: Duration,
    ) -> Result<LockWatch, String> {
        let (ready, made) = channel();
        let thread = std::thread::Builder::new()
            .name("skynet-lockwatch".into())
            .spawn(move || {
                STATE.with(|s| *s.borrow_mut() = Some((Away::default(), Box::new(told))));
                // SAFETY: a window made, pumped and destroyed on this thread.
                unsafe {
                    let hwnd = match window() {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = ready.send(Err(format!("lock watch: {e}")));
                            return;
                        }
                    };
                    let _ = ready.send(Ok(hwnd.0 as isize));
                    let (mut failed, mut tries) = (Some(failed), 0);
                    // Whether it is over: registered, or tried often enough.
                    let mut done = || match register(hwnd) {
                        Ok(()) => true,
                        Err(e) if tries == RETRIES => {
                            if let Some(failed) = failed.take() {
                                failed(format!("lock watch: {e}"));
                            }
                            true
                        }
                        Err(_) => {
                            tries += 1;
                            false
                        }
                    };
                    if !done() {
                        SetTimer(Some(hwnd), 1, retry.as_millis() as u32, None);
                    }
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        if msg.message == WM_TIMER && msg.hwnd == hwnd && done() {
                            let _ = KillTimer(Some(hwnd), 1);
                        }
                        DispatchMessageW(&msg);
                    }
                }
                AWAY.store(false, Ordering::SeqCst);
            })
            .map_err(|e| e.to_string())?;
        let hwnd = made.recv().map_err(|_| "the lock watch did not start".to_string())??;
        Ok(LockWatch { hwnd, thread: Some(thread) })
    }
}

impl Drop for LockWatch {
    fn drop(&mut self) {
        // SAFETY: posting to our own window; gone already is an error, not a crash.
        let asked = unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        if let (Ok(()), Some(t)) = (asked, self.thread.take()) {
            let _ = t.join();
        }
    }
}

unsafe fn window() -> windows::core::Result<HWND> {
    // SAFETY: plain window calls on this thread.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("SkyNetLockWatch");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc); // a second registration fails harmlessly
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("SkyNet lock watch"),
            WS_POPUP, // never shown
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        Ok(hwnd)
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some((state, told)) = s.as_mut()
            && let Some(away) = state.message(msg, wp.0)
        {
            AWAY.store(away, Ordering::SeqCst);
            told(away);
        }
    });
    // SAFETY: our own window, on its thread.
    unsafe {
        if msg == WM_DESTROY {
            let _ = WTSUnRegisterSessionNotification(hwnd);
            PostQuitMessage(0);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use windows::Win32::UI::WindowsAndMessaging::{PBT_APMSUSPEND, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK};

    use super::*;

    /// The messages go to the watch's own window only: nothing is locked.
    #[test]
    fn the_window_passes_a_lock_on() {
        assert_eq!((crate::away::SESSION_CHANGE, crate::away::POWER), (WM_WTSSESSION_CHANGE, WM_POWERBROADCAST));
        let (tx, rx) = channel();
        let watch = LockWatch::start(move |away| tx.send(away).unwrap(), |e| panic!("{e}")).unwrap();
        let post = |msg, wp: u32| {
            // SAFETY: a message to our own window.
            unsafe { PostMessageW(Some(HWND(watch.hwnd as *mut _)), msg, WPARAM(wp as usize), LPARAM(0)) }.unwrap()
        };
        post(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
        assert!(away());
        post(WM_WTSSESSION_CHANGE, 8); // unlocked
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(false));
        post(WM_POWERBROADCAST, PBT_APMSUSPEND);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
        drop(watch);
        assert!(!away() && rx.recv().is_err(), "it ended");

        // Windows is not ready at first: asked again until it is, and no more.
        let not_yet = || Err(windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_06A6u32 as i32)));
        let begin = |ready_at: u32| {
            let ((asked, tries), (failed, told)) = (channel(), channel());
            let mut n = 0;
            let register = move |_| {
                n += 1;
                asked.send(n).unwrap();
                if n == ready_at { Ok(()) } else { not_yet() }
            };
            let watch = LockWatch::with(|_| (), move |e| failed.send(e).unwrap(), register, Duration::from_millis(1));
            std::thread::sleep(Duration::from_millis(1500));
            drop(watch.unwrap());
            (tries.iter().count() as u32, told.iter().count())
        };
        assert_eq!(begin(3), (3, 0));
        assert_eq!(begin(0), (RETRIES + 1, 1), "given up on, and told once");
    }
}
