//! The yes/no question on a pseudo-terminal: first the question itself, then
//! the client's own binary with a stand-in for the brain. Needs no screen and
//! no session bus. Compiled only on Linux.

#![cfg(target_os = "linux")]

use std::fs::File;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep, spawn};
use std::time::{Duration, Instant};

use rustix::pty::{OpenptFlags, grantpt, ioctl_tiocgptpeer, openpt, unlockpt};
use serde_json::{Value, json};
use skynet_client_core::protocol::{ConfirmRequest, Mode};
use skynet_linux::ask::tty::Asker;
use tungstenite::Message;

/// The end of the question's last line: from here on an answer counts.
const PROMPT: &str = "[y/N] ";

/// A new terminal: the person's end and the program's.
fn terminal() -> (File, OwnedFd) {
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY;
    let person = openpt(flags).unwrap();
    grantpt(&person).unwrap();
    unlockpt(&person).unwrap();
    let program = ioctl_tiocgptpeer(&person, flags).unwrap();
    (File::from(person), program)
}

fn request(countdown_s: f64) -> ConfirmRequest {
    ConfirmRequest {
        confirm_id: "k".into(),
        cmd_id: None,
        summary: "press #1 (button \"Send\")".into(),
        countdown_s,
        reason: Some("target is button \"Send\"".into()),
    }
}

/// One question of a run in Background with an app of its own.
fn ask_on(input: BorrowedFd, out: &mut dyn Write, r: &ConfirmRequest, stop: &mut dyn FnMut() -> bool) -> bool {
    Asker::new(Mode::Background, true).ask_on(input, out, r, stop)
}

/// What the program has written so far.
#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Screen {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }

    /// Waits until the program has written `what`.
    fn shows(&self, what: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.text().contains(what) {
            assert!(Instant::now() < end, "no {what:?} in {:?}", self.text());
            sleep(Duration::from_millis(10));
        }
    }
}

