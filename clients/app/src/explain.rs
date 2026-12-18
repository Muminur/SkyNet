//! Why a task stopped, in plain words: the brain says "command failed or
//! denied"; the step's own error says what actually happened.

/// The popover's message for a task that stopped on `error` (the failed
/// step's error) in an app session whose Background target is `target`.
pub fn stopped(error: &str, target: &str) -> String {
    let app = if target.trim().is_empty() { "the app you pick" } else { target.trim() };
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
        "Stopped: Background needs an app to work in. Type its name in the popover first.".into()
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
    Some(format!(
        "{} isn't open. Background works only inside the app named above: open {0}, type another app there, or switch to Drive.",
        target.trim()
    ))
}

/// The note after a Dry-run task: nothing happened, and how to make it act.
pub const DRY_RUN_DONE: &str = "Dry-run: nothing was done. Switch to Background or Drive to let SkyNet act.";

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
    fn a_stop_says_why() {
        let s = stopped("bad_command: shortcuts with modifiers need drive mode on Windows", "Notepad");
        assert!(s.contains("Switch to Drive") && s.contains("Notepad"), "{s}");
        assert!(stopped("off_target_app", "Notepad").contains("acts only in Notepad"));
        assert!(stopped("off_target_window", "").contains("the app you pick"));
        assert!(stopped("confirmation denied", "x").contains("you said no"));
        assert_eq!(stopped("bad_command: something else", "x"), "Stopped: something else");
    }
}
