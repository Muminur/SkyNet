//! The pointer lane against a fake dexter-server (`tests/test_pointer.py`):
//! protocol 106 over a ws:// socket on 127.0.0.1, the masked capture, steps
//! to gated lines, the press limit, a denied line, the frame guard, dry-run
//! stopping after the first press. No model.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use skynet_brain::frames::Frame;
use skynet_brain::image::{Rgb, decode, encode};
use skynet_brain::point::{DexterPointer, Io, Mp, PointResult, pack, unpack};

const W: u32 = 400;
const H: u32 = 300;
/// The target app's window in frame px; black elsewhere.
const APP: (u32, u32, u32, u32) = (100, 80, 300, 220);

fn masked_jpeg(outside: bool) -> Vec<u8> {
    let mut data = vec![0u8; (W * H * 3) as usize];
    let mut paint = |x0: u32, y0: u32, x1: u32, y1: u32, v: u8| {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * W + x) * 3) as usize;
                data[i..i + 3].copy_from_slice(&[v, v, v]);
            }
        }
    };
    paint(APP.0, APP.1, APP.2, APP.3, 200);
    if outside {
        paint(0, 0, 60, 60, 255);
    }
    encode(&Rgb { width: W, height: H, data }, 90)
}

fn frame(jpeg: Vec<u8>, seq: u64) -> Frame {
    Frame {
        seq,
        jpeg: Arc::new(jpeg),
        width: W,
        height: H,
        t: 0.0,
        changed: true,
        display: 1,
        client_ts: 0.0,
        captured: None,
        region: None,
        changed_rect: None,
        windows: None,
    }
}

fn msg(kind: &str, fields: Vec<(&str, Mp)>) -> Vec<u8> {
    let mut m = vec![("type".to_string(), Mp::Str(kind.into()))];
    m.extend(fields.into_iter().map(|(k, v)| (k.to_string(), v)));
    let mut out = vec![];
    pack(&Mp::Map(m), &mut out);
    out
}