impl Write for Screen {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Types `keys` well after the question has thrown away what came before it.
fn type_after(screen: &Screen, mut person: File, keys: &'static [u8]) -> JoinHandle<File> {
    let screen = screen.clone();
    spawn(move || {
        screen.shows(PROMPT);
        sleep(Duration::from_millis(300));
        person.write_all(keys).unwrap();
        person
    })
}

fn ask_with(keys: &'static [u8], countdown_s: f64) -> (bool, String) {
    let (person, program) = terminal();
    let screen = Screen::default();
    let typed = type_after(&screen, person, keys);
    let yes = ask_on(program.as_fd(), &mut screen.clone(), &request(countdown_s), &mut || false);
    typed.join().unwrap();
    (yes, screen.text())
}

#[test]
fn only_a_typed_yes_with_enter_lets_the_step_run() {
    for keys in [&b"yes\n"[..], b"Y\n"] {
        let (yes, screen) = ask_with(keys, 60.0);
        assert!(yes, "{screen}");
        assert!(screen.contains("yes: sent"), "{screen}");
        assert!(screen.contains("  | press #1 (button \"Send\")\n") && screen.contains("Type yes and Enter within "), "{screen}");
    }
    // The last two: the end of input (Ctrl+D) after a "yes" without Enter, and alone.
    for keys in [&b"\n"[..], b"no\n", b"ok\n", b"\x1b\x1byes\n", b"yes yes\n", b"yes\x04", b"\x04"] {
        let (yes, screen) = ask_with(keys, 60.0);
        assert!(!yes, "{keys:?}: {screen}");
        assert!(screen.contains("that is not a yes"), "{keys:?}: {screen}");
    }
}

#[test]
fn keys_typed_before_the_question_do_not_answer_it() {
    let (mut person, program) = terminal();
    // Whole lines, and the beginning of one.
    person.write_all(b"yes\ny\nye").unwrap();
    sleep(Duration::from_millis(100));
    let mut screen = Screen::default();
    // While the step is already shown and the question is not.
    let (early, mut hand) = (screen.clone(), person.try_clone().unwrap());
    let typed = spawn(move || {
        early.shows("because:");
        hand.write_all(b"s\nyes\n").unwrap();
    });
    let began = Instant::now();
    assert!(!ask_on(program.as_fd(), &mut screen, &request(2.0), &mut || false), "{}", screen.text());
    typed.join().unwrap();
    assert!(began.elapsed() >= Duration::from_secs(2), "it waited for a real answer");
    assert!(screen.text().contains("no answer in time"), "{}", screen.text());

    // The next question is not answered by the last one's late keys either.
    person.write_all(b"yes\n").unwrap();
    sleep(Duration::from_millis(100));
    assert!(!ask_on(program.as_fd(), &mut screen, &request(1.0), &mut || false));
}

#[test]
fn the_countdown_and_a_stop_are_no() {
    for countdown_s in [0.0, -1.0, f64::NAN, 0.2] {
        let (_person, program) = terminal();
        assert!(!ask_on(program.as_fd(), &mut Screen::default(), &request(countdown_s), &mut || false), "{countdown_s}");
    }
    // A stop just as the yes arrives, and one before the question is put.
    for early in [false, true] {
        let (person, program) = terminal();
        let mut screen = Screen::default();
        let watched = screen.clone();
        let typed = (!early).then(|| type_after(&screen, person.try_clone().unwrap(), b"yes\n"));
        let began = Instant::now();
        let mut asked: Option<Instant> = None;
        let mut stop = || {
            if watched.text().contains(PROMPT) {
                asked.get_or_insert_with(Instant::now);
            }
            early || asked.is_some_and(|t| t.elapsed() > Duration::from_millis(250))
        };
        assert!(!ask_on(program.as_fd(), &mut screen, &request(60.0), &mut stop), "{}", screen.text());
        assert!(screen.text().contains("stopped: refused"), "{}", screen.text());
        assert_eq!(screen.text().contains(PROMPT), !early);
        assert!(began.elapsed() < Duration::from_secs(5), "at once");
        if let Some(typed) = typed {
            typed.join().unwrap();
        }
    }
}

#[test]
fn a_terminal_that_fails_is_a_no() {
    // No terminal: what is typed ahead cannot be thrown away.
    let (from, mut to) = std::io::pipe().unwrap();
    to.write_all(b"yes\n").unwrap();
    let mut screen = Screen::default();
    assert!(!ask_on(from.as_fd(), &mut screen, &request(60.0), &mut || false));
    assert!(screen.text().contains("cannot ask"), "{}", screen.text());

    // The window is closed while the question waits.
    let (person, program) = terminal();
    let mut screen = Screen::default();
    let closed = type_after(&screen, person, b"ye");
    let hand = spawn(move || drop(closed.join().unwrap()));
    let began = Instant::now();
    assert!(!ask_on(program.as_fd(), &mut screen, &request(60.0), &mut || false));
    assert!(began.elapsed() < Duration::from_secs(10), "it does not wait for the time limit");
    hand.join().unwrap();

    // The question cannot be shown.
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (_person, program) = terminal();
    assert!(!ask_on(program.as_fd(), &mut Broken, &request(60.0), &mut || false));
}

#[test]
fn after_two_questions_without_an_answer_no_more_are_put() {
    let (person, program) = terminal();
    let mut asker = Asker::new(Mode::Background, true);
    let nobody = "nobody answers";
    let late = |asker: &mut Asker| {
        let mut screen = Screen::default();
        assert!(!asker.ask_on(program.as_fd(), &mut screen, &request(0.7), &mut || false));
        screen.text()
    };
    assert!(!late(&mut asker).contains(nobody));
    // An answer, though a no, begins the count again.
    let mut screen = Screen::default();
    let typed = type_after(&screen, person, b"no\n");
    assert!(!asker.ask_on(program.as_fd(), &mut screen, &request(60.0), &mut || false));
    let person = typed.join().unwrap();
    assert!(!late(&mut asker).contains(nobody));
    let second = late(&mut asker);
    assert!(second.contains(PROMPT) && second.contains(nobody), "{second}");
    let began = Instant::now();
    assert_eq!(late(&mut asker), "", "said once");
    assert!(began.elapsed() < Duration::from_millis(500), "at once");
    drop(person);
}

#[test]
fn a_step_that_cannot_run_is_refused_without_a_question() {
    let (_person, program) = terminal();
    let mut screen = Screen::default();
    let mut r = request(60.0);
    r.summary = "click 640 315 (button \"Send\")".into();
    let began = Instant::now();
    assert!(!ask_on(program.as_fd(), &mut screen, &r, &mut || false));
    assert!(began.elapsed() < Duration::from_millis(500), "at once");
    let said = screen.text();
    assert!(said.contains("refused without a question") && said.contains("acts on elements only"), "{said}");
    assert!(!said.contains(PROMPT), "{said}");
}

/// A late answer must not be left for the shell: `yes` is a command.
#[test]
fn a_half_typed_answer_is_not_left_in_the_terminal() {
    let (person, program) = terminal();
    let mut screen = Screen::default();
    let typed = type_after(&screen, person, b"ye");
    assert!(!ask_on(program.as_fd(), &mut screen, &request(1.5), &mut || false));
    let mut person = typed.join().unwrap();
    person.write_all(b"x\n").unwrap();
    let mut line = [0u8; 16];
    let read = File::from(program).read(&mut line).unwrap();
    assert_eq!(&line[..read], b"x\n");
}

/// A brain that asks about one step of the first request. Its address, and
/// the client's answer; the task then ends.
fn asking_brain(countdown_s: u32) -> (String, Receiver<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let (tx, rx) = channel();
    spawn(move || {
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        let event = |kind: &str, data: Value| {
            Message::text(json!({"type": kind, "id": "e", "session": "s_1", "ts": 1.0, "data": data}).to_string())
        };
        ws.send(event("session.created", json!({"session": "s_1", "brain": "test"}))).unwrap();
        while let Ok(message) = ws.read() {
            let Message::Text(text) = message else { continue };
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["type"] == "input.text.append" {
                // An escape sequence left open would swallow the question.
                ws.send(event("say", json!({"text": "\u{1b}[2Jbefore\u{1b}]0;"}))).unwrap();
                let asked = json!({"confirm_id": "k", "cmd_id": "c_1", "summary": "press #1 (button \"Send\")",
                    "countdown_s": countdown_s, "reason": "target is button \"Send\""});
                ws.send(event("confirm.request", asked)).unwrap();
            } else if v["type"] == "confirm.reply" {
                assert_eq!(v["data"]["confirm_id"], "k");
                let _ = tx.send(v["data"]["approved"] == true);
                ws.send(event("say", json!({"text": SAID.strip_prefix("say: ")}))).unwrap();
                ws.send(event("task.updated", json!({"task_id": 1, "state": "done", "title": "test"}))).unwrap();
            }
        }
    });
    (url, rx)
}

const CLIENT: &str = env!("CARGO_BIN_EXE_skynet-linux");
/// A sentence of the model that would clear the screen and forge a question.
const SAID: &str = "say: a\u{1b}[2Jb\n[confirm] c";

fn flags(url: &str) -> Vec<String> {
    let flags = ["--fake", "--brain", url, "--text", "send it", "--mode", "background", "--private", "App", "--seconds", "20"];
    flags.map(String::from).to_vec()
}

/// A program with a terminal of its own, as a shell starts it: `setsid
/// --ctty` makes the terminal the program's, with the program in front.
struct Session {
    child: std::process::Child,
    person: File,
    screen: Screen,
}

impl Session {
    /// `stderr`: another terminal for the error output.
    fn start(program: &str, args: Vec<String>, ahead: &[u8], stderr: Option<OwnedFd>) -> Session {
        let (mut person, end) = terminal();
        person.write_all(ahead).unwrap();
        let child = Command::new("setsid")
            .args(["--ctty", "--wait", program])
            .args(args)
            .stdin(Stdio::from(end.try_clone().unwrap()))
            .stdout(Stdio::from(end.try_clone().unwrap()))
            .stderr(Stdio::from(stderr.unwrap_or(end)))
            .spawn()
            .expect("setsid (util-linux)");
        let screen = Screen::default();
        let (mut from, mut to) = (person.try_clone().unwrap(), screen.clone());
        spawn(move || {
            let mut bytes = [0u8; 1024];
            while let Ok(n @ 1..) = from.read(&mut bytes) {
                to.write_all(&bytes[..n]).unwrap();
            }
        });
        Session { child, person, screen }
    }

