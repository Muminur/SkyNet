//! The confirm pill's words: what SkyNet is about to do, where, and why it
//! asks, in plain words ("Click in Notepad — this deletes text") instead of
//! the command line the brain checked ("click 380 300"). The brain's
//! `confirm.request` carries the line (with the target it saw, if any) as
//! its summary; the safety gate's reason comes just before it, in
//! `computer.safety.finished` (the core puts it on the request). The line
//! itself is shown only when nothing better can be said.

use skynet_client_core::lines::{self, Button, Line};
use skynet_client_core::protocol::{CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED, PASSWORD_MASK};

/// The pill's text for a confirmation of `summary` (the brain's), asked for
/// `reason` (the gate's), in `app` (Private mode's app, if any).
pub fn describe(summary: &str, reason: Option<&str>, app: Option<&str>) -> String {
    describe_without(summary, reason, app, &[])
}

/// `describe`, with `secrets` (passwords the session learned) masked in the
/// text that would be typed, before it is shortened. Nowhere else: what is
/// asked (the action, the element, the reason) stays readable, even when a
/// password is an ordinary word.
pub fn describe_without(summary: &str, reason: Option<&str>, app: Option<&str>, secrets: &[String]) -> String {
    let hide = |text: String| crate::session::scrubbed(&text, secrets);
    let hidden = |l: Line| match l {
        Line::Type { text } => Line::Type { text: hide(text) },
        Line::TypeElement { n, text } => Line::TypeElement { n, text: hide(text) },
        l => l,
    };
    let (line, notes) = split(summary);
    // For a password field (or one SkyNet could not check), what would be
    // typed is never shown, even if the summary came unmasked.
    let secure = reason.is_some_and(secure_reason);
    let what = lines::parse(line).ok().map(|l| if secure { masked(l) } else { hidden(l) }).and_then(|l| action(&l));
    let what = what.or_else(|| secure.then(|| "Enter text or keys".to_string()));
    let Some(mut what) = what else {
        // A line this client does not read: the brain's words as they are.
        let summary = hide(summary.to_string());
        return match reason.and_then(why) {
            Some(w) => format!("{} — {w}", summary.trim()),
            None => summary.trim().to_string(),
        };
    };
    // On what: the element the brain saw ("button \"Send\"").
    let target = notes
        .iter()
        .find_map(|n| n.strip_prefix("target is ").map(str::to_string).or_else(|| element(n)))
        .or_else(|| reason.and_then(|r| r.strip_prefix("target is ")).map(str::to_string));
    if let Some(t) = target.filter(|t| !t.is_empty()) {
        what = format!("{what} on {}", t.trim());
    }
    if let Some(a) = app.map(str::trim).filter(|a| !a.is_empty()) {
        what = format!("{what} in {}", a.trim_end_matches(".exe").trim_end_matches(".EXE"));
    }
    match reason.and_then(why) {
        Some(w) => format!("{what} — {w}"),
        None => what,
    }
}

