//! The shared screen on Wayland: a headless Mutter (GNOME's compositor), the
//! desktop portal and PipeWire, with a stand-in for GNOME's dialog. Run by `clients/linux/scripts/e2e-wayland.sh`, which starts
//! all of that and builds with the `pipewire` feature; skipped unless
//! SKYNET_WAYLAND_E2E=1, and compiled only on Linux.
//!
//! The only screen is the virtual one, and nothing is clicked or typed.

#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use skynet_client_core::privacy::{CaptureScope, plan_capture};
use skynet_client_core::protocol::Mode;
use skynet_client_core::runner::{self, Args, FAKE_TARGET, RunHooks, SHARING_ENDED};
use skynet_linux::{CLIENT_NAME, Real, real_backends, require_monitor, user_monitor};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

/// The brain with the scripted model; `think` is how long each answer takes.
/// It ends when this value is dropped, also when an assert fails.
struct Brain {
    child: Child,
    url: String,
}

impl Brain {
    fn start(name: &str, think: Duration) -> Brain {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let data = PathBuf::from(var("SKYNET_WAYLAND_SCRATCH")).join(name);
        std::fs::create_dir_all(&data).unwrap();
        let mut child = Command::new(var("SKYNET_PYTHON"))
            .arg(root.join("clients/scripts/fake_brain.py"))
            .args(["--provider", "fake:scripted", "--data-dir"])
            .arg(&data)
            .env("SKYNET_FAKE_TTFT_MS", think.as_millis().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let port = line.trim().strip_prefix("PORT ").expect("the brain's port").to_string();
        Brain {
            child,
            url: format!("ws://127.0.0.1:{port}/v1/session"),
        }
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn dry_run(real: Real, brain: &Brain, output: impl FnMut(String)) -> Result<(), String> {
    let args = Args {
        brain: brain.url.clone(),
        text: Some("show me a dry run".into()),
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: Some(20),
    };
    let hooks = RunHooks {
        target: FAKE_TARGET,
        user_events: user_monitor(require_monitor(Mode::DryRun, real.monitor)?, Default::default()),
        stop: Default::default(),
    };
    runner::run_with_output(CLIENT_NAME, &args, real.backends, hooks, output).map(|_| ()).map_err(|failure| failure.why)
}

/// One test: the end of it kills the desktop's portal.
#[test]
fn a_shared_screen_is_seen_and_its_end_ends_the_run() {
    if std::env::var("SKYNET_WAYLAND_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: run clients/linux/scripts/e2e-wayland.sh (sets SKYNET_WAYLAND_E2E=1)");
        return;
    }

    // 1. The picture: the whole virtual screen, with the white window on it.
    let mut real = real_backends(Mode::DryRun, None).unwrap();
    let displays = real.backends.capture.displays();
    assert_eq!(displays.len(), 1, "{displays:?}");
    let d = &displays[0];
    assert_eq!((d.width_pt, d.height_pt, d.scale), (1280.0, 800.0, 1.0), "{d:?}");
    let bounds = real.backends.capture.display_bounds(1).unwrap();
    let plan = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
    let began = Instant::now();
    // The first frame may be older than the window.
    let (white, cells) = loop {
        let frame = real.backends.capture.grab(1, &plan).unwrap();
        assert_eq!((frame.width, frame.height, frame.owner), (1280, 800, None));
        assert_eq!(&frame.jpeg[..2], &[0xff, 0xd8], "a JPEG");
        let grid = frame.grid.unwrap();
        let white = grid.iter().filter(|cell| **cell > 235).count();
        if white > 1000 || began.elapsed() > Duration::from_secs(5) {
            break (white, grid.len());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        white > 1000 && white < cells / 2,
        "the white window on a darker screen: {white} of {cells} cells are white"
    );
    eprintln!("wayland: a picture of 1280 x 800, {white} of {cells} cells are the white window");
    eprintln!("wayland: a stop shortcut was bound: {}", real.monitor.is_some());

    // 2. A whole run, on the same sharing.
    let brain = Brain::start("brain", Duration::ZERO);
    let mut lines = Vec::new();
    dry_run(real, &brain, |line| lines.push(line)).unwrap_or_else(|why| panic!("{why}: {lines:?}"));
    assert!(lines[0].starts_with("session "), "{lines:?}");
    eprintln!("wayland: a dry run ended well: {lines:?}");

    // 3. The portal goes away while the model thinks: no picture may be
    //    taken any more, and the run ends at once and says why.
    let brain = Brain::start("slow-brain", Duration::from_secs(60));
    let real = real_backends(Mode::DryRun, None).unwrap();
    let portal = var("SKYNET_PORTAL_PID");
    let (session, started) = channel();
    let killer = std::thread::spawn(move || {
        started.recv_timeout(Duration::from_secs(10)).expect("the session started");
        std::thread::sleep(Duration::from_secs(2));
        let killed = Instant::now();
        assert!(Command::new("kill").args(["-KILL", &portal]).status().unwrap().success());
        killed
    });
    let ended = dry_run(real, &brain, |_| {
        let _ = session.send(());
    });
    let at = Instant::now();
    let took = at.checked_duration_since(killer.join().unwrap()).expect("the run ended before the portal did");
    let why = ended.expect_err("a run without a screen went well");
    assert!(why.starts_with(SHARING_ENDED), "{why}");
    assert!(took < Duration::from_secs(2), "it took {took:?}");
    eprintln!("wayland: the run ended {took:?} after the portal: {why}");
}
