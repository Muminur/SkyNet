//! The command line of `skynet-brain`: `--version` and `--help`, `doctor` (the
//! voice the SkyNet app saved, and the on-device model it suggests), `run`
//! without a client, `models` of a server running on this computer, and
//! `mcp setup`, which prints, reads no settings and changes nothing.
//! The brain runs as a child process with a temporary home (and a temporary
//! %APPDATA%: the app's settings read here are made up); every server it
//! asks is a loopback mock or a port nothing listens on.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::{Reply, serve};
use serde_json::{Value, json};

fn home() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("skynet-cli-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    home
}

/// What the brain would read from its environment but a test never sets.
const NOT_FROM_THE_ENVIRONMENT: &[&str] = &[
    "SKYNET_STT", "SKYNET_PROVIDER", "SKYNET_DECIDER", "SKYNET_CLIENT", "SKYNET_DATA_DIR", "SKYNET_PORT",
    "SKYNET_MCP_TOKEN", "SKYNET_ALLOW_CLEARTEXT_BASE_URL", "SKYNET_OLLAMA_BASE_URL", "SKYNET_LMSTUDIO_BASE_URL",
    "SKYNET_VLLM_BASE_URL", "SKYNET_OPENAI_COMPATIBLE_BASE_URL", "SKYNET_OPENROUTER_BASE_URL",
    "SKYNET_VERCEL_BASE_URL", "OPENAI_API_KEY", "OPENROUTER_API_KEY", "ANTHROPIC_API_KEY", "CLAUDE_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "DEEPSEEK_API_KEY", "GROQ_API_KEY", "MISTRAL_API_KEY", "AI_GATEWAY_API_KEY",
    "OPENAI_COMPATIBLE_API_KEY", "DEEPGRAM_API_KEY", "TYPESAFE_API_KEY", "DASHSCOPE_API_KEY", "SKYNET_DEXTER_KEY",
];

fn brain(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    c.env("USERPROFILE", home)
        .env("HOME", home)
        .env("APPDATA", home.join("AppData").join("Roaming"))
        .env("LOCALAPPDATA", home.join("AppData").join("Local"))
        .stdin(Stdio::null());
    for name in NOT_FROM_THE_ENVIRONMENT {
        c.env_remove(name);
    }
    c
}

/// (exit code, stdout, stderr)
fn run(mut c: Command) -> (Option<i32>, String, String) {
    let o = c.output().unwrap();
    (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

fn args(home: &Path, a: &[&str]) -> (Option<i32>, String, String) {
    let mut c = brain(home);
    c.args(a);
    run(c)
}

// ------------------------------------------------------------ --version and --help

#[test]
fn version_prints_the_workspace_version_and_exits() {
    let home = home();
    let want = format!("skynet-brain {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        assert_eq!(args(&home, &[flag]), (Some(0), want.clone(), String::new()), "{flag}");
    }
    // A config that cannot be read does not keep it from answering.
    let (code, out, _) = args(&home, &["--config", "no-such-file.toml", "--version"]);
    assert_eq!((code, out), (Some(0), want));
    let _ = std::fs::remove_dir_all(home);
}

const SUBCOMMANDS: [&str; 8] = ["models", "speech-model", "mcp", "doctor", "notes", "replay", "bench", "run"];

#[test]
fn help_lists_every_subcommand_and_the_version_flag() {
    let home = home();
    let (code, out, err) = args(&home, &["--help"]);
    assert_eq!((code, err.as_str()), (Some(0), ""));
    for sub in SUBCOMMANDS {
        assert!(out.contains(&format!("skynet-brain {sub} ")) || out.contains(&format!("skynet-brain {sub}\n")), "{sub}: {out}");
    }
    assert!(out.contains("speech-model install|status|remove"), "{out}");
    assert!(out.contains("--version"), "{out}");
    assert_eq!(args(&home, &["-h"]).1, out, "-h says the same");
    // A subcommand's own --help is its usage, not a run of it.
    let (code, doctor_help, _) = args(&home, &["doctor", "--help"]);
    assert_eq!(code, Some(0));
    assert!(doctor_help.contains("skynet-brain doctor"), "{doctor_help}");
    assert!(!doctor_help.contains("Provider keys"), "it did not run doctor: {doctor_help}");
    let _ = std::fs::remove_dir_all(home);
}

// ------------------------------------------------------------ doctor

/// The SkyNet app's settings file (`%APPDATA%\SkyNet\settings.json`) in a temporary home.
fn app_settings(home: &Path, text: &str) -> PathBuf {
    let dir = home.join("AppData").join("Roaming").join("SkyNet");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    std::fs::write(&path, text).unwrap();
    path
}

fn doctor(home: &Path) -> String {
    let (code, out, err) = args(home, &["doctor"]);
    assert_eq!(code, Some(0), "{out}{err}");
    out
}

fn line_starting<'a>(text: &'a str, start: &str) -> &'a str {
    text.lines().find(|l| l.starts_with(start)).unwrap_or_else(|| panic!("no line starts with {start:?}: {text}"))
}

