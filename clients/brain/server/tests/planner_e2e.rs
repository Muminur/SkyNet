//! The whole path with a real provider adapter: the Rust client (fake OS
//! backends) asks skynet-brain for a task, the brain plans it with
//! `ollama:` against a local mock model server, gates every line and sends
//! it to the client. Checks what the model was sent (the Python prompt, the
//! screenshot) and the retry of an unreadable reply. Loopback only.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{Mock, Reply, error, serve, serve_full, sse};
use skynet_client_core::fakes;
use skynet_client_core::protocol::{BrainEvent, Mode};
use skynet_client_core::transport::WsTransport;
use skynet_client_core::{Client, ClientConfig};
use serde_json::{Value, json};
use skynet_brain::prompt::{PromptOptions, system_prompt};

struct Brain(Child, String);

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn brain(provider: &str, model_base: &str) -> Brain {
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
        .args(["--port", "0", "--print-port", "--provider", provider, "--decider", "local"])
        // A home of its own: the acting lock and config are per user, and
        // test brains run side by side.
        .env("USERPROFILE", test_home())
        .env("HOME", test_home())
        .env("SKYNET_OLLAMA_BASE_URL", model_base)
        .env("SKYNET_ANTHROPIC_BASE_URL", model_base)
        .env("ANTHROPIC_API_KEY", "test-key-0000")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("SKYNET_PROVIDER")
        .env_remove("SKYNET_COORDINATE_SPACE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain(child, format!("ws://127.0.0.1:{port}/v1/session"))
}

fn chat(text: &str) -> Reply {
    let events: Vec<Value> = text
        .as_bytes()
        .chunks(9)
        .map(|c| json!({"choices": [{"delta": {"content": String::from_utf8_lossy(c)}}]}))
        .collect();
    sse(&events, true)
}

/// Run "show me a dry run" to its end; the final task state.
fn run(url: &str) -> (Client<WsTransport>, String) {
    run_in(Mode::DryRun, url)
}

fn run_in(mode: Mode, url: &str) -> (Client<WsTransport>, String) {
    let (backends, _) = fakes::backends(None);
    let t = WsTransport::connect(url, Duration::from_secs(5)).unwrap();
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = mode;
    let mut c = Client::new(cfg, t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text("show me a dry run").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        match c.pump(Duration::from_millis(100)).unwrap() {
            Some(BrainEvent::TaskUpdated(t)) if t.state == "done" || t.state == "stopped" => return (c, t.state),
            _ => {}
        }
    }
    panic!("no end: {:?}", c.log);
}

const SCRIPT: &str = "say \"Planning it.\"\nmove 640 360\nclick 640 360\ntype \"hello\"\ndone \"typed hello\"\n";

#[test]
fn a_real_adapter_plans_the_task_with_the_python_prompt() {
    let m = serve(vec![chat(SCRIPT)]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "done", "{:?}", c.log);
    assert!(c.said.iter().any(|s| s == "Planning it."));
    assert_eq!(c.results.len(), 5, "{:?}", c.results);
    assert!(c.results.iter().all(|r| r.ok));

    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1, "one turn");
    let body = reqs[0].json();
    assert_eq!(body["model"], "test-vl");
    assert_eq!((body["reasoning_effort"].clone(), body["think"].clone()), (json!("none"), json!(false)));
    let messages = body["messages"].as_array().unwrap();
    let want = system_prompt(&PromptOptions {
        app_client: true,
        draw: false,
        ..PromptOptions::default()
    });
    assert_eq!(messages[0]["content"], json!(want), "the Python system prompt");
    let parts = messages[1]["content"].as_array().unwrap();
    assert!(parts[0]["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,/9j/"));
    let context = parts[1]["text"].as_str().unwrap();
    let head = "Task: show me a dry run\nTasks:\n#1 [active] show me a dry run\nScreenshot: ";
    assert!(context.starts_with(head), "{context}");
    for line in [
        "Held modifiers: none",
        "Confirmed commands: none",
        "Mode: dry-run. Commands are recorded",
        "Turn 1 of 400. Reply with command lines only.",
    ] {
        assert!(context.contains(line), "{line}: {context}");
    }
}

