//! The on-device speech model is loaded on demand: never at startup, never
//! for status or doctor, never when the selected speech-to-text is an online
//! service (and never as a fallback for one that failed), and once, on the
//! thread of the first voice request that needs it, when it is on-device.
//!
//! The ONNX runtime is replaced by a counting stand-in (`use_engine`), so
//! this needs no model files and runs on every toolchain. The brain under
//! test runs in this process (loopback WebSocket, a loopback mock for the
//! online service) with a temporary home; nothing here reads or writes the
//! real user's folders.

mod common;

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use common::{Reply, serve as serve_http};
use serde_json::{Value, json};
use skynet_brain::Config;
use skynet_brain::local_speech::{self, Engine, Loaded, LocalModel, LocalTranscription};
use skynet_brain::session::{Hub, Out, Session};
use skynet_brain::stt::{Stt, SttError};
use tungstenite::{Message, WebSocket};

/// What the stand-in "model" hears, whatever the audio: a request the demo
/// planner runs as a dry run.
const SAID: &str = "show me a dry run";

/// Stands in for ONNX Runtime: every model is "downloaded", loading one is
/// counted (and takes `load_ms`), and it can be told to fail or to panic.
struct Counting {
    loads: AtomicUsize,
    heard: Arc<AtomicUsize>,
    load_ms: AtomicU64,
    installed: AtomicBool,
    panics: AtomicBool,
    /// Its files are damaged: a load removes them, as the real one does.
    damaged: AtomicBool,
    fails: Mutex<Option<String>>,
    /// The name of the thread of each load.
    threads: Mutex<Vec<String>>,
}

impl Counting {
    fn new() -> Arc<Counting> {
        Arc::new(Counting {
            loads: AtomicUsize::new(0),
            heard: Arc::new(AtomicUsize::new(0)),
            load_ms: AtomicU64::new(0),
            installed: AtomicBool::new(true),
            panics: AtomicBool::new(false),
            damaged: AtomicBool::new(false),
            fails: Mutex::new(None),
            threads: Mutex::new(vec![]),
        })
    }

    fn loads(&self) -> usize {
        self.loads.load(Ordering::SeqCst)
    }

    fn heard(&self) -> usize {
        self.heard.load(Ordering::SeqCst)
    }

    fn slow(&self, ms: u64) {
        self.load_ms.store(ms, Ordering::SeqCst);
    }
}

struct Model {
    heard: Arc<AtomicUsize>,
}

impl Loaded for Model {
    fn transcribe(&mut self, _wave: &[f32], _language: Option<&str>) -> Result<String, String> {
        self.heard.fetch_add(1, Ordering::SeqCst);
        Ok(SAID.to_string())
    }
}

impl Engine for Counting {
    fn available(&self) -> bool {
        true
    }

    fn installed(&self, _m: &LocalModel) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn load(&self, _m: &'static LocalModel) -> Result<Box<dyn Loaded>, String> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.threads.lock().unwrap().push(std::thread::current().name().unwrap_or("").to_string());
        let fails = self.fails.lock().unwrap().clone();
        std::thread::sleep(Duration::from_millis(self.load_ms.load(Ordering::SeqCst)));
        if self.panics.load(Ordering::SeqCst) {
            panic!("the stand-in loader panicked");
        }
        if self.damaged.load(Ordering::SeqCst) {
            self.installed.store(false, Ordering::SeqCst);
            return Err("encoder was damaged and is removed".into());
        }
        if let Some(why) = fails {
            return Err(why);
        }
        Ok(Box::new(Model { heard: self.heard.clone() }))
    }
}

/// A temporary home, in the environment of this whole test process before
/// anything reads it (the brain finds `~/.skynet`, the models and the app's
/// settings from it).
fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("skynet-on-demand-{}-{t}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: the first call of every test, before it starts any thread
        // that reads the environment; the others wait for it here.
        unsafe {
            std::env::set_var("USERPROFILE", &dir);
            std::env::set_var("HOME", &dir);
            std::env::set_var("APPDATA", dir.join("AppData").join("Roaming"));
            std::env::set_var("LOCALAPPDATA", dir.join("AppData").join("Local"));
            std::env::set_var("SKYNET_MODELS_DIR", dir.join("models"));
        }
        dir
    })
}

fn config(stt: &str) -> Config {
    home();
    Config { stt: stt.into(), codex_bin: "/nonexistent/codex".into(), ..Config::default() }
}

