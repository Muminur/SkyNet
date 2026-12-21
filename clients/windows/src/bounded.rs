//! Work that may never come back (a call into another app through UI
//! Automation, whose own timeouts do not bound it), on a thread of its own
//! with a deadline. Pure; the calls are in `win::input` and `win::ax`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Counts one running thread; the count goes back when the thread ends,
/// however it does.
struct Running(&'static AtomicUsize);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `work` on a thread of its own, waited for at most `deadline`: its result,
/// or None when it does not come in time, when it ends without one (a
/// panic), when the thread cannot be started, and at once when `max` such
/// threads are running already (`running` counts them). A thread that is
/// past its deadline runs on until the call it is in returns.
pub fn bounded<T: Send + 'static>(
    running: &'static AtomicUsize,
    max: usize,
    deadline: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if running.fetch_add(1, Ordering::SeqCst) >= max {
        running.fetch_sub(1, Ordering::SeqCst);
        return None;
    }
    let count = Running(running);
    let (tx, rx) = mpsc::channel();
    let started = std::thread::Builder::new().name("skynet-uia".into()).spawn(move || {
        let _count = count;
        let _ = tx.send(work());
    });
    if started.is_err() {
        return None; // `count` went with the closure
    }
    rx.recv_timeout(deadline).ok()
}

/// Who decides about one action on a bounded thread: the thread, which
/// begins it, or the caller, which gives up on it. Only one of them can: an
/// action given up on before it began never happens later.
#[derive(Clone, Default)]
pub struct Claim(Arc<AtomicU8>);

impl Claim {
    fn take(&self, as_: u8) -> bool {
        self.0.compare_exchange(0, as_, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }
    /// The thread, right before the action: false when it was given up on.
    pub fn begin(&self) -> bool {
        self.take(1)
    }
    /// The caller, at its deadline: true when the action had not begun, so
    /// it never will; false when it may or may not take effect.
    pub fn give_up(&self) -> bool {
        self.take(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    fn wait_for_none(running: &AtomicUsize) {
        let end = Instant::now() + Duration::from_secs(10);
        while running.load(Ordering::SeqCst) != 0 {
            assert!(Instant::now() < end, "the count never went back");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn work_that_answers_in_time_is_taken_and_work_that_does_not_counts_as_failed() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        assert_eq!(bounded(&RUNNING, 3, Duration::from_secs(10), || 7), Some(7));
        // Slow: None after the deadline, not when the work ends.
        let begun = Instant::now();
        let slow = bounded(&RUNNING, 3, Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_millis(1500));
            7
        });
        assert_eq!(slow, None);
        assert!(begun.elapsed() < Duration::from_millis(1000), "waited for the work: {:?}", begun.elapsed());
        // The thread runs on past its deadline, and counts until it ends.
        assert_eq!(RUNNING.load(Ordering::SeqCst), 1);
        wait_for_none(&RUNNING);
    }

    #[test]
    fn no_more_work_starts_while_the_most_is_unanswered() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let (release, held) = mpsc::channel::<()>();
        // One that never answers (until released) takes the only place.
        let first = bounded(&RUNNING, 1, Duration::from_millis(50), move || {
            let _ = held.recv();
        });
        assert_eq!(first, None);
        // The next is refused at once, and its work does not start.
        let begun = Instant::now();
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let next = bounded(&RUNNING, 1, Duration::from_secs(10), move || flag.store(true, Ordering::SeqCst));
        assert_eq!(next, None);
        assert!(begun.elapsed() < Duration::from_millis(500), "{:?}", begun.elapsed());
        assert!(!started.load(Ordering::SeqCst));
        // Once the first ends, the place is free again.
        drop(release);
        wait_for_none(&RUNNING);
        assert_eq!(bounded(&RUNNING, 1, Duration::from_secs(10), || "answered"), Some("answered"));
    }

    #[test]
    fn work_that_panics_counts_as_failed_and_leaves_no_count() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let got = bounded(&RUNNING, 3, Duration::from_secs(10), || -> &'static str { panic!("a provider crashed") });
        assert_eq!(got, None);
        wait_for_none(&RUNNING);
    }

    /// An app that hangs while it is asked what the element can do, and
    /// comes back after the deadline: nothing is pressed then.
    #[test]
    fn an_action_given_up_on_before_it_began_never_happens() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let (answer, hangs) = mpsc::channel::<()>();
        let (claim, pressed) = (Claim::default(), Arc::new(AtomicBool::new(false)));
        let (theirs, press) = (claim.clone(), pressed.clone());
        let done = bounded(&RUNNING, 1, Duration::from_millis(50), move || {
            let _ = hangs.recv();
            if theirs.begin() {
                press.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(done, None);
        assert!(claim.give_up(), "it had not begun");
        drop(answer);
        wait_for_none(&RUNNING);
        assert!(!pressed.load(Ordering::SeqCst));
        // One that had begun may or may not take effect.
        let claim = Claim::default();
        assert!(claim.clone().begin());
        assert!(!claim.give_up());
    }
}
