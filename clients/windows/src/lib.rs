//! SkyNet client for Windows.
//!
//! The session, protocol, safety and privacy rules come from
//! `skynet-client-core`. This crate adds the Windows backends:
//!
//! - capture: Windows.Graphics.Capture. Full screen (the default): one
//!   monitor item, any monitor of the virtual desktop ([`monitors`]). Private mode (opt-in): one item per top-level window of
//!   the bound process (pid plus creation time), composited on black; no
//!   window, no frame ([`frame`], [`winlist`], `win::capture`).
//! - accessibility: UI Automation, one cache request on the target's own
//!   windows; password fields are never read ([`uia`], `win::ax`).
//! - input: UIA patterns (Invoke, Toggle, Select, Value, SetFocus) for
//!   element lines and posted window messages for raw lines in background
//!   mode, never moving the pointer ([`background`]); SendInput tagged with
//!   EVENT_TAG only in drive mode, refused while a modifier is held ([`keys`]).
//!   In both modes keys and text never reach a password field unless the
//!   user confirmed that line for it ([`secure`]).
//! - user monitor: low-level keyboard and mouse hooks; Esc twice stops
//!   everything, user input takes over ([`hooks`], `win::monitor`).
//! - sound: the microphone and the agent's voice (WASAPI, PCM16 24 kHz
//!   mono) and spoken replies (SAPI) ([`playout`], `win::audio`).
//!
//! Everything that decides something is OS-neutral and tested on any OS.
//! The `win` module only calls the Windows APIs and is compiled on Windows
//! (checked from a Mac with `make check-windows`).

pub mod apps;
pub mod away;
pub mod background;
pub mod bounded;
pub mod frame;
pub mod hooks;
pub mod keys;
pub mod launch;
pub mod monitors;
pub mod overlay_geom;
pub mod playout;
pub mod secure;
pub mod timings;
pub mod uia;
pub mod winlist;

#[cfg(windows)]
pub mod win;

use skynet_client_core::fakes;
use skynet_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};
use skynet_client_core::safety::StopFlag;

pub const CLIENT_NAME: &str = "skynet-windows/0.1";

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name} (Private mode)"),
        None => "your full screen (display 1)".into(),
    };
    format!(
        "SkyNet is sharing {what} with the brain at {} until this run ends. \
         Windows draws a yellow border around what is shared. Press Esc twice to stop everything. \
         Esc twice may not reach SkyNet while a window running as administrator has focus; \
         click another window first, or press Ctrl+C in this terminal.",
        a.brain
    )
}

/// The binary: `--fake` runs the fake backends on any OS; otherwise the real
/// Windows backends (Windows only).
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match runner::parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    #[cfg(windows)]
    let stop = win::console::stop_flag(); // Ctrl+C
    #[cfg(not(windows))]
    let stop = StopFlag::default();
    let closed = StopFlag::default();
    let print = runner::to_stdout(closed.clone(), stop.clone());
    let result = if a.fake {
        let backends = fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0;
        runner::run_with_output(CLIENT_NAME, &a, backends, RunHooks { stop, ..RunHooks::fake() }, print)
    } else {
        eprintln!("{}", disclosure(&a));
        real(&a, stop, print)
    };
    if closed.raised() && result == Ok(runner::Ended::ByPerson) {
        return runner::NOT_READ;
    }
    runner::exit_code(result)
}

#[cfg(windows)]
fn real(a: &Args, stop: StopFlag, output: impl FnMut(String)) -> runner::Outcome {
    win::init()?;
    let target = a.private.as_deref().map(win::find_target).transpose()?;
    let backends = win::backends(target, a.mode == skynet_client_core::protocol::Mode::Background)?;
    let monitor = win::monitor::Monitor::start()?;
    let hooks = RunHooks {
        // Unused without --private (full screen binds nothing).
        target: target.unwrap_or(FAKE_TARGET),
        // The session owns the monitor; the hooks come off when it ends.
        user_events: Box::new(move || monitor.drain()),
        stop,
    };
    runner::run_with_output(CLIENT_NAME, a, backends, hooks, output)
}

#[cfg(not(windows))]
fn real(_: &Args, stop: StopFlag, _: impl FnMut(String)) -> runner::Outcome {
    let _ = RunHooks {
        target: FAKE_TARGET,
        user_events: Box::new(Vec::new),
        stop,
    };
    Err("the real Windows backends run on Windows only; use --fake here".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_disclosure_names_what_is_shared() {
        let full = runner::parse_args(&["--fake".to_string()]).unwrap();
        assert!(disclosure(&full).contains("full screen"));
        assert!(disclosure(&full).contains("Esc twice"));
        assert!(
            disclosure(&full).contains("running as administrator has focus"),
            "the hooks' known gap is said"
        );
        let private = runner::parse_args(&["--private".to_string(), "notepad".to_string()]).unwrap();
        assert!(disclosure(&private).contains("only the windows of notepad"));
    }

    #[test]
    fn real_backends_say_where_they_run() {
        #[cfg(not(windows))]
        assert!(
            real(&runner::parse_args(&[]).unwrap(), StopFlag::default(), |_| {})
                .unwrap_err()
                .why
                .contains("Windows only")
        );
    }
}
