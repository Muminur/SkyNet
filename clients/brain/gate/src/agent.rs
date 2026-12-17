//! Typing a command that starts another SkyNet agent (public #63: under
//! --live the model retyped a `skynet run --live --yes-live ...` it saw on
//! screen into a terminal and pressed Return, at risk 0). Such a command
//! asks; one that also turns the new agent's checks off is refused. Port of
//! `starts_skynet_agent`, `at_command_position` and `join_continuations` in
//! `skynet/safety/gate.py`, with Python's patterns as written (translated by
//! `skynet_pycompat::pattern`, run on fancy-regex).
//!
//! Versions before the CLI took whole flag names only read `--yes` as
//! --yes-live and `--no-c` as --no-confirm, so prefixes still count. A
//! command typed in pieces is checked again on Return (the typed line).

use std::sync::OnceLock;

use fancy_regex::{Regex, RegexBuilder};
use skynet_pycompat::pattern::{Flags, translate};

use crate::rules::LINE_BREAKS;

/// Python's `_BREAKS`: every character that types as Return, for a
/// character class (the characters themselves; Python `re.escape`s them).
const BREAKS: &str = "\x03\n\x0b\x0c\r\x1c\x1d\x1e\u{85}\u{2028}\u{2029}";

const BACKTRACK_LIMIT: usize = 50_000_000;

struct Patterns {
    agent: Regex,
    command_end: Regex,
    quoted: Regex,
    quoted_separators: Regex,
    checks_off: Regex,
    continuation: Regex,
    crlf_continuation: Regex,
}

