//! Live mode, OS-neutral and tested with fakes: what the session asked the
//! brain for against the brain's live.state (`Link`), the popover's switch
//! (`Switch`), the transcript of the last few turns (`Transcript`) and the
//! Live model the app may start (`provider`). `main.rs` draws them and
//! opens the microphone.

use std::collections::VecDeque;
use std::time::Instant;

use crate::session::Event;

/// The brain's own default Live model.
pub const DEFAULT_PROVIDER: &str = "gemini-live:gemini-4-live";

/// Vendors the app starts Live with (`fake`: offline, for trying it out).
const VENDORS: [&str; 6] = ["gemini-live", "gemini", "openai-realtime", "realtime", "openai", "fake"];

/// `spec` when the app may start it, else the default.
pub fn provider(spec: &str) -> String {
    let spec = spec.trim();
    let vendor = spec.split(':').next().unwrap_or_default().to_ascii_lowercase();
    if VENDORS.contains(&vendor.as_str()) { spec.to_string() } else { DEFAULT_PROVIDER.to_string() }
}

/// The key a Live model needs (its Credential Manager name), or None when it
/// needs none (the offline fake).
/// From the provider table (`providers::key_for`), as the Live key row is.
pub fn key_for(spec: &str) -> Option<&'static str> {
    crate::providers::key_for(&provider(spec)).map(|k| k.env)
}

/// Why Live cannot start with the saved keys, in plain words; None when it can.
pub fn missing_key(spec: &str, has: impl Fn(&str) -> bool) -> Option<String> {
    let key = key_for(spec)?;
    if has(key) {
        return None;
    }
    let who = crate::providers::by_env(key).map_or("its", |k| k.label);
    let a = crate::onboarding::article(who);
    Some(format!(
        "Live needs {a} {who} key (Live model {spec}). Add it under the Live model in Settings > Voice, or pick          another Live model there. Anthropic keys can't run Live."
    ))
}

#[cfg(test)]
mod key_tests {
    use super::*;

    #[test]
    fn live_says_which_key_it_needs() {
        assert_eq!(key_for("gemini-live:gemini-4-live"), Some("GEMINI_API_KEY"));
        assert_eq!(key_for("openai-realtime:gpt-realtime"), Some("OPENAI_API_KEY"));
        assert_eq!(key_for("fake:fixture"), None, "the offline model needs no key");
        let only_anthropic = |k: &str| k == "ANTHROPIC_API_KEY";
        let why = missing_key("gemini-live:gemini-4-live", only_anthropic).unwrap();
        assert!(why.starts_with("Live needs a Gemini key"), "{why}");
        assert!(why.contains("Settings > Voice") && why.contains("Anthropic keys can't run Live"), "{why}");
        assert!(missing_key("gemini-live:gemini-4-live", |k| k == "GEMINI_API_KEY").is_none());
        assert!(missing_key("fake:fixture", only_anthropic).is_none());
        assert!(missing_key("openai-realtime:x", only_anthropic).unwrap().starts_with("Live needs an OpenAI key"));
    }
}

/// The session's side of Live: what it asked the brain for, and which
/// live.state replies are echoes of a request since overtaken (on, off, on
/// again quickly: the brain answers on, off, on).
#[derive(Debug, Default)]
pub struct Link {
    want: bool,
    /// When Live last ended.
    ended: Option<Instant>,
}

impl Link {
    pub fn on(&self) -> bool {
        self.want
    }

    /// The app asks for `on`: true when the brain must be told.
    pub fn ask(&mut self, on: bool) -> bool {
        let changed = self.want != on;
        if changed && !on {
            self.ended = Some(Instant::now());
        }
        self.want = on;
        changed
    }

    /// Live ends without asking the brain (Stop, Esc twice, a new session,
    /// the connection lost, quit): true when it was on.
    pub fn end(&mut self) -> bool {
        self.ask(false)
    }

    /// Microphone audio right after Live ended is Live's, still on its way
    /// before the app closed the stream: dropped, so it never starts a push
    /// to talk. A push to talk sends nothing for its first `MIN_HOLD`.
    pub fn drops_audio(&self) -> bool {
        !self.want && self.ended.is_some_and(|t| t.elapsed() < crate::voice::MIN_HOLD)
    }

    /// A live.state: what to tell the app, or None for an echo. Off with a
    /// reason (refused, failed, closed by the provider) always ends Live;
    /// off without one only answers a live.stop, so while Live is wanted it
    /// is an earlier stop's echo and the start after it answers next.
    pub fn state(&mut self, on: bool, error: Option<String>) -> Option<(bool, Option<String>)> {
        match (self.want, on) {
            (true, true) => Some((true, None)),
            (true, false) if error.is_some() => {
                self.end();
                Some((false, error))
            }
            (false, false) if error.is_some() => Some((false, error)),
            _ => None,
        }
    }
}

