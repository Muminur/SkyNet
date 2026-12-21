//! One SkyNet per signed-in user: two would fight over the keyboard hooks,
//! the brain's folder and the tray. The first holds a named mutex; a second
//! start asks it to show its popover and ends. A SkyNet that is on its way
//! out (the installer starts the new one while the old one still ends) does
//! not answer, so the new one waits for it to be gone and then runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, WAIT_ABANDONED_0, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::HSTRING;

/// The app's name for the mutex and events (`Local\` is per signed-in session).
pub const NAME: &str = "SkyNet.App";

/// How long a second start waits for the first to answer or to be gone: a
/// quitting SkyNet takes a few seconds at most.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// Starts that do one thing and end, for the installer and for developers:
/// they run beside the app and never open a window of their own to say
/// something went wrong.
pub fn one_shot(args: &[String]) -> bool {
    args.iter().any(|a| {
        [crate::login::REMOVE_FLAG, crate::forget::FLAG, "--overlay-demo", "--shots"].contains(&a.as_str())
    })
}

struct Handle(HANDLE);

// SAFETY: handles of kernel objects may be used from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle this struct owns, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl Handle {
    /// It is signalled within `ms`; an auto-reset event is taken by this.
    fn wait(&self, ms: u32) -> bool {
        // SAFETY: a handle this struct owns.
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }

    fn signal(&self) {
        // SAFETY: as above.
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

fn event(name: &str) -> Result<Handle, String> {
    // SAFETY: an auto-reset event, not signalled; opened when it exists.
    unsafe { CreateEventW(None, false, false, &HSTRING::from(name)) }.map(Handle).map_err(|e| format!("instance: {e}"))
}

/// Held by the running SkyNet, on the thread that started it. Dropped (or
/// the process ended): the next one may run.
pub struct Instance {
    mutex: Handle,
    asked: Arc<AtomicBool>,
    leaving: Arc<AtomicBool>,
}

impl Instance {
    /// A second start asked for the popover since the last call.
    pub fn asked(&self) -> bool {
        self.asked.swap(false, Ordering::SeqCst)
    }

    /// Quit has begun: a new start is not answered any more, it takes over.
    pub fn leave(&self) {
        self.leaving.store(true, Ordering::SeqCst);
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.leave();
        // SAFETY: taken on this thread.
        unsafe {
            let _ = ReleaseMutex(self.mutex.0);
        }
    }
}

/// Some: this is the only SkyNet. None: another one runs (and shows its
/// popover, when `show`), so this start ends.
pub fn only(name: &str, show: bool, patience: Duration) -> Result<Option<Instance>, String> {
    // SAFETY: a named mutex, opened when it exists, not taken yet.
    let mutex = unsafe { CreateMutexW(None, false, &HSTRING::from(format!("Local\\{name}"))) }
        .map(Handle)
        .map_err(|e| format!("instance: {e}"))?;
    let ask = event(&format!("Local\\{name}.Show"))?;
    let answer = event(&format!("Local\\{name}.Shown"))?;
    let mine = |w: WAIT_EVENT| w == WAIT_OBJECT_0 || w == WAIT_ABANDONED_0;
    // SAFETY: a handle owned here; a zero wait.
    let mut first = mine(unsafe { WaitForSingleObject(mutex.0, 0) });
    let end = Instant::now() + patience;
    answer.wait(0); // an answer to an earlier start is not one to this one
    while !first {
        if show {
            // SAFETY: lets the running SkyNet bring its popover to the front,
            // as this process, just started by the person, may.
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
            }
            ask.signal();
        }
        let step = end.saturating_duration_since(Instant::now()).min(Duration::from_secs(1));
        // SAFETY: two handles owned here.
        let w = unsafe { WaitForMultipleObjects(&[mutex.0, answer.0], false, step.as_millis() as u32) };
        first = mine(w);
        if !first && (w != WAIT_TIMEOUT || Instant::now() >= end) {
            return Ok(None);
        }
    }
    ask.wait(0); // what was asked of the one before is over
    let (asked, leaving) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (asked2, leaving2) = (asked.clone(), leaving.clone());
    std::thread::Builder::new()
        .name("skynet-instance".into())
        .spawn(move || {
            while !leaving2.load(Ordering::SeqCst) {
                if ask.wait(200) && !leaving2.load(Ordering::SeqCst) {
                    asked2.store(true, Ordering::SeqCst);
                    answer.signal();
                }
            }
        })
        .map_err(|e| format!("instance: {e}"))?;
    Ok(Some(Instance { mutex, asked, leaving }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(test: &str) -> String {
        format!("SkyNet.Test.{test}.{}", std::process::id())
    }

    /// Another process's start (its own thread: a mutex belongs to one).
    fn start(name: &str, show: bool, patience: Duration) -> bool {
        let name = name.to_string();
        std::thread::spawn(move || only(&name, show, patience).unwrap().is_some()).join().unwrap()
    }

    #[test]
    fn a_second_start_shows_the_first_and_ends() {
        let name = name("second");
        let first = only(&name, true, PATIENCE).unwrap().expect("nothing runs yet");
        assert!(!first.asked());
        let t0 = Instant::now();
        assert!(!start(&name, true, PATIENCE), "it ends");
        assert!(t0.elapsed() < Duration::from_secs(5), "at once: {:?}", t0.elapsed());
        assert!(first.asked(), "the popover shows");
        assert!(!first.asked(), "once");
        // At sign-in (`--tray`) nothing is shown.
        assert!(!start(&name, false, Duration::from_millis(100)));
        assert!(!first.asked());
        drop(first);
        assert!(start(&name, true, PATIENCE), "and the next one runs");
    }

    /// The installer starts the new SkyNet while the old one still quits.
    #[test]
    fn a_start_while_the_old_one_quits_takes_over() {
        let name = name("quits");
        let old = only(&name, true, PATIENCE).unwrap().expect("nothing runs yet");
        old.leave();
        let n = name.clone();
        let new = std::thread::spawn(move || only(&n, true, PATIENCE).unwrap().is_some());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!new.is_finished(), "it waits: the old one still lets go of the keys");
        drop(old);
        assert!(new.join().unwrap(), "then it runs");
    }

    #[test]
    fn one_shot_starts_are_known() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for flag in ["--remove-login-item", "--remove-user-data", "--overlay-demo", "--shots"] {
            assert!(one_shot(&args(&["skynet.exe", flag])), "{flag}");
        }
        assert!(!one_shot(&args(&["skynet.exe"])) && !one_shot(&args(&["skynet.exe", "--tray"])));
    }
}