/// The line and the brain's notes after it: "click 1 2 (button \"OK\")
/// (held: shift)" is ("click 1 2", ["button \"OK\"", "held: shift"]).
fn split(summary: &str) -> (&str, Vec<&str>) {
    let mut line = summary.trim();
    let mut notes = vec![];
    while line.ends_with(')') {
        // The note's opening " (" that matches the last ")".
        let mut depth = 0i32;
        let mut open = None;
        for (i, c) in line.char_indices().rev() {
            match c {
                ')' => depth += 1,
                '(' => {
                    depth -= 1;
                    if depth == 0 {
                        open = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(i) = open.filter(|&i| i > 0 && line[..i].ends_with(' ')) else { break };
        let rest = &line[..i - 1];
        // Only when what is left is still a line: a typed "(x)" stays text.
        if lines::parse(rest).is_err() && lines::parse(line).is_ok() {
            break;
        }
        notes.insert(0, &line[i + 1..line.len() - 1]);
        line = rest.trim_end();
    }
    (line, notes)
}

/// The gate asks because the line may go into a password field.
fn secure_reason(reason: &str) -> bool {
    let r = reason.trim();
    r.starts_with(CONFIRM_SECURE_ENTRY) || r.starts_with(CONFIRM_SECURE_UNCHECKED)
}

/// `l` with its text and character keys masked (`PASSWORD_MASK`, `•`); a
/// named key or a shortcut stays, as the app shows a masked line.
fn masked(l: Line) -> Line {
    const SHORTCUT_KEYS: &[&str] = &["ctrl", "control", "alt", "option", "cmd", "command", "win", "super", "meta"];
    let dot = |k: String| if lines::key_name(&k).chars().count() == 1 { "\u{2022}".to_string() } else { k };
    match l {
        Line::Type { .. } => Line::Type { text: PASSWORD_MASK.into() },
        Line::TypeElement { n, .. } => Line::TypeElement { n, text: PASSWORD_MASK.into() },
        Line::Press { keys } if keys.iter().any(|k| SHORTCUT_KEYS.contains(&k.as_str())) => Line::Press { keys },
        Line::Press { keys } => Line::Press { keys: keys.into_iter().map(dot).collect() },
        Line::Hold { key } => Line::Hold { key: dot(key) },
        other => other,
    }
}

/// An element as the brain describes it: a role then a quoted name.
fn element(note: &str) -> Option<String> {
    let note = note.trim();
    (note.contains('"') && !note.starts_with("held:")).then(|| note.to_string())
}

/// The line as a verb phrase, or None for a line with no action.
fn action(l: &Line) -> Option<String> {
    Some(match l {
        Line::Click { button: Button::Right, .. } => "Right-click".into(),
        Line::Click { button: Button::Middle, .. } => "Middle-click".into(),
        Line::Click { count, .. } if *count >= 3 => "Triple-click".into(),
        Line::Click { count: 2, .. } | Line::Double { .. } => "Double-click".into(),
        Line::Click { .. } => "Click".into(),
        Line::Drag { .. } => "Drag".into(),
        Line::Scroll { .. } => "Scroll".into(),
        Line::Move { .. } => "Move the pointer".into(),
        Line::Type { text } => format!("Type “{}”", short(text)),
        Line::TypeElement { text, .. } => format!("Type “{}”", short(text)),
        Line::Press { keys } => format!("Press {}", combo(keys)),
        Line::Hold { key } => format!("Hold {}", combo(std::slice::from_ref(key))),
        Line::Release { key } if key == "all" => "Let go of every key".into(),
        Line::Release { key } => format!("Let go of {}", combo(std::slice::from_ref(key))),
        Line::PressElement { .. } => "Click".into(),
        Line::FocusElement { .. } => "Focus".into(),
        Line::Open { target } => format!("Open {target}"),
        _ => return None,
    })
}

/// "control+shift+t" as "Ctrl+Shift+T".
fn combo(keys: &[String]) -> String {
    keys.iter()
        .flat_map(|k| k.split('+'))
        .filter(|k| !k.is_empty())
        .map(|k| match k.to_lowercase().as_str() {
            "control" | "ctrl" => "Ctrl".to_string(),
            "cmd" | "command" | "win" | "super" | "meta" => "Win".to_string(),
            "alt" | "option" => "Alt".to_string(),
            "return" | "enter" => "Enter".to_string(),
            "escape" | "esc" => "Esc".to_string(),
            "backspace" => "Backspace".to_string(),
            "delete" | "del" | "forwarddelete" => "Delete".to_string(),
            other => {
                let mut c = other.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().chain(c).collect(),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn short(text: &str) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 40 { format!("{}…", one.chars().take(39).collect::<String>()) } else { one }
}

/// The gate's reason in plain words, or None when it adds nothing.
fn why(reason: &str) -> Option<String> {
    let r = reason.trim();
    let r = r.strip_suffix(" (confirmations off)").unwrap_or(r);
    let lower = r.to_lowercase();
    let plain = if lower.starts_with("deletes") {
        "this deletes text".into()
    } else if lower.starts_with("sends") {
        "this sends it".into()
    } else if lower.starts_with("quits or closes") {
        "this quits or closes a window".into()
    } else if lower.starts_with("opens run or locks the pc") {
        "this opens Run or locks the PC".into()
    } else if lower.starts_with("risk ") || lower.starts_with("no usable risk score") {
        "the safety check asks you first".into()
    } else if r.starts_with(CONFIRM_SECURE_UNCHECKED) {
        // Its own words already say it plainly.
        CONFIRM_SECURE_UNCHECKED.into()
    } else if lower.starts_with("the focused element is unknown") {
        "SkyNet cannot tell what it would act on".into()
    } else if lower.starts_with("multiline text presses return") {
        "the text presses Enter".into()
    } else if lower.starts_with("a key or mouse button is held") {
        "a key or mouse button is held".into()
    } else if lower.starts_with("starts another skynet agent") {
        "this starts another SkyNet agent".into()
    } else if lower.starts_with("target is ") || r.is_empty() {
        return None; // said as "on …" already
    } else {
        // A rule's own words ("pays", "enters a password" ...).
        format!("this {}", r.split(':').next().unwrap_or(r).trim())
    };
    Some(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A learned password goes out of the text to type and out of nothing
    /// else, though it is a word of the question.
    #[test]
    fn a_learned_password_hides_only_what_would_be_typed() {
        let known: Vec<String> = ["Delete", "password", "380"].map(String::from).to_vec();
        let say = |summary: &str, reason| describe_without(summary, reason, None, &known);
        for (summary, reason) in [
            ("click 380 300 (button \"Delete\")", Some("deletes text")),
            ("type \"abc\"", Some(CONFIRM_SECURE_ENTRY)),
        ] {
            assert_eq!(say(summary, reason), describe(summary, reason, None));
        }
        let long = format!("type \"{} password\"", "word ".repeat(6));
        assert!(say(&long, None).contains(PASSWORD_MASK) && !say(&long, None).contains("pass"));
        for name in ["comma", "plus", "a"] {
            let said = say(&format!("press {name}"), Some(CONFIRM_SECURE_ENTRY));
            assert!(said.starts_with("Press \u{2022}"), "{name}: {said}");
        }
        assert_eq!(say("frobnicate password", None), format!("frobnicate {PASSWORD_MASK}"));
    }
    #[test]
    fn plain_words_for_what_where_and_why() {
        let deletes = Some("deletes: control+backspace");
        for (summary, reason, app, said) in [
            ("click 380 300", deletes, Some("notepad.exe"), "Click in notepad — this deletes text"),
            ("click 380 300", deletes, Some("Notepad"), "Click in Notepad — this deletes text"),
            ("click 612 488 (button \"Send\")", Some("target is button \"Send\""), None, "Click on button \"Send\""),
            ("press control+enter", Some("sends: control+enter"), None, "Press Ctrl+Enter — this sends it"),
            ("press forwarddelete", None, None, "Press Delete"),
            ("press ctrl+plus", None, None, "Press Ctrl+Plus"),
            ("press alt+f4", Some("quits or closes: alt+f4"), None, "Press Alt+F4 — this quits or closes a window"),
            (
                "type \"hi (there)\"",
                Some("risk 0.91 >= 0.5"),
                None,
                "Type “hi (there)” — the safety check asks you first",
            ),
            (
                "click 5 5 (held: shift)",
                Some("a key or mouse button is held (fast path withdrawn)"),
                None,
                "Click — a key or mouse button is held",
            ),
            ("right_click 5 5", None, None, "Right-click"),
            (
                "type \"•••••••\"",
                Some("enters text into a password field"),
                Some("skynet-fixture.exe"),
                "Type “•••••••” in skynet-fixture — this enters text into a password field",
            ),
            (
                "type \"•••••••\"",
                Some("SkyNet could not check whether this is a password field"),
                Some("skynet-fixture.exe"),
                "Type “•••••••” in skynet-fixture — SkyNet could not check whether this is a password field",
            ),
            (
                "press win+r",
                Some("opens Run or locks the PC: cmd+r"),
                None,
                "Press Win+R — this opens Run or locks the PC",
            ),
        ] {
            assert_eq!(describe(summary, reason, app), said, "{summary}");
        }
    }

    /// A confirmation for a password field (or one SkyNet could not check)
    /// never shows what would be typed, even if the brain sent it unmasked.
    #[test]
    fn a_password_field_confirmation_never_shows_the_text() {
        use skynet_client_core::protocol::{CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED, PASSWORD_MASK};
        for reason in [CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED] {
            for (summary, said) in [
                (format!("type \"{PASSWORD_MASK}\""), format!("Type “{PASSWORD_MASK}”")),
                ("type \"pw-test\"".to_string(), format!("Type “{PASSWORD_MASK}”")),
                ("type #4 \"pw-test\" (edit \"Password\")".to_string(), format!("Type “{PASSWORD_MASK}” on edit \"Password\"")),
                ("press q".to_string(), "Press •".to_string()),
                ("press shift+q".to_string(), "Press Shift+•".to_string()),
                ("hold 7".to_string(), "Hold •".to_string()),
                ("press enter".to_string(), "Press Enter".to_string()),
            ] {
                let shown = describe(&summary, Some(reason), None);
                assert!(!shown.contains("pw-test"), "{shown}");
                assert!(shown.starts_with(&said), "{summary}: {shown}");
                if summary.starts_with("press q") || summary.starts_with("hold") {
                    assert!(!shown.contains('q') && !shown.contains('7'), "{shown}");
                }
            }
        }
        // Any other reason: the text as it came.
        assert_eq!(describe("type \"hello\"", Some("risk 0.9 >= 0.5"), None), "Type “hello” — the safety check asks you first");
    }

    #[test]
    fn the_line_only_when_nothing_better_exists() {
        assert_eq!(describe("frobnicate 1 2", None, None), "frobnicate 1 2");
        assert_eq!(describe("frobnicate 1 2", Some("sends: x"), None), "frobnicate 1 2 — this sends it");
        assert_eq!(describe("  ", None, None), "");
        let notes = vec!["button \"OK\"", "held: shift"];
        assert_eq!(split("click 1 2 (button \"OK\") (held: shift)"), ("click 1 2", notes));
        assert_eq!(split("type \"a (b)\""), ("type \"a (b)\"", vec![]));
    }
}
