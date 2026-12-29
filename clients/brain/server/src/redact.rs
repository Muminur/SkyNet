//! Scrub credentials from text before it is shown or logged (`redact.py`):
//! every configured key value, proxy passwords, URL credentials and common
//! token shapes become `[redacted]`; provider error text also loses
//! key-like runs of no known shape. `tests/redact_parity.rs` checks these
//! against the Python functions' outputs.

use std::sync::{Mutex, OnceLock};

use fancy_regex::{Captures, Regex};

use crate::config::DEFAULT_KEY_ENVS;

pub const MARK: &str = "[redacted]";
/// What text typed into a password field is shown and kept as: seven dots
/// whatever the text, since its length is private too.
pub const PASSWORD_MASK: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";
const SECRET_SUFFIXES: &[&str] = &["_API_KEY", "_KEY", "_TOKEN", "_SECRET"];
const MIN_SECRET_LEN: usize = 8;
pub const MAX_SCAN: usize = 64 * 1024;
const AUTH_SCHEMES: &str =
    r"(?:Token|ApiKey|API-Key|OAuth|Digest|Negotiate|Hawk|Mutual|HOBA|MAC|HMAC|AWS4-HMAC-SHA256|SCRAM-SHA-[0-9]+)";

/// Where a key or a URL may start: not inside an ASCII word. `\b` would also
/// take a letter of any other script for the same word, and miss a key right
/// after one. The character before is part of the match, not a look-behind,
/// which would make a long text slow; what follows a match never needs it.
const START: &str = "(?:^|[^A-Za-z0-9_])";

fn extra_envs() -> &'static Mutex<Vec<String>> {
    static E: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    E.get_or_init(|| Mutex::new(vec![]))
}

/// Treat env var `name` as holding a secret from now on.
pub fn remember_env(name: &str) {
    if !name.is_empty() {
        extra_envs().lock().unwrap_or_else(|e| e.into_inner()).push(name.to_string());
    }
}

