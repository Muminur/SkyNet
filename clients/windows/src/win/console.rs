//! Ctrl+C, Ctrl+Break and a closed terminal window as a stop of the run. By
//! default Windows ends the program there and then: a key or a button that a
//! Background line posted down would stay down in the app, and the brain would
//! not hear of the stop.

use std::sync::OnceLock;
use std::time::Duration;

use skynet_client_core::safety::StopFlag;
use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler};
use windows::core::BOOL;

static STOP: OnceLock<StopFlag> = OnceLock::new();

/// How long the run may take to let go when the terminal is closed. Windows
/// ends the program soon after the handler returns, and after 5 s in any case.
const LET_GO: Duration = Duration::from_secs(4);

/// The flag those keys raise, for `RunHooks::stop`.
pub fn stop_flag() -> StopFlag {
    let install = || {
        // SAFETY: `handler` is a function of this program and touches only the flag.
        let _ = unsafe { SetConsoleCtrlHandler(Some(handler), true) };
        StopFlag::default()
    };
    STOP.get_or_init(install).clone()
}

/// Windows calls it on a thread of its own. True: seen to. A second Ctrl+C
/// ends the program at once, should the run hang.
unsafe extern "system" fn handler(event: u32) -> BOOL {
    let Some(stop) = STOP.get() else { return false.into() };
    let first = !stop.raised();
    stop.raise();
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => first.into(),
        CTRL_CLOSE_EVENT => {
            std::thread::sleep(LET_GO); // the program ends meanwhile
            false.into()
        }
        _ => false.into(),
    }
}