fn map(fields: Vec<(&str, Mp)>) -> Mp {
    Mp::Map(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn server_config() -> Vec<u8> {
    msg(
        "server_config",
        vec![
            ("protocol_version", Mp::Int(106)),
            ("control_hz", Mp::Int(30)),
            (
                "image_schedule",
                map(vec![
                    ("request_stride", Mp::Int(4)),
                    ("images_per_request", Mp::Int(1)),
                    ("image_stride", Mp::Int(1)),
                    ("image_on_every_capture", Mp::Bool(true)),
                ]),
            ),
            (
                "play",
                map(vec![
                    ("button_threshold", Mp::Float(0.5)),
                    ("cursor_deadzone", Mp::Float(0.0)),
                    ("scroll_threshold", Mp::Float(0.5)),
                    ("scroll_gain", Mp::Float(1.0)),
                ]),
            ),
            ("combine", map(vec![("name", Mp::Str("play_steps".into())), ("numbers", map(vec![]))])),
            ("model", Mp::Str("dexter-1-0.8b".into())),
        ],
    )
}

fn rows(x: f64, y: f64, left: [u8; 4]) -> Mp {
    Mp::Array(
        (0..4)
            .map(|i| Mp::Array(vec![Mp::Float(x), Mp::Float(y), Mp::Float(left[i] as f64), Mp::Float(0.0), Mp::Float(0.0)]))
            .collect(),
    )
}

type Step = (Mp, Option<&'static str>);

#[derive(Default)]
struct Seen {
    kinds: Vec<String>,
    view: Option<Mp>,
    instruction: Option<String>,
    obs_sizes: Vec<(u32, u32)>,
    frame_ids: Vec<i64>,
}

/// A fake dexter-server: answers each requested obs with the next step.
fn dexter(steps: Vec<Step>) -> (String, Arc<Mutex<Seen>>) {
    dexter_with(steps, false)
}

/// `echo_view`: set the view the client asked for (any frame size).
fn dexter_with(steps: Vec<Step>, echo_view: bool) -> (String, Arc<Mutex<Seen>>) {
    dexter_mute(steps, echo_view, "")
}

/// `mute`: the message it never answers (its model hangs there).
fn dexter_mute(steps: Vec<Step>, echo_view: bool, mute: &'static str) -> (String, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://127.0.0.1:{}/ws", listener.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s = seen.clone();
    std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else { return };
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut steps = steps.into_iter();
        while let Ok(m) = ws.read() {
            let tungstenite::Message::Binary(b) = m else { continue };
            let raw = unpack(&b).unwrap();
            let kind = match raw.get("type") {
                Some(Mp::Str(k)) => k.clone(),
                _ => continue,
            };
            s.lock().unwrap().kinds.push(kind.clone());
            if kind == mute {
                continue;
            }
            let sid = raw.get("session_id").cloned().unwrap_or(Mp::Nil);
            let size = |raw: &Mp| match raw.get("frame") {
                Some(Mp::Bin(j)) => decode(j).map(|i| (i.width, i.height)).ok(),
                _ => None,
            };
            let reply = match kind.as_str() {
                "config" => server_config(),
                "view" => {
                    s.lock().unwrap().view = Some(raw.clone());
                    let fixed = map(vec![("x", Mp::Int(50)), ("y", Mp::Int(40)), ("w", Mp::Int(300)), ("h", Mp::Int(220))]);
                    let cap = if echo_view { raw.get("wanted").cloned().unwrap_or(fixed) } else { fixed };
                    msg("view_set", vec![("capture", cap)])
                }
                "warmup" => {
                    s.lock().unwrap().obs_sizes.extend(size(&raw));
                    msg("warmup_done", vec![])
                }
                "session_begin" => msg("session_ready", vec![("session_id", sid)]),
                "session_end" => msg("session_ended", vec![("session_id", sid)]),
                "instruction" => {
                    if let Some(Mp::Str(t)) = raw.get("text") {
                        s.lock().unwrap().instruction = Some(t.clone());
                    }
                    continue;
                }
                "obs" => {
                    let Some(Mp::Int(fid)) = raw.get("frame_id").cloned() else { continue };
                    {
                        let mut g = s.lock().unwrap();
                        g.obs_sizes.extend(size(&raw));
                        g.frame_ids.push(fid);
                    }
                    let _ = ws.send(tungstenite::Message::binary(msg(
                        "obs_ack",
                        vec![("session_id", sid.clone()), ("frame_id", Mp::Int(fid))],
                    )));
                    if raw.get("request") != Some(&Mp::Bool(true)) {
                        continue;
                    }
                    let Some((step_rows, status)) = steps.next() else { continue };
                    let mut f = vec![
                        ("session_id", sid),
                        ("rows", step_rows),
                        ("first_frame_id", Mp::Int(fid + 2)),
                        ("read_frame_id", Mp::Int(fid)),
                        ("inference_ms", Mp::Float(12.5)),
                    ];
                    if let Some(st) = status {
                        f.push(("step_status", Mp::Str(st.into())));
                    }
                    msg("actions", f)
                }
                _ => continue,
            };
            if ws.send(tungstenite::Message::binary(reply)).is_err() {
                break;
            }
        }
    });
    (url, seen)
}

fn run(steps: Vec<Step>, jpeg: Vec<u8>, guard: Option<(i64, i64, i64, i64)>, ok: bool, stop_after_press: bool) -> (PointResult, Vec<String>, Arc<Mutex<Seen>>) {
    let (url, seen) = dexter(steps);
    let mut p = DexterPointer::new(&url).unwrap();
    p.max_seconds = 10.0; // debug builds under a loaded test run
    p.guard = guard;
    let f = frame(jpeg, 1);
    let newest = move || Some(f.clone());
    let mut lines = vec![];
    let mut dispatch = |line: &str| {
        lines.push(line.to_string());
        ok
    };
    let stop = || false;
    let result = {
        let mut io = Io { newest: &newest, dispatch: &mut dispatch, should_stop: &stop };
        p.point("Click the \"Search\" button", &mut io, stop_after_press)
    };
    (result, lines, seen)
}

#[test]
fn the_pointer_streams_the_masked_capture_and_maps_steps_to_lines() {
    let steps = vec![
        (rows(0.5, 0.5, [0; 4]), None),
        (rows(0.5, 0.5, [1, 0, 0, 0]), None),
        (rows(0.5, 0.5, [0; 4]), Some("complete")),
    ];
    let (result, lines, seen) = run(steps, masked_jpeg(false), None, true, false);
    assert_eq!(result.status, "done", "{result:?}");
    assert_eq!(lines, ["click 200 150"], "the move is under 3 px from the start point");
    assert_eq!((result.steps, result.step_ms.len(), result.inference_ms.clone()), (3, 3, vec![12.5; 3]));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.kinds[..5], ["config", "view", "warmup", "session_begin", "instruction"]);
    assert_eq!(seen.kinds.last().map(String::as_str), Some("session_end"));
    let view = seen.view.clone().unwrap();
    let int = |m: &Mp, k: &str| match m.get(k) {
        Some(Mp::Int(v)) => *v,
        _ => panic!("{k}"),
    };
    let display = view.get("display").unwrap();
    assert_eq!((int(display, "x"), int(display, "y"), int(display, "w"), int(display, "h")), (0, 0, 400, 300));
    // The view asks for the lit (unmasked) app region only.
    let wanted = view.get("wanted").unwrap();
    assert!((int(wanted, "x") - 100).abs() <= 2 && (int(wanted, "w") - 200).abs() <= 3, "{wanted:?}");
    assert!(seen.obs_sizes.iter().all(|s| *s == (300, 220)), "every frame cropped to the capture: {:?}", seen.obs_sizes);
    assert_eq!(seen.instruction.as_deref(), Some("Click the \"Search\" button"));
    let mut sorted = seen.frame_ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(seen.frame_ids, sorted, "frame ids only go up");
}

