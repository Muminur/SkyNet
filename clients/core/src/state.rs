//! `client.state`: when the app in front and the focus are looked at, and what
//! the brain was told last. Pure (the session does the asking and the
//! sending); what may be told of another app is decided in [`crate::privacy`].
//!
//! Looked at with every request, twice after commands and once a second while
//! the brain plans; never while nothing runs. Told when it changed, and once
//! more after the last command. A command may move the focus late (a button
//! opens a dialog), so what has it is told only 1.2 s after one; but a text
//! field that has it a moment after a click or typed text is told at once.
//! Nobody looks once nothing runs, so a focus told then is taken back soon:
//! the person may have moved it since.

use std::time::{Duration, Instant};

use crate::backend::Focused;
use crate::lines;
use crate::lines::key_name;
use crate::privacy::TargetBinding;
use crate::protocol::{AxFocus, ClientState};

/// After a command the app has this long to move its focus before the first
/// look; the second is late enough for the brain to trust it.
const SOON: Duration = Duration::from_millis(120);
const LATER: Duration = Duration::from_millis(1350);
/// While the brain plans.
const EVERY: Duration = Duration::from_secs(1);
/// After a request: the app the person worked in may only just get the front back.
const AFTER_REQUEST: Duration = Duration::from_millis(400);
/// How often a focus read in progress is asked for its answer.
const POLL: Duration = Duration::from_millis(20);
/// An answer that comes later than this says nothing of now.
const READ_MOST: Duration = Duration::from_millis(1500);
/// After a command that may move the focus it is not read for this long: an
/// app may still be about to move it.
const SETTLE: Duration = Duration::from_millis(1200);
/// A click into a field, or text in it, needs no longer.
const QUICK: Duration = Duration::from_millis(250);
/// How long a focus counts that is not looked at again.
const FRESH: Duration = Duration::from_millis(2500);
/// The most a request waits for the focus once its frame is out.
pub(crate) const REQUEST_WAIT: Duration = Duration::from_millis(150);

/// A focus read in progress.
struct Read {
    /// The last command run when it began.
    after: Option<String>,
    /// Tell the state also when nothing changed.
    tell: bool,
    /// The backend was asked; else the focus is unknown.
    asked: bool,
    begun: Instant,
}

#[derive(Default)]
pub(crate) struct StateLane {
    /// The brain takes what this client sends, and the backend can tell.
    pub on: bool,
    /// It has the client check a focus it counts on (`WireCommand::expect_focus`).
    checks: bool,
    /// The element told last, and the number in its `AxFocus::id`.
    element: Option<(u64, Focused)>,
    told: Option<ClientState>,
    looked: Option<Instant>,
    soon: Option<Instant>,
    later: Option<Instant>,
    read: Option<Read>,
    last_cmd: Option<String>,
    /// Until then a command may still move the focus.
    settled: Option<Instant>,
    /// From then on a text field that has it counts nevertheless.
    quick: Option<Instant>,
    pub front: Option<String>,
    focus: Option<AxFocus>,
    /// When `focus` counts no more.
    stale: Option<Instant>,
    /// The app `open` brought up last, the app in front before it, and when.
    opened: Option<(String, Option<TargetBinding>, Instant)>,
}

impl StateLane {
    /// A session begins: nothing was told yet.
    pub fn begin(&mut self, on: bool, checks: bool) {
        *self = StateLane { on, checks, ..StateLane::default() };
    }

    /// `focus` as it is told, `read` being what it was made from: with an id,
    /// which stays the same for as long as the element does. None for a brain
    /// that would count on it unchecked, but for a password field.
    pub fn tellable(&mut self, read: &Focused, focus: AxFocus) -> Option<AxFocus> {
        if focus.role == AxFocus::PASSWORD {
            return Some(focus);
        }
        if !self.checks {
            return None;
        }
        let n = match &self.element {
            Some((n, last)) if last.same(read) => *n,
            Some((n, _)) => n + 1,
            None => 1,
        };
        self.element = Some((n, read.clone()));
        Some(AxFocus { id: Some(format!("f_{n}")), ..focus })
    }

    /// The element told as `id`, while that still counts.
    pub fn expected(&self, id: &str) -> Option<Focused> {
        let told = self.focus.as_ref()?.id.as_deref() == Some(id);
        self.element.as_ref().filter(|_| told).map(|(_, f)| f.clone())
    }

