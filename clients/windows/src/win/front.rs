//! Giving the front back to the window the person worked in, when one of
//! this process's own windows (the popover, the confirm pill) has it: keys
//! go to the window in front, and drive mode refuses to type into SkyNet
//! ([`keys::refuse_own_windows`]). The choice is [`winlist::front_again`].
//!
//! [`keys::refuse_own_windows`]: crate::keys::refuse_own_windows

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use super::probe;
use crate::winlist;

/// The last window of another program seen in front, 0 for none.
static LAST: AtomicIsize = AtomicIsize::new(0);

/// The window belongs to this process.
pub fn is_own(h: HWND) -> bool {
    probe::pid_of(h) == std::process::id()
}

fn front() -> HWND {
    // SAFETY: a plain read.
    unsafe { GetForegroundWindow() }
}

/// Remembers the window in front, when it is one the person works in. Cheap:
/// the app calls it on its UI timer.
pub fn note() {
    let h = front();
    if h.0 as isize != LAST.load(Ordering::SeqCst)
        && !h.is_invalid()
        && !is_own(h)
        && !winlist::is_shell(&probe::class_name(h))
    {
        LAST.store(h.0 as isize, Ordering::SeqCst);
    }
}

/// The window in front, or while that is one of this process's own the one
/// [`give_back`] would bring back.
pub fn behind() -> Option<HWND> {
    let h = front();
    if !is_own(h) {
        return Some(h).filter(|h| !h.is_invalid());
    }
    let last = Some(LAST.load(Ordering::SeqCst)).filter(|h| *h != 0);
    winlist::front_again(&probe::raw_windows(), std::process::id(), last).map(probe::hwnd)
}

/// When one of this process's windows is in front, brings back the window
/// that was there before it. Does nothing otherwise.
pub fn give_back() {
    if !is_own(front()) {
        return;
    }
    if let Some(h) = behind() {
        // SAFETY: a window handle just listed; a stale one fails harmlessly.
        // Allowed: this process has the foreground.
        unsafe {
            let _ = SetForegroundWindow(h);
        }
    }
}