/// The speech-to-text of `cfg` is an online service: an OpenAI-compatible
/// server on loopback that answers `reply`.
fn online(reply: Reply) -> (Config, common::Mock) {
    let mock = serve_http(vec![reply]);
    let mut cfg = config("openai-compatible:whisper-1");
    cfg.base_urls.insert("openai-compatible".into(), format!("{}/v1", mock.base));
    (cfg, mock)
}

fn transcript(text: &str) -> Reply {
    Reply { status: 200, content_type: "application/json", body: json!({ "text": text }).to_string(), chunk: 4096 }
}

/// The brain in this process, on a free loopback port.
fn brain(cfg: Config) -> u16 {
    let listener = skynet_brain::server::bind("127.0.0.1", 0).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let _ = skynet_brain::server::serve_with(listener, cfg, Arc::new(Hub::default()));
    });
    port
}

/// PCM16 mono at `rate`: loud (speech) for `seconds`.
fn pcm(seconds: f64, rate: u32) -> Vec<u8> {
    (0..(seconds * rate as f64) as usize).flat_map(|i| (((i as f64 * 0.06).sin() * 9000.0) as i16).to_le_bytes()).collect()
}

struct Raw {
    ws: WebSocket<TcpStream>,
    seq: u32,
}

impl Raw {
    fn connect(port: u16) -> Raw {
        let stream = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let ws = tungstenite::client::client(format!("ws://127.0.0.1:{port}/v1/session"), stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let mut r = Raw { ws, seq: 0 };
        r.send(
            "session.create",
            json!({"client": "test/0.1", "modes": ["dry-run"], "mode": "dry-run",
                   "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}),
        );
        r.until(|m| m["type"] == "session.created").unwrap();
        r.media(1, include_bytes!("../../../core/fixtures/frame.jpg"));
        r
    }

    fn send(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        self.ws.send(Message::text(env.to_string())).unwrap();
    }

    fn media(&mut self, kind: u8, payload: &[u8]) {
        self.seq += 1;
        let mut bin = vec![kind];
        bin.extend((self.seq as f64 * 0.01).to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(payload);
        self.ws.send(Message::binary(bin)).unwrap();
    }

    /// A push to talk of `seconds`, released.
    fn talk(&mut self, seconds: f64) {
        for c in pcm(seconds, 24_000).chunks(4800) {
            self.media(2, c);
        }
        self.send("input.audio.end", json!({}));
    }

    fn until(&mut self, f: impl Fn(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    if v["type"] == "computer.commands" {
                        let results: Vec<Value> = v["data"]["cmds"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|c| json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0}))
                            .collect();
                        self.send("computer.command.results", json!({"results": results}));
                    }
                    if f(&v) {
                        return Some(v);
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => panic!("{e}"),
            }
        }
        None
    }

    /// The task that starts, and its end.
    fn task(&mut self) -> (Value, Option<Value>) {
        let started = self.until(|m| m["type"] == "task.updated").expect("a task started");
        let done = self.until(|m| m["type"] == "task.updated" && m["data"]["state"] == "done");
        (started, done)
    }
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("never happened: {what}");
}

// ------------------------------------------------------------ startup and checks

#[test]
fn starting_the_brain_loads_no_model() {
    let engine = Counting::new();
    let _on = local_speech::use_engine(engine.clone());
    // The brain's startup with each kind of speech-to-text selected.
    for spec in [
        "parakeet:v3",
        "canary:180m-flash",
        "whisper:small",
        "whisper:turbo",
        "openai:gpt-4o-mini-transcribe",
        "groq:whisper-large-v3-turbo",
        "whisper-local",
        "fake:hello",
        "none",
        "",
    ] {
        assert_eq!(local_speech::at_startup(spec), None, "{spec}: a model that can run needs no note");
    }
    // A background load would be well under way by now.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(engine.loads(), 0, "nothing is loaded before a transcription asks for it");
    assert_eq!(local_speech::loaded(), None);

    // One that cannot run says why at startup (files only), and still loads nothing.
    engine.installed.store(false, Ordering::SeqCst);
    let note = local_speech::at_startup("parakeet:v3").expect("a note");
    assert!(note.starts_with("note: push to talk will not work yet. The speech model parakeet:v3 is not downloaded"), "{note}");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!((engine.loads(), local_speech::loaded()), (0, None));
}

#[test]
fn status_and_doctor_only_look_at_files() {
    let engine = Counting::new();
    let _on = local_speech::use_engine(engine.clone());
    let mut lines = vec![];
    assert_eq!(local_speech::command("status", "parakeet:v3", &mut |l| lines.push(l)), 0);
    assert!(lines.contains(&"parakeet:v3 ready".to_string()), "{lines:?}");
    assert!(!lines.iter().any(|l| l == "needs-runtime"), "{lines:?}");

    let cfg = config("parakeet:v3");
    let (line, fix) = skynet_brain::cli::voice_check(&cfg);
    assert_eq!(line, "parakeet:v3, audio stays on this device: ready, language auto");
    assert_eq!(fix, None);
    let mut out = vec![];
    assert_eq!(skynet_brain::cli::doctor(&cfg, false, &[], &mut out), 0);
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("Voice (speech-to-text): parakeet:v3, audio stays on this device: ready"), "{text}");

    std::thread::sleep(Duration::from_millis(200));
    assert_eq!((engine.loads(), local_speech::loaded()), (0, None), "status and doctor never load a model");
}

// ------------------------------------------------------------ the load itself

fn local(spec: &str) -> LocalTranscription {
    LocalTranscription { spec: spec.into(), language: String::new() }
}

#[test]
fn two_first_requests_at_once_load_the_model_once() {
    let engine = Counting::new();
    engine.slow(400);
    let _on = local_speech::use_engine(engine.clone());
    let audio = pcm(1.0, 24_000);
    let heard: Vec<Result<String, SttError>> = std::thread::scope(|s| {
        let a = s.spawn(|| local("parakeet:v3").transcribe(&audio, 24_000));
        let b = s.spawn(|| local("parakeet:v3").transcribe(&audio, 24_000));
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(heard, vec![Ok(SAID.to_string()), Ok(SAID.to_string())]);
    assert_eq!(engine.loads(), 1, "the second request waited for the first one's load");
    assert_eq!(engine.heard(), 2);
    assert_eq!(local_speech::loaded(), Some("parakeet:v3"));

    // Loaded for good: later requests do not load again.
    assert_eq!(local("parakeet:v3").transcribe(&audio, 24_000), Ok(SAID.to_string()));
    assert_eq!(engine.loads(), 1);
}

#[test]
fn audio_too_short_to_hold_a_word_loads_nothing() {
    let engine = Counting::new();
    let _on = local_speech::use_engine(engine.clone());
    assert_eq!(local("parakeet:v3").transcribe(&pcm(0.05, 24_000), 24_000), Ok(String::new()));
    assert_eq!((engine.loads(), engine.heard()), (0, 0));
}

#[test]
fn a_model_that_will_not_load_is_a_speech_error_not_a_panic_and_the_next_request_tries_again() {
    let engine = Counting::new();
    let _on = local_speech::use_engine(engine.clone());
    let audio = pcm(1.0, 24_000);

    *engine.fails.lock().unwrap() = Some("cannot read vocab.txt".into());
    assert_eq!(
        local("parakeet:v3").transcribe(&audio, 24_000),
        Err(SttError::Local("The speech model parakeet:v3 did not load: cannot read vocab.txt".into()))
    );
    assert_eq!((engine.loads(), local_speech::loaded()), (1, None), "nothing is left half loaded");

    // The loader itself panics: the same kind of error, on the same thread.
    *engine.fails.lock().unwrap() = None;
    engine.panics.store(true, Ordering::SeqCst);
    let e = local("parakeet:v3").transcribe(&audio, 24_000).unwrap_err();
    assert!(
        matches!(&e, SttError::Local(m) if m.starts_with("The speech model parakeet:v3 did not load: ") && m.contains("the stand-in loader panicked")),
        "{e:?}"
    );
    assert_eq!((engine.loads(), local_speech::loaded()), (2, None));

    // Fixed (say, the file came back): the next request loads and works.
    engine.panics.store(false, Ordering::SeqCst);
    assert_eq!(local("parakeet:v3").transcribe(&audio, 24_000), Ok(SAID.to_string()));
    assert_eq!((engine.loads(), local_speech::loaded()), (3, Some("parakeet:v3")));
}

// ------------------------------------------------------------ voice requests

#[test]
fn a_voice_request_to_an_online_service_never_loads_the_on_device_model() {
    let engine = Counting::new();
    let _on = local_speech::use_engine(engine.clone());
    let (cfg, mock) = online(transcript(SAID));
    let mut r = Raw::connect(brain(cfg));
    r.talk(2.0);
    let (started, done) = r.task();
    assert_eq!(started["data"]["title"], SAID);
    assert!(done.is_some());
    let sent = mock.requests.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "the audio went to the online service");
    assert_eq!(sent[0].path, "/v1/audio/transcriptions");
    assert_eq!(engine.loads(), 0, "an online speech service means no on-device model in memory");
    assert_eq!((engine.heard(), local_speech::loaded()), (0, None));
}

#[test]
fn an_online_failure_is_reported_and_never_falls_back_to_the_on_device_model() {
    let engine = Counting::new();
    let _on = local_speech::use_engine(engine.clone());
    let (cfg, mock) = online(common::error(500, r#"{"error": {"message": "overloaded"}}"#));
    let mut r = Raw::connect(brain(cfg));
    r.talk(2.0);
    let e = r.until(|m| m["type"] == "error").expect("an error event");
    assert_eq!(e["data"]["code"], "audio");
    assert_eq!(e["data"]["message"], "Transcription failed (HTTP 500).");
    assert_eq!(mock.requests.lock().unwrap().len(), 1, "it asked the service once and reported what it said");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(engine.loads(), 0, "no silent fallback to the model on this computer");
    assert_eq!((engine.heard(), local_speech::loaded()), (0, None));
}

#[test]
fn the_on_device_model_loads_on_the_first_voice_request_once_and_off_the_connection_thread() {
    let engine = Counting::new();
    engine.slow(200);
    let _on = local_speech::use_engine(engine.clone());
    let mut r = Raw::connect(brain(config("parakeet:v3")));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(engine.loads(), 0, "connected and idle: nothing loaded");

    r.talk(2.0);
    let (started, done) = r.task();
    assert_eq!(started["data"]["title"], SAID);
    assert!(done.is_some());
    assert_eq!(engine.loads(), 1);
    assert_eq!(local_speech::loaded(), Some("parakeet:v3"));
    // On the thread that began with the talk, or on the transcription's when
    // that came first: never on the one that reads the socket.
    let threads = engine.threads.lock().unwrap().clone();
    assert!(matches!(&threads[..], [t] if t == "skynet-speech-load" || t == "skynet-listen"), "{threads:?}");

    // The second push to talk uses the loaded model.
    r.talk(2.0);
    r.task();
    assert_eq!((engine.loads(), engine.heard()), (1, 2));
}

#[test]
fn the_model_starts_to_load_at_the_first_chunk() {
    for early in ["auto", "off"] {
        let engine = Counting::new();
        let _on = local_speech::use_engine(engine.clone());
        let mut r = Raw::connect(brain(Config { stt_early: early.into(), ..config("whisper:small") }));
        r.media(2, &pcm(0.04, 24_000));
        wait_until("the model loads while they talk", || engine.loads() == 1);
        assert_eq!(engine.heard(), 0, "nothing is transcribed yet");
        r.talk(2.0);
        assert_eq!(r.task().0["data"]["title"], SAID);
        assert_eq!((engine.loads(), engine.heard()), (1, 1), "early: {early}");
    }
}

/// The load that began with the talk finds the damage; the person who waited
/// for it is still told what to do.
#[test]
fn a_damaged_model_says_to_download_it_again() {
    let engine = Counting::new();
    engine.slow(1500);
    engine.damaged.store(true, Ordering::SeqCst);
    let _on = local_speech::use_engine(engine.clone());
    let mut r = Raw::connect(brain(config("parakeet:v3")));
    r.talk(1.0);
    let e = r.until(|m| m["type"] == "error").expect("an error event");
    let said = e["data"]["message"].as_str().unwrap();
    assert_eq!(said, "The speech model parakeet:v3 did not load: encoder was damaged and is removed");
    assert_eq!(engine.loads(), 1);
}

/// The early transcription and the last one of a recording ask for the same
/// model: one that will not load is not read twice for it, only for the next.
#[test]
fn a_model_that_will_not_load_is_tried_once_for_a_recording() {
    let engine = Counting::new();
    *engine.fails.lock().unwrap() = Some("cannot read vocab.txt".into());
    let _on = local_speech::use_engine(engine.clone());
    let mut r = Raw::connect(brain(Config { stt_early: "on".into(), ..config("parakeet:v3") }));
    for talks in 1..=2 {
        for c in pcm(1.0, 24_000).chunks(4800) {
            r.media(2, c);
        }
        for _ in 0..6 {
            r.media(2, &[0; 4800]); // a pause: the early transcription begins
        }
        r.talk(1.0);
        let e = r.until(|m| m["type"] == "error").expect("an error event");
        assert_eq!(e["data"]["message"], "The speech model parakeet:v3 did not load: cannot read vocab.txt");
        assert_eq!(engine.loads(), talks);
    }
}

/// A recording that begins while the load of another one fails is not told of
/// that failure: it tries for itself.
#[test]
fn a_failed_load_is_not_held_against_the_next_recording() {
    let engine = Counting::new();
    engine.slow(1500);
    *engine.fails.lock().unwrap() = Some("cannot read vocab.txt".into());
    let _on = local_speech::use_engine(engine.clone());
    let port = brain(config("parakeet:v3"));
    let (mut first, mut second) = (Raw::connect(port), Raw::connect(port));
    first.media(2, &pcm(0.04, 24_000));
    wait_until("the first load begins", || engine.loads() == 1);
    *engine.fails.lock().unwrap() = None;
    second.talk(1.0);
    let answer = second.until(|m| m["type"] == "task.updated" || m["type"] == "error").expect("an answer");
    assert_eq!(answer["data"]["title"], SAID, "{answer}");
    assert_eq!(engine.loads(), 2);
}

/// Stands in for Whisper: hears each tone of [`tones`] in the first 30 s and
/// nothing after them. `waves` holds the length of each one it was given.
#[derive(Clone, Default)]
struct ThirtySeconds {
    waves: Arc<Mutex<Vec<usize>>>,
}

impl Loaded for ThirtySeconds {
    fn transcribe(&mut self, wave: &[f32], _language: Option<&str>) -> Result<String, String> {
        self.waves.lock().unwrap().push(wave.len());
        let heard = &wave[..wave.len().min(30 * 16_000)];
        let (mut words, mut tone) = (vec![], vec![]);
        for w in heard.chunks(160).chain([[0.0f32; 160].as_slice()]) {
            if w.iter().any(|x| x.abs() > 0.05) {
                tone.extend_from_slice(w);
            } else if !tone.is_empty() {
                // The pitch says which word it is, the length whether all of it is here.
                let rises = tone.windows(2).filter(|p| p[0] < 0.0 && p[1] >= 0.0).count();
                let seconds = tone.len() as f64 / 16_000.0;
                let n = ((rises as f64 / seconds - 200.0) / 40.0).round() as i64;
                words.push(if (seconds - 0.7).abs() < 0.05 { format!("w{n}") } else { format!("cut{n}") });
                tone.clear();
            }
        }
        Ok(words.join(" "))
    }
}

impl Engine for ThirtySeconds {
    fn available(&self) -> bool {
        true
    }

    fn installed(&self, _m: &LocalModel) -> bool {
        true
    }

    fn load(&self, _m: &'static LocalModel) -> Result<Box<dyn Loaded>, String> {
        Ok(Box::new(self.clone()))
    }
}

/// `n` words of 0.7 s, each a tone of its own pitch, 0.4 s apart: PCM16 at 24 kHz.
fn tones(n: usize) -> Vec<u8> {
    let mut out = vec![];
    for k in 0..n {
        let hz = 200.0 + 40.0 * k as f64;
        for i in 0..16_800 {
            out.extend((((i as f64 * hz * std::f64::consts::TAU / 24_000.0).sin() * 9000.0) as i16).to_le_bytes());
        }
        out.resize(out.len() + 2 * 9_600, 0);
    }
    out
}

#[test]
fn whisper_hears_every_word_of_a_long_push_to_talk_once() {
    let engine = ThirtySeconds::default();
    let _on = local_speech::use_engine(Arc::new(engine.clone()));
    // 1.1 s each: 22 s, 44 s and 110 s.
    for n in [20, 40, 100] {
        engine.waves.lock().unwrap().clear();
        let want: Vec<String> = (0..n).map(|k| format!("w{k}")).collect();
        assert_eq!(local("whisper:small").transcribe(&tones(n), 24_000), Ok(want.join(" ")));
        assert!(engine.waves.lock().unwrap().iter().all(|w| *w <= 30 * 16_000));
    }
    // Another model takes it in one piece.
    engine.waves.lock().unwrap().clear();
    let _ = local("parakeet:v3").transcribe(&tones(40), 24_000);
    assert_eq!(engine.waves.lock().unwrap().len(), 1);
}

#[test]
fn long_speech_that_whisper_cannot_take_whole_is_told_and_starts_nothing() {
    let engine = ThirtySeconds::default();
    let _on = local_speech::use_engine(Arc::new(engine.clone()));
    let mut r = Raw::connect(brain(config("whisper:small")));
    r.talk(45.0); // no pause anywhere
    let first = r.until(|m| m["type"] == "task.updated" || m["type"] == "error").expect("an answer");
    assert_eq!((&first["type"], &first["data"]["code"]), (&json!("error"), &json!("audio")), "{first}");
    assert!(first["data"]["message"].as_str().unwrap().contains("no clear pause"), "{first}");
    assert!(engine.waves.lock().unwrap().is_empty(), "nothing is transcribed for nothing");
}

/// Stands in for Whisper: says `texts` in turn, notes the language each part
/// was to be in, and hears French when it is not told one.
#[derive(Clone)]
struct Parts {
    texts: Arc<Mutex<Vec<Result<&'static str, &'static str>>>>,
    told: Arc<Mutex<Vec<Option<String>>>>,
    last: Option<String>,
}

impl Parts {
    fn new(texts: &[Result<&'static str, &'static str>]) -> Parts {
        Parts { texts: Arc::new(Mutex::new(texts.to_vec())), told: Arc::default(), last: None }
    }
}

impl Loaded for Parts {
    fn transcribe(&mut self, _wave: &[f32], language: Option<&str>) -> Result<String, String> {
        self.told.lock().unwrap().push(language.map(str::to_string));
        self.last = Some(language.filter(|l| *l != "xx").unwrap_or("fr").to_string());
        self.texts.lock().unwrap().remove(0).map(str::to_string).map_err(str::to_string)
    }

    fn language(&self) -> Option<String> {
        self.last.clone()
    }
}

struct PartsEngine(Parts);

impl Engine for PartsEngine {
    fn available(&self) -> bool {
        true
    }

    fn installed(&self, _m: &LocalModel) -> bool {
        true
    }

    fn load(&self, _m: &'static LocalModel) -> Result<Box<dyn Loaded>, String> {
        Ok(Box::new(self.0.clone()))
    }
}

/// 20 s of speech three times, 0.5 s apart: three parts.
fn three_parts() -> Vec<u8> {
    let mut out = vec![];
    for _ in 0..3 {
        out.extend(pcm(20.0, 24_000));
        out.resize(out.len() + 24_000, 0);
    }
    out
}

#[test]
fn a_part_without_words_or_that_fails_fails_the_whole_transcript() {
    let whole = |texts: &[Result<&'static str, &'static str>]| {
        let _on = local_speech::use_engine(Arc::new(PartsEngine(Parts::new(texts))));
        local("whisper:small").transcribe(&three_parts(), 24_000)
    };
    assert_eq!(whole(&[Ok("send"), Ok(" it to "), Ok("Ann")]), Ok("send it to Ann".into()));
    for nothing in ["", " ", "[BLANK_AUDIO]"] {
        for at in 0..3 {
            let mut texts = [Ok("send it"); 3];
            texts[at] = Ok(nothing);
            let e = whole(&texts).unwrap_err();
            assert!(
                matches!(&e, SttError::Local(m) if m.starts_with("Only part of your speech was understood")),
                "part {at} {nothing:?}: {e:?}"
            );
        }
        // No words anywhere is no speech, as for a short recording.
        assert_eq!(whole(&[Ok(nothing); 3]), Ok(String::new()));
    }
    assert_eq!(whole(&[Ok("send it"), Err("broken on purpose"), Ok("to Ann")]), Err(SttError::Local("broken on purpose".into())));
}

#[test]
fn every_part_is_transcribed_in_one_language() {
    let told = |language: &str| {
        let model = Parts::new(&[Ok("a"); 4]);
        let _on = local_speech::use_engine(Arc::new(PartsEngine(model.clone())));
        let stt = LocalTranscription { spec: "whisper:small".into(), language: language.into() };
        assert_eq!(stt.transcribe(&three_parts(), 24_000), Ok("a a a".into()));
        assert_eq!(stt.transcribe(&pcm(2.0, 24_000), 24_000), Ok("a".into()));
        let told = model.told.lock().unwrap().clone();
        told.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>()
    };
    // The person's own setting, else the language of the first part; each
    // recording begins anew.
    assert_eq!(told("bn"), ["bn"; 4]);
    assert_eq!(told(""), ["", "fr", "fr", ""]);
    // One that this Whisper does not know is detected, once.
    assert_eq!(told("xx"), ["xx", "fr", "fr", "xx"]);
}

/// Works until its transcription is cancelled (`cancel::scope`), as the real
/// decoders do; the second one answers at once.
struct Endless(Arc<Mutex<Vec<&'static str>>>);

impl Loaded for Endless {
    fn transcribe(&mut self, _wave: &[f32], _language: Option<&str>) -> Result<String, String> {
        if !self.0.lock().unwrap().is_empty() {
            self.0.lock().unwrap().push("second");
            return Ok(SAID.into());
        }
        self.0.lock().unwrap().push("first");
        let stop = skynet_brain::cancel::current();
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            if skynet_brain::cancel::is_set(&stop) {
                self.0.lock().unwrap().push("cancelled");
                return Err("stopped".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok("half of it".into())
    }
}

struct EndlessEngine(Arc<Mutex<Vec<&'static str>>>);

impl Engine for EndlessEngine {
    fn available(&self) -> bool {
        true
    }

    fn installed(&self, _m: &LocalModel) -> bool {
        true
    }

    fn load(&self, _m: &'static LocalModel) -> Result<Box<dyn Loaded>, String> {
        Ok(Box::new(Endless(self.0.clone())))
    }
}

#[test]
fn going_on_after_a_pause_ends_the_early_transcription_at_once() {
    let calls = Arc::new(Mutex::new(vec![]));
    let _on = local_speech::use_engine(Arc::new(EndlessEngine(calls.clone())));
    let mut r = Raw::connect(brain(config("parakeet:v3")));
    for c in pcm(1.0, 24_000).chunks(4800) {
        r.media(2, c);
    }
    for _ in 0..5 {
        r.media(2, &[0; 4800]);
    }
    wait_until("the early transcription starts", || !calls.lock().unwrap().is_empty());
    let t0 = Instant::now();
    r.talk(1.0);
    assert_eq!(r.task().0["data"]["title"], SAID, "the whole recording's transcript, not the early one");
    assert!(t0.elapsed() < Duration::from_secs(5), "it waited for the early one: {:?}", t0.elapsed());
    assert_eq!(*calls.lock().unwrap(), ["first", "cancelled", "second"]);
}

#[test]
fn a_load_in_progress_does_not_hold_up_another_session() {
    let engine = Counting::new();
    engine.slow(3000);
    let _on = local_speech::use_engine(engine.clone());
    let port = brain(config("parakeet:v3"));
    let mut talker = Raw::connect(port);
    talker.talk(2.0);
    wait_until("the load starts", || engine.loads() == 1);

    // Meanwhile another person types a request: it runs at once.
    let mut typist = Raw::connect(port);
    typist.send("input.text.append", json!({"text": SAID}));
    let (started, done) = typist.task();
    assert_eq!(started["data"]["title"], SAID);
    assert!(done.is_some(), "the typed task finished");
    assert_eq!(engine.heard(), 0, "while the first session was still waiting for its model");

    // Then the model arrives and the first request goes on.
    let (started, _) = talker.task();
    assert_eq!(started["data"]["title"], SAID);
    assert_eq!(engine.loads(), 1);
}

#[test]
fn two_sessions_talking_at_once_load_the_model_once() {
    let engine = Counting::new();
    engine.slow(500);
    let _on = local_speech::use_engine(engine.clone());
    let port = brain(config("parakeet:v3"));
    let (mut a, mut b) = (Raw::connect(port), Raw::connect(port));
    a.talk(2.0);
    b.talk(2.0);
    assert_eq!(a.task().0["data"]["title"], SAID);
    assert_eq!(b.task().0["data"]["title"], SAID);
    assert_eq!((engine.loads(), engine.heard()), (1, 2));
}

#[test]
fn a_load_that_fails_reaches_the_person_as_a_speech_error_and_the_session_goes_on() {
    let engine = Counting::new();
    *engine.fails.lock().unwrap() = Some("cannot read encoder-model.int8.onnx".into());
    let _on = local_speech::use_engine(engine.clone());
    let mut r = Raw::connect(brain(config("parakeet:v3")));
    r.talk(2.0);
    let e = r.until(|m| m["type"] == "error").expect("an error event");
    assert_eq!(e["data"]["code"], "audio");
    assert_eq!(e["data"]["message"], "The speech model parakeet:v3 did not load: cannot read encoder-model.int8.onnx");

    // Typing still works, and so does the next push to talk once the model loads.
    r.send("input.text.append", json!({"text": SAID}));
    assert!(r.task().1.is_some());
    *engine.fails.lock().unwrap() = None;
    r.talk(2.0);
    assert_eq!(r.task().0["data"]["title"], SAID);
}

/// A model that says it is at work, then gives `said` only once the other end
/// of `hold` is gone: like the real one, it cannot be interrupted.
#[derive(Clone)]
struct Held {
    at_work: mpsc::Sender<()>,
    hold: Arc<Mutex<mpsc::Receiver<()>>>,
    said: Result<String, String>,
}

impl Loaded for Held {
    fn transcribe(&mut self, _wave: &[f32], _language: Option<&str>) -> Result<String, String> {
        let _ = self.at_work.send(());
        let _ = self.hold.lock().unwrap().recv();
        self.said.clone()
    }
}

/// `Held` as an engine (an engine is shared between threads, a model is not).
struct Holding(Mutex<Held>);

impl Engine for Holding {
    fn available(&self) -> bool {
        true
    }

    fn installed(&self, _m: &LocalModel) -> bool {
        true
    }

    fn load(&self, _m: &'static LocalModel) -> Result<Box<dyn Loaded>, String> {
        Ok(Box::new(self.0.lock().unwrap().clone()))
    }
}

/// On-device speech runs on after a stop and still gives its text (or fails):
/// neither may start a task or tell the client anything, whether the
/// transcription began in a pause or once the talk keys were released.
#[test]
fn a_transcript_that_comes_after_a_stop_starts_nothing() {
    let mut wrong = vec![];
    for early in ["on", "off"] {
        for said in [Ok(SAID.to_string()), Err("broken on purpose".to_string())] {
            for stopped in [true, false] {
                let case = format!("early: {early}, {said:?}, stopped: {stopped}");
                let (at_work, working) = mpsc::channel();
                let (release, hold) = mpsc::channel();
                let held = Held { at_work, hold: Arc::new(Mutex::new(hold)), said: said.clone() };
                let _on = local_speech::use_engine(Arc::new(Holding(Mutex::new(held))));
                let (tx, sent) = mpsc::channel();
                let s = Session::new(Config { stt_early: early.into(), ..config("parakeet:v3") }, Arc::new(Hub::default()), tx);
                s.create(json!({"client": "test/0.1", "modes": ["dry-run"], "mode": "dry-run"})).unwrap();

                // Speech, then a pause; the transcription is at work before the stop.
                let begun = || working.recv_timeout(Duration::from_secs(10)).expect("no transcription began");
                let mut talk = vec![0; 13];
                talk[0] = 2;
                talk.extend(pcm(1.0, 24_000));
                talk.resize(talk.len() + 24_000, 0);
                s.receive_binary(&talk).unwrap();
                if early == "on" {
                    begun();
                }
                s.receive_text(r#"{"type": "input.audio.end", "data": {}}"#).unwrap();
                if early == "off" {
                    begun();
                }
                if stopped {
                    s.stop(true);
                }
                let _ = sent.try_iter().count(); // what came before the transcript
                drop(release);
                let listening = s.lock().transcription.take().expect("a transcription");
                listening.handle.join().unwrap();

                // What it starts, it starts before it ends: nothing to wait for.
                let tasks: Vec<String> = s.lock().tasks.list().into_iter().map(|t| t.title).collect();
                let told: Vec<Out> = sent.try_iter().collect();
                if stopped {
                    if !tasks.is_empty() || !told.is_empty() || s.lock().job.is_some() {
                        wrong.push(format!("{case}: {tasks:?}, {told:?}"));
                    }
                } else if said.is_ok() {
                    assert_eq!(tasks, [SAID], "{case}");
                } else {
                    assert!(told.iter().any(|o| matches!(o, Out::Text(t) if t.contains("broken on purpose"))), "{case}: {told:?}");
                }
                s.close();
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn switching_between_online_and_on_device_speech_loads_only_for_on_device_requests() {
    let engine = Counting::new();
    let _on = local_speech::use_engine(engine.clone());
    // The brain is started again with each setting, as the app does when the
    // user picks another speech model.
    let (cfg, _mock) = online(transcript(SAID));
    let mut r = Raw::connect(brain(cfg.clone()));
    r.talk(2.0);
    r.task();
    assert_eq!(engine.loads(), 0, "online first: nothing loads");

    let mut r = Raw::connect(brain(Config { stt: "parakeet:v3".into(), ..cfg.clone() }));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(engine.loads(), 0, "on-device selected: not loaded until it is asked for");
    r.talk(2.0);
    r.task();
    assert_eq!((engine.loads(), engine.heard()), (1, 1));

    let mut r = Raw::connect(brain(cfg));
    r.talk(2.0);
    r.task();
    assert_eq!((engine.loads(), engine.heard()), (1, 1), "back to online: the model in memory is not used or loaded again");
}
