//! The real Windows backends. Compiled on Windows only; every decision they
//! make lives in the OS-neutral modules next to this one, tested on any OS.

pub mod audio;
pub mod ax;
pub mod capture;
pub mod clipboard;
pub mod desktop;
pub mod front;
pub mod input;
pub mod jpeg;
pub mod launch;
pub mod lockwatch;
pub mod monitor;
pub mod overlay;
pub mod probe;

use skynet_client_core::backend::Backends;
use skynet_client_core::privacy::TargetBinding;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BOTTOM, IsIconic, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow,
};

use crate::winlist;

/// On each thread that runs a session: per-monitor DPI awareness (every
/// coordinate is a physical pixel) and a COM apartment (the multithreaded
/// one). The multithreaded apartment is then kept for the life of the
/// process (CoIncrementMTAUsage, once): the WinRT factories `windows` caches
/// for the process (Windows.Graphics.Capture's) live in it, and when the
/// last thread in it ended, the next session's thread crashed on them.
pub fn init() -> Result<(), String> {
    static KEEP_MTA: std::sync::Once = std::sync::Once::new();
    // SAFETY: process-wide settings, called before any window or COM object.
    unsafe {
        // Fails when already set (by a manifest): fine either way.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(format!("COM: {}", windows::core::Error::from(hr)));
        }
        // The cookie is never given back: the apartment stays until exit.
        KEEP_MTA.call_once(|| {
            let _ = CoIncrementMTAUsage();
        });
    }
    Ok(())
}

/// The app instance for `--private NAME`: the process of the topmost
/// on-screen window whose executable is NAME.exe, else of its minimized
/// window (see [`restore_target`]).
pub fn find_target(name: &str) -> Result<TargetBinding, String> {
    winlist::find_target(
        &probe::raw_windows(),
        name,
        &probe::memo_start_time(),
        &probe::image_path,
    )
}

/// Background: when none of the target's windows is on screen, shows its
/// minimized window again so it can be captured and clicked, never
/// activated: ShowWindow(SW_SHOWNOACTIVATE), as `open` does in Background,
/// then SetWindowPos(HWND_BOTTOM, SWP_NOACTIVATE) so it sits behind the
/// user's windows instead of on top of them (just above the desktop). A
/// window maximized before it was minimized comes back maximized
/// (SW_SHOWNOACTIVATE follows WPF_RESTORETOMAXIMIZED), still not activated.
/// True when a window was restored. [`backends`] calls it in Background; a
/// caller that binds without it can call it itself.
pub fn restore_target(target: TargetBinding) -> bool {
    let Some(h) = winlist::window_to_restore(&probe::raw_windows(), target, &probe::memo_start_time()) else {
        return false;
    };
    let h = probe::hwnd(h);
    show_behind(h);
    // SAFETY: a plain query.
    !unsafe { IsIconic(h) }.as_bool()
}

/// Shows a minimized window again behind every other one, never activated
/// ([`restore_target`], `open` in Background).
fn show_behind(h: HWND) {
    // SAFETY: ShowWindow and SetWindowPos only show the window the caller
    // checked and change its place in the z-order.
    unsafe {
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            h,
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Capture, UI Automation, input and the process probe. `target` is the
/// bound instance in Private mode; None for full screen. In Background a
/// minimized target is shown again first ([`restore_target`]).
pub fn backends(target: Option<TargetBinding>, background: bool) -> Result<Backends, String> {
    if background && let Some(t) = target {
        restore_target(t);
    }
    Ok(Backends {
        capture: Box::new(capture::WinCapture::new(target)?),
        ax: Box::new(ax::WinAx::new(background)?),
        input: Box::new(input::WinInput::default()),
        probe: Box::new(probe::WinProbe),
        launcher: Some(Box::new(launch::WinLauncher)),
    })
}