fn build(pattern: &str, flags: Flags) -> Regex {
    RegexBuilder::new(&translate(pattern, flags))
        .backtrack_limit(BACKTRACK_LIMIT)
        .build()
        .unwrap_or_else(|e| panic!("agent pattern {pattern:?}: {e}"))
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let plain = Flags::default();
        let ix = Flags { ignore_case: true, verbose: true, ..Flags::default() };
        let i = Flags { ignore_case: true, ..Flags::default() };
        let b = BREAKS;
        Patterns {
            // `_SKYNET_AGENT` (re.I | re.X).
            agent: build(
                &format!(
                    r#"(?:\A|(?<=[\s;&|(`'"{b}]))
        (?:
            (?:[\w.~:%$-]*[\\/])*(?:python[\d.]*|py)(?:\.exe)?['"]?(?:\s+-[\w.]+)*
            \s+-m\s+(?:skynet|skynet)(?:\.cli)?
          | (?:(?:uvx|pipx\s+run|uv\s+(?:tool\s+)?run)\s+)?
            (?:['"][^'"{b}]*[\\/]|(?:[\w.~:%$-]*[\\/])*)(?:skynet|skynet)(?:-client)?(?:\.exe)?['"]?
        )
        \s+(?:run|serve|connect|mcp)\b"#
                ),
                ix,
            ),
            command_end: build(&format!(r"[;&|`){b}]"), plain),
            // Separators inside quotes (a task text "open Notes (or
            // Pages); then") do not end the command; a line break does.
            quoted: build(&format!(r#"'[^'{b}]*'|"[^"{b}]*""#), plain),
            quoted_separators: build(r"[;&|`)]", plain),
            // --yes-live, --no-confirm and their prefixes; connect's
            // --confirmations off and --confirm yes.
            checks_off: build(
                r#"(?<!\S)(?:--y[\w-]*|--no-c[\w-]*|--confirmations(?:\s+|=)['"]?off\b|--confirm(?:\s+|=)['"]?yes\b)"#,
                i,
            ),
            continuation: build(&format!(r"\\[{b}]"), plain),
            crlf_continuation: build(r"\\\r\n", plain),
        }
    })
}

/// `pattern.sub(repl, text)` for patterns that never match the empty string.
/// An engine error (the backtrack limit) leaves the text as it is.
fn sub(re: &Regex, text: &str, mut repl: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in re.find_iter(text) {
        let Ok(m) = m else { break };
        out.push_str(&text[last..m.start()]);
        out.push_str(&repl(m.as_str()));
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
}

/// `join_continuations`: the text as the shell reads it after a backslash
/// before a line break: both gone, the lines joined with nothing between
/// them (`su\` Return `do` is `sudo`). Any character that types as Return
/// counts, and so does CR LF.
pub fn join_continuations(text: &str) -> String {
    let p = patterns();
    let once = sub(&p.crlf_continuation, text, |_| String::new());
    sub(&p.continuation, &once, |_| String::new())
}

/// Characters skipped back over before a command start (with any space).
const COMMAND_LEAD: &[char] = &[' ', '\t', '\'', '"', '(', '`'];

/// `at_command_position`: whether a shell starts a new command at byte
/// `start`: the start of the text or of a line (any line break), or after
/// `;` `&` `|` `$(`, also opening a subshell or backtick substitution there.
pub fn at_command_position(text: &str, start: usize) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let start = text[..start].chars().count();
    let mut j = start;
    while j > 0 && (COMMAND_LEAD.contains(&chars[j - 1]) || skynet_pycompat::text::is_space(chars[j - 1])) {
        j -= 1;
    }
    if j == 0 || matches!(chars[j - 1], ';' | '&' | '|') || LINE_BREAKS.contains(&chars[j - 1]) {
        return true;
    }
    if chars[j - 1] == '$' && chars.get(j) == Some(&'(') {
        return true;
    }
    chars[j..start].iter().any(|c| LINE_BREAKS.contains(c))
}

/// `starts_skynet_agent`: "deny" when the text runs a SkyNet agent with its
/// checks off, "confirm" when it runs one at all, else None. An engine error
/// (the backtrack limit) counts as a run with its checks off (fails closed).
pub fn starts_skynet_agent(text: &str) -> Option<&'static str> {
    let p = patterns();
    let mut found = None;
    let mut seen: Vec<String> = vec![];
    for v in [text.to_string(), crate::deny::normalize_for_deny(text)] {
        let t = sub(&p.continuation, &v, |_| String::new());
        if seen.contains(&t) {
            continue;
        }
        seen.push(t.clone());
        // Same length as `t`: separators in quotes become spaces.
        let masked = sub(&p.quoted, &t, |q| sub(&p.quoted_separators, q, |_| " ".into()));
        for m in p.agent.find_iter(&t) {
            let Ok(m) = m else { return Some("deny") };
            let end = match p.command_end.find_from_pos(&masked, m.end()) {
                Ok(e) => e.map_or(t.len(), |e| e.start()),
                Err(_) => return Some("deny"),
            };
            let args = &t[m.end()..end];
            if at_command_position(&t, m.start()) && p.checks_off.is_match(args).unwrap_or(true) {
                return Some("deny");
            }
            found = Some("confirm");
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_ask_and_checks_off_are_refused() {
        assert_eq!(starts_skynet_agent("skynet run --text hi"), Some("confirm"));
        assert_eq!(starts_skynet_agent("skynet run --live --yes-live"), Some("deny"));
        assert_eq!(starts_skynet_agent("echo hi\nskynet run --live --yes-live --text hi"), Some("deny"));
        assert_eq!(starts_skynet_agent("To try it, type skynet run --live --yes-live in a terminal"), Some("confirm"));
        assert_eq!(starts_skynet_agent("skynet run --live \\\n--yes-live --text hi"), Some("deny"));
        assert_eq!(starts_skynet_agent("uvx skynet serve"), Some("confirm"));
        assert_eq!(starts_skynet_agent("python -m skynet run --live --no-c --text hi"), Some("deny"));
        assert_eq!(
            starts_skynet_agent("skynet run --live --text \"open Notepad (or WordPad) and type hi\" --yes-live"),
            Some("deny")
        );
        assert_eq!(starts_skynet_agent("the skynet project"), None);
        assert_eq!(join_continuations("su\\\ndo ls"), "sudo ls");
        assert_eq!(join_continuations("su\\\r\ndo ls"), "sudo ls");
        assert!(at_command_position("a; b", 3) && !at_command_position("say b", 4) && at_command_position("$(b", 2));
    }
}