#[test]
fn dry_run_stops_after_the_first_press() {
    let mut steps = vec![(rows(0.2, 0.2, [0; 4]), None), (rows(0.2, 0.2, [1, 0, 1, 0]), None)];
    steps.extend((0..20).map(|_| (rows(0.2, 0.2, [0; 4]), None)));
    let (result, lines, _) = run(steps, masked_jpeg(false), None, true, true);
    assert_eq!(result.status, "pressed");
    assert_eq!(lines, ["move 110 84", "double 110 84"]);
    assert!(result.first_press_ms.is_some());
}

#[test]
fn a_denied_line_stops_the_pointer_and_presses_stop_at_the_limit() {
    let mut steps = vec![(rows(0.3, 0.3, [1, 0, 0, 0]), None)];
    steps.extend((0..20).map(|_| (rows(0.3, 0.3, [0; 4]), None)));
    let (result, lines, _) = run(steps, masked_jpeg(false), None, false, false);
    assert_eq!((result.status.as_str(), lines), ("stopped", vec!["click 140 106".to_string()]));
    // The app shows no effect: Dexter keeps clicking, never without limit.
    let steps = (0..20).map(|_| (rows(0.3, 0.3, [1, 0, 0, 0]), None)).collect();
    let (result, lines, _) = run(steps, masked_jpeg(false), None, true, false);
    assert_eq!(result.status, "stopped");
    assert!(result.detail.contains("press limit"), "{}", result.detail);
    assert_eq!(lines, ["click 140 106", "click 140 106"]);
}

