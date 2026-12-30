//! Why a task stopped, in plain words: the brain says "command failed or
//! denied"; the step's own error says what actually happened. Apps are named
//! as the person knows them (`targets::label`), not by their executables.

use crate::targets::label;

/// The brain's own words for a stop it does not explain.
pub const GENERIC_STOP: &str = "command failed or denied";

/// What this app saw before the brain's `error` event, for `brain_error`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Seen<'a> {
    /// The confirm pill's words for a step the person did not confirm (no, or
    /// the countdown ran out).
    pub declined: Option<&'a str>,
    /// The reason of a step the safety gate refused.
    pub blocked: Option<&'a str>,
    /// The error of the step that failed last, in its client's own words.
    pub failed: Option<&'a str>,
    /// The app Background is bound to ("" when there is none).
    pub app: &'a str,
}

/// How the brain shows text typed into a password field (`type "•••••••"`,
/// `press •`): the text never leaves it.
const MASK: char = '\u{2022}';

/// A stop the brain gave only its generic words for: a step failed or was
/// refused, and which one is not in `message`. `code` says it was a stop
/// (`stopped`); a brain that sends no code is told by its words.
fn generic_stop(code: &str, message: &str) -> bool {
    message.contains(GENERIC_STOP) && (code == "stopped" || code.is_empty())
}

/// What the popover says for the brain's `error` event (its `code` and
/// `message`), given what this app saw before it. Only a stop on a step that
/// failed or was refused is explained: the brain says just "Task stopped:
/// command failed or denied" for a step the person did not confirm, one the
/// safety gate refused and one that failed, and this app knows which. Any
/// other code, and a stop with a reason of its own, is shown as the brain
/// said it.
///
/// A message that carries a masked password entry is shown exactly as it
/// came. The text behind the mask is not here to look up, and the failed
/// step's own error (`Seen::failed`) may repeat the text it was given.
pub fn brain_error(code: &str, message: &str, seen: Seen) -> String {
    if !generic_stop(code, message) || message.contains(MASK) {
        return message.to_string();
    }
    let said = |s: Option<&str>| s.map(|s| s.trim().trim_end_matches('.').trim_end().to_string()).filter(|s| !s.is_empty());
    match (said(seen.declined), said(seen.blocked)) {
        (Some(what), _) => format!(
            "Stopped: SkyNet asked for your OK and did not get it (you said no, or the countdown ran out): {what}."
        ),
        (None, Some(why)) => format!("Stopped: SkyNet's safety check did not allow a step ({why})."),
        (None, None) => match seen.failed.map(str::trim).filter(|e| !e.is_empty()) {
            Some(error) => stopped(error, seen.app),
            None => message.to_string(),
        },
    }
}

/// The popover's message for a task that stopped on `error` (the failed
/// step's error) in an app session whose Background target is `target`.
pub fn stopped(error: &str, target: &str) -> String {
    let app = if target.trim().is_empty() { "the app you pick".to_string() } else { label(target) };
    let e = error.to_ascii_lowercase();
    if e.contains("shortcuts with modifiers need drive") {
        format!(
            "Stopped: Background can't press keyboard shortcuts like the Windows key; it works inside {app} only. \
             Switch to Drive to let SkyNet use your keyboard."
        )
    } else if e.contains("off_target_app") {
        format!("Stopped: Background acts only in {app}. Pick the app in the popover, or switch to Drive.")
    } else if e.contains("off_target_window") {
        format!("Stopped: that spot is outside {app}'s window, so Background did not click it.")
    } else if e.contains("no_target_app") {
        "Stopped: Background needs an app to work in. Choose it in the popover's app list first.".into()
    } else if e.contains("denied") || e.contains("declined") || e.contains("timed out") {
        "Stopped: you said no (or the countdown ran out), so nothing was done.".into()
    } else if e.contains("cannot open apps") {
        "Stopped: this SkyNet cannot open apps yet.".into()
    } else {
        format!("Stopped: {}", error.trim_start_matches("bad_command: "))
    }
}

