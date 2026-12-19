//! A key never reaches app.log: a fake Groq key goes through every path that
//! logs near a key (Test key with each kind of answer, a refused save, the
//! brain's environment and its launch description) and app.log, written in
//! a temporary %LOCALAPPDATA%, never holds it. The brain's own log and run
//! logs are checked by the brain's `tests/groq_e2e.rs`. Fake keys and an
//! in-memory key store only: Credential Manager is never touched.

use std::cell::RefCell;

use skynet_app::providers::{self, NetFail, Probe, Statuses};
use skynet_app::secrets::MemoryStore;
use skynet_app::{Settings, applog, brain_env, supervisor};

struct FakeProbe(RefCell<Vec<Result<u16, NetFail>>>);

impl Probe for FakeProbe {
    fn status(&self, _url: &str, _headers: &[(&'static str, String)]) -> Result<u16, NetFail> {
        self.0.borrow_mut().pop().unwrap_or(Ok(200))
    }
}

#[test]
fn no_key_reaches_app_log() {
    let dir = std::env::temp_dir().join(format!("skynet-key-logs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: this test binary has one test, so no other thread reads the
    // environment while it changes.
    unsafe { std::env::set_var("LOCALAPPDATA", &dir) };
    let key = format!("gsk_{}", "x".repeat(52));
    assert_eq!(key.len(), 56);

    let keys = MemoryStore::default();
    let mut st = Statuses::default();
    // A refused save (a key pasted into the wrong provider), then a good one.
    let e = providers::save("OPENAI_API_KEY", &format!("{key} extra"), &keys, &mut st).unwrap_err();
    applog::line(&format!("save refused: {e}"));
    providers::save("GROQ_API_KEY", &key, &keys, &mut st).unwrap();
    let answers = [Ok(200), Ok(401), Ok(429), Ok(500), Err(NetFail::Timeout), Err(NetFail::Tls), Err(NetFail::Unreachable)];
    for status in answers {
        let probe = FakeProbe(RefCell::new(vec![status]));
        for value in [key.as_str(), ""] {
            let v = providers::test("GROQ_API_KEY", value, &keys, &probe);
            applog::line(&providers::log_line("GROQ_API_KEY", &v));
            applog::line(&format!("status: {}", v.text));
        }
    }
    let row = providers::row_for("groq:qwen/qwen3.8-27b", &keys, &st);
    applog::line(&format!("row: {row:?}"));
    assert_eq!(row.preview, "gsk_••••••••xxxx");

    // A Gemini key in Google's newer format ("AQ."), through the same paths.
    let gemini = format!("AQ.Ab8R{}Z9q4", "y".repeat(40));
    let e = providers::save("OPENAI_API_KEY", &gemini, &keys, &mut st).unwrap_err();
    applog::line(&format!("save refused: {e}"));
    providers::save("GEMINI_API_KEY", &gemini, &keys, &mut st).unwrap();
    for status in answers {
        let probe = FakeProbe(RefCell::new(vec![status]));
        for value in [gemini.as_str(), ""] {
            let v = providers::test("GEMINI_API_KEY", value, &keys, &probe);
            applog::line(&providers::log_line("GEMINI_API_KEY", &v));
            applog::line(&format!("status: {}", v.text));
        }
    }
    let row = providers::row_for("gemini-live:gemini-4-live", &keys, &st);
    applog::line(&format!("row: {row:?}"));
    assert_eq!(row.preview, "AQ.••••••••Z9q4");

    let env = brain_env(&Settings::default(), &keys).unwrap();
    assert!(env.contains(&("GROQ_API_KEY".into(), key.clone())), "the key reaches the brain's environment");
    assert!(env.contains(&("GEMINI_API_KEY".into(), gemini.clone())));
    let owner = supervisor::owner_token();
    let cfg = supervisor::BrainConfig { exe: "skynet-brain.exe".into(), env, log: dir.join("brain.log"), owner: Some(owner.into()) };
    applog::line(&format!("starting the brain: {cfg:?}"));
    assert!(!owner.is_empty());

    let log = std::fs::read_to_string(dir.join("SkyNet").join("Logs").join("app.log")).unwrap();
    assert!(log.contains("key test Groq: accepted") && log.contains("GROQ_API_KEY"), "{log}");
    assert!(log.contains("key test Gemini: accepted"), "{log}");
    for needle in [key.as_str(), &key[key.len() - 12..], &key[4..20], gemini.as_str(), &gemini[gemini.len() - 12..], &gemini[3..20]] {
        assert!(!log.contains(needle), "app.log holds the key");
    }
    assert!(!log.contains(owner), "app.log holds the owner token");
    let _ = std::fs::remove_dir_all(&dir);
}