#[test]
fn the_frame_guard_refuses_before_anything_is_sent() {
    let guard = Some((APP.0 as i64, APP.1 as i64, (APP.2) as i64, (APP.3) as i64));
    let (result, lines, seen) = run(vec![(rows(0.5, 0.5, [0; 4]), Some("complete"))], masked_jpeg(true), guard, true, false);
    assert_eq!(result.status, "error");
    assert!(result.detail.contains("frame guard"), "{}", result.detail);
    assert!(seen.lock().unwrap().kinds.is_empty() && lines.is_empty(), "no connection, no frame");
    let (ok, _, seen) = run(vec![(rows(0.5, 0.5, [0; 4]), Some("complete"))], masked_jpeg(false), guard, true, false);
    assert_eq!(ok.status, "done");
    assert!(!seen.lock().unwrap().obs_sizes.is_empty());
}

#[test]
fn an_unreachable_server_is_an_error_not_a_crash() {
    let p = DexterPointer::new("ws://127.0.0.1:9/ws").unwrap();
    let f = frame(masked_jpeg(false), 1);
    let newest = move || Some(f.clone());
    let mut dispatch = |_: &str| true;
    let stop = || false;
    let mut io = Io { newest: &newest, dispatch: &mut dispatch, should_stop: &stop };
    let r = p.point("Click OK", &mut io, false);
    assert_eq!(r.status, "error");
    assert!(r.detail.contains("cannot reach"), "{}", r.detail);
}

/// Run against `url`, stopped once `when` says so: the result, the lines, and
/// how long after the stop it came.
fn run_stopped(url: &str, when: impl Fn() -> bool + Send + 'static) -> (PointResult, Vec<String>, Duration) {
    let p = DexterPointer::new(url).unwrap();
    let f = frame(masked_jpeg(false), 1);
    let newest = move || Some(f.clone());
    let mut lines = vec![];
    let mut dispatch = |line: &str| {
        lines.push(line.to_string());
        true
    };
    let stopped: Arc<Mutex<Option<Instant>>> = Arc::default();
    let s = stopped.clone();
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(10);
        while !when() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        *s.lock().unwrap() = Some(Instant::now());
    });
    let should_stop = || stopped.lock().unwrap().is_some();
    let mut io = Io { newest: &newest, dispatch: &mut dispatch, should_stop: &should_stop };
    let r = p.point("Click OK", &mut io, false);
    let late = stopped.lock().unwrap().expect("it ended before the stop").elapsed();
    (r, lines, late)
}

/// Esc twice while the server is silent, at each step of the setup: the run
/// ends at once instead of after the step's own limit (240 s for a warm-up).
#[test]
fn a_stop_ends_every_wait_of_the_setup() {
    for mute in ["config", "view", "warmup", "session_begin"] {
        let (url, seen) = dexter_mute(vec![], false, mute);
        let s = seen.clone();
        let (r, lines, late) = run_stopped(&url, move || s.lock().unwrap().kinds.iter().any(|k| k == mute));
        assert_eq!((r.status.as_str(), r.detail.as_str()), ("stopped", "interrupted"), "{mute}");
        assert!(late < Duration::from_millis(400), "{mute}: {late:?} after the stop");
        assert!(lines.is_empty(), "{mute}: {lines:?}");
        assert_eq!(seen.lock().unwrap().kinds.last().map(String::as_str), Some(mute), "nothing is sent after the stop");
    }
}

/// A server that takes the connection and never answers the WebSocket
/// handshake.
#[test]
fn a_stop_ends_the_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/ws", listener.local_addr().unwrap());
    let begun = Instant::now();
    let (r, lines, late) = run_stopped(&url, move || begun.elapsed() > Duration::from_millis(300));
    assert_eq!((r.status.as_str(), r.detail.as_str()), ("stopped", "interrupted"));
    assert!(late < Duration::from_millis(400), "{late:?} after the stop");
    assert!(lines.is_empty());
}