/// Values of every key env var that is set, longest first.
pub fn configured_secrets() -> Vec<String> {
    let mut names: Vec<String> = DEFAULT_KEY_ENVS
        .iter()
        .flat_map(|(_, v)| v.iter().map(|s| s.to_string()))
        .collect();
    names.extend(extra_envs().lock().unwrap_or_else(|e| e.into_inner()).iter().cloned());
    names.extend(
        std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .filter(|k| SECRET_SUFFIXES.iter().any(|s| k.to_ascii_uppercase().ends_with(s))),
    );
    let mut values: Vec<String> = names
        .iter()
        .filter_map(|n| std::env::var(n).ok())
        .filter(|v| v.chars().count() >= MIN_SECRET_LEN)
        .collect();
    values.sort();
    values.dedup();
    values
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            // None past the end or inside a character ("%aé"): not an escape.
            && let Some(Ok(v)) = s.get(i + 1..i + 3).map(|h| u8::from_str_radix(h, 16))
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Passwords in the proxies this process would use (*_PROXY variables), raw
/// and percent-decoded.
pub fn proxy_passwords() -> Vec<String> {
    let mut out = vec![];
    for (k, v) in std::env::vars() {
        if !k.to_ascii_lowercase().ends_with("_proxy") {
            continue;
        }
        let rest = v.split_once("://").map_or(v.as_str(), |(_, r)| r);
        let netloc = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if let Some((userinfo, _)) = netloc.rsplit_once('@')
            && let Some((_, password)) = userinfo.split_once(':')
            && !password.is_empty()
        {
            out.push(password.to_string());
            out.push(percent_decode(password));
        }
    }
    out
}

fn scrub_url_credentials(token: &str) -> String {
    let Some(start) = token.find("://") else { return token.to_string() };
    match token.rfind('@') {
        Some(at) if at >= start + 3 => format!("{}://{MARK}{}", &token[..start], &token[at..]),
        _ => token.to_string(),
    }
}

struct Patterns {
    /// (pattern, what follows its group 1, which stays, before the mark)
    list: Vec<(Regex, &'static str)>,
    token: Regex,
    keyish: Regex,
    support_id: Regex,
    id_label: Regex,
    url: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let re = |p: &str| Regex::new(p).expect("redact pattern compiles");
        let s = AUTH_SCHEMES;
        Patterns {
            list: vec![
                (re(&format!(r"({START}(?i:Bearer|Basic))\s+[A-Za-z0-9._~+/=\-]{{6,}}")), " "),
                (re(&format!(r#"(?i)(authorization"?\s*[:=]\s*"?{s}\s+)[^\s"',;&}}]{{6,}}"#)), ""),
                (
                    re(&format!(
                        r#"(?i)(authorization"?\s*[:=]\s*"?)(?!\s*(?:(?:Bearer|Basic)|{s})\b)[^\r\n"']+"#
                    )),
                    "",
                ),
                (
                    re(r#"(?i)([?&;](?:key|api[_-]?key|apikey|access[_-]?token|token|secret|sig|signature|x-amz-signature|x-amz-security-token|x-amz-credential|x-goog-signature|x-goog-credential)=)[^&\s"'<>]+"#),
                    "",
                ),
                (
                    re(&format!(
                        r#"(?i)((?:x-goog-api-key|x-api-key|api[_-]?key|access[_-]?token|authorization)"?\s*[:=]\s*"?)(?!Bearer\b|Basic\b|{s}\b)[^\s"',;&}}]{{6,}}"#
                    )),
                    "",
                ),
                (
                    re(&format!(r#"({START}(?i:signature|accountkey|sharedaccesskey|sharedaccesssignature)"?\s*=\s*"?)[^\s"',;&}}]{{6,}}"#)),
                    "",
                ),
                (re(&format!(r"({START})sk-[A-Za-z0-9_\-]{{8,}}")), ""),
                (re(&format!(r"({START})xox[abposr]-[A-Za-z0-9\-]{{8,}}")), ""),
                (re(&format!(r"({START})gsk_[A-Za-z0-9]{{20,}}")), ""),
                (re(&format!(r"({START})vck_[A-Za-z0-9_\-]{{16,}}")), ""),
                (re(&format!(r"({START})AIza[0-9A-Za-z_\-]{{30,}}")), ""),
                // Gemini auth keys (AI Studio's keys since May 2026): "AQ." and a
                // long URL-safe run. Their length and alphabet are not documented,
                // so the whole token goes: 20+ characters after "AQ." (URL-safe,
                // and dots between them, a short part after a dot included), never
                // the period that ends a sentence, never "FAQ." (`START`).
                (re(&format!(r"({START})AQ\.[0-9A-Za-z_\-](?:[0-9A-Za-z_\-]|\.(?=[0-9A-Za-z_\-])){{19,}}")), ""),
                (re(&format!(r"({START})eyJ[A-Za-z0-9_-]{{8,}}\.[A-Za-z0-9_-]{{4,}}\.[A-Za-z0-9_-]{{4,}}")), ""),
            ],
            token: re(r"\S+"),
            keyish: re(r"(?<![A-Za-z0-9_\-*+/=])[A-Za-z0-9_\-*+/=]{12,}(?![A-Za-z0-9_\-*+/=])"),
            support_id: re(r"(?i)^(?:req_|gen-)[A-Za-z0-9]"),
            id_label: re(
                r#"(?i)\b(?:request[\s_-]?id|cf[\s_-]?ray|trace[\s_-]?id|trace|correlation[\s_-]?id)["']?\s*(?:[:=]|is)?\s*["'`(]?\s*$"#,
            ),
            url: re(&format!(r#"({START})([A-Za-z][A-Za-z0-9+.\-]*://[^\s'"<>]+)"#)),
        }
    })
}

fn cut(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// `text` with every match of `re` replaced. The engine gives up on a text it
/// would need too long for: what cannot be checked is not shown at all.
fn sub(re: &Regex, text: &str, f: impl Fn(&Captures<'_, str>) -> String) -> String {
    match re.try_replacen(text, 0, |c: &Captures<'_, str>| f(c)) {
        Ok(t) => t.into_owned(),
        Err(_) => MARK.to_string(),
    }
}

/// A line that sends text or keys into a password field, as it may be shown,
/// logged, told to a model or returned to an MCP client: `type "•••••••"`,
/// `press •`; never the text. Named keys and shortcuts (`press return`,
/// `press ctrl+v`) are not text and stay as they are. The client alone gets
/// the line itself, once the user has confirmed it. Any other line comes back
/// as the model wrote it. Keys are read from the parsed line (`press plus`
/// is `press •`, `press shift++` is `press shift+•`), never split from it.
pub fn masked_entry(cmd: &skynet_lines::Command) -> String {
    match cmd.verb.as_str() {
        "type" => format!("type \"{PASSWORD_MASK}\""),
        "el_type" => format!("type #{} \"{PASSWORD_MASK}\"", cmd.int("el")),
        "press" | "hold" => {
            let keys = entry_keys(cmd);
            let shortcut = keys.iter().any(|k| is_shortcut_key(k));
            if !keys.is_empty() && (shortcut || keys.iter().all(|k| k.chars().count() > 1)) {
                // Nothing of it is text: as written.
                return cmd.as_written().to_string();
            }
            let shown: Vec<&str> =
                keys.iter().map(|k| if !shortcut && k.chars().count() == 1 { "\u{2022}" } else { k.as_str() }).collect();
            if shown.is_empty() {
                // Not a parsed key line: nothing of it is shown.
                return format!("{} \u{2022}", cmd.verb);
            }
            format!("{} {}", cmd.verb, shown.join("+"))
        }
        _ => cmd.as_written().to_string(),
    }
}

const SHORTCUT_KEYS: &[&str] = &["ctrl", "control", "alt", "option", "cmd", "command", "win", "super", "meta"];

fn is_shortcut_key(k: &str) -> bool {
    SHORTCUT_KEYS.contains(&k.to_ascii_lowercase().as_str())
}

/// The keys of a parsed `press` (`keys`) or `hold` (`key`) line.
fn entry_keys(cmd: &skynet_lines::Command) -> Vec<String> {
    match (cmd.args.get("keys"), cmd.args.get("key")) {
        (Some(serde_json::Value::Array(a)), _) => a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect(),
        (_, Some(serde_json::Value::String(k))) => vec![k.clone()],
        _ => vec![],
    }
}

/// What of a key-entering line is text a password may be in: the text of a
/// `type` line, the single-character keys of a `press` or `hold` that is
/// not a shortcut. Empty for any other line.
pub fn entered_text(cmd: &skynet_lines::Command) -> Vec<String> {
    match cmd.verb.as_str() {
        "type" | "el_type" => cmd.args.get("text").and_then(serde_json::Value::as_str).map(str::to_string).into_iter().collect(),
        "press" | "hold" => {
            let keys = entry_keys(cmd);
            if keys.iter().any(|k| is_shortcut_key(k)) {
                return vec![];
            }
            keys.into_iter().filter(|k| k.chars().count() == 1).collect()
        }
        _ => vec![],
    }
}

/// `text` with configured key values, proxy passwords, `extra` values, URL
/// credentials and token shapes scrubbed.
pub fn redact(text: &str, extra: &[&str]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut text = cut(text, MAX_SCAN).to_string();
    let mut values: Vec<String> = configured_secrets();
    values.extend(
        proxy_passwords()
            .into_iter()
            .chain(extra.iter().map(|s| s.to_string()))
            .filter(|v| v.chars().count() >= MIN_SECRET_LEN),
    );
    values.sort();
    values.dedup();
    values.sort_by_key(|v| std::cmp::Reverse(v.chars().count()));
    for v in &values {
        if text.contains(v.as_str()) {
            text = text.replace(v.as_str(), MARK);
        }
    }
    let p = patterns();
    if text.contains("://") {
        text = sub(&p.token, &text, |c| scrub_url_credentials(&c[0]));
    }
    for (re, keep) in &p.list {
        text = sub(re, &text, |c| format!("{}{keep}{MARK}", &c[1]));
    }
    text
}

fn looks_random(piece: &str) -> bool {
    if piece.chars().count() < 16 {
        return false;
    }
    let digits = piece.chars().filter(|c| c.is_ascii_digit()).count();
    let letters = piece.chars().filter(|c| c.is_alphabetic()).count();
    let distinct = piece.chars().collect::<std::collections::BTreeSet<_>>().len();
    digits >= 2 && letters >= 2 && distinct >= 10
}

fn looks_base64(run: &str) -> bool {
    let compact: String = run.chars().filter(|c| c.is_alphanumeric()).collect();
    if compact.chars().count() < 20 || !looks_random(&compact) {
        return false;
    }
    let kinds: Vec<char> = compact
        .chars()
        .map(|c| if c.is_ascii_digit() { 'd' } else if c.is_uppercase() { 'u' } else { 'l' })
        .collect();
    let switches = kinds.windows(2).filter(|w| w[0] != w[1]).count();
    switches as f64 >= 0.3 * kinds.len() as f64
}

/// Key-like runs of no known shape, scrubbed; support ids kept.
pub fn scrub_long_tokens(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let text = cut(text, MAX_SCAN);
    let p = patterns();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in p.keyish.find_iter(text) {
        // As in `sub`: not checked, so not shown.
        let Ok(m) = m else { return MARK.to_string() };
        let run = m.as_str();
        let before_start = text[..m.start()]
            .char_indices()
            .rev()
            .nth(39)
            .map_or(0, |(i, _)| i);
        let support = p.support_id.is_match(run).unwrap_or(false)
            || p.id_label.is_match(&text[before_start..m.start()]).unwrap_or(false);
        let scrub = !support
            && ((run.contains("****") && run.chars().any(|c| c.is_ascii_alphanumeric()))
                || run.split(['-', '_', '*', '+', '/', '=']).any(looks_random)
                || (run.contains(['+', '/', '=']) && looks_base64(run)));
        out.push_str(&text[last..m.start()]);
        out.push_str(if scrub { MARK } else { run });
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
}

/// `redact`, then `scrub_long_tokens`: for a provider's error message.
pub fn redact_provider_text(text: &str) -> String {
    scrub_long_tokens(&redact(text, &[]))
}

/// One item of a FastAPI validation error, as `body.store: Extra inputs are not permitted`.
fn field_error(item: &serde_json::Value) -> String {
    use serde_json::Value;
    let part = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) if !n.is_f64() => Some(n.to_string()),
        _ => None,
    };
    let loc: Vec<String> = item["loc"].as_array().into_iter().flatten().filter_map(part).collect();
    let said: Vec<String> =
        [loc.join("."), item["msg"].as_str().unwrap_or_default().to_string()].into_iter().filter(|t| !t.is_empty()).collect();
    if said.is_empty() { "invalid request".into() } else { said.join(": ") }
}

/// The error message of a provider's error body, scrubbed and cut
/// (`providers/_http._safe_error_text`).
pub fn safe_error_text(body: &[u8], limit: usize) -> String {
    use serde_json::Value;
    let raw = String::from_utf8_lossy(body).into_owned();
    let mut text = raw.clone();
    if let Ok(data) = serde_json::from_str::<Value>(&raw) {
        let mut err = match &data {
            Value::Object(m) => m.get("error").cloned().unwrap_or(data.clone()),
            other => other.clone(),
        };
        if let Value::Array(a) = &err
            && let Some(Value::Object(first)) = a.first()
        {
            err = first.get("error").cloned().unwrap_or(Value::Object(first.clone()));
        }
        let py_str = |v: &Value| match v {
            Value::String(s) => s.clone(),
            other => crate::pyjson::dumps(&crate::pyjson::PyValue::from_json(other)),
        };
        let said = |v: &&Value| !matches!(v, Value::Null | Value::Bool(false)) && v.as_str() != Some("");
        // Under `message` too: some servers put the whole object there.
        let detail = match err.get("message").filter(said) {
            None => err.get("detail"),
            Some(m) => m.get("detail"),
        };
        if let Some(Value::String(d)) = detail
            && !d.is_empty()
        {
            text = d.clone(); // Mistral's 401, and any FastAPI server
        } else if let Some(Value::Array(items)) = detail
            && !items.is_empty()
        {
            // Its 422: which field, and why; never `input`, which is the request's own.
            text = items.iter().map(field_error).collect::<Vec<_>>().join("; ");
        } else if let Value::Object(e) = &err {
            let pick = ["message", "type", "status"]
                .iter()
                .filter_map(|k| e.get(*k))
                .find(said);
            text = pick.map(py_str).unwrap_or_else(|| py_str(&err));
            let code = e
                .get("code")
                .filter(|v| !v.is_null() && v.as_str() != Some(""))
                .or_else(|| e.get("status"));
            if let Some(code) = code {
                let c = match code {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) if n.is_i64() => Some(n.to_string()),
                    _ => None,
                };
                if let Some(c) = c
                    && !text.contains(&c)
                {
                    text = format!("{text} ({c})");
                }
            }
        } else {
            text = py_str(&err);
        }
    }
    cut(&redact_provider_text(&text), limit).to_string()
}

fn url_origin(whole: &str) -> String {
    let host_start = whole.find("://").map_or(0, |i| i + 3);
    let host_end = ['/', '?', '#']
        .iter()
        .filter_map(|c| whole[host_start..].find(*c).map(|i| i + host_start))
        .min()
        .unwrap_or(whole.len());
    let mut end = whole.len();
    if let Some(i) = whole[host_start..host_end].find(['(', ')']) {
        end = host_start + i;
    }
    let mut open: Vec<usize> = vec![];
    for (i, ch) in whole[..end].char_indices() {
        if ch == '(' {
            open.push(i);
        } else if ch == ')' && open.pop().is_none() {
            end = i;
            break;
        }
    }
    if let Some(&first) = open.first()
        && first < end
    {
        end = first;
    }
    end = whole[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']).len();
    let (url, tail) = whole.split_at(end);
    let tail = if tail.contains("://") { cut_urls(tail) } else { tail.to_string() };
    let scheme_end = url.find("://").unwrap_or(0);
    let url = match url.rfind('@') {
        Some(at) if at > scheme_end => format!("{}{}", &url[..scheme_end + 3], &url[at + 1..]),
        _ => url.to_string(),
    };
    let hostport = url[scheme_end + 3..].split(['/', '?', '#']).next().unwrap_or_default();
    let port_part = match hostport.rfind(']') {
        Some(b) => hostport[b + 1..].strip_prefix(':'),
        None => hostport.rsplit_once(':').map(|(_, p)| p),
    };
    match crate::config::parse_url(&url) {
        Ok(u) if !u.host.is_empty() => {
            let port = match port_part {
                Some(p) if !p.is_empty() => format!(":{}", u.port),
                _ => String::new(),
            };
            let query_or_path = u.path.trim_matches('/');
            let rest = if !query_or_path.is_empty() || url.contains('#') { "/\u{2026}" } else { "" };
            format!("{}://{}{port}{rest}{tail}", u.scheme, u.host)
        }
        _ => format!("[url]{tail}"),
    }
}

fn cut_urls(text: &str) -> String {
    sub(&patterns().url, text, |c| format!("{}{}", &c[1], url_origin(&c[2])))
}

/// One line naming what went wrong, safe to show and log (`error_text`):
/// scrubbed, every URL cut to its scheme and host, line breaks removed.
pub fn error_text(text: &str, limit: usize) -> String {
    let t = cut_urls(&redact(text, &[]));
    cut(&t.split_whitespace().collect::<Vec<_>>().join(" "), limit).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> skynet_lines::Command {
        match skynet_lines::parse_line(line, Some(1280), Some(800), 0, None, true) {
            Some(skynet_lines::Parsed::Command(c)) => c,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn percent_escapes_beside_letters_of_more_than_one_byte() {
        assert_eq!(percent_decode("p%40ss"), "p@ss");
        assert_eq!(percent_decode("p%aé"), "p%aé", "no escape, and no panic");
        assert_eq!(percent_decode("p%é%4"), "p%é%4");
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn text_entered_into_a_password_field_is_seven_dots_whatever_it_was() {
        for text in ["a", "pw-test", "correct horse battery staple, with a very long tail"] {
            let m = masked_entry(&parsed(&format!("type \"{text}\"")));
            assert_eq!(m, "type \"•••••••\"", "{text}");
            assert_eq!(m.matches('\u{2022}').count(), 7, "the length of the text is not told");
        }
        // Keys that are one character of text are masked; named keys and shortcuts are not text.
        assert_eq!(masked_entry(&parsed("press a")), "press •");
        assert_eq!(masked_entry(&parsed("press shift+a")), "press shift+•");
        assert_eq!(masked_entry(&parsed("hold x")), "hold •");
        for line in ["press return", "press tab", "press ctrl+v", "hold shift"] {
            assert_eq!(masked_entry(&parsed(line)), line);
        }
        // Another line is told as written.
        assert_eq!(masked_entry(&parsed("click 10 20")), "click 10 20");
    }

    #[test]
    fn a_masked_key_is_read_from_the_parsed_keys_not_the_line() {
        // '+' is a key of its own here, and "plus" names it: the line split on '+' would show it.
        assert_eq!(masked_entry(&parsed("press plus")), "press •");
        assert_eq!(masked_entry(&parsed("press shift++")), "press shift+•");
        assert_eq!(masked_entry(&parsed("hold plus")), "hold •");
        for line in ["press ctrl++", "press ctrl+a"] {
            let m = masked_entry(&parsed(line));
            assert!(!m.contains('•'), "a shortcut is not text: {line} -> {m}");
        }
    }

    /// Fake Gemini keys: the classic shape, and the newer one that starts
    /// with "AQ." (AI Studio's auth keys).
    const CLASSIC: &str = "AIzaSyA1234567890abcdefghijklmnopqrstu";
    const AUTH_KEY: &str = "AQ.Ab8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6Xe0Ua2Io9Kl3By7Tw1Zv5Rs";

    #[test]
    fn gemini_keys_of_both_shapes_are_scrubbed_wherever_they_are() {
        for key in [CLASSIC, AUTH_KEY] {
            for text in [
                format!("key {key} end"),
                key.to_string(),
                format!("GET https://generativelanguage.googleapis.com/v1beta/models?key={key}&pageSize=5 failed"),
                format!("wss://generativelanguage.googleapis.com/ws/x.BidiGenerateContent?key={key}"),
                format!(r#"{{"error": {{"code": 400, "message": "API key not valid: {key}", "status": "INVALID_ARGUMENT"}}}}"#),
                format!("Gemini Live WebSocket closed (code=1008, reason=bad key {key}.)"),
            ] {
                let out = redact(&text, &[]);
                assert!(!out.contains(&key[3..20]), "{text} -> {out}");
                assert!(out.contains(MARK), "{text} -> {out}");
            }
            let body = format!(
                r#"{{"error": {{"code": 400, "message": "API key not valid. Please pass a valid API key: {key}", "status": "INVALID_ARGUMENT"}}}}"#
            );
            let shown = safe_error_text(body.as_bytes(), 300);
            assert!(!shown.contains(&key[3..20]), "{shown}");
            assert!(shown.starts_with("API key not valid. Please pass a valid API key: [redacted]"), "{shown}");
            assert!(!error_text(&format!("failed: {key}"), 300).contains(&key[3..20]));
        }
        // The end of a sentence after the key stays.
        assert_eq!(redact(&format!("bad key {AUTH_KEY}. Try again."), &[]), "bad key [redacted]. Try again.");
        // The whole key goes, not its head: 20 characters after "AQ." are enough (their length is not
        // documented), and every dot-joined part is the key's, a short one too.
        let long = "Ab8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6X";
        for key in [
            "AQ.Ab8RN6Lr0x2bWq9TzYk3".to_string(),
            "AQ.Ab8RN6Lr0x2bWq9TzYk3Hs7Vd".to_string(),
            "AQ.Ab8RN6Lr0x.2bWq9TzYk3".to_string(),
            format!("AQ.{long}.e0"),
            format!("AQ.{long}.e0Ua2Io9Kl3.By"),
            format!("AQ.{long}.x.y.z"),
            format!("AQ.{long}.e0Ua2Io9Kl3By7Tw1Zv5Rs.Qm"),
        ] {
            assert_eq!(redact(&key, &[]), MARK, "{key}");
            assert_eq!(redact(&format!("bad key {key}. Try again."), &[]), format!("bad key {MARK}. Try again."), "{key}");
            assert_eq!(redact(&format!("it was {key}."), &[]), format!("it was {MARK}."), "{key}");
            assert_eq!(redact(&format!("(\"{key}\", next)"), &[]), format!("(\"{MARK}\", next)"), "{key}");
            assert_eq!(redact(&format!("a=AQ.{long}&b={key}"), &[]), format!("a={MARK}&b={MARK}"), "{key}");
        }
        // Ordinary text near the shape is left alone.
        for text in [
            "AQ. Ab8R is how the new keys start",
            "see AQ.",
            "AQ.short-run",
            "AQ.Ab8R",
            "FAQ.Ab8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6X",
            "The AQ.Ab8R prefix, then letters",
            "AQI.Ab8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6X",
            "It is in AQ. Then Ab8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6X follows",
            "AQ.\nAb8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6X",
            "AQ..Ab8RN6Lr0x2bWq9TzYk3Hs7Vd1Fg5Jm8Pn4Qc6X",
            // One short of a key: 19 characters after "AQ." (a dot inside counts as one; one at the end is
            // the sentence's own, and does not count).
            "AQ.Ab8RN6Lr0x2bWq9TzYk",
            "AQ.Ab8RN6Lr0x.2bWq9TzY",
            "AQ.Ab8RN6Lr0x2bWq9TzYk.",
        ] {
            assert_eq!(redact(text, &[]), text);
        }
    }

    #[test]
    fn urls_are_cut_to_their_origin() {
        assert_eq!(error_text("failed: https://api.example.com/v1/x?key=1 (retry)", 300), "failed: https://api.example.com/… (retry)");
        assert_eq!(error_text("see http://localhost:8000.", 300), "see http://localhost:8000.");
        assert_eq!(error_text("a\nb", 300), "a b");
    }

    /// A URL is cut a character at a time, never in the middle of one: this
    /// text comes from servers and from apps in every language.
    #[test]
    fn a_url_next_to_letters_of_more_than_one_byte_is_cut_and_never_panics() {
        for (text, want) in [
            ("échec: https://h.example/v1/clé", "échec: https://h.example/…"),
            ("见 https://h.example/v1/x。", "见 https://h.example/…"),
            ("https://h.example/v1/モデル", "https://h.example/…"),
            ("https://h.example/🙂", "https://h.example/…"),
            ("🙂https://h.example/v1🙂.", "🙂https://h.example/…."),
            ("https://h.example/é...", "https://h.example/…..."),
            ("(https://h.example/é)é", "(https://h.example/…)é"),
            ("https://h.example/v1?key=é", "https://h.example/…"),
        ] {
            assert_eq!(error_text(text, 300), want, "{text}");
        }
        // Every end a URL can have, its scheme alone too: some answer, no panic, and no secret in it.
        let secret = "sk-abcdefghijklmnop";
        for end in ["", ".", "...", ":", "é", "é.", "。", "🙂", "🙂!", "(é", "é)", "@é", "/é?", "#é", ":é", "]é", "[é", "(🙂)", "@"] {
            for head in ["http://", "https://h", "https://[::1", "https://h:80", "https://é", "a://(", "https://u:p@h"] {
                let text = format!("{head}{end}");
                error_text(&text, 300);
                let out = error_text(&format!("{text} {secret} {head}/{secret}{end}"), 300);
                assert!(!out.contains("abcdefgh"), "{text} -> {out}");
            }
        }
    }

    /// The pattern engine gives up on a text it would need too long for.
    /// Nothing of such a text is shown: it could not be checked.
    #[test]
    fn a_text_that_cannot_be_checked_is_redacted_whole() {
        let hard = Regex::new(r"^(?:(a+)\1?)+$").unwrap();
        let text = format!("{}! fake-secret", "a".repeat(200));
        assert!(hard.is_match(&text).is_err(), "the test needs a text the engine gives up on");
        assert_eq!(sub(&hard, &text, |c| c[0].to_string()), MARK);
    }

    /// Text of any script may stand right beside a key or a URL.
    #[test]
    fn a_key_or_url_beside_a_letter_of_any_script_is_found() {
        let long = "Ab3dEf6hIj9kLm2nOp5qRs8tUv1wXy4zAb7d";
        let keys = [
            "sk-abcdefghijklmnop".to_string(),
            "xoxb-123456789012".into(),
            format!("vck_{long}"),
            format!("AIza{long}"),
            format!("AQ.{long}"),
            "eyJhbGciOiJI.eyJzdWIi.abcdEFGH".into(),
            "Bearer abcdef123456".into(),
            "basic abcdef123456".into(),
            "Signature=abcdef123456".into(),
        ];
        for beside in ["\u{5bc6}\u{94a5}", "\u{e9}", "e\u{301}", "\u{17f}", "\u{212a}", " "] {
            for key in &keys {
                let secret = key.split([' ', '=']).next_back().unwrap();
                let text = format!("{beside}{key}{beside}{beside}{key}\u{65e0}");
                for out in [redact(&text, &[]), error_text(&text, 300)] {
                    assert!(out.contains(MARK) && !out.contains(secret), "{text} -> {out}");
                }
            }
            let out = error_text(&format!("{beside}https://h/v1/x?session=abc{beside}"), 300);
            assert!(out.contains("https://h/\u{2026}") && !out.contains("session"), "{out}");
        }
        assert_eq!(redact("task-abcdefghijkl FAQ.abcdefghijklmnopqrstuvwx", &[]), "task-abcdefghijkl FAQ.abcdefghijklmnopqrstuvwx");
    }
}
