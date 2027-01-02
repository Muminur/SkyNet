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
//! nor push it away. The text of `type #N` is shown, since it is often the
//! danger itself, but not when the field or the reason speaks of a password
//! or another credential.
//!
//! A step this client could not run after a yes is refused without a question
//! ([`cannot_run`]), and so is every step once two questions in a row got no
//! answer: nobody is there.

use skynet_client_core::lines::{self, Line};
use skynet_client_core::protocol::{CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED, ConfirmRequest, Mode, PASSWORD_MASK};
use skynet_client_core::safety::check_mode;
use skynet_client_core::session::Confirmer;

use crate::input::BACKGROUND_REFUSAL;

/// How long a question waits for its answer (s). The brain waits 60 s.
pub const ASK_S: u64 = 30;
/// So many questions in a row without an answer, and no more are put.
pub const UNANSWERED_MOST: u32 = 2;

/// The most characters of the step, and of the reason, that are shown.
const STEP: usize = 600;
const REASON: usize = 200;
/// What stands before every line that is not SkyNet's own words.
const QUOTED: &str = "  | ";

/// Words in the name of a field that takes a password or another credential,
/// anywhere in it (Bestätigungscode): the password, card, code, secret and
/// wallet words of the brain's list (`_SENSITIVE_LATIN` and `_SENSITIVE_OTHER`
/// in `src/skynet/safety/gate.py`). Its names, addresses and accounts are left
/// out: what goes into those is shown.
const CREDENTIAL: &[&str] = &[
    "passw", "passc", "passphrase", "pwd", "kennw", "wachtw", "hasł", "hasl", "contrase", "senha", "mot de passe", "mdp",
    "parola", "clave", "sifre", "şifre", "sandi", "losenord", "lösenord", "salasana", "heslo", "jelsz", "mat khau",
    "mật khẩu", "card", "karte", "tarjeta", "cartão", "cartao", "kaart", "karta", "thẻ", "cvv", "cvc", "csc", "cvn",
    "security", "maiden", "bestätig", "bestatig", "weryfik", "sicherheits",
    "sécurité", "securite", "seguridad", "segurança", "seguranca", "sicurezza", "beveilig", "authent",
    "cryptogramme", "prüfziffer", "pruefziffer", "iban", "code", "codice", "código", "codigo", "kod", "one-time",
    "one time", "einmal", "token", "secret", "geheim", "segredo", "secreto", "apikey", "api-key", "credential",
    "private key", "seed", "mnemonic", "wallet", "recovery", "2fa", "mfa", "карт", "код", "пароль", "парол", "секрет",
    "ключ", "بطاق", "رمز", "كود", "كلمة المرور", "كلمة السر", "سري", "مفتاح", "कार्ड", "कोड", "पासवर्ड", "पिन", "ओटीपी",
    "卡", "码", "碼", "密", "助记", "助記", "私钥", "私鑰", "カード", "コード", "パスワード", "暗証", "秘密", "카드", "코드",
    "비밀번호", "암호", "비밀",
];
/// The same as whole words only: a "keyboard" is no key, and "Digite uma
/// mensagem" asks for a message.
const CREDENTIAL_WORDS: &[&str] = &[
    "pin", "pins", "key", "keys", "otp", "pass", "ssn", "пин", "phrase", "carte", "digit", "digits", "ziffer", "ziffern",
    "chiffre", "chiffres", "dígito", "dígitos", "cifra", "cifras", "cifre", "verify", "verification", "vérification",
    "verificación", "verificação", "verifica", "auth",
];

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

/// Asks in this process's terminal, for a run in `mode`; `bound`: it has an
/// app of its own (`--private`).
pub fn confirmer(mode: Mode, bound: bool) -> Confirmer {
    #[cfg(target_os = "linux")]
    {
        let mut asker = tty::Asker::new(mode, bound);
        Box::new(move |r, stop| asker.ask(r, stop))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mode, bound);
        Box::new(|_, _| false)
    }
}

/// Call it when the run is over: what was typed at a question and not read
/// must not reach the shell, which would run it as a command (there is one
/// called `yes`). Without a question it does nothing.
pub fn finish() {
    #[cfg(target_os = "linux")]
    tty::finish();
}