/// The stop comes while a line runs: the ones queued behind it do not.
#[test]
fn a_line_queued_before_a_stop_does_not_run_after_it() {
    // A move, then two clicks: each step is a line.
    let steps = vec![(rows(0.2, 0.2, [0; 4]), None), (rows(0.8, 0.8, [1, 0, 0, 0]), None), (rows(0.5, 0.5, [1, 0, 0, 0]), None)];
    let (url, _seen) = dexter(steps);
    let p = DexterPointer::new(&url).unwrap();
    let f = frame(masked_jpeg(false), 1);
    let newest = move || Some(f.clone());
    let stopped = std::sync::atomic::AtomicBool::new(false);
    let mut lines = vec![];
    let mut dispatch = |line: &str| {
        lines.push(line.to_string());
        stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        true
    };
    let should_stop = || stopped.load(std::sync::atomic::Ordering::SeqCst);
    let mut io = Io { newest: &newest, dispatch: &mut dispatch, should_stop: &should_stop };
    let r = p.point("Click OK", &mut io, false);
    assert_eq!((r.status.as_str(), lines.len()), ("stopped", 1), "{lines:?}");
}

#[test]
fn gestures_and_lines_match_python() {
    use skynet_brain::point::{Gesture, Lane, Rect, classify, presses_twice, to_px};
    let all: serde_json::Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    let g = &all["gestures"];
    let rows_of = |v: &serde_json::Value| -> Vec<[f64; 5]> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let r: Vec<f64> = r.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
                [r[0], r[1], r[2], r[3], r[4]]
            })
            .collect()
    };
    for c in g["classify"].as_array().unwrap() {
        let got = classify(&rows_of(&c[0]), c[1].as_bool().unwrap(), 0.5, 0.5, 1.0);
        assert_eq!(serde_json::json!([got.kind, got.x, got.y, got.ticks]), c[2], "{c}");
    }
    for c in g["presses_twice"].as_array().unwrap() {
        assert_eq!(presses_twice(&rows_of(&c[0]), 0.5), c[1].as_bool().unwrap(), "{c}");
    }
    for c in g["to_px"].as_array().unwrap() {
        let (x, y) = to_px(c[0].as_f64().unwrap(), c[1].as_f64().unwrap(), Rect { x: 0, y: 0, w: 3, h: 5 });
        assert_eq!(serde_json::json!([x, y]), c[2], "{c}");
    }
    let cap: Vec<i64> = g["lane"]["capture"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    let mut lane = Lane::new(Rect { x: cap[0], y: cap[1], w: cap[2], h: cap[3] }, None);
    for step in g["lane"]["steps"].as_array().unwrap() {
        let s = &step[0];
        let kind: &'static str = Box::leak(s[0].as_str().unwrap().to_string().into_boxed_str());
        let gesture = Gesture { kind, x: s[1].as_f64().unwrap(), y: s[2].as_f64().unwrap(), ticks: s[3].as_i64().unwrap() };
        assert_eq!(serde_json::json!(lane.lines(&gesture)), step[1], "{step}");
    }
}