#[test]
fn an_unreadable_reply_is_planned_once_more() {
    let m = serve(vec![
        sse(&[json!({"error": {"message": "XML syntax error on line 3: unexpected EOF"}})], false),
        chat(SCRIPT),
    ]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "done", "{:?}", c.log);
    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    let ctx = reqs[1].json()["messages"][1]["content"][1]["text"].as_str().unwrap().to_string();
    assert!(ctx.contains("Feedback: Your last reply could not be read by the model server."), "{ctx}");
}

/// A reply of `text` that ends for `why` ("": no end marker).
fn ending(text: &str, why: &str) -> Reply {
    let mut ev = vec![json!({"choices": [{"delta": {"content": text}}]})];
    if !why.is_empty() {
        ev.push(json!({"choices": [{"delta": {}, "finish_reason": why}]}));
    }
    sse(&ev, false)
}

/// The text part of the `i`th request's user message.
fn told(m: &Mock, i: usize) -> String {
    m.requests.lock().unwrap()[i].json()["messages"][1]["content"].as_array().unwrap().last().unwrap()["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_model_call_that_fails_for_a_moment_is_made_again() {
    let busy = || error(503, r#"{"error": {"message": "overloaded"}}"#);
    for replies in [
        vec![(error(429, r#"{"error": {"message": "slow down"}}"#), "Retry-After: 2\r\n", false), (chat(SCRIPT), "", false)],
        vec![(busy(), "", false), (busy(), "", false), (chat(SCRIPT), "", false)],
        // Dropped before the first whole line: broken off, and closed with no end marker.
        vec![(ending("say \"Plan", ""), "", true), (chat(SCRIPT), "", false)],
        vec![(ending("say \"Plan", ""), "", false), (chat(SCRIPT), "", false)],
    ] {
        let (calls, wait) = (replies.len(), if replies[0].1.is_empty() { 1 } else { 2 });
        let m = serve_full(replies);
        let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
        let start = Instant::now();
        let (c, state) = run(&b.1);
        assert!(start.elapsed() >= Duration::from_secs(wait), "it waits first");
        assert_eq!((state.as_str(), c.results.len()), ("done", 5), "{:?}", c.log);
        assert_eq!(m.requests.lock().unwrap().len(), calls);
        assert!(told(&m, calls - 1).contains("Turn 1 of 400."), "the same turn again");
    }
}

/// The lines that ran stand, and the next turn, on a new call, goes on.
#[test]
fn a_model_call_that_drops_after_a_line_ran_is_not_made_again_and_the_task_goes_on() {
    let half = "say \"Planning it.\"\nmove 640 360\nclick 64";
    let delta = json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": half}});
    let anthropic = |text: &str, stop: &str| {
        let delta = json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}});
        sse(&[delta, json!({"type": "message_delta", "delta": {"stop_reason": stop}}), json!({"type": "message_stop"})], false)
    };
    for (provider, base, replies) in [
        // The connection breaks inside the body.
        ("ollama:test-vl", "/v1", vec![(ending(half, ""), "", true), (chat("done \"ok\"\n"), "", false)]),
        // It closes without the end marker this service always sends.
        ("anthropic:test", "", vec![(sse(std::slice::from_ref(&delta), false), "", false), (anthropic("done \"ok\"\n", "end_turn"), "", false)]),
    ] {
        let m = serve_full(replies);
        let b = brain(provider, &format!("{}{base}", m.base));
        let (c, state) = run(&b.1);
        assert_eq!(state, "done", "{provider}: {:?}", c.log);
        assert_eq!((m.requests.lock().unwrap().len(), c.results.len()), (2, 3), "{provider}: say, move, done");
        assert_eq!(c.said.iter().filter(|s| *s == "Planning it.").count(), 1);
        let body = m.requests.lock().unwrap()[1].json().to_string();
        assert!(body.contains("cut off by a lost connection") && body.contains("Turn 2 of 400."), "{provider}: {body}");
    }
}

#[test]
fn a_whole_reply_still_runs_a_last_line_with_no_newline() {
    let m = serve(vec![ending("move 640 360\nclick 640 352", "stop"), chat("done \"ok\"\n")]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!((state.as_str(), c.results.len()), ("done", 3), "{:?}", c.log);
    assert!(!told(&m, 1).contains("cut off"));
}

#[test]
fn a_server_that_asks_for_a_long_wait_ends_the_task_at_once() {
    let m = serve_full(vec![(error(429, r#"{"error": {"message": "quota"}}"#), "Retry-After: 300\r\n", false)]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "stopped");
    assert_eq!(m.requests.lock().unwrap().len(), 1);
    let want = "the model service is limiting requests and asks to wait 5 minutes. Try again then, or pick another model. HTTP 429";
    assert!(c.log.iter().any(|l| l.contains(want)), "{:?}", c.log);
}

#[test]
fn the_half_written_last_line_of_a_cut_reply_never_runs() {
    for (why, note) in [("length", "cut off at its length limit"), ("", "cut off by a lost connection")] {
        let m = serve(vec![ending("move 640 360\nclick 640 35", why), chat("click 640 352\ndone \"clicked\"\n")]);
        let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
        let (c, state) = run(&b.1);
        assert_eq!(state, "done", "{:?}", c.log);
        assert_eq!(c.results.len(), 3, "move, click, done: {:?}", c.results);
        let ctx = told(&m, 1);
        assert!(ctx.contains("move 640 360") && !ctx.contains("click 640 35"), "{ctx}");
        assert!(ctx.contains(note) && ctx.contains("Turn 2 of 400."), "{ctx}");
    }
}

/// The lines after a command line that does not parse were written for a
/// screen it was to change: a click that never ran, then text and Return into
/// whatever has the focus.
#[test]
fn a_command_line_that_does_not_parse_stops_the_lines_after_it() {
    for (bad, told_as) in [
        ("click Save", "click Save"),
        ("Click Save", "Click Save"),
        ("Open Safari", "Open Safari"),
        ("Press Ctrl + Foo", "press Ctrl + Foo"),
    ] {
        let m = serve(vec![
            chat(&format!("move 640 360\n{bad}\ntype \"x\"\npress return\ndone \"saved\"\n")),
            chat("done \"ok\"\n"),
        ]);
        let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
        let (c, state) = run(&b.1);
        assert_eq!((state.as_str(), c.results.len()), ("done", 2), "{bad}: the move and the last done: {:?}", c.results);
        let ctx = told(&m, 1);
        assert!(ctx.contains(&format!("rejected '{told_as}'")), "{bad}: {ctx}");
        assert!(ctx.contains("The lines after the rejected line did not run"), "{bad}: {ctx}");
    }
}

#[test]
fn a_question_followed_only_by_rejected_lines_is_still_a_question() {
    let q = "say \"Which account?\"\n";
    for (reply, calls) in [
        (format!("{q}click Save\n"), 1),
        (format!("{q}Click OK\nOpen Safari\n"), 1),
        // No question, one that comes after the lost line, and a line that can run is lost too.
        ("say \"Saving it.\"\nclick Save\n".to_string(), 2),
        (format!("click Save\n{q}"), 2),
        (format!("{q}click Save\nclick 10 10\n"), 2),
    ] {
        let m = serve(vec![chat(&reply), chat("done \"ok\"\n")]);
        let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
        run(&b.1);
        assert_eq!(m.requests.lock().unwrap().len(), calls, "{reply}");
    }
}

/// The model wrote commands, though none it can use: it is told so, and not
/// that it only talks. A model that never writes a usable one still ends.
#[test]
fn a_turn_stopped_by_a_rejected_line_is_not_a_model_that_only_talks() {
    let lost = || chat("click Save\n");
    let m = serve(vec![lost(), lost(), lost(), chat("done \"ok\"\n")]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (_, state) = run_in(Mode::Background, &b.1);
    assert_eq!((state.as_str(), m.requests.lock().unwrap().len()), ("done", 4));
    let m = serve((0..12).map(|_| lost()).collect());
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!((state.as_str(), m.requests.lock().unwrap().len()), ("stopped", 5), "{:?}", c.log);
    assert!(c.log.iter().any(|l| l.contains("commands that SkyNet cannot read 5 times")), "{:?}", c.log);
}

#[test]
fn a_cut_guide_answer_goes_on_in_the_next_turn() {
    let m = serve(vec![ending("say \"First.\"\nsay \"Sec", "length"), chat("say \"Second.\"\n")]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run_in(Mode::Guide, &b.1);
    assert_eq!((state.as_str(), m.requests.lock().unwrap().len()), ("done", 2), "{:?}", c.log);
    assert!(["First.", "Second."].iter().all(|t| c.said.iter().any(|s| s == t)), "{:?}", c.said);
}

#[test]
fn replies_that_are_always_cut_off_after_a_line_end_the_task() {
    let half = "say \"Opening the report\"\nclick 64";
    for (reply, says) in [
        ((ending(half, ""), "", true), "the connection to the model keeps breaking"),
        ((ending(half, "length"), "", false), "the model reached its length limit 3 times in a row"),
    ] {
        let lost = reply.2;
        let m = serve_full(vec![reply]);
        let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
        let start = Instant::now();
        let (c, state) = run(&b.1);
        assert_eq!((state.as_str(), m.requests.lock().unwrap().len()), ("stopped", 3), "{:?}", c.log);
        assert!(c.log.iter().any(|l| l.contains(says)), "{:?}", c.log);
        assert!(!lost || start.elapsed() >= Duration::from_secs(2), "it waits before each next call");
    }
}

#[test]
fn a_whole_reply_starts_the_count_of_cut_ones_again() {
    let cut = || (ending("say \"Opening the report\"\nclick 64", ""), "", true);
    let m = serve_full(vec![cut(), cut(), (chat("move 640 360\n"), "", false), cut(), cut(), (chat("done \"ok\"\n"), "", false)]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!((state.as_str(), m.requests.lock().unwrap().len()), ("done", 6), "{:?}", c.log);
}

#[test]
fn a_model_that_hits_its_limit_every_turn_is_stopped() {
    let m = serve(vec![ending("I will think about this for a very long", "length")]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "stopped");
    assert_eq!(m.requests.lock().unwrap().len(), 3);
    assert!(c.log.iter().any(|l| l.contains("the model reached its length limit 3 times")), "{:?}", c.log);
}

#[test]
fn a_model_error_stops_the_task_and_a_missing_key_is_named() {
    let m = serve(vec![common::error(500, r#"{"error": {"message": "model crashed"}}"#)]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "stopped");
    assert!(
        c.log.iter().any(|l| l.starts_with("brain error error: Model call failed (ollama:test-vl): HTTP 500 from 127.0.0.1: model crashed")),
        "{:?}",
        c.log
    );
    assert_eq!(m.requests.lock().unwrap().len(), 3, "two more tries, then it says so");
    assert!(c.log.iter().any(|l| l.contains("model crashed (tried 3 times)")), "{:?}", c.log);
    // A refusal that will not pass is not tried again.
    let m = serve(vec![common::error(401, r#"{"error": {"message": "bad key"}}"#)]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!((state.as_str(), m.requests.lock().unwrap().len()), ("stopped", 1));
    assert!(c.log.iter().any(|l| l.contains("bad key") && !l.contains("tried")), "{:?}", c.log);

    let b = brain("openrouter:google/gemini-2.5-flash", "http://127.0.0.1:9/v1");
    let (backends, _) = fakes::backends(None);
    let t = WsTransport::connect(&b.1, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.send_text("write an email to Ana").unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end && c.log.is_empty() {
        c.pump(Duration::from_millis(100)).unwrap();
    }
    assert_eq!(
        c.log.first().map(String::as_str),
        Some("brain error missing_key: No key for OpenRouter. Add it in Settings > Models, or set OPENROUTER_API_KEY.")
    );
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
