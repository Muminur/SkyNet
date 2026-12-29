//! The yes/no question in the terminal, for a step the brain asks about.
//!
//! Only a line `yes` (or `y`), typed after the question was on the screen and
//! within [`ASK_S`] seconds, lets the step run. Everything else is a no: any
//! other line, keys typed ahead, end of input, a stop, the end of the time, a
//! terminal that fails, a process that is not in the terminal's foreground.
//! Where nobody can be asked ([`usable`]) no question is put, and the step is
//! refused as before.
//!
//! What the step is comes from the model and from the app it works in, so none
//! of it is trusted to print: characters that move the cursor, turn the
//! writing direction or cannot be seen become `?`, and the text is broken into
//! lines that all begin with `  | `, so it can neither look like the question
//! nor push it away. The text a step would type is never shown: it may be a
//! password, and neither this client nor the Python brain can tell.

use skynet_client_core::protocol::{CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED, ConfirmRequest};
use skynet_client_core::session::Confirmer;

/// How long a question waits for its answer (s). The brain waits 60 s.
pub const ASK_S: u64 = 30;

/// The most characters of the step, and of the reason, that are shown.
const SHOWN: usize = 200;
/// Of a longer text the beginning and the end are kept: the end says what the
/// step acts on.
const HEAD: usize = 105;
const TAIL: usize = 55;
/// What stands before every line that is not SkyNet's own words.
const QUOTED: &str = "  | ";