#[test]
fn a_point_line_runs_its_lines_through_the_gate_and_the_client() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    use skynet_client_core::fakes;
    use skynet_client_core::privacy::{CaptureScope, TargetBinding};
    use skynet_client_core::protocol::{BrainEvent, Mode};
    use skynet_client_core::safety::ConfirmPolicy;
    use skynet_client_core::transport::WsTransport;
    use skynet_client_core::{Client, ClientConfig};

    let steps = vec![(rows(0.5, 0.5, [1, 0, 0, 0]), None), (rows(0.5, 0.5, [0; 4]), Some("complete"))];
    let (url, seen) = dexter_with(steps, true);
    let dir = std::env::temp_dir().join(format!("skynet-pointer-{}", skynet_brain::ids::hex128()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("script.txt");
    std::fs::write(&script, "point \"Click the Search button\"\ndone \"clicked\"\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
        .args(["--port", "0", "--print-port", "--provider", "fake:scripted"])
        .env("USERPROFILE", &dir)
        .env("HOME", &dir)
        .env("SKYNET_FAKE_SCRIPT_FILE", &script)
        .env("SKYNET_POINTER", format!("dexter:{url}"))
        .env("SKYNET_POINTER_MAX_SECONDS", "15")
        .env_remove("SKYNET_FAKE_ANSWERS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    let app = TargetBinding { pid: 4242, start_time: 1 };
    let (backends, _h) = fakes::backends(Some(app));
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Background;
    cfg.confirm = ConfirmPolicy::Approve;
    cfg.scope = CaptureScope::Private { display: 1, binding: app, name: "FixtureApp".into() };
    let t = WsTransport::connect(&format!("ws://127.0.0.1:{port}/v1/session"), Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text("send it").unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    let mut state = String::new();
    while Instant::now() < end && state.is_empty() {
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && (t.state == "done" || t.state == "stopped")
        {
            state = t.state;
        }
    }
    drop(child.stdin.take());
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(state, "done", "{:?}", c.log);
    // The pointer's click went through the gate and the client; the point line itself never did.
    // The pointer's click reached the client and was posted to the app;
    // then only done (a fixture screen never changes, so done may come
    // twice). The point line itself never goes out.
    assert!(c.results.len() >= 2, "{:?}", c.results);
    assert!(c.results[1..].iter().all(|r| r.observed.as_ref().unwrap()["via"] == "noop"), "{:?}", c.results);
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    assert_eq!(c.results[0].observed.as_ref().unwrap()["via"], "pid-events");
    let kinds = seen.lock().unwrap().kinds.clone();
    assert_eq!(kinds[..5], ["config", "view", "warmup", "session_begin", "instruction"]);
}

/// The job of a stopped task holds the acting lock until its thread ends: a
/// pointer that waited out its warm-up kept every other task from acting.
#[test]
fn a_stop_during_the_warmup_lets_go_of_the_acting_lock() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    use skynet_brain::acting::{AgentActing, acquire_at};
    use skynet_client_core::fakes;
    use skynet_client_core::privacy::{CaptureScope, TargetBinding};
    use skynet_client_core::protocol::Mode;
    use skynet_client_core::safety::ConfirmPolicy;
    use skynet_client_core::transport::WsTransport;
    use skynet_client_core::{Client, ClientConfig};

    let (url, seen) = dexter_mute(vec![], true, "warmup");
    let dir = std::env::temp_dir().join(format!("skynet-pointer-{}", skynet_brain::ids::hex128()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("script.txt");
    std::fs::write(&script, "point \"Click the Search button\"\ndone \"clicked\"\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
        .args(["--port", "0", "--print-port", "--provider", "fake:scripted"])
        .env("USERPROFILE", &dir)
        .env("HOME", &dir)
        .env("SKYNET_FAKE_SCRIPT_FILE", &script)
        .env("SKYNET_POINTER", format!("dexter:{url}"))
        .env_remove("SKYNET_FAKE_ANSWERS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    let app = TargetBinding { pid: 4242, start_time: 1 };
    let (backends, _h) = fakes::backends(Some(app));
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Background;
    cfg.confirm = ConfirmPolicy::Approve;
    cfg.scope = CaptureScope::Private { display: 1, binding: app, name: "FixtureApp".into() };
    let t = WsTransport::connect(&format!("ws://127.0.0.1:{port}/v1/session"), Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text("send it").unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end && !seen.lock().unwrap().kinds.iter().any(|k| k == "warmup") {
        c.pump(Duration::from_millis(50)).unwrap();
    }
    let lock = dir.join(".skynet").join("acting.lock");
    let during = acquire_at(&lock).err();
    c.cancel().unwrap();
    let stopped = Instant::now();
    let mut free = false;
    while !free && stopped.elapsed() < Duration::from_secs(5) {
        c.pump(Duration::from_millis(20)).unwrap();
        free = acquire_at(&lock).is_ok();
    }
    let kinds = seen.lock().unwrap().kinds.clone();
    drop(child.stdin.take());
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(during, Some(AgentActing::Held), "the task holds it while the pointer warms up");
    assert!(free, "still held {:?} after the stop", stopped.elapsed());
    assert_eq!(kinds, ["config", "view", "warmup"]);
    assert!(c.results.iter().all(|r| r.observed.as_ref().is_none_or(|o| o["via"] == "noop")), "{:?}", c.results);
}