/// Background with a target app that is not running: what to say before the
/// request goes out (None: the app is open, or no target is set). `running`
/// holds the running apps' exe names and descriptions.
pub fn target_missing(target: &str, running: &[String]) -> Option<String> {
    let t = target.trim().to_lowercase();
    let t = t.trim_end_matches(".exe");
    if t.is_empty() || running.iter().any(|r| r.to_lowercase().trim_end_matches(".exe") == t) {
        return None;
    }
    let name = label(target);
    Some(format!(
        "{name} isn't open. Background works only inside the app you chose: open {name} and click Refresh, \
         choose another app from the list, or switch to Drive."
    ))
}

/// A pick the picker could not bind (`why`: the binder's own words).
pub fn cannot_pick(app: &str, why: &str) -> String {
    format!("SkyNet can't work in {}: {}.", label(app), why.trim().trim_end_matches('.'))
}

/// The popover's status while Background's app is not there to bind.
pub fn target_status(app: &str) -> String {
    format!("Open {}", label(app))
}

/// Background's app is not there (closed, or never opened since): the
/// brain is fine, nothing is retried until the person opens the app.
pub fn target_unavailable(app: &str, why: &str) -> String {
    let app = label(app);
    format!(
        "{app} isn't available for Background: {}. Open {app}, then click Refresh or ask again.",
        why.trim().trim_end_matches('.')
    )
}

/// The brain's words for a request it had no screen picture for
/// (skynet-brain's planner: "no screen picture arrived", "No screen picture yet").
pub fn no_picture(message: &str) -> bool {
    message.to_lowercase().contains("no screen picture")
}

/// Background's app runs, but no window of it could be shown and seen
/// (hidden, or on another virtual desktop), so the brain had no picture.
pub fn target_hidden(app: &str) -> String {
    let app = label(app);
    format!(
        "SkyNet can't see {app}: its window is hidden or on another desktop, and SkyNet could not show it. \
         Open {app}'s window, then ask again."
    )
}

/// Background's app is completely behind other windows, where a browser
/// stops drawing (`Client::page_covered`).
pub fn page_covered(app: &str) -> String {
    let app = label(app);
    format!(
        "{app} is completely behind other windows and stops drawing its page there, so SkyNet may see an old \
         picture of it. Leave part of its window in view while SkyNet works."
    )
}

/// The Demo model's refusal to act (`dry_run_only`): with `detail`, the
/// providers whose key the brain has (`openai,gemini`), the first one the
/// picker offers is named, else the first; without, the brain's own words.
pub fn demo_only(detail: Option<&str>, message: &str) -> String {
    let saved: Vec<_> = detail
        .unwrap_or_default()
        .split(',')
        .filter_map(|id| crate::providers::KEYS.iter().find(|k| k.vendor == id.trim() && !id.trim().is_empty()))
        .collect();
    let offered = |k: &&&crate::providers::KeyKind| crate::providers::planner_for_key(k.env).is_some();
    match saved.iter().find(offered).or(saved.first()) {
        Some(k) => {
            let a = if crate::onboarding::article(k.label) == "an" { "an" } else { "a" };
            let choose = if offered(&k) {
                format!("Choose {} in Settings > Models.", k.label)
            } else {
                format!("Choose Custom in Settings > Models and type {}:<model>.", k.vendor)
            };
            format!("You have {a} {} key saved. {choose}", k.label)
        }
        None => message.to_string(),
    }
}

/// While the brain that died by itself is started again.
pub const BRAIN_RESTARTING: &str = "The brain stopped, restarting it…";

/// The note after a Dry-run task: nothing happened, and how to make it act.
pub const DRY_RUN_DONE: &str = "Dry-run: nothing was done. Switch to Background or Drive to let SkyNet act.";