/// Why this client could not run the step even after a yes, in the words it
/// would then answer the brain with. None: it can, or it only plans (Dry-run).
pub fn cannot_run(summary: &str, mode: Mode, bound: bool) -> Option<String> {
    if mode == Mode::DryRun {
        return None;
    }
    if let Err(why) = check_mode(mode, None, false, bound) {
        return Some(why);
    }
    let (verb, element, rest) = split(summary);
    // The text of `type #N` has its own checks: here only the kind of line counts.
    let bare = format!("{verb} {element} \"x\"");
    let line = lines::parse(if verb_is_type(verb) { &bare } else { bare.trim_end_matches(" \"x\"") });
    let why = match line {
        Ok(Line::TypeElement { .. }) => return None,
        // A press on these would take the focus, and so the front.
        Ok(Line::PressElement { .. }) if !["(field", "(combobox", "(document"].iter().any(|r| rest.trim_start().starts_with(r)) => {
            return None;
        }
        Ok(Line::PressElement { .. } | Line::FocusElement { .. }) => {
            "background_focus: focusing would steal the foreground in Background mode"
        }
        _ if verb.eq_ignore_ascii_case("open") => "bad_command: this client cannot open apps or folders yet",
        _ => BACKGROUND_REFUSAL,
    };
    Some(why.into())
}

/// How long the question waits: the brain's own time, at most [`ASK_S`].
pub fn limit(countdown_s: f64) -> std::time::Duration {
    let most = std::time::Duration::from_secs(ASK_S);
    std::time::Duration::try_from_secs_f64(countdown_s).unwrap_or_default().min(most)
}

