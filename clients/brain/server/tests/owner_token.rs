//! The owner token (`server/__init__.py` Hub.is_owner, public #958): the
//! app that started the brain presents SKYNET_OWNER_TOKEN in session.create
//! and may set the user's settings; every other client can only make them
//! stricter than the brain's own config. Over the wire, the token is taken
//! out of the environment and never echoed.

use std::sync::Arc;
use std::sync::mpsc::channel;

use serde_json::{Value, json};
use skynet_brain::Config;
use skynet_brain::session::{Hub, OwnerToken, Session};

const TOKEN: &str = "0123456789abcdef0123456789abcdef-owner";

fn hub(token: Option<&str>) -> Arc<Hub> {
    Arc::new(Hub {
        owner_token: token.and_then(OwnerToken::new),
        ..Default::default()
    })
}

fn create(hub: &Arc<Hub>, cfg: Config, extra: Value) -> Arc<Session> {
    let (tx, _rx) = channel();
    let s = Session::new(cfg, hub.clone(), tx);
    let mut d = json!({"client": "t/0", "modes": ["dry-run", "background", "drive"], "mode": "dry-run",
                       "confirmations": false, "drive_consent": true});
    for (k, v) in extra.as_object().unwrap() {
        d[k] = v.clone();
    }
    s.create(d).unwrap();
    std::mem::forget(_rx);
    s
}

#[test]
fn only_the_owner_turns_confirmations_off_and_grants_drive() {
    let h = hub(Some(TOKEN));
    let owner = create(&h, Config::default(), json!({"owner_token": TOKEN}));
    let st = owner.lock();
    assert!(st.owner && st.consent && !st.confirmations);
    drop(st);
    for presented in [json!("0123456789abcdef0123456789abcdef-other"), json!(null), json!(3), json!(TOKEN.to_uppercase())] {
        let other = create(&h, Config::default(), json!({"owner_token": presented}));
        let st = other.lock();
        assert!(!st.owner && !st.consent && st.confirmations, "{presented}");
    }
    let no_token = create(&h, Config::default(), json!({}));
    assert!(!no_token.lock().owner);
    // The brain's own config can still allow Drive for any client.
    let cfg = Config { drive_allowed: true, ..Default::default() };
    assert!(create(&h, cfg, json!({})).lock().consent);
    // A brain started without a token (or with a short one) has no owner.
    for h in [hub(None), hub(Some("short"))] {
        assert!(!create(&h, Config::default(), json!({"owner_token": "short"})).lock().owner);
    }
    // Anyone may ask for confirmations.
    let asked = create(&h, Config { confirmations: false, ..Default::default() }, json!({"confirmations": true}));
    assert!(asked.lock().confirmations);
}

#[test]
fn the_token_never_shows_in_debug_output() {
    let h = hub(Some(TOKEN));
    let shown = format!("{h:?}");
    assert!(!shown.contains(TOKEN) && shown.contains("OwnerToken(..)"), "{shown}");
    assert!(h.is_owner(Some(&json!(TOKEN))) && !h.is_owner(Some(&json!(&TOKEN[1..]))));
}
