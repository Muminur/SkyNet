//! The confirm pill (`BuddyModel` confirm on the Mac): the brain asks before
//! sending, deleting, paying or entering credentials; the pill shows what,
//! counts down, and answers no when time runs out. Cancel answers no, Allow
//! answers yes; hovering pauses the countdown. The session thread waits in
//! [`Pill::ask`] while the UI shows it.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use skynet_client_core::safety::StopFlag;

/// The pill waits the shorter of the brain's countdown and Settings; a
/// missing or nonsense value falls back to the 10 s cap (`confirmWait`).
pub fn wait_s(requested: f64, limit: f64) -> f64 {
    let cap = if limit.is_finite() && limit > 0.0 { limit } else { 10.0 };
    let asked = if requested.is_finite() && requested > 0.0 { requested } else { cap };
    asked.min(cap)
}

/// A question must have been on screen this long before Allow counts: a
/// second click on the question before it, or one aimed at a question that
/// just timed out, never says yes to one nobody has read. Cancel always counts.
pub const ALLOW_AFTER: Duration = Duration::from_millis(500);

/// What the UI shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub id: u64,
    pub summary: String,
    pub total_s: f64,
    pub remaining_s: f64,
}

#[derive(Debug)]
struct Pending {
    id: u64,
    summary: String,
    total: f64,
    start: Instant,
    paused: Duration,
    hover_start: Option<Instant>,
    answer: Option<bool>,
}

impl Pending {
    fn remaining(&self, now: Instant) -> f64 {
        let paused = self.paused + self.hover_start.map_or(Duration::ZERO, |h| now - h);
        self.total - (now - self.start).saturating_sub(paused).as_secs_f64()
    }
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
    next: u64,
    /// The question the UI showed last, and since when (`Pill::drawn`).
    drawn: Option<(u64, Instant)>,
    /// What the last "no" was said to (see `Pill::take_refusal`).
    refused: Option<String>,
    /// The pointer is over the pill (`Pill::hover`): the next question
    /// starts paused too, though the pointer never left and came back.
    hovering: bool,
}

/// Shared between the session thread (ask) and the UI (show, answer).
#[derive(Clone, Default)]
pub struct Pill {
    st: Arc<(Mutex<State>, Condvar)>,
    /// The person's Stop, seen by the session's clients at once.
    stop: StopFlag,
}

impl Pill {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ask and wait for the answer; time running out is no. `notify` tells
    /// the UI to show the pill. A no is remembered (`take_refusal`).
    pub fn ask(&self, summary: &str, total_s: f64, notify: impl Fn()) -> bool {
        self.ask_unless(summary, total_s, notify, || false)
    }

    /// [`Pill::ask`]; `stopped` is asked every moment meanwhile (never with
    /// the pill locked), and true answers no (Esc twice).
    pub fn ask_unless(&self, summary: &str, total_s: f64, notify: impl Fn(), stopped: impl FnMut() -> bool) -> bool {
        let approved = self.wait_for_answer(summary, total_s, notify, stopped);
        if !approved {
            self.lock().refused = Some(summary.to_string());
        }
        approved
    }

    /// The words of the step the last no was said to, once: the person
    /// answered no, pressed Stop, or the countdown ran out. A task the brain
    /// then stops without a reason of its own was stopped by that.
    pub fn take_refusal(&self) -> Option<String> {
        self.lock().refused.take()
    }

    fn wait_for_answer(
        &self,
        summary: &str,
        total_s: f64,
        notify: impl Fn(),
        mut stopped: impl FnMut() -> bool,
    ) -> bool {
        let id = {
            let mut st = self.lock();
            st.next += 1;
            let id = st.next;
            let now = Instant::now();
            let hover_start = st.hovering.then_some(now);
            st.pending = Some(Pending {
                id,
                summary: summary.to_string(),
                total: total_s.max(1.0),
                start: now,
                paused: Duration::ZERO,
                hover_start,
                answer: None,
            });
            id
        };
        notify();
        loop {
            let ended = stopped();
            let mut st = self.lock();
            if ended {
                st.pending = None;
                return false;
            }
            let now = Instant::now();
            let Some(p) = st.pending.as_mut().filter(|p| p.id == id) else { return false };
            if let Some(a) = p.answer {
                st.pending = None;
                return a;
            }
            let left = p.remaining(now);
            if left <= 0.0 {
                st.pending = None;
                return false; // time-out means no
            }
            let step = Duration::from_secs_f64(left.min(0.1));
            drop(self.st.1.wait_timeout(st, step));
        }
    }