/// The popover's Live switch, which the person flips and the session's
/// events turn off. Setting it from here never counts as a flip, so the
/// brain's echo cannot loop back into a request.
#[derive(Debug, Default)]
pub struct Switch {
    on: bool,
    resume: bool,
}

impl Switch {
    pub fn on(&self) -> bool {
        self.on
    }

    /// The person flipped it: true when that changes anything (open or
    /// close the microphone, tell the session).
    pub fn flip(&mut self, on: bool) -> bool {
        let changed = self.on != on;
        self.on = on;
        self.resume &= on;
        changed
    }

    /// The brain restarts with new settings: Live comes back once the new
    /// session is up, if it was on.
    pub fn restarting(&mut self) {
        self.resume |= self.on;
    }

    /// True when this event is the new session after a restart and Live
    /// should start again.
    pub fn resumes(&mut self, e: &Event) -> bool {
        matches!(e, Event::Connected { .. }) && std::mem::take(&mut self.resume)
    }

    /// A session event: true when Live just ended (close the microphone,
    /// show the switch off).
    pub fn on_event(&mut self, e: &Event) -> bool {
        match e {
            Event::Stopped => {
                self.resume = false; // a stop means off, restart or not
                std::mem::take(&mut self.on)
            }
            // A restart that ended without a session (or with Live refused)
            // forgets the resume: Live never switches itself on at some later
            // connect the person did not ask it for.
            Event::Disconnected(_) | Event::TargetMissing { .. } | Event::Live { on: false, error: Some(_) } => {
                self.resume = false;
                std::mem::take(&mut self.on)
            }
            Event::Live { on: false, .. } => std::mem::take(&mut self.on),
            _ => false,
        }
    }

    /// Push to talk only while Live is off: Live already listens.
    pub fn allows_talk(&self) -> bool {
        !self.on
    }
}

/// How many turns the popover keeps.
pub const TURNS: usize = 6;
/// How much of a turn it keeps (the end of it).
pub const CHARS: usize = 400;

/// One turn: what was heard (`user`) or what SkyNet said.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub user: bool,
    pub text: String,
    /// Final: the words will not change.
    pub done: bool,
    /// SkyNet was talked over and stopped mid-reply.
    pub cut: bool,
}

/// The last few turns of a Live conversation. Partial text is replaced by
/// later text of the same turn, then by the final; a turn ends with its
/// final, the person starting to speak (theirs) or being talked over
/// (SkyNet's).
#[derive(Debug, Default)]
pub struct Transcript {
    turns: VecDeque<(Turn, bool)>,
    /// What the person said in finals since they last started speaking: the
    /// brain's text for them grows from it.
    said: String,
}

impl Transcript {
    pub fn turns(&self) -> Vec<Turn> {
        self.turns.iter().map(|(t, _)| t.clone()).collect()
    }

    pub fn clear(&mut self) {
        self.turns.clear();
        self.said.clear();
    }

    /// A live.transcript.
    pub fn heard(&mut self, user: bool, text: &str, last: bool) {
        let full = text;
        let mut text = text;
        if user && !self.said.is_empty() && text.starts_with(self.said.as_str()) {
            text = text[self.said.len()..].trim_start();
        }
        let text = tail(text.trim(), CHARS);
        let open = self.turns.iter_mut().rev().find(|(t, open)| *open && t.user == user);
        match open {
            Some((t, open)) => {
                if !text.is_empty() || last {
                    if !text.is_empty() {
                        t.text = text;
                    }
                    t.done = last;
                    *open = !last;
                }
            }
            None if text.is_empty() => {}
            None => {
                self.turns.push_back((Turn { user, text, done: last, cut: false }, !last));
                while self.turns.len() > TURNS {
                    self.turns.pop_front();
                }
            }
        }
        if user && last && !full.trim().is_empty() {
            // The brain's next text for this speech starts with all of it.
            self.said = full.to_string();
        }
    }

    /// A live.activity: the person started speaking, or SkyNet was cut off.
    pub fn activity(&mut self, user: bool, active: bool, interrupted: bool) {
        if user && active {
            self.said.clear();
            self.seal(true, false);
        } else if !user && interrupted {
            self.seal(false, true);
        }
    }

    fn seal(&mut self, user: bool, cut: bool) {
        for (t, open) in self.turns.iter_mut().filter(|(t, open)| *open && t.user == user) {
            *open = false;
            t.done = true;
            t.cut = cut;
        }
    }
}

