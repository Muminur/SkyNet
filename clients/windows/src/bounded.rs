//! Work that may never come back (a call into another app through UI
//! Automation, whose own timeouts do not bound it), on a thread of its own
//! with a deadline and a way to stop waiting. Pure; the calls are in
//! `win::input` and `win::ax`.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

/// How often a wait looks whether it was cancelled.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// The threads that work on each app, by its process id: at most `most` in
/// one app, those nobody waits for any more included. An app that hangs uses
/// up its own only.
pub struct Slots {
    most: usize,
    running: Mutex<Vec<(u32, usize)>>,
}

impl Slots {
    pub const fn new(most: usize) -> Slots {
        Slots { most, running: Mutex::new(Vec::new()) }
    }

    fn running(&self) -> MutexGuard<'_, Vec<(u32, usize)>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn take(&'static self, app: u32) -> Option<Running> {
        let mut running = self.running();
        match running.iter_mut().find(|(a, _)| *a == app) {
            Some((_, n)) if *n >= self.most => return None,
            Some((_, n)) => *n += 1,
            None => running.push((app, 1)),
        }
        Some(Running { slots: self, app })
    }
}

/// Counts one running thread; the count goes back when the thread ends,
/// however it does.
struct Running {
    slots: &'static Slots,
    app: u32,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = self.slots.running();
        if let Some(i) = running.iter().position(|(a, _)| *a == self.app) {
            running[i].1 -= 1;
            if running[i].1 == 0 {
                running.swap_remove(i);
            }
        }
    }
}

/// Why there is no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unanswered {
    /// `cancelled` said so before it came.
    Cancelled,
    /// It did not come in time, or cannot come.
    Failed,
}

/// `work` on a thread of its own, waited for at most `deadline`: its result,
/// or `Failed` when it does not come in time, when it ends without one (a
/// panic), when the thread cannot be started, and at once when as many
/// threads as `slots` allows work on `app` already. `Cancelled` within
/// [`CANCEL_POLL`] or so once `cancelled` says so (nothing is started when
/// it does from the start). A thread nobody waits for any more runs on until
/// the call it is in returns.
pub fn bounded<T: Send + 'static>(
    slots: &'static Slots,
    app: u32,
    deadline: Duration,
    cancelled: &dyn Fn() -> bool,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Unanswered> {
    if cancelled() {
        return Err(Unanswered::Cancelled);
    }
    let Later { rx, end } = later(slots, app, deadline, work);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(CANCEL_POLL)) {
            Ok(answer) => return Ok(answer),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Unanswered::Failed),
            Err(mpsc::RecvTimeoutError::Timeout) if cancelled() => return Err(Unanswered::Cancelled),
            Err(mpsc::RecvTimeoutError::Timeout) if left <= CANCEL_POLL => return Err(Unanswered::Failed),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The answer of [`later`], on its way.
pub struct Later<T> {
    rx: mpsc::Receiver<T>,
    end: Instant,
}

impl<T> Later<T> {
    /// The answer, `Failed` as for [`bounded`], or None: not yet.
    pub fn answer(&self) -> Option<Result<T, Unanswered>> {
        match self.rx.try_recv() {
            Ok(answer) => Some(Ok(answer)),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(Unanswered::Failed)),
            Err(mpsc::TryRecvError::Empty) => (Instant::now() >= self.end).then_some(Err(Unanswered::Failed)),
        }
    }
}

/// [`bounded`] for a caller that does not wait but asks now and then. Nobody
/// has to: dropped, the answer goes nowhere.
pub fn later<T: Send + 'static>(
    slots: &'static Slots,
    app: u32,
    deadline: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Later<T> {
    let (tx, rx) = mpsc::channel();
    if let Some(count) = slots.take(app) {
        // Not started: `tx` goes with the closure, and that is the answer.
        let _ = std::thread::Builder::new().name("skynet-uia".into()).spawn(move || {
            let answer = work();
            drop(count); // first: whoever has the answer may ask this app again at once
            let _ = tx.send(answer);
        });
    }
    Later { rx, end: Instant::now() + deadline }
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
    /// The caller, when it stops waiting: true when the action had not begun, so
    /// it never will; false when it may or may not take effect.
    pub fn give_up(&self) -> bool {
        self.take(2)
    }
}

/// Something an action on a bounded thread holds while it runs, and its caller
/// ends when it stops waiting: the call the thread is in may take long to
/// return, or never. Dropped once, by whoever is first; after the end nothing
/// is taken any more.
pub struct DuringCall<T>(Arc<Mutex<Holding<T>>>);

enum Holding<T> {
    NotYet,
    Now(T),
    Over,
}

impl<T> Default for DuringCall<T> {
    fn default() -> Self {
        DuringCall(Arc::new(Mutex::new(Holding::NotYet)))
    }
}

