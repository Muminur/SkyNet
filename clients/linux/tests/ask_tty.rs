//! The yes/no question on a pseudo-terminal: first the question itself, then
//! the client's own binary with a stand-in for the brain. Needs no screen and
//! no session bus. Compiled only on Linux.

#![cfg(target_os = "linux")]

use std::fs::File;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::{AsFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep, spawn};
use std::time::{Duration, Instant};

use rustix::pty::{OpenptFlags, grantpt, ioctl_tiocgptpeer, openpt, unlockpt};
use serde_json::{Value, json};
use skynet_client_core::protocol::ConfirmRequest;
use skynet_linux::ask::tty::ask_on;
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
fn asking_brain() -> (String, Receiver<bool>) {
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
                let asked = json!({"confirm_id": "k", "cmd_id": "c_1", "summary": "press #1 (button \"Send\")",
                    "countdown_s": 60, "reason": "target is button \"Send\""});
                ws.send(event("confirm.request", asked)).unwrap();
            } else if v["type"] == "confirm.reply" {
                assert_eq!(v["data"]["confirm_id"], "k");
                let _ = tx.send(v["data"]["approved"] == true);
                ws.send(event("task.updated", json!({"task_id": 1, "state": "done", "title": "test"}))).unwrap();
            }
        }
    });
    (url, rx)
}

const CLIENT: &str = env!("CARGO_BIN_EXE_skynet-linux");
const REPLY: Duration = Duration::from_secs(25);

fn flags(url: &str) -> [&str; 7] {
    ["--fake", "--brain", url, "--text", "send it", "--seconds", "20"]
}

/// The client as a shell starts it: `setsid --ctty` makes the terminal its
/// own, with the client in the foreground.
fn in_a_terminal(keys: &'static [u8], ahead: &[u8]) -> bool {
    let (url, reply) = asking_brain();
    let (mut person, program) = terminal();
    person.write_all(ahead).unwrap();
    let mut child = Command::new("setsid")
        .args(["--ctty", "--wait", CLIENT])
        .args(flags(&url))
        .stdin(Stdio::from(program.try_clone().unwrap()))
        .stdout(Stdio::from(program.try_clone().unwrap()))
        .stderr(Stdio::from(program))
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
    let typed = type_after(&screen, person, keys);
    let approved = reply.recv_timeout(REPLY).unwrap_or_else(|e| panic!("{e}: {}", screen.text()));
    let _person = typed.join().unwrap();
    assert!(child.wait().unwrap().success(), "{}", screen.text());
    assert!(!screen.text().contains("No terminal to ask in"), "{}", screen.text());
    approved
}

#[test]
fn the_client_asks_in_its_terminal_and_sends_the_answer() {
    assert!(in_a_terminal(b"yes\n", b""));
    assert!(!in_a_terminal(b"n\n", b""));
    assert!(!in_a_terminal(b"\n", b"yes\nyes\n"), "typed before the question");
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
        let (url, reply) = asking_brain();
        let mut child = Command::new(CLIENT).args(flags(&url)).stdin(stdin).stdout(Stdio::null()).stderr(stderr).spawn().unwrap();
        assert!(!reply.recv_timeout(Duration::from_secs(10)).expect("an answer at once"));
        assert!(child.wait().unwrap().success());
    }
}