    /// What to show now, if anything.
    pub fn shown(&self) -> Option<Shown> {
        let st = self.lock();
        let p = st.pending.as_ref().filter(|p| p.answer.is_none())?;
        Some(Shown {
            id: p.id,
            summary: p.summary.clone(),
            total_s: p.total,
            remaining_s: p.remaining(Instant::now()).max(0.0),
        })
    }

    /// Cancel (no) or Allow (yes) for the pill `id`. The first answer
    /// stands: an Allow never takes back a no (a Stop's, say).
    pub fn answer(&self, id: u64, approved: bool) {
        let mut st = self.lock();
        if let Some(p) = st.pending.as_mut().filter(|p| p.id == id && p.answer.is_none()) {
            p.answer = Some(approved);
        }
        drop(st);
        self.st.1.notify_all();
    }

    /// The UI shows question `id` now (told again and again while it does).
    pub fn drawn(&self, id: u64) {
        let mut st = self.lock();
        if st.drawn.is_none_or(|(d, _)| d != id) {
            st.drawn = Some((id, Instant::now()));
        }
    }

    /// Whether this press on the pill counts: Cancel always; Allow only on
    /// the question that waits now, once it has been shown for `ALLOW_AFTER`.
    pub fn takes(&self, approved: bool) -> bool {
        let st = self.lock();
        let waits = st.pending.as_ref().filter(|p| p.answer.is_none()).map(|p| p.id);
        !approved || st.drawn.is_some_and(|(id, since)| waits == Some(id) && since.elapsed() >= ALLOW_AFTER)
    }

    /// Cancel or Allow, pressed on the pill as it is on screen: the answer to
    /// the question shown there. One that came after it, not shown yet, is
    /// not answered, nor is one shown too short a time to read (`takes`).
    pub fn answer_drawn(&self, approved: bool) {
        if !self.takes(approved) {
            return;
        }
        let drawn = self.lock().drawn;
        if let Some((id, _)) = drawn {
            self.answer(id, approved);
        }
    }

    /// The person's Stop (and Quit): no to anything still waiting, and the
    /// line in progress ends. `Cmd::Stop`, sent after this, does the rest.
    pub fn stop(&self) {
        self.stop.raise();
        self.dismiss();
    }

    pub fn stop_flag(&self) -> &StopFlag {
        &self.stop
    }

    /// The pointer over the pill pauses the countdown. The app tells it where
    /// the pointer really is all the time, and `false` once the pill is
    /// gone: a pause can never outlast the pointer.
    pub fn hover(&self, inside: bool) {
        let mut st = self.lock();
        st.hovering = inside;
        if let Some(p) = st.pending.as_mut() {
            let now = Instant::now();
            match (inside, p.hover_start) {
                (true, None) => p.hover_start = Some(now),
                (false, Some(h)) => {
                    p.paused += now - h;
                    p.hover_start = None;
                }
                _ => {}
            }
        }
    }