/// Whether a typed line is a yes. None: there was no whole line.
pub fn answer(line: Option<&str>) -> bool {
    line.is_some_and(|l| matches!(l.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// The step in one line that is safe to print.
pub fn shown(r: &ConfirmRequest) -> String {
    let summary = r.summary.trim();
    let (verb, element, rest) = split(summary);
    let kind = secure(r).map(|s| {
        if s == CONFIRM_SECURE_ENTRY { "it goes into a password field" } else { "it may go into a password field" }
    });
    if !verb_is_type(verb) {
        return match kind {
            Some(why) => format!("a step whose words are not shown: {why}"),
            None => printable(summary, STEP),
        };
    }
    if element.is_empty() {
        // A note after it cannot be told from the model's own text: a plain
        // `type` may have no quotes.
        let why = kind.unwrap_or("SkyNet cannot tell which field it goes to");
        return format!("type {}", not_shown(Some(rest), why));
    }
    let (text, note) = match text_and_note(rest) {
        Some((text, note)) => (Some(text), note),
        None => (None, rest),
    };
    let target = r.reason.as_deref().and_then(|why| why.trim().strip_prefix("target is ")).unwrap_or("");
    let why = kind.or_else(|| {
        (credential(note) || credential(target)).then_some("the field's name speaks of a password, a code or a key")
    });
    match (text, why) {
        // The Rust brain hides it: the dots are not the text.
        (Some(text), None) if unquoted(text) == PASSWORD_MASK => {
            printable(&format!("type {element} [text not shown: the brain did not send it]{note}"), STEP)
        }
        (Some(text), Some(why)) => {
            let note = if kind.is_some() { "" } else { note };
            printable(&format!("type {element} {}{note}", not_shown(Some(text), why)), STEP)
        }
        (None, Some(why)) => printable(&format!("type {element} {}", not_shown(None, why)), STEP),
        (Some(text), None) => printable(&format!("type {element} {text}{note}"), STEP),
        (None, None) => printable(&format!("type {element} [where its text ends is not clear] {rest}"), STEP),
    }
}

/// What is said in place of a text. None: where it ends is not clear.
fn not_shown(text: Option<&str>, why: &str) -> String {
    let Some(text) = text.map(unquoted) else {
        return format!("[text not shown: {why}; where it ends is not clear]");
    };
    if text == PASSWORD_MASK {
        return format!("[text not shown: {why}]");
    }
    let lines = if text.contains(['\n', '\r']) { "with a line break" } else { "no line break" };
    format!("[text not shown: {why}; characters: {}, {lines}]", text.chars().count())
}

/// The text of a line as it would be typed.
fn unquoted(text: &str) -> String {
    match lines::parse(&format!("type {text}")) {
        Ok(Line::Type { text }) => text,
        _ => text.into(),
    }
}

/// Whether `name` names a credential.
fn credential(name: &str) -> bool {
    // The Turkish capital of i becomes an i and a dot of its own.
    let name = name.to_lowercase().replace('\u{307}', "");
    CREDENTIAL.iter().any(|w| name.contains(w)) || name.split(|c: char| !c.is_alphanumeric()).any(|w| CREDENTIAL_WORDS.contains(&w))
}

/// Why the brain asks, safe to print.
pub fn why(r: &ConfirmRequest) -> String {
    match (secure(r), r.reason.as_deref().map(str::trim)) {
        (Some(reason), _) => reason.into(),
        (None, None | Some("")) => "the brain gave no reason".into(),
        (None, Some(reason)) => printable(reason, REASON),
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

/// What is said of a step that is refused without a question.
pub fn refusal(r: &ConfirmRequest, why: &str, columns: u16) -> String {
    format!("\n[confirm] refused without a question:\n{}  because:\n{}", quoted(&shown(r), columns), quoted(why, columns))
}

/// A line of the run's output for a terminal: the model's sentences and the
/// app's errors are in it. A line break stays one, and the next line says that
/// it belongs to the same text; so does every row of a line that is too long
/// for a terminal of `columns` (0: not known).
pub fn output_line(line: &str, columns: u16) -> String {
    let rows = line.lines().enumerate().map(|(i, l)| {
        let first = if i == 0 { "" } else { QUOTED };
        rows(&clean(&l.replace('\t', " ")), first, columns, usize::MAX)
    });
    rows.collect::<Vec<_>>().join("\n")
}

/// How wide the terminal is that shows the questions (0: not known).
pub fn columns() -> u16 {
    #[cfg(target_os = "linux")]
    {
        tty::columns()
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// The reason, as the protocol words it, when the step enters a password or may.
fn secure(r: &ConfirmRequest) -> Option<&'static str> {
    let reason = r.reason.as_deref()?.trim();
    [CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED].into_iter().find(|s| reason.starts_with(s))
}

/// The verb of `summary`, its element (`#3`, or nothing) and the rest.
fn split(summary: &str) -> (&str, &str, &str) {
    let line = summary.trim().trim_start_matches(|c: char| !c.is_ascii_alphabetic());
    let end = line.find(|c: char| !c.is_ascii_alphabetic() && c != '_').unwrap_or(line.len());
    let (verb, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let digits = rest.strip_prefix('#').map_or(0, |n| n.chars().take_while(char::is_ascii_digit).count());
    let (element, rest) = if digits > 0 { rest.split_at(1 + digits) } else { ("", rest) };
    (verb, element, rest.trim_start())
}

fn verb_is_type(verb: &str) -> bool {
    verb.eq_ignore_ascii_case("type") || verb.eq_ignore_ascii_case("write")
}

/// The quoted text that `rest` of a `type #N` begins with, and what the brain
/// wrote after it (the field, the keys held). None when more than one quote
/// could be the end of the text: the model may leave the quotes in its text
/// unescaped, and then a "field" in it could be the model's own.
fn text_and_note(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    if !rest.ends_with(')') {
        return Some((rest, "")); // the text is always quoted, so nothing follows it
    }
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let mut escaped = false;
    let (at, _) = rest.char_indices().skip(1).find(|(_, c)| {
        let end = !escaped && *c == quote;
        escaped = !escaped && *c == '\\';
        end
    })?;
    (rest.rfind(&format!("{quote} (")) == Some(at)).then(|| rest.split_at(at + 1))
}

/// `text` cut to `most` characters, which it says, and [`clean`]. Of a longer
/// text the beginning and the end are kept: the end says what the step acts on.
fn printable(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        return clean(text);
    }
    let room = most - 40; // for the words between them
    let (head, tail) = (room - room / 3, room / 3);
    let first: String = text.chars().take(head).collect();
    let last: String = text.chars().skip(count - tail).collect();
    clean(&format!("{first}... ({} characters not shown) ...{last}", count - room))
}

/// `text` without anything that would print as something else than itself.
fn clean(text: &str) -> String {
    let mut marks = 0;
    text.chars()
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
    rows(text, QUOTED, columns, 104) + "\n"
}

/// `text` in rows of a terminal of `columns`, at most `most` wide: the first
/// begins with `first`, the others with [`QUOTED`].
fn rows(text: &str, first: &str, columns: u16, most: usize) -> String {
    let columns = if columns == 0 { 80 } else { usize::from(columns) };
    // One column stays free: some terminals break a line that fills the last one.
    let room = columns.saturating_sub(1).clamp(QUOTED.len() + 8, most);
    let mut out = String::from(first);
    let mut used = first.len();
    for c in text.chars() {
        // Outside ASCII a character may take two columns.
        let wide = if c.is_ascii() { 1 } else { 2 };
        if used + wide > room {
            out.push('\n');
            out.push_str(QUOTED);
            used = QUOTED.len();
        }
        out.push(c);
        used += wide;
    }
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
    use skynet_client_core::protocol::{ConfirmRequest, Mode};

    use super::{UNANSWERED_MOST, answer, cannot_run, limit, question, refusal};

    /// How often a waiting question looks for a stop.
    const SLICE: Duration = Duration::from_millis(100);
    /// The step is on the screen this long before an answer counts: keys that
    /// were on their way to something else are thrown away.
    const SETTLE: Duration = Duration::from_millis(500);
    /// The longest line a terminal hands over at once.
    const LINE: usize = 4096;

    /// A question was put: something typed at it may still be unread.
    static ASKED: AtomicBool = AtomicBool::new(false);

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

    /// [`super::finish`].
    pub fn finish() {
        if ASKED.swap(false, Ordering::Relaxed) && usable() {
            let _ = tcflush(stdin(), QueueSelector::IFlush);
        }
    }

    /// Puts the questions of one run ([`super::confirmer`]).
    pub struct Asker {
        mode: Mode,
        bound: bool,
        /// How many questions in a row got no answer.
        unanswered: u32,
    }

    /// [`super::columns`].
    pub fn columns() -> u16 {
        tcgetwinsize(stdin()).or_else(|_| tcgetwinsize(std::io::stdout())).map_or(0, |size| size.ws_col)
    }

    enum Outcome {
        Yes,
        No,
        Late,
        Stopped,
        Failed,
    }

    impl Asker {
        pub fn new(mode: Mode, bound: bool) -> Self {
            Asker { mode, bound, unanswered: 0 }
        }

        /// On standard input and the error output.
        pub fn ask(&mut self, r: &ConfirmRequest, stop: &mut dyn FnMut() -> bool) -> bool {
            usable() && self.ask_on(stdin().as_fd(), &mut stderr(), r, &mut || stop() || !foreground())
        }

        /// Ask on the terminal `input`, with the words going to `out`. `stop` is
        /// looked at every moment: true ends the question with a no.
        pub fn ask_on(
            &mut self,
            input: BorrowedFd,
            out: &mut dyn Write,
            r: &ConfirmRequest,
            stop: &mut dyn FnMut() -> bool,
        ) -> bool {
            if let Some(why) = cannot_run(&r.summary, self.mode, self.bound) {
                let columns = tcgetwinsize(input).map_or(0, |size| size.ws_col);
                let _ = show(out, &refusal(r, &why, columns));
                return false;
            }
            if self.unanswered >= UNANSWERED_MOST {
                return false; // said when the last one ended
            }
            ASKED.store(true, Ordering::Relaxed);
            let outcome = put(input, out, r, stop);
            let said = match outcome {
                Outcome::Yes if self.mode == Mode::DryRun => "yes: sent (Dry-run only plans it)",
                Outcome::Yes => "yes: sent",
                Outcome::No => "that is not a yes: refused",
                Outcome::Late => "no answer in time: refused",
                Outcome::Stopped => "stopped: refused",
                Outcome::Failed => "the terminal cannot ask: refused",
            };
            let answered = matches!(outcome, Outcome::Yes | Outcome::No);
            match outcome {
                Outcome::Late => self.unanswered += 1,
                _ if answered => self.unanswered = 0,
                _ => {}
            }
            if matches!(outcome, Outcome::Late | Outcome::Stopped) && foreground_of(input) {
                // What was typed of the answer is for nobody else.
                let _ = tcflush(input, QueueSelector::IFlush);
            }
            // An answer that is only half typed ends in the middle of the line.
            let gap = if answered { "" } else { "\n" };
            let _ = writeln!(out, "{gap}[confirm] {said}");
            if self.unanswered == UNANSWERED_MOST && !answered {
                let _ = writeln!(out, "[confirm] nobody answers: every further step that needs a yes is refused");
            }
            matches!(outcome, Outcome::Yes)
        }
    }

    fn put(input: BorrowedFd, out: &mut dyn Write, r: &ConfirmRequest, stop: &mut dyn FnMut() -> bool) -> Outcome {
        let began = Instant::now();
        let limit = limit(r.countdown_s);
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
        assert_eq!(shown(&asked("type #2 \"a\u{1b}[2Kb\"", None)), "type #2 \"a?[2Kb\"");
        for reason in [CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED] {
            let tail = format!(" {reason}: hunter2");
            for summary in ["type \"hunter2\"", "type #3 \"hunter2\" (field \"x hunter2\")", "press h", "frobnicate hunter2"] {
                let r = asked(summary, Some(&tail));
                assert!(shown(&r).contains("not shown") && shown(&r).contains("password field"), "{}", shown(&r));
                assert_eq!(shown(&r).contains("characters: 7, no line break"), summary.starts_with("type"), "{}", shown(&r));
                assert_eq!(why(&r), reason);
                assert!(!question(&r, 80).contains("hunter2") && !question(&r, 80).contains("press h"));
            }
        }
    }

    /// The text is often the danger itself: "pay 1000 to Sam", a shell command.
    #[test]
    fn the_text_of_an_element_line_is_shown_and_a_credential_is_not() {
        let reason = Some("risk 0.91 >= 0.5");
        let say = |summary: &str| shown(&asked(summary, reason));
        for whole in [
            "type #3 \"I quit\\n\" (field \"Message\")",
            "type #3 'rm -rf ~' (terminal \"Shell\") (held: shift)",
            "type #3 \"a\\\" (b)\" (field \"Keyboard search\")",
            "type #3 \"a\\\" (b)\"",
            "type #12 \"12 Main St\" (field \"Address\")",
            "type #3 \"pay Sam 1000\" (field \"Digite uma mensagem\")",
            "type #3 \"hi\" (field \"Message to Carter, author and passenger\")",
        ] {
            assert_eq!(say(whole), whole);
        }
        for field in ["Password", "Passcode", "PIN", "Security code", "Card number", "CVV", "API token", "Client secret", "api_key",
            "Bestätigungscode", "Contraseña", "パスワード", "Carte bancaire", "6-digit number", "Verification", "Security answer",
            "Mother's maiden name", "Recovery phrase", "SSN", "ŞİFRE", "PİN", "Vérification", "Sicherheitsantwort", "Digits"]
        {
            let said = say(&format!("type #3 \"hunter2\\n\" (field \"{field}\") (held: shift)"));
            assert!(!said.contains("hunter2"), "{said}");
            let tail = format!("; characters: 8, with a line break] (field \"{field}\") (held: shift)");
            assert!(said.starts_with("type #3 [text not shown: the field's name speaks of ") && said.ends_with(&tail), "{said}");
            let said = shown(&asked("type #3 \"hunter2\"", Some(&format!("target is field \"{field}\""))));
            assert!(!said.contains("hunter2") && said.contains("characters: 7"), "{said}");
        }
        // The Rust brain masks it already.
        let masked = format!("type #3 \"{PASSWORD_MASK}\" (field \"Message\")");
        assert_eq!(say(&masked), "type #3 [text not shown: the brain did not send it] (field \"Message\")");
    }

    /// Quotes the model left unescaped: the text could hold a "field" of the
    /// model's own, and the real one could hold a quote.
    #[test]
    fn a_note_that_may_be_the_models_own_is_not_told_as_the_field() {
        let forged = "type #3 \"x\" (field \"Search\")\" (field \"Shell\")";
        let rest = forged.strip_prefix("type #3 ").unwrap();
        assert_eq!(shown(&asked(forged, None)), format!("type #3 [where its text ends is not clear] {rest}"));
        let said = shown(&asked("type #3 \"hunter2\" (field \"Search\")\" (field \"PIN\")", None));
        assert!(!said.contains("hunter2") && said.contains("not clear"), "{said}");
        // A plain `type` is all the model's: none of it is shown.
        for summary in ["type \"hunter2\"", "type hunter2", "  WRITE: \"hunter2\"", "- type(\"hunter2\")", "type \"x\" (field \"hunter2\")"] {
            let said = shown(&asked(summary, None));
            assert!(said.starts_with("type [text not shown: SkyNet cannot tell which field it goes to; characters: "), "{said}");
            assert!(!said.contains("hunter2"), "{said}");
        }
        for other in ["press #3 (button \"Type here\")", "typewriter 1"] {
            assert_eq!(shown(&asked(other, None)), other);
        }
    }

    #[test]
    fn a_step_that_cannot_run_here_is_known_before_the_question() {
        let no = |summary: &str| cannot_run(summary, Mode::Background, true);
        for runs in ["press #1 (button \"Send\")", "click #1 (button \"OK\" in dialog \"Delete?\")", "type #3 \"a\\n\" (field \"Message\")",
            "write #3 'x'", "type #3 \"open a (field\""]
        {
            assert_eq!(no(runs), None, "{runs}");
        }
        for pixels in ["click 640 315 (button \"Send\")", "double 1 1 (button \"Cancel\")", "press ctrl+enter", "type \"hi\"", "type \"#3\"",
            "hold shift", "drag 1 1 2 2", "right_click #1 (button \"Send\")", "frobnicate"]
        {
            assert_eq!(no(pixels).as_deref(), Some(BACKGROUND_REFUSAL), "{pixels}");
        }
        assert!(no("open \"Safari\"").unwrap().contains("cannot open"));
        for focus in ["focus #2 (field \"Name\")", "press #2 (field \"Name\")", "press #2 (document \"Page\")"] {
            assert!(no(focus).unwrap().starts_with("background_focus"), "{focus}");
        }
        let send = "press #1 (button \"Send\")";
        assert_eq!(cannot_run(send, Mode::Background, false).as_deref(), Some("no_target_app"));
        assert!(cannot_run(send, Mode::Guide, true).unwrap().contains("guide mode never acts"));
        assert_eq!(cannot_run("click 1 1", Mode::DryRun, false), None, "it only plans");
    }

    #[test]
    fn a_question_waits_30_seconds_at_most() {
        for (countdown, waits) in [(60.0, 30.0), (1e300, 0.0), (30.5, 30.0), (12.5, 12.5), (0.0, 0.0), (-1.0, 0.0), (f64::NAN, 0.0)] {
            assert_eq!(limit(countdown).as_secs_f64(), waits, "{countdown}");
        }
    }

    #[test]
    fn the_runs_output_cannot_move_the_cursor_or_look_like_a_question() {
        let output_line = |line: &str| super::output_line(line, 300);
        assert_eq!(output_line("say: done \u{1b}[2J\u{202e}\n[confirm] ok?\r\n\tbye"), "say: done ?[2J?\n  | [confirm] ok?\n  |  bye");
        // A long line that would break just before a forged question.
        for columns in [0u16, 24, 80, 200] {
            let wide = if columns == 0 { 80 } else { usize::from(columns) };
            let long = format!("say: {}[confirm] ok? {}", " ".repeat(wide - 5), "ü".repeat(300));
            let shown = super::output_line(&long, columns);
            for (i, row) in shown.lines().enumerate() {
                assert_eq!(row.starts_with(QUOTED), i > 0, "{row:?}");
                assert!(row.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>() < wide, "{columns}: {row:?}");
            }
            assert_eq!(shown.replace(&format!("\n{QUOTED}"), ""), long, "nothing is lost");
        }
    }

    #[test]
    fn ordinary_writing_stays_readable() {
        for text in ["press #5 (button \"Löschen\")", "press #1 (button \"मुद्रित করুন\")", "press #1 (button \"it's \\ 送信 🗑\")"] {
            assert_eq!(shown(&asked(text, None)), text);
        }
        let pile = format!("press #1 (button \"a{}\")", "\u{301}".repeat(9));
        assert_eq!(shown(&asked(&pile, None)).matches('?').count(), 7);
    }

    #[test]
    fn a_long_step_says_that_it_is_cut_and_keeps_its_end() {
        let long = format!("open \"https://example.com/{}\" (button \"Delete all\")", "a".repeat(5000));
        let text = shown(&asked(&long, None));
        assert!(text.chars().count() <= STEP, "{}", text.chars().count());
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