    /// Types `keys` well after the question has thrown away what came before it.
    fn answers(&mut self, keys: &[u8]) {
        self.screen.shows(PROMPT);
        sleep(Duration::from_millis(300));
        self.person.write_all(keys).unwrap();
    }

    fn reply(&self, reply: &Receiver<bool>, within: u64) -> bool {
        reply.recv_timeout(Duration::from_secs(within)).unwrap_or_else(|e| panic!("{e}: {}", self.screen.text()))
    }

    fn ends_well(&mut self) {
        assert!(self.child.wait().unwrap().success(), "{}", self.screen.text());
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn in_a_terminal(keys: &[u8], ahead: &[u8]) -> bool {
    let (url, reply) = asking_brain(60);
    let mut s = Session::start(CLIENT, flags(&url), ahead, None);
    s.answers(keys);
    let approved = s.reply(&reply, 25);
    s.ends_well();
    assert!(!s.screen.text().contains("No terminal to ask in"), "{}", s.screen.text());
    approved
}

#[test]
fn the_client_asks_in_its_terminal_and_sends_the_answer() {
    assert!(in_a_terminal(b"yes\n", b""));
    assert!(!in_a_terminal(b"n\n", b""));
    assert!(!in_a_terminal(b"\n", b"yes\nyes\n"), "typed before the question");
}

/// The client stands still (Ctrl+Z, here SIGSTOP) while the answer is typed,
/// and goes on after the time is over.
#[test]
fn an_answer_read_after_the_time_is_over_is_a_no() {
    use rustix::process::{Pid, Signal, kill_process};
    let (url, reply) = asking_brain(3);
    let mut s = Session::start(CLIENT, flags(&url), b"", None);
    s.screen.shows(PROMPT);
    sleep(Duration::from_millis(300));
    // `setsid` became the client: the process id is the same.
    let client = Pid::from_child(&s.child);
    kill_process(client, Signal::STOP).unwrap();
    s.person.write_all(b"yes\n").unwrap();
    sleep(Duration::from_secs(4));
    kill_process(client, Signal::CONT).unwrap();
    assert!(!s.reply(&reply, 10));
    s.ends_well();
    assert!(s.screen.text().contains("no answer in time"), "{}", s.screen.text());
}

/// `| tee log`: the output is a pipe that ends in the same terminal.
#[test]
fn a_question_stays_whole_when_the_output_goes_through_a_pipe() {
    let (url, reply) = asking_brain(60);
    let mut args = vec!["-c".to_string(), "\"$0\" \"$@\" | cat".into(), CLIENT.into()];
    args.extend(flags(&url));
    let mut s = Session::start("bash", args, b"", None);
    s.answers(b"yes\n");
    assert!(s.reply(&reply, 25));
    s.ends_well();
    let screen = s.screen.text();
    assert!(!screen.contains('\u{1b}'), "{screen:?}");
    assert!(screen.contains("say: ?[2Jbefore?]0;") && screen.contains("  | press #1 (button \"Send\")"), "{screen:?}");
}

/// `| head -1`: nobody reads what the run goes on to say. It stops, tells the
/// brain, and says so by its exit status.
#[test]
fn a_run_stops_when_nobody_reads_its_output() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let brain = spawn(move || {
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let event = |kind: &str, data: Value| {
            Message::text(json!({"type": kind, "id": "e", "session": "s_1", "ts": 1.0, "data": data}).to_string())
        };
        ws.send(event("session.created", json!({"session": "s_1", "brain": "test"}))).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if ws.send(event("say", json!({"text": "on and on"}))).is_err() {
                return false;
            }
            match ws.read() {
                Ok(Message::Text(text)) if text.contains("computer.input.nack") => return text.contains("escape"),
                Ok(_) | Err(tungstenite::Error::Io(_)) => {}
                Err(_) => return false,
            }
        }
        false
    });
    let script = "\"$0\" \"$@\" | head -n 1; echo \"code ${PIPESTATUS[0]}\"";
    let out = Command::new("bash").args(["-c", script, CLIENT]).args(flags(&url)).stdin(Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.starts_with("session s_1") && said.ends_with("code 8\n"), "{said} {}", String::from_utf8_lossy(&out.stderr));
    assert!(brain.join().unwrap(), "the brain was told to stop");
}

/// Without `--seconds` nothing but the person or the task ends the run: it says
/// how to stop it, and Ctrl+C does so, also at a question.
#[test]
fn a_run_without_a_limit_says_how_to_stop_and_ctrl_c_does_it() {
    use std::os::unix::process::ExitStatusExt;
    let (url, reply) = asking_brain(60);
    let mut args = flags(&url);
    args.truncate(args.len() - 2); // --seconds 20
    let mut s = Session::start(CLIENT, args, b"", None);
    s.screen.shows("To stop: Ctrl+C here. The run lasts until the task ends");
    s.answers(b"\x03");
    let began = Instant::now();
    let status = s.child.wait().unwrap();
    assert_eq!(status.signal(), Some(2), "{status:?}: {}", s.screen.text());
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(reply.try_recv().is_err(), "no yes went out");
}

/// A shell that starts the client: what is typed at the question and not read
/// must not become the shell's next command.
#[test]
fn nothing_typed_at_a_question_is_left_for_the_shell() {
    for (keys, yes) in [(&b"yes\nyes\n"[..], true), (b"no\nyes\n", false)] {
        let (url, reply) = asking_brain(60);
        let script = "\"$0\" \"$@\"; echo BACK; IFS= read -r line; echo \"shell got <$line>\"";
        let mut args = vec!["-c".to_string(), script.into(), CLIENT.into()];
        args.extend(flags(&url));
        let mut s = Session::start("bash", args, b"", None);
        s.answers(keys);
        assert_eq!(s.reply(&reply, 25), yes);
        s.screen.shows("BACK");
        s.person.write_all(b"next\n").unwrap();
        s.screen.shows("shell got <");
        s.screen.shows(">");
        s.ends_well();
        s.screen.shows("shell got <next>");
    }
}

/// Another process takes the terminal's foreground while the question waits.
#[test]
fn a_question_ends_when_the_client_loses_the_foreground() {
    let (url, reply) = asking_brain(60);
    let go = std::env::temp_dir().join(format!("skynet-ask-{}", std::process::id()));
    let _ = std::fs::remove_file(&go);
    // With `set -m` each command has a process group of its own.
    let script = r#"set -m
(trap '' TTOU; exec python3 -c 'import os, sys, time
while not os.path.exists(sys.argv[1]): time.sleep(0.02)
os.tcsetpgrp(0, os.getpgrp())
time.sleep(3)' "$1") &
shift
"$0" "$@""#;
    let mut args = vec!["-c".to_string(), script.into(), CLIENT.into(), go.to_str().unwrap().into()];
    args.extend(flags(&url));
    let s = Session::start("bash", args, b"", None);
    s.screen.shows(PROMPT);
    std::fs::write(&go, "").unwrap();
    let approved = s.reply(&reply, 10);
    let _ = std::fs::remove_file(&go);
    assert!(!approved);
    s.screen.shows("stopped: refused");
}

#[test]
fn the_question_needs_one_terminal_for_keys_and_words() {
    // The words would go to another terminal than the one that takes the keys.
    let (url, reply) = asking_brain(60);
    let (_other, stderr) = terminal();
    let mut s = Session::start(CLIENT, flags(&url), b"", Some(stderr));
    assert!(!s.reply(&reply, 10), "a question would wait 30 s");
    s.ends_well();
}

/// The model's sentences: cleaned on a terminal, byte for byte in a pipe.
#[test]
fn what_the_model_says_cannot_steer_the_terminal() {
    let (url, _reply) = asking_brain(60);
    let out = Command::new(CLIENT).args(flags(&url)).stdin(Stdio::null()).output().unwrap();
    assert!(String::from_utf8(out.stdout).unwrap().contains(SAID));

    let (url, _reply) = asking_brain(60);
    let mut s = Session::start(CLIENT, flags(&url), b"", None);
    s.answers(b"no\n");
    s.ends_well();
    s.screen.shows("say: a?[2Jb");
    s.screen.shows("  | [confirm] c");
    assert!(!s.screen.text().contains('\u{1b}'), "{:?}", s.screen.text());
}

#[test]
fn a_pipe_is_never_asked() {
    // Standard input is a pipe with a yes in it; or both ends are a terminal
    // that is not the client's own, as for a program in the background. A
    // question would wait 30 s for its answer.
    let (_person, program) = terminal();
    let same = program.try_clone().unwrap();
    let (from, mut to) = std::io::pipe().unwrap();
    to.write_all(b"yes\n").unwrap();
    let (_screen, stderr) = terminal();
    for (stdin, stderr) in [(Stdio::from(from), Stdio::from(stderr)), (Stdio::from(program), Stdio::from(same))] {
        let (url, reply) = asking_brain(60);
        let mut child = Command::new(CLIENT).args(flags(&url)).stdin(stdin).stdout(Stdio::null()).stderr(stderr).spawn().unwrap();
        assert!(!reply.recv_timeout(Duration::from_secs(10)).expect("an answer at once"));
        assert!(child.wait().unwrap().success());
    }
}
