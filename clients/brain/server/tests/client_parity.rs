//! Parity with the Python brain: the Rust client's end-to-end runs from
//! `clients/core/tests/brain_e2e.rs`, unchanged, against `skynet-brain`
//! (the scripted `fake:demo` planner) instead of `fake_brain.py`. Fake OS
//! backends: nothing on this machine is captured or touched. Unlike the
//! Python runs these never skip: the brain is this crate's own binary. One
//! run differs on purpose: the Python Demo acted in Background, this brain's
//! Demo only plans (in Dry-run) and refuses to act anywhere else.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use skynet_client_core::fakes;
use skynet_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use skynet_client_core::protocol::{BrainEvent, Mode};
use skynet_client_core::transport::WsTransport;
use skynet_client_core::{Client, ClientConfig};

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

fn brain() -> Option<FakeBrain> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
        .args(["--port", "0", "--print-port"])
        // A home of its own: the acting lock and config are per user, and
        // test brains run side by side.
        .env("USERPROFILE", test_home())
        .env("HOME", test_home())
        .env_remove("SKYNET_FAKE_SCRIPT_FILE")
        .env_remove("SKYNET_FAKE_ANSWERS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start skynet-brain");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = line
        .trim()
        .strip_prefix("PORT ")
        .unwrap_or_else(|| panic!("skynet-brain said {line:?}"));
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
fn private_background_demo_with_the_real_brain_never_acts() {
    // The Python brain's Demo clicked the bound app in Background. The Demo only
    // shows a plan: outside Dry-run the brain refuses it, says why, and nothing
    // reaches the app.
    let Some(b) = brain() else { return };
    let (backends, h) = fakes::backends(Some(APP));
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
    let t = WsTransport::connect(&b.url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text("show me a dry run").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !c.log.iter().any(|l| l.starts_with("brain error")) {
        c.pump(Duration::from_millis(100)).unwrap();
    }
    // Time for a task that had started to send its lines.
    let settle = Instant::now() + Duration::from_millis(500);
    while Instant::now() < settle {
        c.pump(Duration::from_millis(100)).unwrap();
    }
    assert_eq!(
        c.log.iter().filter(|l| l.starts_with("brain error")).collect::<Vec<_>>(),
        ["brain error dry_run_only: The Demo model only shows a plan. Pick a model in Settings to act."],
        "{:?}",
        c.log
    );
    assert!(c.results.is_empty(), "no line reached the client: {:?}", c.results);
    assert!(h.posted.borrow().is_empty(), "nothing was posted to the target app");
}

/// A fresh, empty home folder for one test brain.
fn test_home() -> std::path::PathBuf {
    // A counter, not the clock: parallel tests can read the same instant.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("skynet-test-home-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