    /// The command `id` ran. When it may have moved the focus, what had it
    /// before counts no more, nor does a read begun before it, whose answer
    /// may come long after.
    pub fn ran(&mut self, id: &str, line: &str) {
        let now = Instant::now();
        self.last_cmd = Some(id.to_string());
        let mut soon = SOON;
        if !leaves_focus(line) {
            (self.focus, self.read) = (None, None);
            self.settled = Some(now + SETTLE);
            self.quick = enters_field(line).then_some(now + QUICK);
            if self.quick.is_some() {
                soon = QUICK;
            }
        }
        (self.soon, self.later) = (Some(now + soon), Some(now + LATER));
    }

    /// Whether `focus`, just read, is where the last command left it.
    pub fn at_rest(&self, focus: &AxFocus) -> bool {
        let early = self.read.as_ref().zip(self.settled).is_some_and(|(r, t)| r.begun < t);
        !early || matches!(focus.role.as_str(), AxFocus::PASSWORD | "field" | "combobox" | "document" | "terminal")
    }

    /// `open` launched or brought up `name` while `before` was in front, which
    /// from now on is not told to be.
    pub fn opened(&mut self, name: &str, before: Option<TargetBinding>) {
        self.opened = Some((name.to_string(), before, Instant::now()));
        self.front = None;
    }

    /// The person asked for something.
    pub fn requested(&mut self) {
        self.opened = None;
        self.soon = Some(Instant::now() + AFTER_REQUEST);
    }

    /// What the brain may take the app in front for. One that came to the
    /// front since `open "Rechner"` under a name of its own ("Calculator") is
    /// most likely the app opened: not told, or the brain would hold that
    /// "Rechner" is not in front. Nor is the app from before it told while
    /// the one opened may still be on its way.
    pub fn front_name(&self, name: String, owner: TargetBinding) -> Option<String> {
        let unsure = self.opened.as_ref().is_some_and(|(opened, before, at)| {
            !alike(opened, &name) && (*before != Some(owner) || at.elapsed() < LATER)
        });
        (!unsure).then_some(name)
    }

    /// Whether a look is due now; `works`: the brain plans or a line waits.
    pub fn due(&self, works: bool) -> bool {
        self.read.is_none() && self.next(works).is_some_and(|t| t <= Instant::now())
    }

    fn next(&self, works: bool) -> Option<Instant> {
        let every = works.then(|| self.looked.map_or_else(Instant::now, |t| t + EVERY));
        [self.soon, self.later, every].into_iter().flatten().min()
    }

    /// How long nothing is to be done here; None: until something happens.
    pub fn wait(&self, works: bool) -> Option<Duration> {
        if !self.on {
            return None;
        }
        if self.read.is_some() {
            return Some(POLL);
        }
        let next = self.next(works).into_iter().chain(self.stale).min();
        next.map(|t| t.saturating_duration_since(Instant::now()))
    }

    /// A look begins, and a read still going on is forgotten. Whether the
    /// state is told also when nothing changed.
    pub fn look(&mut self, request: bool) -> bool {
        let now = Instant::now();
        self.read = None;
        if request {
            (self.focus, self.stale) = (None, None);
        }
        let last = self.later.is_some_and(|t| t <= now);
        self.soon = self.soon.filter(|t| *t > now);
        self.later = self.later.filter(|t| *t > now);
        self.looked = Some(now);
        request || last
    }

    /// Whether the last command may still move the focus, so that it is not looked at.
    pub fn settling(&self) -> bool {
        self.quick.or(self.settled).is_some_and(|t| Instant::now() < t)
    }

    pub fn reads(&mut self, tell: bool, asked: bool) {
        self.read = Some(Read { after: self.last_cmd.clone(), tell, asked, begun: Instant::now() });
    }

    pub fn reading(&self) -> bool {
        self.read.is_some()
    }

    /// The backend was not asked, or what it says now comes too late.
    pub fn unread(&self) -> bool {
        self.read.as_ref().is_none_or(|r| !r.asked || r.begun.elapsed() >= READ_MOST)
    }

    /// The command the read came after.
    pub fn after(&self) -> Option<String> {
        self.read.as_ref().and_then(|r| r.after.clone())
    }

    /// The read came to `focus`. Whether to tell the state anyway.
    pub fn read_over(&mut self, focus: Option<AxFocus>) -> bool {
        let read = self.read.take();
        self.stale = read.as_ref().filter(|_| focus.is_some()).map(|r| r.begun + FRESH);
        self.focus = focus;
        read.is_some_and(|r| r.tell)
    }

