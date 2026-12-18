//! The Windows app's provider table (`app/src/providers.rs`) against the
//! brain: every key it keeps is stored under the name this brain reads for
//! that vendor, and every spec its pickers offer that needs a key (by this
//! brain's `key_vendor`) has a row in the app's table. Read from the app's
//! source, as `speech_catalog.rs` does.

use skynet_brain::config::{Config, DEFAULT_KEY_ENVS, key_vendor};

const PROVIDERS: &str = include_str!("../../../app/src/providers.rs");
const SPEECH: &str = include_str!("../../../app/src/speech_model.rs");
const ONBOARDING: &str = include_str!("../../../app/src/onboarding.rs");

/// The string after `field: "` on a line.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.trim().strip_prefix(&format!("{name}: \""))?;
    rest.split('"').next()
}

/// (vendor, env, also) of every entry in the app's KEYS.
fn app_keys() -> Vec<(String, String, Vec<String>)> {
    let block = PROVIDERS.split("pub const KEYS: &[KeyKind] = &[").nth(1).unwrap().split("\n];").next().unwrap();
    let mut out = vec![];
    let (mut vendor, mut env) = (None, None);
    for line in block.lines() {
        if let Some(v) = field(line, "vendor") {
            vendor = Some(v.to_string());
        }
        if let Some(e) = field(line, "env") {
            env = Some(e.to_string());
        }
        if let Some(rest) = line.trim().strip_prefix("also: &[") {
            let also: Vec<String> = rest
                .trim_end_matches("],")
                .split(',')
                .map(|s| s.trim().trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            out.push((vendor.take().unwrap(), env.take().unwrap(), also));
        }
    }
    out
}

/// Every quoted spec in `("label", "spec")` or `c("label", "spec")` rows of
/// the block after `start`.
fn specs(src: &str, start: &str) -> Vec<String> {
    let block = src.split(start).nth(1).unwrap().split("\n];").next().unwrap();
    block
        .lines()
        .filter_map(|l| {
            let q: Vec<&str> = l.split('"').collect();
            (q.len() >= 5).then(|| q[3].to_string())
        })
        .collect()
}

#[test]
fn the_app_keeps_each_key_under_the_name_the_brain_reads() {
    let keys = app_keys();
    assert!(keys.len() >= 10, "{keys:?}");
    for (vendor, env, also) in &keys {
        let (_, names) = DEFAULT_KEY_ENVS
            .iter()
            .find(|(v, _)| v == vendor)
            .unwrap_or_else(|| panic!("the brain has no key for {vendor}"));
        assert_eq!(names[0], env, "{vendor}: the app stores the name the brain reads first");
        for a in also {
            assert!(names.contains(&a.as_str()), "{vendor}: {a}");
        }
        assert_eq!(Config::default().key_env_name(vendor), *env);
    }
    for (vendor, _) in DEFAULT_KEY_ENVS.iter().filter(|(v, _)| *v != "dexter") {
        assert!(keys.iter().any(|(v, _, _)| v == vendor), "the app cannot keep the {vendor} key the brain reads");
    }
}

#[test]
fn every_spec_the_app_offers_that_needs_a_key_has_a_row() {
    let keys = app_keys();
    let groq = PROVIDERS.split("pub const GROQ_PLANNER: &str = \"").nth(1).unwrap().split('"').next().unwrap();
    assert_eq!(groq, format!("groq:{}", skynet_brain::provider::GROQ_DEFAULT_MODEL));
    let mut all = vec![groq.to_string()];
    let tables = ["pub const PLANNERS: &[Choice] = &[", "pub const DECIDERS: &[Choice] = &[", "pub const LIVE: &[Choice] = &["];
    for start in tables {
        all.extend(specs(PROVIDERS, start));
    }
    all.extend(specs(SPEECH, "pub const STT_CHOICES: [(&str, &str); 6] = ["));
    all.extend(specs(ONBOARDING, "pub const VOICES: [(&str, &str); 5] = ["));
    assert!(all.len() >= 25, "{all:?}");
    for spec in all.iter().filter(|s| !s.is_empty()) {
        if let Some(v) = key_vendor(spec) {
            assert!(keys.iter().any(|(kv, _, _)| *kv == v), "{spec} needs the {v} key: the app has no row for it");
        }
    }
    assert_eq!(key_vendor("groq:whisper-large-v3-turbo").as_deref(), Some("groq"));
}