/// The key is named by its variable, whether it is there or not, and never shown.
#[test]
fn doctor_names_a_mistral_key_and_never_shows_it() {
    let home = home();
    assert!(line_starting(&doctor(&home), "  mistral ").ends_with("missing (MISTRAL_API_KEY)"));
    let key = "k3yF".repeat(8);
    let out = brain(&home).args(["doctor", "--provider", "mistral:mistral-small-latest"]).env("MISTRAL_API_KEY", &key).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(line_starting(&text, "  mistral ").ends_with("found in $MISTRAL_API_KEY"), "{text}");
    assert!(!text.contains(&key), "{text}");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn doctor_shows_the_voice_the_app_saved_and_changes_nothing() {
    let home = home();
    // A byte order mark in front, as Windows tools write it.
    let path = app_settings(&home, "\u{feff}{\"provider\": \"fake:demo\", \"stt\": \"parakeet:v3\", \"mode\": \"dry-run\"}");
    let before = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
    let text = doctor(&home);
    let voice = line_starting(&text, "Voice (speech-to-text):");
    assert!(voice.starts_with("Voice (speech-to-text): parakeet:v3, audio stays on this device: "), "{voice}");
    assert!(voice.ends_with(" (as saved in the SkyNet app)"), "{voice}");
    assert!(line_starting(&text, "Configured:").ends_with(" stt=parakeet:v3"), "{text}");
    let after = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
    assert_eq!(before, after, "doctor only reads the app's settings");
    assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "and leaves nothing beside them");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn doctor_says_when_the_app_has_its_voice_off() {
    let home = home();
    app_settings(&home, r#"{"stt": ""}"#);
    let text = doctor(&home);
    let voice = line_starting(&text, "Voice (speech-to-text):");
    assert_eq!(voice, "Voice (speech-to-text): off: the SkyNet app is set to None (Settings > Speech to text)");
    assert!(!text.contains("To fix"), "nothing to fix for a voice that is off: {text}");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn doctor_does_not_guess_a_voice_it_cannot_read() {
    for (settings, why) in [
        ("{ not json", "is not valid JSON"),
        (r#"{"provider": "fake:demo"}"#, "does not say which voice the app uses"),
        (r#"{"stt": 7}"#, "does not say which voice the app uses"),
    ] {
        let home = home();
        let path = app_settings(&home, settings);
        let text = doctor(&home);
        // The brain's own setting is what is checked, and it is said not to be the app's.
        let voice = line_starting(&text, "Voice (speech-to-text):");
        assert!(voice.starts_with("Voice (speech-to-text): openai:gpt-4o-mini-transcribe, audio is sent to"), "{voice}");
        assert!(!voice.contains("as saved in the SkyNet app"), "{voice}");
        let note = line_starting(&text, "  The SkyNet app's voice is not known");
        assert!(note.contains(&path.display().to_string()) && note.contains(why), "{settings}: {note}");
        assert!(note.ends_with("the app may use another."), "{note}");
        let _ = std::fs::remove_dir_all(home);
    }
}

#[test]
fn doctor_is_as_before_when_the_app_has_no_settings() {
    let home = home();
    let text = doctor(&home);
    let voice = line_starting(&text, "Voice (speech-to-text):");
    assert!(voice.starts_with("Voice (speech-to-text): openai:gpt-4o-mini-transcribe, audio is sent to"), "{voice}");
    assert!(!text.contains("as saved in the SkyNet app") && !text.contains("voice is not known"), "{text}");
    assert!(!home.join("AppData").join("Roaming").join("SkyNet").exists(), "it creates nothing there");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn doctor_suggests_the_on_device_model_the_installer_brings() {
    let home = home();
    // Online voice, no key: the fix offers the on-device model, not a Whisper server of one's own.
    for settings in [None, Some(r#"{"stt": "openai:gpt-4o-mini-transcribe"}"#)] {
        if let Some(s) = settings {
            app_settings(&home, s);
        }
        let text = doctor(&home);
        let fix = text.lines().find(|l| l.contains("Voice uses")).unwrap_or_else(|| panic!("no voice fix: {text}"));
        assert!(fix.contains("OPENAI_API_KEY"), "{fix}");
        assert!(fix.contains("skynet-brain speech-model install parakeet:v3"), "{fix}");
        assert!(fix.contains("SKYNET_STT=parakeet:v3"), "{fix}");
        assert!(fix.contains("On this PC (Parakeet)"), "the app's own name for it: {fix}");
        assert!(!fix.contains("whisper-local") && !fix.contains("Whisper server"), "{fix}");
    }
    // Someone who chose a Whisper server of their own and has none running is offered the model too.
    app_settings(&home, r#"{"stt": "whisper-local"}"#);
    let mut c = brain(&home);
    // A port nothing listens on.
    c.arg("doctor").env("SKYNET_WHISPER_LOCAL_BASE_URL", format!("http://127.0.0.1:{}/v1", CLOSED_PORT));
    let (code, text, _) = run(c);
    assert_eq!(code, Some(0));
    let fix = text.lines().find(|l| l.contains("no local Whisper server answers")).unwrap_or_else(|| panic!("{text}"));
    assert!(fix.contains("skynet-brain speech-model install parakeet:v3"), "{fix}");
    let _ = std::fs::remove_dir_all(home);
}

/// `doctor` with the Live mode settings in `envs`, the app's voice on this computer.
fn doctor_live(envs: &[(&str, &str)], stt: &str) -> String {
    let home = home();
    app_settings(&home, &format!(r#"{{"stt": "{stt}"}}"#));
    let mut c = brain(&home);
    c.arg("doctor");
    for v in ["SKYNET_LIVE_PROVIDER", "SKYNET_ALLOW_GEMINI_LIVE", "SKYNET_ALLOW_OPENAI_LIVE"] {
        c.env_remove(v);
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    let (code, text, err) = run(c);
    assert_eq!(code, Some(0), "{text}{err}");
    let _ = std::fs::remove_dir_all(home);
    text
}

#[test]
fn doctor_tells_the_live_providers_key_and_its_own_consent() {
    let openai = [("SKYNET_LIVE_PROVIDER", "openai-realtime:gpt-realtime-2.1"), ("OPENAI_API_KEY", "sk-test-doctor-0123456789")];
    // Gemini's consent is not OpenAI's.
    let text = doctor_live(&[openai[0], openai[1], ("SKYNET_ALLOW_GEMINI_LIVE", "1")], "parakeet:v3");
    assert!(!text.contains("sk-test-doctor-0123456789"), "{text}");
    assert_eq!(
        line_starting(&text, "Live mode:"),
        "Live mode: openai-realtime:gpt-realtime-2.1 (OpenAI Realtime): key found in $OPENAI_API_KEY"
    );
    assert_eq!(
        line_starting(&text, "  With speech on this computer:"),
        "  With speech on this computer: OpenAI Realtime is not allowed, so Live will not start. Allow it in \
         Settings > Voice > Allow OpenAI Realtime with local push-to-talk (SKYNET_ALLOW_OPENAI_LIVE=1)."
    );
    let text = doctor_live(&[openai[0], openai[1], ("SKYNET_ALLOW_OPENAI_LIVE", "1")], "parakeet:v3");
    assert_eq!(
        line_starting(&text, "  With speech on this computer:"),
        "  With speech on this computer: OpenAI Realtime is allowed (SKYNET_ALLOW_OPENAI_LIVE=1)"
    );
    // The default, Gemini Live, without its key.
    let text = doctor_live(&[("SKYNET_ALLOW_GEMINI_LIVE", "1")], "parakeet:v3");
    assert_eq!(
        line_starting(&text, "Live mode:"),
        "Live mode: gemini-live:gemini-4-live (Gemini Live): key missing (GEMINI_API_KEY), Live will not start"
    );
    assert_eq!(
        line_starting(&text, "  With speech on this computer:"),
        "  With speech on this computer: Gemini Live is allowed (SKYNET_ALLOW_GEMINI_LIVE=1)"
    );
    // Voice in the cloud: no consent to tell.
    let text = doctor_live(&openai, "openai:gpt-4o-mini-transcribe");
    assert!(!text.contains("With speech on this computer"), "{text}");
}

// ------------------------------------------------------------ run

#[test]
fn run_without_a_client_says_what_an_installed_copy_can_do() {
    if std::env::var_os("SKYNET_CLIENT").is_some() {
        return;
    }
    let args = skynet_brain::cli::RunArgs {
        text: "open the Downloads folder".into(),
        live: false,
        yes_live: false,
        private: None,
        client: None,
        seconds: None,
    };
    let mut out = vec![];
    let code = skynet_brain::cli::run(skynet_brain::Config::default(), args, &mut "".as_bytes(), &mut out);
    let said = String::from_utf8(out).unwrap();
    assert_eq!(code, 2);
    assert_eq!(
        said.trim(),
        "no client found: `skynet-brain run` needs the developer client skynet-windows.exe (built from clients/windows; \
         the installer does not include it). To give SkyNet a task, use the SkyNet app. To use a client of your own, \
         pass --client PATH (or set SKYNET_CLIENT)."
    );
}

#[test]
fn a_live_run_without_an_app_is_refused_before_anything_is_asked() {
    let args = skynet_brain::cli::RunArgs {
        text: "open the Downloads folder".into(),
        live: true,
        yes_live: false,
        private: None,
        client: None,
        seconds: None,
    };
    let cfg = skynet_brain::Config { provider: "openai:gpt-test".into(), ..Default::default() };
    let mut out = vec![];
    let code = skynet_brain::cli::run(cfg, args, &mut "live\n".as_bytes(), &mut out);
    let said = String::from_utf8(out).unwrap();
    assert_eq!((code, said.trim()), (2, "--live is Background mode, which needs one app: add --private APP"));
}

// ------------------------------------------------------------ models

fn json_reply(status: u16, body: &str) -> Reply {
    Reply { status, content_type: "application/json", body: body.into(), chunk: 4096 }
}

/// A loopback port nothing is listening on, and nothing comes to: one that was
/// free a moment ago may be another test's server by now, but no system hands
/// out one this low.
const CLOSED_PORT: u16 = 1;

fn models(home: &Path, vendor: &str, base_url_var: &str, base: &str, extra: &[&str]) -> (Option<i32>, String, String) {
    let mut c = brain(home);
    c.arg("models").arg(vendor).args(extra).env(base_url_var, base);
    run(c)
}

const TAGS: &str = r#"{"models": [
    {"name": "llama3.2:latest", "model": "llama3.2:latest", "size": 2019393189,
     "details": {"family": "llama", "parameter_size": "3.2B", "quantization_level": "Q4_K_M"}},
    {"name": "qwen2.5vl:7b", "model": "qwen2.5vl:7b", "size": 5969245856,
     "details": {"family": "qwen25vl", "parameter_size": "8.3B", "quantization_level": "Q4_K_M"}}]}"#;

#[test]
fn models_of_ollama_come_from_its_own_list() {
    let home = home();
    let m = serve(vec![json_reply(200, TAGS)]);
    // The configured address is the OpenAI-compatible one (/v1); the list is Ollama's own.
    let (code, out, err) = models(&home, "ollama", "SKYNET_OLLAMA_BASE_URL", &format!("{}/v1", m.base), &[]);
    assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            format!("ollama models (running at {}, 2 installed)", m.base).as_str(),
            "ollama:llama3.2:latest  3.2B Q4_K_M, 2.0 GB",
            "ollama:qwen2.5vl:7b  8.3B Q4_K_M, 6.0 GB",
        ]
    );
    let seen = m.requests.lock().unwrap().clone();
    assert_eq!(seen.iter().map(|r| (r.method.as_str(), r.path.as_str())).collect::<Vec<_>>(), [("GET", "/api/tags")]);

    let (code, out, _) = models(&home, "ollama", "SKYNET_OLLAMA_BASE_URL", &format!("{}/v1", m.base), &["--json"]);
    assert_eq!(code, Some(0));
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["vendor"].as_str(), v["running"].as_bool()), (Some("ollama"), Some(true)), "{v}");
    assert_eq!(v["models"][0], json!({"id": "llama3.2:latest", "name": "llama3.2:latest", "detail": "3.2B Q4_K_M, 2.0 GB"}));
    assert_eq!(v["models"].as_array().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn models_of_an_openai_compatible_server_come_from_its_models_list() {
    let body = r#"{"object": "list", "data": [{"id": "qwen2.5-vl-7b-instruct", "object": "model"}, {"id": "llama-3.1-8b"}]}"#;
    for (vendor, var) in [
        ("lmstudio", "SKYNET_LMSTUDIO_BASE_URL"),
        ("vllm", "SKYNET_VLLM_BASE_URL"),
        ("openai-compatible", "SKYNET_OPENAI_COMPATIBLE_BASE_URL"),
    ] {
        let home = home();
        let m = serve(vec![json_reply(200, body)]);
        let base = format!("{}/v1", m.base);
        let (code, out, err) = models(&home, vendor, var, &base, &[]);
        assert_eq!((code, err.as_str()), (Some(0), ""), "{vendor}: {out}");
        assert_eq!(
            out.lines().collect::<Vec<_>>(),
            [
                format!("{vendor} models (running at {base}, 2 served)").as_str(),
                format!("{vendor}:qwen2.5-vl-7b-instruct").as_str(),
                format!("{vendor}:llama-3.1-8b").as_str(),
            ],
            "{vendor}"
        );
        let seen = m.requests.lock().unwrap().clone();
        assert_eq!(seen.iter().map(|r| (r.method.as_str(), r.path.as_str())).collect::<Vec<_>>(), [("GET", "/v1/models")]);
        assert_eq!(seen[0].header("authorization"), None, "{vendor}: no key was set, none is sent");
        let _ = std::fs::remove_dir_all(home);
    }
}

#[test]
fn an_openai_compatible_server_that_wants_its_key_gets_it() {
    let home = home();
    let m = serve(vec![json_reply(200, r#"{"data": [{"id": "m1"}]}"#)]);
    let mut c = brain(&home);
    c.args(["models", "openai-compatible"])
        .env("SKYNET_OPENAI_COMPATIBLE_BASE_URL", format!("{}/v1", m.base))
        .env("OPENAI_COMPATIBLE_API_KEY", "sk-local-test");
    let (code, out, _) = run(c);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(m.requests.lock().unwrap()[0].header("authorization"), Some("Bearer sk-local-test"));
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_server_that_is_not_running_is_said_to_be_not_running() {
    for (vendor, var, name) in [
        ("ollama", "SKYNET_OLLAMA_BASE_URL", "Ollama"),
        ("lmstudio", "SKYNET_LMSTUDIO_BASE_URL", "LM Studio"),
        ("vllm", "SKYNET_VLLM_BASE_URL", "vLLM"),
        ("openai-compatible", "SKYNET_OPENAI_COMPATIBLE_BASE_URL", "The OpenAI-compatible server"),
    ] {
        let home = home();
        let base = format!("http://127.0.0.1:{}/v1", CLOSED_PORT);
        let (code, out, err) = models(&home, vendor, var, &base, &[]);
        assert_eq!(code, Some(1), "{vendor}: {out}{err}");
        let said = format!("{out}{err}");
        assert!(said.contains(&format!("{name} is not running")), "{vendor}: {said}");
        assert!(said.contains(base.trim_end_matches("/v1")), "it says where it looked: {said}");
        assert!(!said.contains("no public catalog"), "{said}");
        // In JSON too, for a program reading it.
        let (code, out, _) = models(&home, vendor, var, &base, &["--json"]);
        assert_eq!(code, Some(1));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!((v["running"].as_bool(), v["models"].as_array().map(Vec::len)), (Some(false), Some(0)), "{v}");
        assert!(v["error"].as_str().unwrap().contains("is not running"), "{v}");
        let _ = std::fs::remove_dir_all(home);
    }
}

#[test]
fn something_that_answers_but_is_not_that_server_is_said_so() {
    let home = home();
    let m = serve(vec![json_reply(404, r#"{"error": "not found"}"#)]);
    let (code, out, err) = models(&home, "ollama", "SKYNET_OLLAMA_BASE_URL", &format!("{}/v1", m.base), &[]);
    assert_eq!(code, Some(1), "{out}{err}");
    let said = format!("{out}{err}");
    assert!(said.contains("answered HTTP 404") && said.contains("/api/tags"), "{said}");
    assert!(!said.contains("is not running"), "{said}");

    let m = serve(vec![json_reply(200, "<html>hello</html>")]);
    let (code, out, err) = models(&home, "vllm", "SKYNET_VLLM_BASE_URL", &format!("{}/v1", m.base), &[]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(format!("{out}{err}").contains("did not answer with a model list"), "{out}{err}");

    // A server with nothing loaded is running, and says so.
    let m = serve(vec![json_reply(200, r#"{"models": []}"#)]);
    let (code, out, _) = models(&home, "ollama", "SKYNET_OLLAMA_BASE_URL", &format!("{}/v1", m.base), &[]);
    assert_eq!(code, Some(0));
    assert_eq!(
        out.trim(),
        format!("Ollama is running at {} but has no models yet. Pull one (ollama pull <model>), then run this again.", m.base)
    );
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn models_never_asks_a_server_on_another_computer_over_plain_http() {
    let home = home();
    let (code, out, err) = models(&home, "openai-compatible", "SKYNET_OPENAI_COMPATIBLE_BASE_URL", "http://models.example.com/v1", &[]);
    assert_eq!(code, Some(2), "{out}{err}");
    assert!(err.contains("cleartext http://") && err.contains("models.example.com"), "{err}");
    assert!(out.is_empty(), "{out}");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn the_public_catalogs_and_unknown_vendors_are_as_they_were() {
    let home = home();
    // No catalog cached and nobody to fetch it from.
    let (code, _, err) = models(&home, "openrouter", "SKYNET_OPENROUTER_BASE_URL", &format!("http://127.0.0.1:{}/v1", CLOSED_PORT), &[]);
    assert_eq!(code, Some(2));
    assert!(err.contains("could not fetch the openrouter catalog"), "{err}");
    let (code, out, err) = args(&home, &["models", "nosuchvendor"]);
    assert_eq!(code, Some(2), "{out}{err}");
    assert!(
        err.contains("no model list for \"nosuchvendor\"; pick one of: openrouter, vercel, ollama, lmstudio, vllm, openai-compatible"),
        "{err}"
    );
    let (code, out, err) = args(&home, &["models"]);
    assert_eq!(code, Some(2), "{out}");
    assert!(err.starts_with("usage: skynet-brain"), "{err}");
    let _ = std::fs::remove_dir_all(home);
}

// ------------------------------------------------------------ mcp setup

/// `mcp setup` in a home and a working folder that are both empty, with every
/// place an agent keeps its settings pointed into that home.
fn setup(home: &Path, work: &Path, a: &[&str]) -> (Option<i32>, String, String) {
    let mut c = brain(home);
    c.args(["mcp", "setup"]).args(a).current_dir(work);
    for (name, folder) in [("XDG_CONFIG_HOME", ".config"), ("CODEX_HOME", ".codex"), ("CLAUDE_CONFIG_DIR", ".claude")] {
        c.env(name, home.join(folder));
    }
    run(c)
}

#[test]
fn mcp_setup_changes_no_file() {
    let (home, work) = (home(), home());
    let me = std::fs::canonicalize(env!("CARGO_BIN_EXE_skynet-brain")).unwrap();
    let same_file = |told: &Value| std::fs::canonicalize(told.as_str().unwrap()).ok() == Some(me.clone());

    // For a person: every agent, with the place of this very program.
    let (code, text, err) = setup(&home, &work, &[]);
    assert_eq!((code, err.as_str()), (Some(0), ""), "{text}");
    for agent in ["claude-code", "codex", "muse-code", "cursor"] {
        assert!(text.contains(&format!("(skynet-brain mcp setup {agent})")), "{agent}: {text}");
    }
    assert!(text.contains("claude mcp add --scope user skynet -- "), "{text}");
    assert!(text.contains("[mcp_servers.skynet]") && text.contains("\"mcpServers\""), "{text}");

    // For a program: the same, and each file's text names this program.
    let (code, out, err) = setup(&home, &work, &["--json"]);
    assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    let all: Value = serde_json::from_str(&out).unwrap();
    let list = all.as_array().unwrap();
    assert_eq!(list.len(), 4, "{all}");
    let muse: Value = serde_json::from_str(list[2]["snippet"].as_str().unwrap()).unwrap();
    assert!(same_file(&muse["mcp_servers"]["skynet"]["command"]), "{muse}");
    let cursor: Value = serde_json::from_str(list[3]["snippet"].as_str().unwrap()).unwrap();
    assert!(same_file(&cursor["mcpServers"]["skynet"]["command"]), "{cursor}");
    for told in list {
        let mut keys: Vec<&str> = told.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["agent", "command", "command_note", "file", "snippet"], "{told}");
    }

    // One agent, an agent it does not know, and its usage.
    for agent in ["claude-code", "codex", "muse-code", "cursor"] {
        let (code, one, _) = setup(&home, &work, &[agent]);
        assert_eq!(code, Some(0), "{agent}");
        assert!(one.contains(&format!("(skynet-brain mcp setup {agent})")), "{one}");
        assert_eq!(one.matches("(skynet-brain mcp setup ").count(), 1, "{agent} alone:\n{one}");
        for line in one.lines() {
            assert!(text.lines().any(|l| l == line), "{agent} alone is its part of the whole: {line}");
        }
        let (code, one, _) = setup(&home, &work, &[agent, "--json"]);
        assert_eq!(code, Some(0), "{agent}");
        let one: Value = serde_json::from_str(&one).unwrap();
        assert_eq!(one.as_array().map(Vec::len), Some(1), "{one}");
        assert_eq!(one[0]["agent"], json!(agent));
    }
    let (code, out, err) = setup(&home, &work, &["copilot"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert_eq!(err.trim(), "no setup for \"copilot\"; pick one of: claude-code, codex, muse-code, cursor");
    let (code, out, _) = setup(&home, &work, &["--help"]);
    assert_eq!(
        (code, out.trim()),
        (Some(0), "usage: skynet-brain mcp setup [claude-code|codex|muse-code|cursor] [--json]")
    );
    let (_, help, _) = args(&home, &["--help"]);
    assert!(help.contains("skynet-brain mcp setup [claude-code|codex|muse-code|cursor] [--json]"), "{help}");

    // Nothing was written: not where the agents keep their settings, not where it ran.
    for (name, folder) in [("the home folder", &home), ("the working folder", &work)] {
        let left: Vec<PathBuf> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
        assert!(left.is_empty(), "{name} is no longer empty: {left:?}");
    }
    let _ = std::fs::remove_dir_all(home);
    let _ = std::fs::remove_dir_all(work);
}

/// `mcp setup` needs no setting, so none is read: one that is wrong does not
/// keep a person, or the app's Settings, from an answer.
#[test]
fn mcp_setup_answers_whatever_the_settings_are() {
    let (home, work) = (home(), home());
    let user = home.join(".config").join("skynet").join("config.toml");
    let local = work.join("skynet.toml");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(&user, "x = [").unwrap();
    std::fs::write(&local, "provider = ").unwrap();
    let with = |a: &[&str]| {
        let mut c = brain(&home);
        c.args(a).current_dir(&work).env("SKYNET_RING_SIZE", "0");
        run(c)
    };
    let (code, _, err) = with(&["notes", "list"]);
    assert_eq!(code, Some(2), "these settings stop a command that reads them: {err}");

    let (code, out, err) = with(&["mcp", "setup", "--json"]);
    assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    let all: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(all.as_array().map(Vec::len), Some(4), "{all}");
    let (code, out, err) = with(&["mcp", "setup", "codex"]);
    assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    assert!(out.contains("[mcp_servers.skynet]"), "{out}");

    // Both folders hold what they held.
    let names = |dir: &Path| -> Vec<_> { std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect() };
    assert_eq!((names(&home), names(&home.join(".config"))), (vec![".config".into()], vec!["skynet".into()]));
    assert_eq!((names(user.parent().unwrap()), names(&work)), (vec!["config.toml".into()], vec!["skynet.toml".into()]));
    assert_eq!(std::fs::read_to_string(&user).unwrap(), "x = [");
    assert_eq!(std::fs::read_to_string(&local).unwrap(), "provider = ");
    let _ = std::fs::remove_dir_all(home);
    let _ = std::fs::remove_dir_all(work);
}

/// The line that adds SkyNet to `agent` (`claude` or `codex`), as a person sees it.
#[cfg(windows)]
fn command_line(text: &str, agent: &str) -> String {
    let start = format!("{agent} mcp add ");
    text.lines().map(str::trim).find(|l| l.starts_with(&start)).unwrap_or_else(|| panic!("{agent}: {text}")).to_string()
}

/// What a `claude.cmd` gets when Windows PowerShell runs each printed line:
/// PowerShell reads the line, and then cmd reads it again. The batch file
/// stands in for the one npm makes, which hands `%*` on to a program.
#[cfg(windows)]
#[test]
fn a_path_without_a_warning_reaches_a_batch_file_whole() {
    let dir = home();
    std::fs::write(dir.join("claude.cmd"), "@echo %*\r\n").unwrap();
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let told = |path: &str| {
        let one: Value = serde_json::from_str(&skynet_brain::cli::mcp_setup_json(Some("claude-code"), Path::new(path)).unwrap()).unwrap();
        one[0]["command_note"].is_string()
    };
    let arrives = |path: &str| {
        let text = skynet_brain::cli::mcp_setup(Some("claude-code"), Path::new(path)).unwrap();
        let done = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", "Invoke-Expression $env:SKYNET_TEST_LINE"])
            .env("SKYNET_TEST_LINE", command_line(&text, "claude"))
            // No real `claude` can be found.
            .env("PATH", std::env::join_paths([&dir, &system]).unwrap())
            .current_dir(&dir)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let got = String::from_utf8_lossy(&done.stdout).trim().replace('"', "");
        assert!(got.starts_with("mcp add --scope user skynet -- "), "{path}: {got}{}", String::from_utf8_lossy(&done.stderr));
        got == format!("mcp add --scope user skynet -- {path} mcp")
    };
    // Every other sign of ASCII that a Windows name may hold, without a space and with one.
    for path in [
        r"C:\Users\ana\AppData\Local\Programs\SkyNet\skynet-brain.exe",
        r"C:\Users\a;b,c=d(e)f'g{h}i@j#k~l+m[n]o-p_q$r`s\skynet-brain.exe",
        r"C:\Users\a ;b,c=d(e)f'g{h}i@j#k~l+m[n]o-p_q$r`s\skynet-brain.exe",
    ] {
        assert!(!told(path), "{path}");
        assert!(arrives(path), "{path}");
    }
    // Two that do no harm here and do not arrive: the warning is about a real thing.
    for path in [r"C:\Users\a^b\skynet-brain.exe", r"C:\Users\%OS%\skynet-brain.exe", r"C:\Users\a %OS%\skynet-brain.exe"] {
        assert!(!arrives(path), "{path}");
        assert!(told(path), "{path}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// One line as Windows PowerShell's own parser read it.
#[cfg(windows)]
struct Parsed {
    /// Parse errors.
    errors: usize,
    /// Commands in the line.
    commands: usize,
    /// Each word of the first command: its kind and its text. Kind `s` is a
    /// constant word, in which PowerShell expands nothing.
    words: Vec<(char, String)>,
}

/// What Windows PowerShell's own parser makes of each line. The lines are
/// parsed as data and never run.
#[cfg(windows)]
fn powershell_words(lines: &[String]) -> Vec<Parsed> {
    let dir = home();
    let file = dir.join("lines.txt");
    std::fs::write(&file, lines.join("\n")).unwrap();
    // One argument of powershell.exe: no double quote in it. Its answer is
    // digits only (UTF-16 numbers), whatever the console's code page is.
    let script = r#"
$ErrorActionPreference = 'Stop'
foreach ($line in [System.IO.File]::ReadAllLines($env:SKYNET_TEST_LINES, [System.Text.Encoding]::UTF8)) {
    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput($line, [ref]$tokens, [ref]$errors)
    $commands = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] }, $true))
    $words = foreach ($element in $commands[0].CommandElements) {
        if ($element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
            $kind = 's'
            $text = $element.Value
        } else {
            $kind = 'o'
            $text = $element.Extent.Text
        }
        $kind + (([int[]]$text.ToCharArray()) -join ',')
    }
    [Console]::Out.WriteLine(('' + @($errors).Count + ' ' + $commands.Count + ' ' + ($words -join ' ')))
}
"#;
    let done = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("SKYNET_TEST_LINES", &file)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (out, err) = (String::from_utf8_lossy(&done.stdout).into_owned(), String::from_utf8_lossy(&done.stderr).into_owned());
    assert!(done.status.success(), "{out}{err}");
    let _ = std::fs::remove_dir_all(dir);
    let read: Vec<_> = out
        .lines()
        .map(|row| {
            let mut parts = row.split(' ');
            let mut count = || parts.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or_else(|| panic!("{row}"));
            let (errors, commands) = (count(), count());
            let words = parts
                .filter(|w| !w.is_empty())
                .map(|w| {
                    let units: Vec<u16> = w[1..].split(',').filter(|n| !n.is_empty()).map(|n| n.parse().unwrap()).collect();
                    (w.chars().next().unwrap(), String::from_utf16(&units).unwrap())
                })
                .collect();
            Parsed { errors, commands, words }
        })
        .collect();
    assert_eq!(read.len(), lines.len(), "{out}{err}");
    read
}

/// The command lines `mcp setup` prints on Windows are for PowerShell: it
/// must take this program's path as one word and change nothing in it,
/// whatever the folder is called.
#[cfg(windows)]
#[test]
fn powershell_takes_the_printed_path_as_one_word() {
    let paths = [
        r"C:\Users\ana\AppData\Local\Programs\SkyNet\skynet-brain.exe",
        r"C:\Program Files\Sky Net\skynet-brain.exe",
        r"C:\Users\a\O'Brien\it's here\skynet-brain.exe",
        r"C:\Users\a$b\$env:TEMP\$(whoami)\skynet-brain.exe",
        r"C:\Users\a\back`tick\`n`0\skynet-brain.exe",
        "C:\\Users\\a\\J\u{fc}rgen \u{201c}J\u{201d} \u{201e}x \u{2018}y\u{2019}\\skynet-brain.exe",
        r"C:\Users\a;b&c(d)e,f{g}@h#i %TEMP% ^ !\skynet-brain.exe",
        r"\\server\share\Sky Net\skynet-brain.exe",
        r"C:\Users\R&D\AppData\Local\Programs\SkyNet\skynet-brain.exe",
        r"C:\Users\%OS%\skynet-brain.exe",
    ];
    let agents: [(&str, &[&str]); 2] =
        [("claude-code", &["claude", "mcp", "add", "--scope", "user", "skynet", "--"]), ("codex", &["codex", "mcp", "add", "skynet", "--"])];
    let (mut lines, mut wanted) = (vec![], vec![]);
    for path in paths {
        for (agent, before) in agents {
            lines.push(command_line(&skynet_brain::cli::mcp_setup(Some(agent), Path::new(path)).unwrap(), before[0]));
            let mut words: Vec<String> = before.iter().map(|w| w.to_string()).collect();
            words.extend([path.to_string(), "mcp".to_string()]);
            wanted.push(words);
        }
    }
    // The line the real program prints for its own place, too.
    let (home, work) = (home(), home());
    let (code, out, _) = setup(&home, &work, &["claude-code", "--json"]);
    assert_eq!(code, Some(0));
    let told: Value = serde_json::from_str(&out).unwrap();
    lines.push(told[0]["command"].as_str().unwrap().to_string());

    let read = powershell_words(&lines);
    for ((line, want), got) in lines.iter().zip(&wanted).zip(&read) {
        assert_eq!((got.errors, got.commands), (0, 1), "{line}");
        assert_eq!(&got.words.iter().map(|(_, text)| text.clone()).collect::<Vec<_>>(), want, "{line}");
        assert_eq!(got.words[want.len() - 2].0, 's', "PowerShell would expand something in the path: {line}");
    }
    let own = read.last().unwrap();
    assert_eq!((own.errors, own.commands, own.words.len()), (0, 1, 9), "{:?}", own.words);
    let me = std::fs::canonicalize(env!("CARGO_BIN_EXE_skynet-brain")).unwrap();
    assert_eq!(std::fs::canonicalize(&own.words[7].1).ok(), Some(me), "{:?}", own.words);
    let _ = std::fs::remove_dir_all(home);
    let _ = std::fs::remove_dir_all(work);
}