    pub fn focus(&self) -> Option<AxFocus> {
        self.focus.clone()
    }

    /// Forgets a focus that was not looked at for too long; true: just now.
    pub fn expire(&mut self) -> bool {
        let over = self.stale.is_some_and(|t| t <= Instant::now());
        if over {
            (self.focus, self.stale) = (None, None);
        }
        over
    }

    /// Whether the brain was told of these keys as held, and of no app in
    /// front that an `open` may have replaced.
    pub fn told_held(&self, held: &[String]) -> bool {
        self.told
            .as_ref()
            .map_or(held.is_empty(), |t| t.held == held && (self.front.is_some() || t.frontmost_app.is_none()))
    }

    /// `state` is sent now, unless it is what was told last (`tell`: anyway).
    pub fn tells(&mut self, state: &ClientState, tell: bool) -> bool {
        if !tell && self.told.as_ref() == Some(state) {
            return false;
        }
        self.told = Some(state.clone());
        true
    }
}

/// A line after which the focus is where it was: what the brain's
/// `moves_focus` says no to. Any line this does not know may move it.
fn leaves_focus(line: &str) -> bool {
    let mut words = line.split_whitespace();
    match words.next() {
        Some("move" | "scroll" | "copy") => true,
        Some("press" | "hold" | "release") => {
            let mut keys = words.flat_map(|w| w.split('+')).peekable();
            let modifier = |k: &str| matches!(key_name(k).as_str(), "shift" | "control" | "option" | "cmd" | "fn");
            keys.peek().is_some() && keys.all(modifier)
        }
        _ => lines::parse(line).is_ok_and(|l| !l.posts_input()) || crate::draw::verb_of(line).is_some(),
    }
}

/// A click, or text without a Tab or line break: what it leaves the focus in
/// is most likely the field meant. (Not Return, nor pressing an element.)
fn enters_field(line: &str) -> bool {
    match line.split_whitespace().next() {
        Some("click" | "double" | "focus") => true,
        Some("type") => !["\\n", "\\r", "\\t"].iter().any(|k| line.contains(k)) && !line.contains(char::is_control),
        _ => false,
    }
}