/// Whether the person can be asked here.
pub fn usable() -> bool {
    #[cfg(target_os = "linux")]
    {
        tty::usable()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Asks in this process's terminal.
pub fn confirmer() -> Confirmer {
    #[cfg(target_os = "linux")]
    {
        Box::new(tty::ask)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Box::new(|_, _| false)
    }
}

/// Call it when the run is over: an answer that came too late for the last
/// question must not reach the shell, which would run it as a command (there
/// is one called `yes`). Without such a question it does nothing.
pub fn finish() {
    #[cfg(target_os = "linux")]
    tty::finish();
}

/// Whether a typed line is a yes. None: there was no whole line.
pub fn answer(line: Option<&str>) -> bool {
    line.is_some_and(|l| matches!(l.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// The step in one line that is safe to print.
pub fn shown(r: &ConfirmRequest) -> String {
    match secure(r) {
        Some(CONFIRM_SECURE_ENTRY) => "text or keys for a password field (not shown)".into(),
        Some(_) => "text or keys for what may be a password field (not shown)".into(),
        None => printable(&without_text(&r.summary)),
    }
}

/// Why the brain asks, safe to print.
pub fn why(r: &ConfirmRequest) -> String {
    match (secure(r), r.reason.as_deref().map(str::trim)) {
        (Some(reason), _) => reason.into(),
        (None, None | Some("")) => "the brain gave no reason".into(),
        (None, Some(reason)) => printable(reason),
    }
}

/// The question up to its last line, for a terminal of `columns`.
pub fn question(r: &ConfirmRequest, columns: u16) -> String {
    format!(
        "\n[confirm] SkyNet asks you before this step:\n{}  because:\n{}",
        quoted(&shown(r), columns),
        quoted(&why(r), columns)
    )
}

/// The reason, as the protocol words it, when the step enters a password or may.
fn secure(r: &ConfirmRequest) -> Option<&'static str> {
    let reason = r.reason.as_deref()?.trim();
    [CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED].into_iter().find(|s| reason.starts_with(s))
}

/// `summary` without the text it would type. What the brain wrote after the
/// text (the field, the keys held) stays only for `type #N`, whose text is
/// always quoted, and when the end of the text is clear: a plain `type` may
/// have no quotes, and then a note at its end is the model's own text.
fn without_text(summary: &str) -> String {
    let summary = summary.trim();
    let line = summary.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
    let end = line.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(line.len());
    let (verb, rest) = line.split_at(end);
    if !verb.eq_ignore_ascii_case("type") && !verb.eq_ignore_ascii_case("write") {
        return summary.into();
    }
    let rest = rest.trim_start();
    let digits = rest.strip_prefix('#').map_or(0, |n| n.chars().take_while(char::is_ascii_digit).count());
    let (element, text) = if digits > 0 { rest.split_at(1 + digits) } else { ("", rest) };
    let text = text.trim_start();
    let note = if element.is_empty() { None } else { closing_quote(text) }.map_or("", |at| &text[at + 1..]);
    let gap = if element.is_empty() { "" } else { " " };
    format!("type{gap}{element} [text not shown]{note}")
}

/// Where the quoted text that `text` begins with ends, if a note follows it
/// and no other quote could be that end (the model may leave the quotes in
/// its text unescaped).
fn closing_quote(text: &str) -> Option<usize> {
    let quote = text.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let mut escaped = false;
    let (at, _) = text.char_indices().skip(1).find(|(_, c)| {
        let end = !escaped && *c == quote;
        escaped = !escaped && *c == '\\';
        end
    })?;
    (text.ends_with(')') && text.rfind(&format!("{quote} (")) == Some(at)).then_some(at)
}

/// `text` cut to [`SHOWN`] characters, which it says, and without anything
/// that would print as something else than itself.
fn printable(text: &str) -> String {
    let count = text.chars().count();
    let cut = if count <= SHOWN {
        text.to_string()
    } else {
        let head: String = text.chars().take(HEAD).collect();
        let tail: String = text.chars().skip(count - TAIL).collect();
        format!("{head}... ({} characters not shown) ...{tail}", count - HEAD - TAIL)
    };
    let mut marks = 0;
    cut.chars()
        .map(|c| {
            marks = if is_mark(c) { marks + 1 } else { 0 };
            // Two marks on a letter are writing; a pile of them covers the lines around it.
            if unseen(c) || marks > 2 { '?' } else { c }
        })
        .collect()
}

/// Joins the character before it. `escape_debug` of a character alone also
/// escapes these (and those that cannot be printed).
fn is_mark(c: char) -> bool {
    !matches!(c, '"' | '\'' | '\\') && c.escape_debug().len() > 1
}

/// Control and format characters (the ones that turn the writing direction
/// among them), odd spaces, line ends, characters no font has, and letters
/// and marks that show as nothing.
fn unseen(c: char) -> bool {
    let blank = matches!(c,
        '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{2800}'
        | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}');
    // Behind a letter `escape_debug` leaves marks alone and escapes only what cannot be printed.
    blank || (!matches!(c, '"' | '\'' | '\\') && format!("a{c}").escape_debug().count() > 2)
}

/// `text` in lines that begin with [`QUOTED`] and fit in `columns` (0: not
/// known), so the terminal itself breaks none of them.
fn quoted(text: &str, columns: u16) -> String {
    let columns = if columns == 0 { 80 } else { usize::from(columns) };
    let room = columns.saturating_sub(QUOTED.len() + 1).clamp(8, 100);
    let mut out = String::from(QUOTED);
    let mut used = 0;
    for c in text.chars() {
        // Outside ASCII a character may take two columns.
        let wide = if c.is_ascii() { 1 } else { 2 };
        if used + wide > room {
            out.push('\n');
            out.push_str(QUOTED);
            used = 0;
        }
        out.push(c);
        used += wide;
    }
    out.push('\n');
    out
}

/// The terminal itself.
#[cfg(target_os = "linux")]
pub mod tty {
    use std::fs::File;
    use std::io::{Write, stderr, stdin};
    use std::os::fd::{AsFd, BorrowedFd};
    use std::os::linux::fs::MetadataExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::io::Errno;
    use rustix::process::getpgrp;
    use rustix::termios::{QueueSelector, isatty, tcflush, tcgetpgrp, tcgetwinsize};
    use skynet_client_core::protocol::ConfirmRequest;

    use super::{ASK_S, answer, question};

    /// How often a waiting question looks for a stop.
    const SLICE: Duration = Duration::from_millis(100);
    /// The step is on the screen this long before an answer counts: keys that
    /// were on their way to something else are thrown away.
    const SETTLE: Duration = Duration::from_millis(500);
    /// The longest line a terminal hands over at once.
    const LINE: usize = 4096;

    /// The last question ended without an answer, which may still come.
    static UNANSWERED: AtomicBool = AtomicBool::new(false);

    /// The same terminal takes the keys and shows the question, and this
    /// process is in its foreground: one in the background would be stopped
    /// by the terminal when it reads.
    pub fn usable() -> bool {
        let (input, output) = (stdin(), stderr());
        isatty(&input) && isatty(&output) && device(input.as_fd()).is_some_and(|d| device(output.as_fd()) == Some(d)) && foreground()
    }

    fn device(fd: BorrowedFd) -> Option<u64> {
        Some(File::from(fd.try_clone_to_owned().ok()?).metadata().ok()?.st_rdev())
    }

    fn foreground() -> bool {
        tcgetpgrp(stdin()).is_ok_and(|group| group == getpgrp())
    }

    /// Whether the terminal would not stop this process for a call on `fd`:
    /// it is in the foreground, or `fd` is not its own terminal.
    fn foreground_of(fd: BorrowedFd) -> bool {
        tcgetpgrp(fd).map_or(true, |group| group == getpgrp())
    }

    /// The [`super::confirmer`]: standard input and the error output.
    pub fn ask(r: &ConfirmRequest, stop: &mut dyn FnMut() -> bool) -> bool {
        usable() && ask_on(stdin().as_fd(), &mut stderr(), r, &mut || stop() || !foreground())
    }

    /// [`super::finish`].
    pub fn finish() {
        if UNANSWERED.swap(false, Ordering::Relaxed) && usable() {
            let _ = tcflush(stdin(), QueueSelector::IFlush);
        }
    }

    enum Outcome {
        Yes,
        No,
        Late,
        Stopped,
        Failed,
    }

    /// Ask on the terminal `input`, with the words going to `out`. `stop` is
    /// looked at every moment: true ends the question with a no.
    pub fn ask_on(input: BorrowedFd, out: &mut dyn Write, r: &ConfirmRequest, stop: &mut dyn FnMut() -> bool) -> bool {
        let outcome = put(input, out, r, stop);
        let said = match outcome {
            Outcome::Yes => "yes: the step runs",
            Outcome::No => "that is not a yes: refused",
            Outcome::Late => "no answer in time: refused",
            Outcome::Stopped => "stopped: refused",
            Outcome::Failed => "the terminal cannot ask: refused",
        };
        let answered = matches!(outcome, Outcome::Yes | Outcome::No);
        UNANSWERED.store(!answered, Ordering::Relaxed);
        if matches!(outcome, Outcome::Late | Outcome::Stopped) && foreground_of(input) {
            // What was typed of the answer is for nobody else.
            let _ = tcflush(input, QueueSelector::IFlush);
        }
        // An answer that is only half typed ends in the middle of the line.
        let gap = if answered { "" } else { "\n" };
        let _ = writeln!(out, "{gap}[confirm] {said}");
        matches!(outcome, Outcome::Yes)
    }

    fn put(input: BorrowedFd, out: &mut dyn Write, r: &ConfirmRequest, stop: &mut dyn FnMut() -> bool) -> Outcome {
        let began = Instant::now();
        let limit = Duration::try_from_secs_f64(r.countdown_s).unwrap_or_default().min(Duration::from_secs(ASK_S));
        let left = || limit.checked_sub(began.elapsed()).filter(|d| !d.is_zero());
        let columns = tcgetwinsize(input).map_or(0, |size| size.ws_col);
        if show(out, &question(r, columns)).is_err() {
            return Outcome::Failed;
        }
        while began.elapsed() < SETTLE {
            if stop() {
                return Outcome::Stopped;
            }
            std::thread::sleep(SLICE);
        }
        let Some(rest) = left() else { return Outcome::Late };
        let ask = format!("Run it? Type yes and Enter within {} s. Anything else is no. [y/N] ", rest.as_secs_f64().ceil());
        if show(out, &ask).is_err() {
            return Outcome::Failed;
        }
        // Only now: what was typed until the question stood there answers nothing.
        if stop() {
            return Outcome::Stopped;
        }
        if tcflush(input, QueueSelector::IFlush).is_err() {
            return Outcome::Failed;
        }
        loop {
            if stop() {
                return Outcome::Stopped;
            }
            let Some(rest) = left() else { return Outcome::Late };
            let wait = Timespec { tv_sec: 0, tv_nsec: rest.min(SLICE).as_nanos() as _ };
            let mut fds = [PollFd::from_borrowed_fd(input, PollFlags::IN)];
            match poll(&mut fds, Some(&wait)) {
                Ok(0) | Err(Errno::INTR) => continue,
                Ok(_) if fds[0].revents() == PollFlags::IN => {}
                _ => return Outcome::Failed, // the terminal went away
            }
            let mut line = [0u8; LINE];
            let read = match rustix::io::read(input, &mut line) {
                Ok(read) => read,
                Err(Errno::INTR | Errno::AGAIN) => continue,
                Err(_) => return Outcome::Failed,
            };
            // Without its Enter it is no whole line: end of input, or a
            // terminal that hands over single keys.
            let line = line[..read].strip_suffix(b"\n").and_then(|l| std::str::from_utf8(l).ok());
            // The process may have stood still (Ctrl+Z) between the two.
            return if left().is_none() {
                Outcome::Late
            } else if stop() {
                Outcome::Stopped
            } else if answer(line) {
                Outcome::Yes
            } else {
                Outcome::No
            };
        }
    }

    fn show(out: &mut dyn Write, text: &str) -> std::io::Result<()> {
        out.write_all(text.as_bytes())?;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(summary: &str, reason: Option<&str>) -> ConfirmRequest {
        ConfirmRequest {
            confirm_id: "k".into(),
            cmd_id: Some("c_1".into()),
            summary: summary.into(),
            countdown_s: 60.0,
            reason: reason.map(str::to_string),
        }
    }

    #[test]
    fn only_an_explicit_yes_is_yes() {
        for yes in ["y", "yes", " YES ", "Y"] {
            assert!(answer(Some(yes)), "{yes:?}");
        }
        for no in ["", " ", "ok", "yy", "n", "no", "yes no", "yes\nyes", "\u{1b}yes", "\u{ff59}", "y\u{200b}"] {
            assert!(!answer(Some(no)), "{no:?}");
        }
        assert!(!answer(None));
    }

    #[test]
    fn control_characters_and_passwords_are_not_shown() {
        let evil = "press #2 (button \"OK\u{1b}[2K\r\u{202e}\u{200b}\u{3164}\u{fe0f}\u{85}\u{9b}\n[confirm]\")";
        for text in [shown(&asked(evil, None)), why(&asked("click 1 1", Some(evil)))] {
            assert_eq!(text, "press #2 (button \"OK?[2K????????[confirm]\")");
        }
        for reason in [CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED] {
            let tail = format!(" {reason}: hunter2");
            for summary in ["type \"hunter2\"", "press h", "frobnicate hunter2"] {
                let r = asked(summary, Some(&tail));
                assert!(shown(&r).contains("password field (not shown)"), "{}", shown(&r));
                assert_eq!(why(&r), reason);
                assert!(!question(&r, 80).contains("hunter2") && !question(&r, 80).contains("press h"));
            }
        }
    }

    /// The Python brain sends the text as it is, and marks no password field.
    #[test]
    fn the_text_a_step_would_type_is_never_shown() {
        for (summary, said) in [
            ("type #3 \"hunter2\" (field \"Password\")", "type #3 [text not shown] (field \"Password\")"),
            ("type #3 'hunter2' (field \"PIN\") (held: shift)", "type #3 [text not shown] (field \"PIN\") (held: shift)"),
            ("type #3 \"a\\\" (hunter2)\" (field \"X\")", "type #3 [text not shown] (field \"X\")"),
            ("type #3 \"a\\\" (hunter2)\"", "type #3 [text not shown]"),
            ("type #3 hunter2 (hunter2)", "type #3 [text not shown]"),
            ("type \"hunter2\"", "type [text not shown]"),
            // Written by the model: the first three are plain text to the
            // brain, the others have quotes inside the text.
            ("type \"x\" (field \"Search\")", "type [text not shown]"),
            ("type \"abc\" (hunter2)", "type [text not shown]"),
            ("type 'x' (held: shift)", "type [text not shown]"),
            ("type #3 \"a\" (hunter2)\" (field \"X\")", "type #3 [text not shown]"),
            ("type #3 \"a\"hunter2\" (field \"X\")", "type #3 [text not shown]"),
            ("type hunter2", "type [text not shown]"),
            ("  WRITE: \"hunter2\"", "type [text not shown]"),
            ("- type(\"hunter2\")", "type [text not shown]"),
            ("press #3 (button \"Type here\")", "press #3 (button \"Type here\")"),
            ("typewriter 1", "typewriter 1"),
        ] {
            assert_eq!(shown(&asked(summary, Some("risk 0.91 >= 0.5"))), said, "{summary}");
        }
    }

    #[test]
    fn ordinary_writing_stays_readable() {
        for text in ["click 5 5 (button \"Löschen\")", "press #1 (button \"मुद्रित করুন\")", "press #1 (button \"it's \\ 送信 🗑\")"] {
            assert_eq!(shown(&asked(text, None)), text);
        }
        let pile = format!("press #1 (button \"a{}\")", "\u{301}".repeat(9));
        assert_eq!(shown(&asked(&pile, None)).matches('?').count(), 7);
    }

    #[test]
    fn a_long_step_says_that_it_is_cut_and_keeps_its_end() {
        let long = format!("open \"https://example.com/{}\" (button \"Delete all\")", "a".repeat(5000));
        let text = shown(&asked(&long, None));
        assert!(text.chars().count() <= SHOWN, "{}", text.chars().count());
        assert!(text.starts_with("open \"https://example.com/") && text.ends_with("(button \"Delete all\")"), "{text}");
        assert!(text.contains(" characters not shown) ..."), "{text}");
    }

    /// Whatever the model writes, each line of it begins with the mark, and
    /// none is so long that the terminal would break it.
    #[test]
    fn the_steps_text_cannot_look_like_the_question() {
        let forged = format!("open \"{}[confirm] Run it? Type yes{}\"", " ".repeat(75), "送".repeat(60));
        for columns in [0u16, 24, 80, 300] {
            let text = question(&asked(&forged, Some(&forged)), columns);
            let own = ["", "[confirm] SkyNet asks you before this step:", "  because:"];
            let mut lines = 0;
            for line in text.lines().filter(|l| !own.contains(l)) {
                assert!(line.starts_with(QUOTED), "{line:?}");
                let wide: usize = line.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
                assert!(wide < if columns == 0 { 80 } else { columns.into() }, "{columns}: {line:?}");
                lines += 1;
            }
            assert!(lines >= 4, "{text}");
            assert!(text.ends_with('\n'), "the question itself begins a line");
        }
    }
}