    /// A stop answers no to anything still waiting.
    pub fn dismiss(&self) {
        let mut st = self.lock();
        if let Some(p) = st.pending.as_mut() {
            p.answer = Some(false);
        }
        drop(st);
        self.st.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_the_shorter_countdown() {
        assert_eq!(wait_s(30.0, 3.0), 3.0);
        assert_eq!(wait_s(2.0, 3.0), 2.0);
        assert_eq!(wait_s(f64::NAN, 0.0), 10.0);
    }

    #[test]
    fn now_cancel_and_time_out() {
        let pill = Pill::default();
        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Send the email", 5.0, || {}));
        let shown = loop {
            if let Some(s) = pill.shown() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(shown.summary, "Send the email");
        pill.answer(shown.id, true);
        assert!(asked.join().unwrap(), "Allow");

        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Pay", 5.0, || {}));
        while pill.shown().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        pill.dismiss();
        assert!(!asked.join().unwrap(), "a stop answers no");

        let t0 = Instant::now();
        assert!(!pill.ask("Delete", 1.0, || {}), "time-out means no");
        assert!(t0.elapsed() >= Duration::from_millis(950));
        assert!(pill.shown().is_none());
    }

    fn wait_shown(pill: &Pill) -> Shown {
        loop {
            if let Some(s) = pill.shown() {
                return s;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A press on the pill answers the question on screen, never one that
    /// replaced it a moment ago.
    #[test]
    fn now_answers_only_the_question_that_was_shown() {
        let pill = Pill::default();
        let ask = |what: &'static str| {
            let p = pill.clone();
            std::thread::spawn(move || p.ask(what, 1.0, || {}))
        };
        let first = ask("Type hello");
        pill.drawn(wait_shown(&pill).id);
        pill.dismiss();
        assert!(!first.join().unwrap());
        let second = ask("Pay 900 euros");
        let shown = wait_shown(&pill);
        pill.answer_drawn(true); // aimed at the first
        assert!(!second.join().unwrap(), "never seen: time runs out, no");
        assert_eq!(shown.summary, "Pay 900 euros");
        let third = ask("Send");
        pill.drawn(wait_shown(&pill).id);
        std::thread::sleep(ALLOW_AFTER);
        pill.answer_drawn(true);
        assert!(third.join().unwrap());
    }

    /// The second click of a double click on Allow, or a click aimed at a
    /// question that just timed out, lands on the next one as it appears.
    #[test]
    fn now_allow_counts_only_once_the_question_could_be_read() {
        let pill = Pill::default();
        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Pay 900 euros", 5.0, || {}));
        let id = wait_shown(&pill).id;
        pill.drawn(id);
        assert!(!pill.takes(true) && pill.takes(false));
        pill.answer_drawn(true);
        assert!(pill.shown().is_some(), "still asked");
        std::thread::sleep(ALLOW_AFTER);
        pill.drawn(id); // drawn again and again: the time counts from the first
        assert!(pill.takes(true));
        pill.answer_drawn(true);
        assert!(asked.join().unwrap());

        // Cancel is a no at once.
        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Delete", 5.0, || {}));
        pill.drawn(wait_shown(&pill).id);
        pill.answer_drawn(false);
        assert!(!asked.join().unwrap());
        assert!(!pill.takes(true), "nothing is asked any more");
    }

    /// The first answer stands, whichever thread looks at it when.
    #[test]
    fn a_late_allow_never_takes_back_a_no() {
        let pill = Pill::default();
        // The session's thread is not waiting yet: both answers come first.
        let p = pill.clone();
        let both = move || {
            let id = p.shown().unwrap().id;
            p.answer(id, false);
            p.answer(id, true);
        };
        assert!(!pill.ask("Pay", 5.0, both));
    }

    #[test]
    fn a_stop_seen_while_waiting_answers_no_at_once() {
        let pill = Pill::default();
        let (t0, p) = (Instant::now(), pill.clone());
        let mut polls = 0;
        let stopped = || {
            polls += 1;
            let _ = p.shown(); // the pill is not locked here
            polls == 3
        };
        assert!(!pill.ask_unless("Pay", 30.0, || {}, stopped));
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(pill.shown().is_none());
        assert_eq!(pill.take_refusal().as_deref(), Some("Pay"));
    }

    #[test]
    fn a_no_is_remembered_once_for_the_stop_that_follows() {
        let pill = Pill::default();
        assert_eq!(pill.take_refusal(), None);
        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Type “hi” in Notepad", 5.0, || {}));
        let shown = loop {
            if let Some(s) = pill.shown() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        pill.answer(shown.id, true);
        assert!(asked.join().unwrap());
        assert_eq!(pill.take_refusal(), None, "a yes is not a refusal");
        // Cancel (and a Stop, and the countdown running out) answer no.
        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Type “hi” in Notepad", 5.0, || {}));
        let shown = loop {
            if let Some(s) = pill.shown() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        pill.answer(shown.id, false);
        assert!(!asked.join().unwrap());
        assert_eq!(pill.take_refusal().as_deref(), Some("Type “hi” in Notepad"));
        assert_eq!(pill.take_refusal(), None, "told once");
        assert!(!pill.ask("Delete", 1.0, || {}));
        assert_eq!(pill.take_refusal().as_deref(), Some("Delete"), "time-out means no");
    }

    #[test]
    fn hovering_pauses() {
        let pill = Pill::default();
        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Pay", 1.0, || {}));
        while pill.shown().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        pill.hover(true);
        std::thread::sleep(Duration::from_millis(1300));
        let s = pill.shown().expect("still waiting while hovered");
        assert!(s.remaining_s > 0.5);
        pill.answer(s.id, false);
        assert!(!asked.join().unwrap());
    }

    /// Two questions in a row under a resting pointer: the second waits too.
    #[test]
    fn a_second_question_under_the_pointer_starts_paused() {
        let pill = Pill::default();
        pill.hover(true);
        let p = pill.clone();
        let asked = std::thread::spawn(move || p.ask("Pay", 1.0, || {}));
        while pill.shown().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(1300));
        assert!(pill.shown().is_some_and(|s| s.remaining_s > 0.9), "paused from the start");
        // The pointer leaves: it counts down, and running out still means no.
        pill.hover(false);
        assert!(!asked.join().unwrap());
        // Nothing stays paused for the next one.
        assert!(!pill.ask("Delete", 1.0, || {}));
    }
}
