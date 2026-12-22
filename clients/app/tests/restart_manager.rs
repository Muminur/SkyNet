//! What an installer does to a running SkyNet: Windows' Restart Manager asks
//! the process to close, unforced, and it must go by itself. The process here
//! is this test program with the app's own hidden window (`endsession`) and a
//! message loop, not SkyNet; nothing else is asked to close.
#![cfg(windows)]

use std::cell::Cell;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME, HANDLE};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RM_UNIQUE_PROCESS, RmEndSession, RmGetList, RmRegisterResources, RmShutdown,
    RmStartSession,
};
use windows::Win32::System::Threading::GetProcessTimes;
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PostQuitMessage};
use windows::core::PWSTR;

const CHILD: &str = "SKYNET_TEST_RM_CHILD";

/// The process the Restart Manager closes; does nothing in a normal run.
#[test]
fn child() {
    let Some(dir) = std::env::var_os(CHILD).map(PathBuf::from) else { return };
    let asked = Rc::new(Cell::new(false));
    let _watch = {
        let asked = asked.clone();
        // SAFETY: ends this thread's own message loop.
        skynet_app::endsession::watch(move || unsafe {
            asked.set(true);
            PostQuitMessage(0);
        })
        .unwrap()
    };
    std::fs::write(dir.join("ready"), "").unwrap();
    let mut m = MSG::default();
    // SAFETY: a plain message loop.
    unsafe {
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    }
    assert!(asked.get());
    std::fs::write(dir.join("closed"), "").unwrap();
}

#[test]
fn the_restart_manager_closes_it_without_force() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = std::env::temp_dir().join(format!("skynet-rm-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child"])
        .env(CHILD, &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !dir.join("ready").exists() {
        assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none(), "the child did not start");
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let mut times = [FILETIME::default(); 4];
    let [start, exit, kernel, user] = &mut times;
    // SAFETY: one Restart Manager session about one process, the child; every
    // buffer lives across its call.
    let result = unsafe {
        GetProcessTimes(HANDLE(child.as_raw_handle()), start, exit, kernel, user).unwrap();
        let process = RM_UNIQUE_PROCESS { dwProcessId: child.id(), ProcessStartTime: *start };
        assert_eq!(RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())), ERROR_SUCCESS);
        assert_eq!(RmRegisterResources(session, None, Some(&[process]), None), ERROR_SUCCESS);
        // Only the child may be on the list before anything is closed.
        let (mut needed, mut count, mut reasons) = (0u32, 4u32, 0u32);
        let mut found = [RM_PROCESS_INFO::default(); 4];
        assert_eq!(
            RmGetList(session, &mut needed, &mut count, Some(found.as_mut_ptr()), &mut reasons),
            ERROR_SUCCESS
        );
        assert_eq!(count, 1);
        assert_eq!(found[0].Process.dwProcessId, child.id());
        let result = RmShutdown(session, 0, None);
        let _ = RmEndSession(session);
        result
    };
    let gone = child.try_wait().unwrap();
    let _ = child.kill();
    let closed = dir.join("closed").exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(result, ERROR_SUCCESS);
    assert!(closed && gone.is_some_and(|s| s.success()), "it closed by itself: {gone:?}");
}
