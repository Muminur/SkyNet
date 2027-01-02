//! The client against the real Python brain with the scripted fake model
//! (`fake:demo`), over a loopback WebSocket. Fake OS backends: nothing on
//! this machine is captured or touched.
//!
//! Runs when SKYNET_PYTHON points at a Python with the brain installed
//! (`make test-clients` sets it); skipped otherwise, or failed if
//! SKYNET_REQUIRE_E2E=1 (CI sets both).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use skynet_client_core::fakes;
use skynet_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use skynet_client_core::protocol::{BrainEvent, Mode};
use skynet_client_core::safety::ConfirmPolicy;
use skynet_client_core::transport::WsTransport;
use skynet_client_core::{Client, ClientConfig};

mod gated;

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};

struct FakeBrain {
    child: Child,
    url: String,
}

impl Drop for FakeBrain {
    fn drop(&mut self) {
        drop(self.child.stdin.take()); // the script exits when stdin closes
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn repo() -> PathBuf {
    // No canonicalize: on Windows it yields a \\?\ path some tools reject.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn brain() -> Option<FakeBrain> {
    brain_with("fake:demo", None)
}

/// `script`: a file with what the model says, one reply a turn.
fn brain_with(provider: &str, script: Option<&Path>) -> Option<FakeBrain> {
    let Ok(python) = std::env::var("SKYNET_PYTHON") else {
        gated::skip("set SKYNET_PYTHON to a Python with the brain installed");
        return None;
    };
    let root = repo();
    let data = root.join(".scratch/fake-brain");
    std::fs::create_dir_all(&data).unwrap();
    let mut command = Command::new(python);
    if let Some(script) = script {
        command.env("SKYNET_FAKE_SCRIPT_FILE", script);
        // A home of its own: one agent acts at a time for each home, and another
        // test here may be acting.
        command.env("HOME", &data).env("USERPROFILE", &data);
    }
    let mut child = command
        .arg(root.join("clients/scripts/fake_brain.py"))
        .arg("--data-dir")
        .arg(&data)
        .arg("--provider")
        .arg(provider)
        .current_dir(&root)
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the fake brain");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = line
        .trim()
        .strip_prefix("PORT ")
        .unwrap_or_else(|| panic!("fake brain said {line:?}"));
    Some(FakeBrain {
        child,
        url: format!("ws://127.0.0.1:{port}/v1/session"),
    })
}

fn run_demo(c: &mut Client<WsTransport>) {
    c.capture_once().unwrap();
    c.send_text("show me a dry run").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last = Instant::now();
    while Instant::now() < deadline {
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && t.state == "done"
        {
            return;
        }
        if last.elapsed() > Duration::from_millis(500) {
            c.capture_once().unwrap();
            last = Instant::now();
        }
    }
    panic!("task did not finish: results {:?} log {:?}", c.results, c.log);
}

#[test]
fn dry_run_demo_with_the_real_brain_posts_nothing() {
    let Some(b) = brain() else { return };
    let (backends, h) = fakes::backends(None);
    let t = WsTransport::connect(&b.url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), t, backends);
    let created = c.start(Duration::from_secs(5)).unwrap();
    assert_eq!(created.brain, "skynet/0.2");
    run_demo(&mut c);
    let lines: Vec<&str> = c.results.iter().map(|r| r.cmd_id.as_str()).collect();
    assert!(c.results.len() >= 4, "{lines:?}");
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    let click = c.results.iter().find(|r| {
        r.observed
            .as_ref()
            .is_some_and(|o| o["planned"].to_string().contains("mouse_down"))
    });
    assert!(click.is_some(), "the demo click was planned: {:?}", c.results);
    assert!(c.said.iter().any(|s| s.contains("dry run")), "{:?}", c.said);
    assert!(h.posted.borrow().is_empty(), "dry-run posts nothing");
}

#[test]
fn runner_distinguishes_a_connection_check_from_an_unfinished_request() {
    use skynet_client_core::runner::{Args, Kind, parse_args, run};

    let Some(b) = brain() else { return };
    let mut args = parse_args(&["--fake".into(), "--brain".into(), b.url.clone()]).unwrap();
    let request = |args: &Args| run("skynet-test/0.1", args, fakes::backends(None).0);
    args.seconds = Some(0);
    assert!(request(&args).is_ok());
    args.text = Some("show me a dry run".into());
    assert_eq!(request(&args).unwrap_err().why, "timed out before the task ended");

    // A typed click has no pointer. The brain stops this instant task before it can act.
    args.text = Some("click".into());
    args.seconds = Some(5);
    let failure = request(&args).unwrap_err();
    assert!(failure.kind == Kind::Stopped && failure.why.starts_with("task stopped"), "{failure:?}");
}

#[test]
fn runner_takes_the_largest_seconds_without_overflowing() {
    // --seconds is a budget, not a deadline added to Instant::now().
    let Some(b) = brain() else { return };
    let args: Vec<String> = ["--fake", "--brain", &b.url, "--text", "show me a dry run"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut a = skynet_client_core::runner::parse_args(&args).unwrap();
    a.seconds = Some(u64::MAX);
    let out = skynet_client_core::runner::run("skynet-test/0.1", &a, fakes::backends(None).0).unwrap();
    assert!(out.iter().any(|l| l.starts_with("say: ")), "{out:?}");
}

#[test]
fn the_binaries_runner_finishes_the_demo() {
    let Some(b) = brain() else { return };
    let args: Vec<String> = [
        "--fake",
        "--brain",
        &b.url,
        "--text",
        "show me a dry run",
        "--seconds",
        "20",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let a = skynet_client_core::runner::parse_args(&args).unwrap();
    let out = skynet_client_core::runner::run("skynet-test/0.1", &a, fakes::backends(None).0).unwrap();
    assert!(out[0].starts_with("session s_"), "{out:?}");
    assert!(out.iter().any(|l| l.starts_with("say: ")), "{out:?}");
    assert!(
        !out.iter().any(|l| l.contains("ok=false") || l.contains("timed out")),
        "{out:?}"
    );
}

#[test]
fn the_runner_stops_on_escape_twice_from_the_monitor() {
    let Some(b) = brain() else { return };
    let args: Vec<String> = [
        "--fake",
        "--brain",
        &b.url,
        "--text",
        "show me a dry run",
        "--seconds",
        "20",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let a = skynet_client_core::runner::parse_args(&args).unwrap();
    // The user presses Esc twice on the monitor's second poll.
    let mut polls = 0;
    let esc = |t| skynet_client_core::safety::UserEvent {
        kind: skynet_client_core::safety::UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    let hooks = skynet_client_core::runner::RunHooks {
        target: skynet_client_core::runner::FAKE_TARGET,
        user_events: Box::new(move || {
            polls += 1;
            if polls == 2 { vec![esc(1.0), esc(1.3)] } else { vec![] }
        }),
        stop: Default::default(),
    };
    let out = skynet_client_core::runner::run_with("skynet-test/0.1", &a, fakes::backends(None).0, hooks).unwrap();
    assert!(out.iter().any(|l| l == "stopped by you"), "{out:?}");
    assert!(!out.iter().any(|l| l.contains("timed out")), "{out:?}");
}

#[test]
fn private_background_demo_with_the_real_brain_stays_on_the_target() {
    let Some(b) = brain() else { return };
    let (backends, h) = fakes::backends(Some(APP));
    h.tree.borrow_mut().push(AxNode {
        role: "button".into(),
        title: Some("Search".into()),
        enabled: true,
        owner: Some(APP),
        rect: [600, 300, 80, 30],
        ..Default::default()
    });
    // The text field the demo clicks before it types.
    h.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        title: Some("Message".into()),
        enabled: true,
        owner: Some(APP),
        rect: [540, 340, 200, 40],
        ..Default::default()
    });
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    // This client reports no keyboard focus and cannot approve (Deny). The
    // demo clicks the text field under (640, 360) and types a phrase with
    // spaces: the click names the focus (a "field"), so nothing asks.
    assert_eq!(cfg.confirm, ConfirmPolicy::Deny);
    let t = WsTransport::connect(&b.url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    run_demo(&mut c);
    assert!(!c.log.iter().any(|l| l.starts_with("confirm ")), "{:?}", c.log);
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    let posted = h.posted.borrow();
    assert!(!posted.is_empty(), "background input went to the fake target");
    assert!(posted.iter().all(|(m, _)| *m == Mode::Background));
    assert!(h.ax_reads.borrow().iter().all(|r| *r == APP));
    assert!(!c.log.iter().any(|l| l.starts_with("brain error")), "{:?}", c.log);
}

/// The question the brain puts reaches the person with what the step acts on,
/// and only their yes lets the line run.
#[test]
fn a_yes_runs_the_line_and_a_no_refuses_it() {
    use skynet_client_core::runner::{FAKE_TARGET, RunHooks, parse_args, run_asking};
    use std::cell::RefCell;
    use std::rc::Rc;

    let script = repo().join(".scratch").join(format!("ask-script-{}.txt", std::process::id()));
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "press #1\n---\npress #1\n---\ndone \"finished\"\n").unwrap();
    let started = brain_with("fake:script", Some(&script));
    let Some(b) = started else { return };
    let (backends, h) = fakes::backends(Some(FAKE_TARGET));
    h.tree.borrow_mut().push(AxNode {
        role: "button".into(),
        title: Some("Send".into()),
        enabled: true,
        owner: Some(FAKE_TARGET),
        rect: [600, 300, 80, 30],
        ..Default::default()
    });
    let args = ["--fake", "--brain", &b.url, "--text", "please finish my letter", "--mode", "background"];
    let args: Vec<String> = args.iter().chain(&["--private", "FixtureApp", "--seconds", "20"]).map(|s| s.to_string()).collect();
    let asked = Rc::new(RefCell::new(Vec::new()));
    let seen = asked.clone();
    let confirmer = move |r: &skynet_client_core::protocol::ConfirmRequest, _: &mut dyn FnMut() -> bool| {
        seen.borrow_mut().push((r.summary.clone(), r.reason.clone()));
        seen.borrow().len() == 1
    };
    let mut out = Vec::new();
    let hooks = RunHooks::fake();
    let ran = run_asking("skynet-linux/0.1", &parse_args(&args).unwrap(), backends, hooks, Some(Box::new(confirmer)), |l| out.push(l));
    std::fs::remove_file(&script).unwrap();
    assert_eq!(ran.as_ref().unwrap_err().kind, skynet_client_core::runner::Kind::Refused, "{ran:?}");
    let asked = asked.borrow();
    assert_eq!(asked.len(), 2, "{ran:?} {asked:?} {out:?}");
    assert!(asked[0].0.contains("button \"Send\""), "{asked:?}");
    assert!(asked[0].1.as_deref().is_some_and(|why| why.contains("Send")), "{asked:?}");
    assert_eq!(h.acted.borrow().len(), 1, "the yes ran once, the no never: {:?} {out:?}", h.acted.borrow());
    assert_eq!(h.acted.borrow()[0].0, "Send");
    assert!(h.posted.borrow().is_empty(), "no pointer, no keys");
    assert_eq!(out.iter().filter(|l| l.contains("ok=true")).count(), 1, "{out:?}");
}

/// The model's own tasks, and its early word that the request's is done, do
/// not end the run: every sentence after them still comes.
#[test]
fn a_run_lasts_until_the_requests_own_task_is_over() {
    use skynet_client_core::runner::{Ended, RunHooks, parse_args, run_with_output};

    let sub_first = "task add \"look it up\"\ntask done 2\nsay \"one\"\nclick 640 360\n---\nsay \"two\"\ndone \"finished\"\n";
    let main_first = "task add \"look it up\"\ntask done 1\nsay \"one\"\nclick 640 360\n---\ntask done 2\nsay \"two\"\ndone \"finished\"\n";
    for (name, replies) in [("sub", sub_first), ("main", main_first)] {
        let script = repo().join(".scratch").join(format!("tasks-{name}-{}.txt", std::process::id()));
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, replies).unwrap();
        let started = brain_with("fake:script", Some(&script));
        let Some(b) = started else { return };
        let args = ["--fake", "--brain", &b.url, "--text", "please finish my letter", "--seconds", "20"];
        let a = parse_args(&args.map(String::from)).unwrap();
        let mut out = Vec::new();
        let ran = run_with_output("skynet-linux/0.1", &a, fakes::backends(None).0, RunHooks::fake(), |l| out.push(l));
        std::fs::remove_file(&script).unwrap();
        assert_eq!(ran, Ok(Ended::Done), "{name}: {out:?}");
        let said: Vec<&String> = out.iter().filter(|l| l.starts_with("say: ")).collect();
        assert_eq!(said, ["say: one", "say: two"], "{name}: {out:?}");
    }
}