impl<T> Clone for DuringCall<T> {
    fn clone(&self) -> Self {
        DuringCall(self.0.clone())
    }
}

impl<T> DuringCall<T> {
    fn state(&self) -> MutexGuard<'_, Holding<T>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// The thread, right before the action.
    pub fn hold(&self, take: impl FnOnce() -> T) {
        let mut state = self.state();
        if matches!(*state, Holding::NotYet) {
            *state = Holding::Now(take());
        }
    }
    /// What `ask` says of it, while it is held.
    pub fn ask<A>(&self, ask: impl FnOnce(&T) -> A) -> Option<A> {
        match &*self.state() {
            Holding::Now(held) => Some(ask(held)),
            _ => None,
        }
    }
    pub fn end(&self) {
        *self.state() = Holding::Over;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts how often it was let go of.
    struct Lock(Arc<AtomicU8>);

    impl Drop for Lock {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn what_a_call_that_never_returns_holds_ends_with_the_wait_for_it() {
        static SLOTS: Slots = Slots::new(2);
        let gone = Arc::new(AtomicU8::new(0));
        let count = || gone.load(Ordering::SeqCst);
        let (release, wait) = mpsc::channel::<()>();
        let (held, lock) = (DuringCall::default(), gone.clone());
        let theirs = held.clone();
        let out = bounded(&SLOTS, APP, Duration::from_millis(200), &never, move || {
            theirs.hold(|| Lock(lock));
            let _ = wait.recv(); // the app does not answer
            theirs.end();
        });
        assert_eq!((out, count()), (Err(Unanswered::Failed), 0), "held while it is waited for");
        held.end();
        assert_eq!(count(), 1, "the call has not returned");
        release.send(()).unwrap();
        wait_for_none(&SLOTS);
        assert_eq!(count(), 1, "let go of once");
    }

    #[test]
    fn what_a_call_holds_ends_when_it_panics_and_is_not_taken_after_the_end() {
        static SLOTS: Slots = Slots::new(2);
        let gone = Arc::new(AtomicU8::new(0));
        let (held, lock) = (DuringCall::default(), gone.clone());
        let theirs = held.clone();
        let out = bounded::<()>(&SLOTS, OTHER, Duration::from_secs(10), &never, move || {
            theirs.hold(|| Lock(lock));
            panic!("expected by this test");
        });
        assert_eq!(out, Err(Unanswered::Failed));
        held.end();
        assert_eq!(gone.load(Ordering::SeqCst), 1);
        // Given up on before it began: it takes nothing any more.
        held.hold(|| panic!("taken after the end"));
        assert_eq!(held.ask(|_| ()), None);
    }
    use std::sync::atomic::AtomicBool;

    const APP: u32 = 1;
    const OTHER: u32 = 2;

    fn never() -> bool {
        false
    }

    fn wait_for_none(slots: &Slots) {
        let end = Instant::now() + Duration::from_secs(10);
        while !slots.running().is_empty() {
            assert!(Instant::now() < end, "the count never went back");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn an_answer_asked_for_now_and_then_holds_nothing_up() {
        static SLOTS: Slots = Slots::new(1);
        let (go, wait) = mpsc::channel::<()>();
        let start = Instant::now();
        let slow = later(&SLOTS, APP, Duration::from_secs(10), move || wait.recv().is_ok());
        assert_eq!(slow.answer(), None);
        // That app has its one thread; another app's goes on.
        assert_eq!(later(&SLOTS, APP, Duration::from_secs(10), || 1).answer(), Some(Err(Unanswered::Failed)));
        let quick = later(&SLOTS, OTHER, Duration::from_secs(10), || 2);
        go.send(()).unwrap();
        let until = |l: &dyn Fn() -> bool| while !l() { std::thread::sleep(Duration::from_millis(2)) };
        until(&|| slow.answer() == Some(Ok(true)));
        until(&|| quick.answer() == Some(Ok(2)));
        assert!(start.elapsed() < Duration::from_secs(5));
        wait_for_none(&SLOTS);
        // Past its deadline it counts as failed, and the thread still as running.
        let (go, wait) = mpsc::channel::<()>();
        let late = later(&SLOTS, APP, Duration::ZERO, move || wait.recv().is_ok());
        assert_eq!(late.answer(), Some(Err(Unanswered::Failed)));
        assert_eq!(SLOTS.running().len(), 1);
        drop(go);
        wait_for_none(&SLOTS);
    }

    /// Whoever has an answer can ask the same app the next thing at once.
    #[test]
    fn an_answer_gives_its_place_back_before_it_is_told() {
        static SLOTS: Slots = Slots::new(1);
        let refused = (0..5000).filter(|_| bounded(&SLOTS, APP, Duration::from_secs(10), &never, || 1) != Ok(1)).count();
        assert_eq!(refused, 0, "of 5000 questions one after the other");
    }

    #[test]
    fn work_that_answers_in_time_is_taken_and_work_that_does_not_counts_as_failed() {
        static SLOTS: Slots = Slots::new(3);
        assert_eq!(bounded(&SLOTS, APP, Duration::from_secs(10), &never, || 7), Ok(7));
        // Slow: failed after the deadline, not when the work ends.
        let begun = Instant::now();
        let (release, held) = mpsc::channel::<()>();
        let slow = bounded(&SLOTS, APP, Duration::from_millis(100), &never, move || {
            let _ = held.recv_timeout(Duration::from_secs(10));
            7
        });
        assert_eq!(slow, Err(Unanswered::Failed));
        assert!(begun.elapsed() >= Duration::from_millis(100), "gave up early: {:?}", begun.elapsed());
        assert!(begun.elapsed() < Duration::from_secs(5), "waited for the work: {:?}", begun.elapsed());
        // The thread runs on past its deadline, and counts until it ends.
        assert_eq!(*SLOTS.running(), [(APP, 1)]);
        drop(release);
        wait_for_none(&SLOTS);
    }

    #[test]
    fn a_wait_that_is_cancelled_ends_at_once_and_its_thread_counts_until_it_ends() {
        static SLOTS: Slots = Slots::new(3);
        let (release, held) = mpsc::channel::<()>();
        let begun = Instant::now();
        let cancelled = || begun.elapsed() >= Duration::from_millis(100);
        let got = bounded(&SLOTS, APP, Duration::from_secs(10), &cancelled, move || {
            let _ = held.recv();
        });
        assert_eq!(got, Err(Unanswered::Cancelled));
        assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
        assert_eq!(*SLOTS.running(), [(APP, 1)]);
        drop(release);
        wait_for_none(&SLOTS);
        // Cancelled from the start: the work never begins.
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let got = bounded(&SLOTS, APP, Duration::from_secs(10), &|| true, move || flag.store(true, Ordering::SeqCst));
        assert_eq!(got, Err(Unanswered::Cancelled));
        assert!(SLOTS.running().is_empty() && !started.load(Ordering::SeqCst));
    }

    #[test]
    fn no_more_work_starts_in_an_app_while_the_most_is_unanswered_and_other_apps_go_on() {
        static SLOTS: Slots = Slots::new(1);
        let (release, held) = mpsc::channel::<()>();
        // One that never answers (until released) takes the app's only place.
        let first = bounded(&SLOTS, APP, Duration::from_millis(50), &never, move || {
            let _ = held.recv();
        });
        assert_eq!(first, Err(Unanswered::Failed));
        // The next in it is refused at once, and its work does not start.
        let begun = Instant::now();
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let next =
            bounded(&SLOTS, APP, Duration::from_secs(10), &never, move || flag.store(true, Ordering::SeqCst));
        assert_eq!(next, Err(Unanswered::Failed));
        assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
        assert!(!started.load(Ordering::SeqCst));
        // Another app is asked as ever.
        assert_eq!(bounded(&SLOTS, OTHER, Duration::from_secs(10), &never, || "answered"), Ok("answered"));
        // Once the first ends, the place is free again.
        drop(release);
        wait_for_none(&SLOTS);
        assert_eq!(bounded(&SLOTS, APP, Duration::from_secs(10), &never, || "answered"), Ok("answered"));
    }

    #[test]
    fn work_that_panics_counts_as_failed_and_leaves_no_count() {
        static SLOTS: Slots = Slots::new(3);
        let got =
            bounded(&SLOTS, APP, Duration::from_secs(10), &never, || -> &'static str { panic!("a provider crashed") });
        assert_eq!(got, Err(Unanswered::Failed));
        wait_for_none(&SLOTS);
    }

    /// An app that hangs while it is asked what the element can do, and
    /// comes back after the deadline: nothing is pressed then.
    #[test]
    fn an_action_given_up_on_before_it_began_never_happens() {
        static SLOTS: Slots = Slots::new(1);
        let (answer, hangs) = mpsc::channel::<()>();
        let (claim, pressed) = (Claim::default(), Arc::new(AtomicBool::new(false)));
        let (theirs, press) = (claim.clone(), pressed.clone());
        let done = bounded(&SLOTS, APP, Duration::from_millis(50), &never, move || {
            let _ = hangs.recv();
            if theirs.begin() {
                press.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(done, Err(Unanswered::Failed));
        assert!(claim.give_up(), "it had not begun");
        drop(answer);
        wait_for_none(&SLOTS);
        assert!(!pressed.load(Ordering::SeqCst));
        // One that had begun may or may not take effect.
        let claim = Claim::default();
        assert!(claim.clone().begin());
        assert!(!claim.give_up());
    }
}