/// The note after a task update: the Dry-run note once a dry-run task is
/// done, nothing otherwise.
pub fn after_task(state: &str, mode: &str) -> Option<&'static str> {
    (state == "done" && mode == "dry-run").then_some(DRY_RUN_DONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_target_is_named() {
        let running = vec!["claude".to_string(), "Claude".to_string(), "explorer".to_string()];
        assert!(target_missing("Notepad", &running).unwrap().starts_with("Notepad isn't open"));
        assert!(target_missing("Claude", &running).is_none());
        assert!(target_missing("claude.exe", &running).is_none());
        assert!(target_missing("", &running).is_none(), "no target, nothing to say");
    }

    #[test]
    fn the_guidance_points_at_the_picker_not_a_text_field() {
        let closed = target_missing("Notepad", &[]).unwrap();
        assert!(closed.contains("open Notepad and click Refresh") && closed.contains("choose another app"), "{closed}");
        let none = stopped("no_target_app", "");
        assert!(none.contains("app list") && !none.to_lowercase().contains("type"), "{none}");
        assert!(!closed.contains("type"), "{closed}");
    }

    #[test]
    fn an_unavailable_target_names_the_app_not_the_brain() {
        let why = "no open window of an app named \"Notepad\"; start it first";
        let m = target_unavailable(" Notepad ", why);
        assert_eq!(
            m,
            "Notepad isn't available for Background: no open window of an app named \"Notepad\"; start it first. \
             Open Notepad, then click Refresh or ask again."
        );
        assert!(!m.contains("brain"));
        assert_eq!(target_status("Notepad"), "Open Notepad");
        assert_eq!(cannot_pick("Paint", "gone."), "SkyNet can't work in Paint: gone.");
    }

    #[test]
    fn friendly_names_in_every_sentence_about_the_app() {
        use crate::notes::RunningApp;
        // Its own stem: the names are remembered for the whole test process.
        let running = [RunningApp { exe: "zz-explain-test".into(), description: Some("Zed Explain".into()) }];
        crate::targets::remember(&crate::targets::picker(&running, &[], "", None));
        assert_eq!(target_status("zz-explain-test"), "Open Zed Explain");
        let closed = target_missing("zz-explain-test", &[]).unwrap();
        assert!(closed.starts_with("Zed Explain isn't open") && closed.contains("open Zed Explain and click Refresh"), "{closed}");
        // Running means running by its executable (or description), as before.
        assert!(target_missing("zz-explain-test", &["zz-explain-test".to_string()]).is_none());
        assert!(target_unavailable("zz-explain-test", "gone").starts_with("Zed Explain isn't available"));
        assert!(cannot_pick("zz-explain-test", "gone.").contains("work in Zed Explain:"));
        assert!(stopped("off_target_app", "zz-explain-test").contains("acts only in Zed Explain"));
    }

    const GENERIC: &str = "Task stopped: command failed or denied";

    #[test]
    fn the_brains_generic_stop_gets_the_reason_this_app_saw() {
        let stop = |seen: Seen| brain_error("stopped", GENERIC, seen);
        // A step the person did not confirm (the pill's own words for it).
        let said_no = stop(Seen {
            declined: Some("Type “hello from SkyNet” in Notepad — the safety check asks you first"),
            ..Seen::default()
        });
        assert_eq!(
            said_no,
            "Stopped: SkyNet asked for your OK and did not get it (you said no, or the countdown ran out): \
             Type “hello from SkyNet” in Notepad — the safety check asks you first."
        );
        // A step the gate refused.
        let blocked = stop(Seen { blocked: Some("enters a password"), ..Seen::default() });
        assert_eq!(blocked, "Stopped: SkyNet's safety check did not allow a step (enters a password).");
        let both = stop(Seen { declined: Some("Click"), blocked: Some("x"), ..Seen::default() });
        assert!(both.contains("asked for your OK"), "the person's answer is the nearer cause");
        // A step that failed: its own error says what happened.
        let failed = stop(Seen { failed: Some("off_target_app"), app: "Notepad", ..Seen::default() });
        assert_eq!(failed, "Stopped: Background acts only in Notepad. Pick the app in the popover, or switch to Drive.");
        let refused = Seen { declined: Some("Click"), failed: Some("off_target_app"), ..Seen::default() };
        assert!(stop(refused).contains("asked for your OK"), "the person said no, whatever failed before");
        // Nothing seen: the brain's words as they are.
        assert_eq!(stop(Seen::default()), GENERIC);
        assert_eq!(stop(Seen { declined: Some("  "), blocked: Some("."), failed: Some(" "), ..Seen::default() }), GENERIC, "no empty reasons");
        // A reason of the brain's own stays, whatever this app saw.
        let seen = Seen { declined: Some("Click"), blocked: Some("x"), failed: Some("off_target_app"), app: "Notepad" };
        let own = "Task stopped: the file is read-only";
        assert_eq!(brain_error("stopped", own, seen), own);
        assert_eq!(brain_error("error", "Task failed: no network", seen), "Task failed: no network");
    }

    /// The brain's newer words name the step and why (`command failed or
    /// denied: click 10 10: ...`): still the same stop.
    #[test]
    fn a_stop_that_names_its_step_is_explained_too() {
        let named = "Task stopped: command failed or denied: click 10 10: off_target_window";
        let seen = Seen { failed: Some("off_target_window"), app: "Notepad", ..Seen::default() };
        assert!(brain_error("stopped", named, seen).contains("outside Notepad's window"));
        assert_eq!(brain_error("stopped", named, Seen::default()), named, "nothing seen: as it came");
    }

    /// The code says what an error is: only a `stopped` one is a stop to
    /// explain, even when the words of another happen to contain the brain's.
    #[test]
    fn only_a_stop_is_explained_by_what_this_app_saw() {
        let seen = Seen { declined: Some("Click"), blocked: Some("x"), failed: Some("off_target_app"), app: "Notepad" };
        let words = "Model call failed (spec): the answer said command failed or denied";
        for code in [
            "error", "max_turns", "timeout", "stuck", "unverified", "instant", "task", "insert", "agent_acting",
            "acting_lock", "dry_run_only", "missing_key", "bad_event", "audio_busy", "audio_empty", "audio", "unheard-of",
        ] {
            assert_eq!(brain_error(code, words, seen), words, "{code}");
            assert_eq!(brain_error(code, GENERIC, seen), GENERIC, "{code}");
        }
        for (code, message) in [
            ("max_turns", "Stopped after 6 turns without finishing"),
            ("timeout", "Task exceeded its time limit"),
            ("missing_key", "No key for Groq. Add it in Settings > Models, or set GROQ_API_KEY."),
            ("audio", "No speech heard"),
        ] {
            assert_eq!(brain_error(code, message, seen), message, "{code}");
        }
        assert!(brain_error("stopped", GENERIC, seen).starts_with("Stopped:"), "the code that is a stop");
    }

    /// A brain that sends no code (an empty one) is told by its words, as
    /// before codes were looked at.
    #[test]
    fn a_brain_with_no_code_is_told_by_its_words() {
        let seen = Seen { declined: Some("Click"), ..Seen::default() };
        assert!(brain_error("", GENERIC, seen).contains("asked for your OK"));
        let seen = Seen { failed: Some("no_target_app"), ..Seen::default() };
        assert!(brain_error("", GENERIC, seen).contains("needs an app to work in"));
        let own = "Task stopped: the file is read-only";
        assert_eq!(brain_error("", own, Seen { declined: Some("Click"), ..Seen::default() }), own);
        assert_eq!(brain_error("", "Stopped after 6 turns without finishing", seen), "Stopped after 6 turns without finishing");
    }

    /// Text typed into a password field is never shown. The brain masks it
    /// (`type "•••••••"`); the failed step's own error, from the client, may
    /// repeat it. A message with a masked entry is shown as it came, and
    /// nothing else this app saw is put in its place.
    #[test]
    fn a_masked_password_entry_is_shown_as_received() {
        let mask = "\u{2022}".repeat(7);
        let masked = format!("Task stopped: command failed or denied: type \"{mask}\": input: could not type {mask}");
        let repeated = "input: could not type hunter2-secret";
        let seen = Seen { failed: Some(repeated), app: "login", ..Seen::default() };
        let said = brain_error("stopped", &masked, seen);
        assert_eq!(said, masked);
        assert!(!said.contains("hunter2"), "{said}");
        // Keys, an element, the person's no, the gate: still as the brain said it.
        for line in [format!("type #3 \"{mask}\""), "press \u{2022}".to_string(), "press shift+\u{2022}".to_string()] {
            let message = format!("Task stopped: command failed or denied: {line}: denied: user declined");
            let seen = Seen { declined: Some(&line), blocked: Some("enters a password"), failed: Some(repeated), app: "" };
            assert_eq!(brain_error("stopped", &message, seen), message, "{line}");
        }
        // No mask in the words: the failed step's reason, as ever (a shortcut is not a password).
        let key = "Task stopped: command failed or denied: press ctrl+s: off_target_app";
        let plain = Seen { failed: Some("uia: act: The element is not available."), ..Seen::default() };
        assert_eq!(brain_error("stopped", key, plain), "Stopped: uia: act: The element is not available.");
    }

    /// The Demo is still picked while a real key is saved: say which one,
    /// and where to choose it.
    #[test]
    fn the_demo_names_the_key_that_is_saved() {
        const BRAIN: &str = "The Demo model only shows a plan. Pick a model in Settings to act.";
        assert_eq!(demo_only(Some("openai"), BRAIN), "You have an OpenAI key saved. Choose OpenAI in Settings > Models.");
        assert_eq!(demo_only(Some("openai,gemini"), BRAIN), "You have an OpenAI key saved. Choose OpenAI in Settings > Models.");
        assert_eq!(demo_only(Some("gemini,groq"), BRAIN), "You have a Gemini key saved. Choose Gemini in Settings > Models.");
        assert_eq!(demo_only(Some("anthropic"), BRAIN), "You have an Anthropic key saved. Choose Anthropic in Settings > Models.");
        assert_eq!(demo_only(Some(" openrouter , deepseek"), BRAIN), "You have an OpenRouter key saved. Choose OpenRouter in Settings > Models.");
        assert_eq!(demo_only(Some("deepseek"), BRAIN), "You have a DeepSeek key saved. Choose DeepSeek in Settings > Models.");
        assert_eq!(demo_only(Some("unknown-lab,groq"), BRAIN), "You have a Groq key saved. Choose Groq in Settings > Models.");
        // Not in the picker: where to type it.
        assert_eq!(
            demo_only(Some("mistral"), BRAIN),
            "You have a Mistral key saved. Choose Custom in Settings > Models and type mistral:<model>."
        );
        assert_eq!(demo_only(Some("mistral,groq"), BRAIN), "You have a Groq key saved. Choose Groq in Settings > Models.");
        // No detail (an older brain, or no key): the brain's words.
        assert_eq!(demo_only(None, BRAIN), BRAIN);
        assert_eq!(demo_only(Some(""), BRAIN), BRAIN);
        assert_eq!(demo_only(Some("unknown-lab"), BRAIN), BRAIN);
    }

    #[test]
    fn a_dry_run_says_nothing_was_done() {
        assert_eq!(after_task("done", "dry-run"), Some(DRY_RUN_DONE));
        assert_eq!(after_task("active", "dry-run"), None);
        assert_eq!(after_task("done", "background"), None);
    }

    #[test]
    fn a_stop_says_why() {
        let s = stopped("bad_command: shortcuts with modifiers need drive mode on Windows", "Notepad");
        assert!(s.contains("Switch to Drive") && s.contains("Notepad"), "{s}");
        assert!(stopped("off_target_app", "Notepad").contains("acts only in Notepad"));
        assert!(stopped("off_target_window", "").contains("the app you pick"));
        assert!(stopped("confirmation denied", "x").contains("you said no"));
        assert_eq!(stopped("bad_command: something else", "x"), "Stopped: something else");
    }
}