/// The last `n` characters of `s`.
fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_model_the_app_may_start() {
        assert_eq!(provider("openai-realtime:gpt-realtime-2.1"), "openai-realtime:gpt-realtime-2.1");
        assert_eq!(provider(" gemini-live:gemini-4-live "), "gemini-live:gemini-4-live");
        assert_eq!(provider("fake:fixture"), "fake:fixture", "offline, to try Live without a key");
        assert_eq!(provider("qwen-omni:x"), DEFAULT_PROVIDER, "untested backends stay out of the app");
        assert_eq!(provider(""), DEFAULT_PROVIDER);
    }

    #[test]
    fn the_brains_answers() {
        let mut l = Link::default();
        assert!(l.ask(true));
        assert!(!l.ask(true), "asked once");
        assert_eq!(l.state(true, None), Some((true, None)));
        assert!(l.ask(false));
        assert_eq!(l.state(false, None), None, "the echo of our own stop: nothing to show");
        assert!(!l.ask(false));
    }

    #[test]
    fn a_refusal_ends_live_with_its_reason() {
        let mut l = Link::default();
        l.ask(true);
        let e = Some("missing GEMINI_API_KEY".to_string());
        assert_eq!(l.state(false, e.clone()), Some((false, e)));
        assert!(!l.on());
        assert!(l.ask(true), "it may be tried again");
        let closed = Some("live session closed".to_string());
        assert_eq!(l.state(false, closed.clone()), Some((false, closed)), "the provider hung up");
        assert_eq!(l.state(false, Some("late".into())), Some((false, Some("late".into()))), "a reason is shown even when off");
    }

    #[test]
    fn quick_flips_settle_on_the_last_one() {
        let mut l = Link::default();
        l.ask(true);
        l.ask(false);
        l.ask(true);
        // The brain answers each in turn: on, off, on.
        assert_eq!(l.state(true, None), Some((true, None)));
        assert_eq!(l.state(false, None), None, "the stop in between, overtaken");
        assert_eq!(l.state(true, None), Some((true, None)));
        assert!(l.on());
        let mut l = Link::default();
        l.ask(true);
        l.ask(false);
        assert_eq!(l.state(true, None), None, "the start, overtaken: the stop's answer follows");
        assert_eq!(l.state(false, None), None);
        assert!(!l.on());
    }

    #[test]
    fn ending_without_the_brain() {
        let mut l = Link::default();
        assert!(!l.end(), "nothing to end");
        assert!(!l.drops_audio(), "push to talk before any Live");
        l.ask(true);
        assert!(!l.drops_audio(), "Live's own audio");
        assert!(l.end());
        assert!(!l.on());
        assert!(l.drops_audio(), "Live's last chunks, still on their way");
        std::thread::sleep(crate::voice::MIN_HOLD);
        assert!(!l.drops_audio(), "then push to talk again");
        l.ask(true);
        l.state(false, Some("closed".into()));
        assert!(l.drops_audio(), "after the brain ended it too");
    }

    #[test]
    fn live_comes_back_after_a_restart() {
        let connected = Event::Connected { brain: "skynet/0.2".into() };
        let mut s = Switch::default();
        s.restarting();
        assert!(!s.resumes(&connected), "it was off");
        s.flip(true);
        s.restarting();
        assert!(s.on_event(&Event::Live { on: false, error: None }), "the old session ends it");
        assert!(!s.resumes(&Event::Disconnected("restarting".into())), "only the new session");
        assert!(s.resumes(&connected));
        assert!(!s.resumes(&connected), "once");
        s.flip(true);
        s.restarting();
        s.on_event(&Event::Stopped);
        assert!(!s.resumes(&connected), "Stop during the restart wins");
    }

    /// Privacy: Live streams the microphone and the screen. A restart that
    /// failed must not leave it armed for some later, unrelated session.
    #[test]
    fn a_failed_restart_never_turns_live_on_later() {
        let connected = Event::Connected { brain: "skynet/0.2".into() };
        let ends = [
            Event::Disconnected("cannot reach the brain".into()),
            Event::Live { on: false, error: Some("not connected".into()) },
            Event::TargetMissing { app: "Notepad".into(), why: "it was closed".into() },
        ];
        for end in ends {
            let mut s = Switch::default();
            s.flip(true);
            s.restarting();
            s.on_event(&Event::Live { on: false, error: None }); // the old session ends it
            s.on_event(&end);
            assert!(!s.resumes(&connected), "after {end:?}: a later connect leaves Live off");
            assert!(!s.on());
        }
        // A restart that worked still brings it back.
        let mut s = Switch::default();
        s.flip(true);
        s.restarting();
        s.on_event(&Event::Live { on: false, error: None });
        s.on_event(&Event::Tasks(vec![]));
        assert!(s.resumes(&connected));
    }

    #[test]
    fn the_switch() {
        let mut s = Switch::default();
        assert!(s.allows_talk());
        assert!(s.flip(true));
        assert!(!s.flip(true), "no second request");
        assert!(!s.allows_talk(), "push to talk waits while Live listens");
        assert!(!s.on_event(&Event::Live { on: true, error: None }), "the brain's echo is not a flip");
        assert!(s.on());
        assert!(s.on_event(&Event::Live { on: false, error: Some("refused".into()) }));
        assert!(!s.on());
        assert!(!s.on_event(&Event::Live { on: false, error: None }), "already off");
        for e in [Event::Stopped, Event::Disconnected("gone".into())] {
            s.flip(true);
            assert!(s.on_event(&e), "{e:?} ends Live");
            assert!(s.allows_talk());
        }
        s.flip(true);
        assert!(!s.on_event(&Event::Said("hi".into())));
        assert!(s.flip(false));
    }

    fn rows(t: &Transcript) -> Vec<String> {
        t.turns()
            .iter()
            .map(|t| {
                let who = if t.user { "You" } else { "SkyNet" };
                let mark = if t.cut { " (cut)" } else if t.done { "" } else { " …" };
                format!("{who}: {}{mark}", t.text)
            })
            .collect()
    }

    #[test]
    fn partial_text_is_replaced_by_the_final() {
        let mut t = Transcript::default();
        t.activity(true, true, false);
        t.heard(true, "open", false);
        t.heard(true, "open note", false);
        assert_eq!(rows(&t), ["You: open note …"]);
        t.heard(true, "open notepad", true);
        t.heard(false, "Opening", false);
        t.heard(false, "Opening Notepad.", false);
        t.heard(false, "Opening Notepad.", true);
        assert_eq!(rows(&t), ["You: open notepad", "SkyNet: Opening Notepad."]);
        t.heard(false, "Done", false);
        assert_eq!(rows(&t).len(), 3, "a final ends the reply: the next one is a new turn");
    }

    #[test]
    fn the_persons_words_grow_until_they_speak_again() {
        let mut t = Transcript::default();
        t.activity(true, true, false);
        t.heard(true, "open notepad", true);
        t.heard(false, "Sure.", true);
        // The brain keeps the person's words until they start speaking again.
        t.heard(true, "open notepad and type hi", false);
        t.heard(true, "open notepad and type hi", true);
        assert_eq!(rows(&t), ["You: open notepad", "SkyNet: Sure.", "You: and type hi"]);
        t.activity(true, true, false);
        t.heard(true, "open notepad", true);
        assert_eq!(rows(&t)[3], "You: open notepad", "a new utterance starts afresh");
    }

    #[test]
    fn replies_and_speech_may_overlap() {
        let mut t = Transcript::default();
        t.heard(false, "Opening the", false);
        t.activity(true, true, false);
        t.heard(true, "wait", false);
        t.heard(false, "Opening the folder", false);
        assert_eq!(rows(&t), ["SkyNet: Opening the folder …", "You: wait …"], "each turn keeps its place");
        t.activity(false, false, true);
        t.heard(true, "wait stop", true);
        assert_eq!(rows(&t), ["SkyNet: Opening the folder (cut)", "You: wait stop"]);
        t.heard(false, "Stopped.", true);
        assert_eq!(rows(&t)[2], "SkyNet: Stopped.", "after being cut off, a new reply");
    }

    #[test]
    fn empty_text_adds_nothing() {
        let mut t = Transcript::default();
        t.heard(true, "  ", false);
        t.heard(false, "", true);
        assert!(t.turns().is_empty());
        t.heard(false, "Hello", false);
        t.heard(false, "", true);
        assert_eq!(rows(&t), ["SkyNet: Hello"], "an empty final keeps the words");
    }

    #[test]
    fn memory_is_bounded() {
        let mut t = Transcript::default();
        for i in 0..50 {
            t.activity(true, true, false);
            t.heard(true, &format!("request {i}"), true);
            t.heard(false, &format!("reply {i}"), true);
        }
        let turns = t.turns();
        assert_eq!(turns.len(), TURNS);
        assert_eq!(turns.last().unwrap().text, "reply 49");
        t.heard(false, &"é".repeat(CHARS * 3), false);
        assert_eq!(t.turns().last().unwrap().text.chars().count(), CHARS, "the end of a long turn");
        t.clear();
        assert!(t.turns().is_empty());
    }
}
