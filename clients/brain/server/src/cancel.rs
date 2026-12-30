//! A stop reaches a wait that has no cancel argument of its own: a job (a
//! task, an instant command, a Live tool) names its cancel flag for the
//! thread it runs on (`scope`), and the waits underneath (`http.rs`, the
//! Codex CLI, `wsclient.rs`) end as soon as it is set. Without it a silent
//! server would hold a stop up for as long as its own timeout.
//!
//! In the same way a caller that has only so much time in all names it
//! (`deadline`): each wait underneath has its own limit, and many of them one
//! after another, or a peer that sends a byte now and then, would add up to
//! far more.

use std::cell::{Cell, RefCell};
use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often a wait looks at the flag.
const STEP: Duration = Duration::from_millis(20);

/// What a wait ended by the flag says (the job is over: nobody is told).
pub const STOPPED: &str = "stopped";

thread_local! {
    static CURRENT: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Puts back the deadline there was before when it drops.
pub struct Deadline(Option<Instant>);

/// From here until the guard drops, the waits on this thread end `limit` from
/// now at the latest, all of them together. One set further out counts too.
pub fn deadline(limit: Duration) -> Deadline {
    let before = DEADLINE.get();
    let end = Instant::now().checked_add(limit);
    DEADLINE.set(before.into_iter().chain(end).min());
    Deadline(before)
}

impl Drop for Deadline {
    fn drop(&mut self) {
        DEADLINE.set(self.0);
    }
}

/// What is left of this thread's `deadline`, when it has one.
pub fn left() -> Option<Duration> {
    DEADLINE.get().map(|end| end.saturating_duration_since(Instant::now()))
}

/// Whether nobody waits for this thread's work any more: it was stopped, or
/// its time is up.
pub fn over() -> bool {
    is_set(&current()) || left().is_some_and(|l| l.is_zero())
}

/// Puts back what was there before when it drops.
pub struct Scope(Option<Arc<AtomicBool>>);

/// From here until the guard drops, waits on this thread end when `flag` is set.
pub fn scope(flag: Arc<AtomicBool>) -> Scope {
    Scope(CURRENT.with(|c| c.replace(Some(flag))))
}

impl Drop for Scope {
    fn drop(&mut self) {
        let before = self.0.take();
        CURRENT.with(|c| *c.borrow_mut() = before);
    }
}

/// This thread's flag, when it runs in a `scope`.
pub fn current() -> Option<Arc<AtomicBool>> {
    CURRENT.with(|c| c.borrow().clone())
}

pub fn is_set(flag: &Option<Arc<AtomicBool>>) -> bool {
    flag.as_ref().is_some_and(|f| f.load(Ordering::SeqCst))
}

/// `f` in the scope of a flag that is set once the peer of `stream` hangs up:
/// what `f` waits for, nobody waits for any more.
pub fn while_there<T>(stream: &TcpStream, f: impl FnOnce() -> T) -> T {
    let (gone, over) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    if let Ok(peer) = stream.try_clone() {
        let (gone, over) = (gone.clone(), over.clone());
        // Without this thread the wait is only as long as it was asked to be.
        let _ = std::thread::Builder::new().name("skynet-peer".into()).spawn(move || {
            let _ = peer.set_read_timeout(Some(Duration::from_millis(100)));
            while !over.load(Ordering::SeqCst) {
                match peer.peek(&mut [0]) {
                    Ok(0) => break,
                    Ok(_) => std::thread::sleep(Duration::from_millis(100)), // it says more: it is there
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                    Err(_) => break,
                }
            }
            gone.store(true, Ordering::SeqCst);
        });
    }
    let done = {
        let _scope = scope(gone);
        f()
    };
    over.store(true, Ordering::SeqCst);
    done
}

/// `rx.recv_timeout(wait)` that a stop ends early (`Ok(None)` when it did),
/// and this thread's `deadline` too (a timeout).
pub fn recv<T>(rx: &Receiver<T>, wait: Duration, flag: &Option<Arc<AtomicBool>>) -> Result<Option<T>, RecvTimeoutError> {
    let start = Instant::now();
    let wait = left().map_or(wait, |l| l.min(wait));
    loop {
        if is_set(flag) {
            return Ok(None);
        }
        // Even when something is there: a sender that never pauses would be
        // heard for ever.
        if self::left().is_some_and(|l| l.is_zero()) {
            return Err(RecvTimeoutError::Timeout);
        }
        let left = wait.saturating_sub(start.elapsed());
        match rx.recv_timeout(if flag.is_some() { left.min(STEP) } else { left }) {
            Ok(v) => return Ok(Some(v)),
            Err(RecvTimeoutError::Timeout) if start.elapsed() < wait => {}
            Err(e) => return Err(e),
        }
    }
}

/// Wait at most `limit` for a thread to end; one that has not is left to end
/// by itself. False when it was left.
pub fn join_within<T>(h: JoinHandle<T>, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while !h.is_finished() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = h.join();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_ends_a_wait_only_in_its_scope() {
        let flag = Arc::new(AtomicBool::new(true));
        let (_tx, rx) = std::sync::mpsc::channel::<u8>();
        assert!(current().is_none());
        {
            let _s = scope(flag);
            assert_eq!(recv(&rx, Duration::from_secs(60), &current()), Ok(None));
        }
        assert!(current().is_none(), "what was there before");
        assert_eq!(recv(&rx, Duration::from_millis(30), &current()), Err(RecvTimeoutError::Timeout));
    }

    #[test]
    fn a_deadline_is_for_all_the_waits_under_it_together() {
        let (_tx, rx) = std::sync::mpsc::channel::<u8>();
        assert_eq!(left(), None);
        let start = Instant::now();
        {
            let _d = deadline(Duration::from_millis(100));
            let _longer = deadline(Duration::from_secs(60));
            assert!(!over());
            for flag in [None, Some(Arc::new(AtomicBool::new(false)))] {
                for _ in 0..5 {
                    assert_eq!(recv(&rx, Duration::from_secs(60), &flag), Err(RecvTimeoutError::Timeout));
                }
            }
            assert!(over());
            let (tx, full) = std::sync::mpsc::channel();
            tx.send(1u8).unwrap();
            assert_eq!(recv(&full, Duration::from_secs(60), &None), Err(RecvTimeoutError::Timeout), "not even what is there");
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        assert_eq!(left(), None, "what was there before");
        let _endless = deadline(Duration::MAX);
        assert_eq!(left(), None);
    }

    #[test]
    fn a_thread_that_does_not_end_is_left() {
        let (tx, rx) = std::sync::mpsc::channel::<u8>();
        let h = std::thread::spawn(move || rx.recv());
        assert!(!join_within(h, Duration::from_millis(30)));
        drop(tx);
        assert!(join_within(std::thread::spawn(|| ()), Duration::from_secs(5)));
    }
}