/// The brain's own comparison of the app asked for with the app in front
/// ("Chrome" is "Google Chrome").
fn alike(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim().to_lowercase(), b.trim().to_lowercase());
    !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: TargetBinding = TargetBinding { pid: 1, start_time: 1 };
    const B: TargetBinding = TargetBinding { pid: 2, start_time: 2 };

    #[test]
    fn nothing_is_looked_at_while_nothing_runs() {
        let mut s = StateLane::default();
        s.begin(true, true);
        assert_eq!((s.wait(false), s.due(false)), (None, false));
        assert!(s.due(true), "the brain plans: at once");
        assert!(!s.look(false));
        assert!(!s.due(true) && s.wait(true).unwrap() > Duration::from_millis(500), "then once a second");
        assert_eq!(s.wait(false), None);
        // After a command: soon, and once more for the brain to trust it.
        s.ran("c_1", "press return");
        assert!(s.settling(), "the focus is not read yet");
        assert!(!s.due(false) && s.wait(false).unwrap() <= SOON);
        std::thread::sleep(SOON);
        assert!(s.due(false) && !s.look(false));
        assert!(s.wait(false).unwrap() > LATER / 2);
        // A read in progress is asked for its answer, and no other begins.
        s.reads(true, true);
        assert_eq!((s.wait(false), s.due(true)), (Some(POLL), false));
        assert_eq!((s.after().as_deref(), s.unread()), (Some("c_1"), false));
        assert!(s.read_over(None));
        // One begun before a command says nothing of the time after it, but
        // for one that leaves the focus where it is.
        s.reads(false, true);
        s.ran("c_2", "scroll 1 2 0 360");
        assert!(s.reading());
        s.ran("c_3", "press tab");
        assert!(!s.reading());
        s.begin(false, false);
        assert_eq!(s.wait(true), None, "a brain that does not take it");
    }

    #[test]
    fn a_focus_counts_only_while_it_is_looked_at() {
        let mut s = StateLane::default();
        s.begin(true, true);
        let field = || Some(AxFocus { role: "field".into(), title: "Name".into(), after_cmd: None, id: Some("f_1".into()) });
        s.reads(false, true);
        assert!(!s.read_over(field()));
        assert!(!s.expire() && s.focus() == field());
        assert!(s.wait(false).is_some_and(|t| t <= FRESH), "somebody has to take it back");
        s.stale = Some(Instant::now());
        assert!(s.expire() && s.focus().is_none() && !s.expire());
        assert_eq!(s.expected("f_1"), None);
        assert_eq!(s.wait(false), None);
        // An answer that is late, or was never asked for, is none.
        s.reads(false, false);
        assert!(s.unread());
        s.reads(false, true);
        s.read.as_mut().unwrap().begun -= READ_MOST;
        assert!(s.unread());
    }

    #[test]
    fn a_text_field_counts_a_moment_after_a_click_and_a_button_only_later() {
        let focus = |role: &str| AxFocus { role: role.into(), title: "x".into(), after_cmd: None, id: None };
        let mut s = StateLane::default();
        s.begin(true, true);
        for (line, field) in [("click 1 2", true), ("type \"a b\"", true), ("type \"a\\n\"", false), ("press return", false)] {
            s.ran("c_1", line);
            assert!(s.settling(), "{line}");
            s.quick = s.quick.map(|t| t - QUICK);
            assert_eq!(s.settling(), !field, "{line}");
            s.reads(false, true);
            assert_eq!((s.at_rest(&focus("field")), s.at_rest(&focus("button"))), (true, false), "{line}");
            s.settled = Some(Instant::now());
            s.reads(false, true);
            assert!(!s.settling() || s.quick.is_some(), "{line}");
            assert!(s.at_rest(&focus("button")), "{line}: it had its time");
        }
    }

    #[test]
    fn only_lines_that_may_move_the_focus_make_it_unknown() {
        for line in ["say \"Submitting\"", "note \"x\"", "inspect 1 2 3 4", "wait 100", "move 1 2", "scroll 1 2 0 3", "hold shift", "release ctrl"] {
            assert!(leaves_focus(line), "{line}");
        }
        for line in ["press return", "press tab", "press shift+tab", "type \"a\"", "click 1 2", "press #3", "type #3 \"a\"", "open \"X\"", "hold mouse", "hold return", "release all", "press", "gibberish"] {
            assert!(!leaves_focus(line), "{line}");
        }
    }

    #[test]
    fn an_element_keeps_its_id_and_another_never_gets_it() {
        let read = |id: &str| Focused::Element {
            role: "field".into(),
            name: "Name".into(),
            owner: A,
            rect: [0.0; 4],
            id: id.into(),
        };
        let wire = || AxFocus { role: "field".into(), title: "Name".into(), after_cmd: None, id: None };
        let mut s = StateLane::default();
        s.begin(true, true);
        let mut ids = vec![];
        for id in ["a", "a", "b", "a"] {
            let told = s.tellable(&read(id), wire());
            ids.push(told.as_ref().unwrap().id.clone().unwrap());
            s.read_over(told);
        }
        assert_eq!(ids, ["f_1", "f_1", "f_2", "f_3"]);
        assert!(s.expected("f_3").is_some_and(|f| f.same(&read("a"))));
        assert_eq!((s.expected("f_2"), s.expected("")), (None, None), "only the one told last");
        assert!(!read("").same(&read("")), "nothing to tell it by");
        // A brain that would not have it checked hears of a password field only.
        s.begin(true, false);
        assert_eq!(s.tellable(&read("a"), wire()), None);
        assert!(s.tellable(&Focused::Password { owner: A }, AxFocus { role: AxFocus::PASSWORD.into(), ..wire() }).is_some());
    }

    #[test]
    fn the_app_opened_under_another_name_is_not_told_as_another_app() {
        let mut s = StateLane::default();
        let front = |s: &StateLane, name: &str, owner| s.front_name(name.into(), owner);
        assert_eq!(front(&s, "Editor", A).as_deref(), Some("Editor"));
        s.opened("Rechner", Some(A));
        assert_eq!(front(&s, "Editor", A), None, "it may still come");
        s.opened.as_mut().unwrap().2 -= LATER;
        assert_eq!(front(&s, "Editor", A).as_deref(), Some("Editor"), "what was in front still is: it did not open");
        assert_eq!(front(&s, "Calculator", B), None);
        s.opened("Chrome", Some(A));
        assert_eq!(front(&s, "Google Chrome", B).as_deref(), Some("Google Chrome"));
        s.opened("Rechner", None);
        s.requested();
        assert_eq!(front(&s, "Calculator", B).as_deref(), Some("Calculator"), "a new request");
    }
}
