//! Live model catalogs (`catalog.py`): the public model lists of OpenRouter
//! and Vercel AI Gateway, filtered to models that can drive the agent (they
//! take images and call tools). A plain GET with no key, cookie, prompt or
//! screen; cached in `<data dir>/catalog/<vendor>.json` for 24 hours, and the
//! stale cache is used (with its date) when the network fails. Servers on this
//! computer (Ollama, LM Studio, vLLM, an OpenAI-compatible one) have no public
//! catalog: `local` asks the running server itself.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::config::Config;
use crate::http;

pub const CATALOG_VENDORS: &[&str] = &["openrouter", "vercel"];
pub const TTL_S: f64 = 24.0 * 3600.0;
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
const TESTED: &str = include_str!("../../../../src/skynet/tested_models.json");

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub vision: bool,
    pub tools: bool,
    pub context: i64,
    pub tested: bool,
}

impl Model {
    pub fn drives(&self) -> bool {
        self.vision && self.tools
    }

    fn to_json(&self, with_tested: bool) -> Value {
        let mut v = json!({"id": self.id, "name": self.name, "vision": self.vision, "tools": self.tools,
                           "context": self.context});
        if with_tested {
            v["tested"] = json!(self.tested);
        }
        v
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    pub vendor: String,
    pub models: Vec<Model>,
    /// Epoch seconds.
    pub fetched_at: f64,
    /// network, cache or stale cache, plus any fetch or write failure.
    pub source: String,
}

impl Catalog {
    pub fn filtered(&self, vision: bool, tools: bool) -> Vec<&Model> {
        self.models.iter().filter(|m| (m.vision || !vision) && (m.tools || !tools)).collect()
    }
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v {
        None | Some(Value::Null) => Some(0),
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse().ok(),
        Some(Value::Bool(b)) => Some(*b as i64),
        _ => None,
    }
}

fn openrouter(e: &Value) -> Option<Model> {
    let arch = e.get("architecture").cloned().unwrap_or(json!({}));
    let inputs = strs(arch.get("input_modalities"));
    let mut outputs = strs(arch.get("output_modalities"));
    if arch.get("output_modalities").is_none_or(|v| v.as_array().is_none_or(Vec::is_empty)) {
        outputs = vec!["text".into()];
    }
    if !outputs.iter().any(|o| o == "text") {
        return None;
    }
    let id = id_of(e)?;
    Some(Model {
        name: name_of(e, &id),
        vision: inputs.iter().any(|i| i == "image"),
        tools: strs(e.get("supported_parameters")).iter().any(|p| p == "tools"),
        context: int(e.get("context_length"))?,
        id,
        tested: false,
    })
}

fn vercel(e: &Value) -> Option<Model> {
    if e.get("type").and_then(Value::as_str).unwrap_or("language") != "language" {
        return None;
    }
    let tags = strs(e.get("tags"));
    let mods = e.get("modalities").cloned().unwrap_or(json!({}));
    let mut out = strs(mods.get("output"));
    if out.is_empty() {
        out = vec!["text".into()];
    }
    if !out.iter().any(|o| o == "text") {
        return None;
    }
    let id = id_of(e)?;
    Some(Model {
        name: name_of(e, &id),
        vision: tags.iter().any(|t| t == "vision") || strs(mods.get("input")).iter().any(|i| i == "image"),
        tools: tags.iter().any(|t| t == "tool-use") || strs(e.get("supported_parameters")).iter().any(|p| p == "tools"),
        context: int(e.get("context_window"))?,
        id,
        tested: false,
    })
}

fn id_of(e: &Value) -> Option<String> {
    match e.get("id")? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn name_of(e: &Value, id: &str) -> String {
    match e.get("name") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => id.to_string(),
    }
}

/// The models of a catalog answer, sorted by id.
pub fn parse(vendor: &str, body: &Value) -> Result<Vec<Model>, String> {
    let data = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{vendor} catalog: no model list in the answer"))?;
    let mut out: Vec<Model> = data
        .iter()
        .filter(|e| e.is_object())
        .filter_map(|e| if vendor == "vercel" { vercel(e) } else { openrouter(e) })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Model ids that passed the benchmark (`tested_models.json`).
pub fn tested_ids(vendor: &str) -> Vec<String> {
    serde_json::from_str::<Value>(TESTED)
        .ok()
        .map(|v| strs(v["models"].get(vendor)))
        .unwrap_or_default()
}

pub fn catalog_url(vendor: &str, cfg: &Config) -> Result<String, String> {
    if !CATALOG_VENDORS.contains(&vendor) {
        return Err(format!(
            "no model list for {vendor:?}; pick one of: {}, {}",
            CATALOG_VENDORS.join(", "),
            LOCAL_VENDORS.join(", ")
        ));
    }
    Ok(format!("{}/models", cfg.base_url(vendor)?))
}

// ---------------------------------------------------------------- local servers

/// Vendors that run on this computer (or at an address the user chose) and
/// say themselves which models they serve: `models <vendor>` asks the server,
/// there is no public catalog to read.
pub const LOCAL_VENDORS: &[&str] = &["ollama", "lmstudio", "vllm", "openai-compatible"];

/// The most a local server is given to answer.
const LOCAL_TIMEOUT: Duration = Duration::from_secs(5);

pub fn is_local(vendor: &str) -> bool {
    LOCAL_VENDORS.contains(&vendor)
}

/// How a local server is called, and what to do when it is not running.
fn server_words(vendor: &str) -> (&'static str, &'static str) {
    match vendor {
        "ollama" => ("Ollama", "Start it (ollama serve) and load a model, then run this again."),
        "lmstudio" => ("LM Studio", "Start its server in LM Studio and load a model, then run this again."),
        "vllm" => ("vLLM", "Start it (vllm serve <model>), then run this again."),
        _ => (
            "The OpenAI-compatible server",
            "Start it, or check its address (SKYNET_OPENAI_COMPATIBLE_BASE_URL), then run this again.",
        ),
    }
}

/// "Ollama", "LM Studio", "vLLM" or "The OpenAI-compatible server".
pub fn server_name(vendor: &str) -> &'static str {
    server_words(vendor).0
}

/// A model a local server says it serves.
#[derive(Debug, Clone, PartialEq)]
pub struct Served {
    pub id: String,
    /// Parameters, quantization and size when the server says (Ollama does).
    pub detail: String,
}

/// What a local server answered.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalList {
    pub vendor: String,
    /// Where the server is: its base URL, and for Ollama its root (no `/v1`).
    pub address: String,
    pub models: Vec<Served>,
}

/// Why there is no list to show.
#[derive(Debug, Clone, PartialEq)]
pub enum LocalError {
    /// The configured address cannot be used (cleartext to another computer, credentials in it, none set).
    Address(String),
    /// Nothing answers there.
    NotRunning { vendor: String, address: String },
    /// Something answers, but not with a model list.
    Unlike { address: String, what: String },
}

impl LocalError {
    /// Whether a server is there at all (for programs reading `--json`).
    pub fn running(&self) -> bool {
        matches!(self, LocalError::Unlike { .. })
    }

    pub fn address(&self) -> &str {
        match self {
            LocalError::Address(_) => "",
            LocalError::NotRunning { address, .. } | LocalError::Unlike { address, .. } => address,
        }
    }
}

impl std::fmt::Display for LocalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LocalError::Address(e) => f.write_str(e),
            LocalError::NotRunning { vendor, address } => {
                let (name, how) = server_words(vendor);
                write!(f, "{name} is not running: nothing answers at {address}. {how}")
            }
            LocalError::Unlike { what, .. } => f.write_str(what),
        }
    }
}

/// `12345678` as `12 MB`; decimal units, as Ollama's own list gives them.
fn human_bytes(n: u64) -> String {
    match n {
        0 => String::new(),
        n if n >= 1_000_000_000 => format!("{:.1} GB", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{:.0} MB", n as f64 / 1e6),
        n => format!("{:.0} KB", (n as f64 / 1e3).max(1.0)),
    }
}

/// The models in an Ollama `/api/tags` answer, or None when it is not one.
fn parse_ollama(body: &Value) -> Option<Vec<Served>> {
    let rows = body.get("models")?.as_array()?;
    Some(
        rows.iter()
            .filter_map(|m| {
                let id = m.get("name").or_else(|| m.get("model"))?.as_str()?.to_string();
                let d = m.get("details");
                let text = |k: &str| d.and_then(|d| d.get(k)).and_then(Value::as_str).unwrap_or_default().trim().to_string();
                let tuning = [text("parameter_size"), text("quantization_level")]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let size = human_bytes(m.get("size").and_then(Value::as_u64).unwrap_or(0));
                let detail = [tuning, size].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
                Some(Served { id, detail })
            })
            .collect(),
    )
}

/// The models in an OpenAI-style `/models` answer, or None when it is not one.
fn parse_openai(body: &Value) -> Option<Vec<Served>> {
    let rows = body.get("data")?.as_array()?;
    Some(
        rows.iter()
            .filter_map(|m| m.get("id")?.as_str())
            .map(|id| Served { id: id.to_string(), detail: String::new() })
            .collect(),
    )
}

/// Ask the local server of `vendor` which models it serves: Ollama at
/// `/api/tags` (its own list, beside its OpenAI-compatible `/v1`), the others
/// at `<base URL>/models`. The address is the configured base URL, held to the
/// same rule as every call to it: plain http only to this computer.
pub fn local(vendor: &str, cfg: &Config) -> Result<LocalList, LocalError> {
    let base = cfg.base_url(vendor).map_err(LocalError::Address)?;
    if base.is_empty() {
        return Err(LocalError::Address(format!("no address is set for {vendor} (SKYNET_{}_BASE_URL)", vendor.to_ascii_uppercase().replace('-', "_"))));
    }
    let ollama = vendor == "ollama";
    let (address, url) = if ollama {
        let root = base.strip_suffix("/v1").unwrap_or(&base).to_string();
        let url = format!("{root}/api/tags");
        (root, url)
    } else {
        let url = format!("{base}/models");
        (base, url)
    };
    let mut headers = vec![("accept", "application/json".to_string())];
    if vendor == "openai-compatible"
        && let Some(key) = cfg.api_key("openai-compatible")
    {
        headers.push(("authorization", format!("Bearer {key}")));
    }
    let resp = match http::get(&url, &headers, Some(LOCAL_TIMEOUT)) {
        Ok(r) => r,
        Err(e) if e.starts_with("no server answered") || e.starts_with("cannot resolve") => {
            return Err(LocalError::NotRunning { vendor: vendor.into(), address });
        }
        Err(e) => {
            let what = format!("The server at {address} could not be asked: {e}");
            return Err(LocalError::Unlike { address, what });
        }
    };
    let path = &url[address.len()..];
    if resp.status != 200 {
        let key = if vendor == "openai-compatible" && matches!(resp.status, 401 | 403) {
            " It may want a key: set OPENAI_COMPATIBLE_API_KEY."
        } else {
            ""
        };
        let what = format!("The server at {address} answered HTTP {} to {path}, so there is no model list to show.{key}", resp.status);
        return Err(LocalError::Unlike { address, what });
    }
    let body: Option<Value> = resp.bytes(MAX_BYTES).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let models = body.as_ref().and_then(|b| if ollama { parse_ollama(b) } else { parse_openai(b) });
    match models {
        Some(models) => Ok(LocalList { vendor: vendor.into(), address, models }),
        None => {
            let what = format!("The server at {address} did not answer with a model list at {path}.");
            Err(LocalError::Unlike { address, what })
        }
    }
}

pub fn fetch(url: &str) -> Result<Value, String> {
    let host = crate::config::parse_url(url).map(|u| u.host).unwrap_or_default();
    let mut resp = http::get(url, &[("accept", "application/json".into())], Some(Duration::from_secs(15)))?;
    if resp.status >= 400 {
        resp.finish(); // the models are asked at the same host
        return Err(format!("HTTP {} from {host}", resp.status));
    }
    let body = resp
        .bytes(MAX_BYTES)
        .map_err(|_| format!("catalog from {host} is larger than {} MB", MAX_BYTES >> 20))?;
    serde_json::from_slice(&body).map_err(|_| format!("catalog from {host} is not JSON"))
}

pub fn cache_path(data_dir: &Path, vendor: &str) -> PathBuf {
    data_dir.join("catalog").join(format!("{vendor}.json"))
}

fn read_cache(path: &Path) -> Option<(f64, Vec<Model>)> {
    let data: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let rows = data.get("models")?.as_array()?;
    let mut models = vec![];
    for r in rows {
        let ok = r["id"].as_str().is_some_and(|s| !s.trim().is_empty())
            && r["name"].is_string()
            && r["vision"].is_boolean()
            && r["tools"].is_boolean()
            && r["context"].as_i64().is_some_and(|c| c >= 0)
            && r["context"].is_i64();
        if !ok {
            return None;
        }
        models.push(Model {
            id: r["id"].as_str()?.into(),
            name: r["name"].as_str()?.into(),
            vision: r["vision"].as_bool()?,
            tools: r["tools"].as_bool()?,
            context: r["context"].as_i64()?,
            tested: false,
        });
    }
    Some((data.get("fetched_at")?.as_f64()?, models))
}

fn write_cache(path: &Path, fetched_at: f64, models: &[Model]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let rows: Vec<Value> = models.iter().map(|m| m.to_json(false)).collect();
    let tmp = dir.join(format!(".{}.{}.tmp", path.file_name().unwrap_or_default().to_string_lossy(), crate::ids::hex128()));
    std::fs::write(&tmp, json!({"fetched_at": fetched_at, "models": rows}).to_string())?;
    let mut last = Ok(());
    for delay in [1u64, 4, 16, 32, 0] {
        last = std::fs::rename(&tmp, path);
        if last.is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(delay));
    }
    let _ = std::fs::remove_file(&tmp);
    last
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// The catalog: from the cache when under 24 h old (unless `refresh`), else
/// from the network, else the stale cache with its date.
pub fn load(vendor: &str, cfg: &Config, data_dir: &Path, refresh: bool, t: f64) -> Result<Catalog, String> {
    let url = catalog_url(vendor, cfg)?;
    let path = cache_path(data_dir, vendor);
    let cached = read_cache(&path);
    let mut cat = match &cached {
        Some((at, models)) if !refresh && (0.0..TTL_S).contains(&(t - at)) => Catalog {
            vendor: vendor.into(),
            models: models.clone(),
            fetched_at: *at,
            source: "cache".into(),
        },
        _ => match fetch(&url).and_then(|b| parse(vendor, &b)) {
            Ok(models) => {
                let mut c = Catalog {
                    vendor: vendor.into(),
                    models,
                    fetched_at: t,
                    source: "network".into(),
                };
                if write_cache(&path, t, &c.models).is_err() {
                    c.source = "network (cache write failed)".into();
                }
                c
            }
            Err(reason) => match cached {
                Some((at, models)) => Catalog {
                    vendor: vendor.into(),
                    models,
                    fetched_at: at,
                    source: format!("stale cache (network failed: {reason})"),
                },
                None => {
                    return Err(format!(
                        "could not fetch the {vendor} catalog ({reason}) and there is no cached copy"
                    ));
                }
            },
        },
    };
    let tested = tested_ids(vendor);
    for m in &mut cat.models {
        m.tested = tested.contains(&m.id);
    }
    Ok(cat)
}

/// `YYYY-MM-DD HH:MM UTC`.
pub fn date(epoch: f64) -> String {
    let secs = epoch.max(0.0) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

/// The shape the app reads (`skynet models --json`).
pub fn to_json(cat: &Catalog, models: &[&Model]) -> Value {
    json!({
        "vendor": cat.vendor,
        "fetched_at": date(cat.fetched_at),
        "source": cat.source,
        "models": models.iter().map(|m| m.to_json(true)).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_shapes_and_dates() {
        let or = json!({"data": [
            {"id": "b/vis", "name": "Vis", "architecture": {"input_modalities": ["text", "image"]},
             "supported_parameters": ["tools"], "context_length": 1000},
            {"id": "a/img-out", "architecture": {"output_modalities": ["image"]}},
            {"id": "c/plain"}, "junk", {"name": "no id"}]});
        let m = parse("openrouter", &or).unwrap();
        assert_eq!(m.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["b/vis", "c/plain"]);
        assert!(m[0].drives() && !m[1].drives());
        assert_eq!(m[1].name, "c/plain");
        let v = json!({"data": [{"id": "x", "type": "language", "tags": ["vision", "tool-use"], "context_window": 5},
                                {"id": "e", "type": "embedding"}]});
        let m = parse("vercel", &v).unwrap();
        assert_eq!(m.len(), 1);
        assert!(m[0].drives());
        assert!(parse("vercel", &json!({})).is_err());
        assert_eq!(date(0.0), "1970-01-01 00:00 UTC");
        assert_eq!(date(1_797_513_600.0), "2026-12-17 13:20 UTC");
    }

    #[test]
    fn a_local_servers_list_is_read_as_it_gives_it() {
        assert_eq!(
            [human_bytes(0), human_bytes(900), human_bytes(274_000_000), human_bytes(2_019_393_189)],
            ["", "1 KB", "274 MB", "2.0 GB"]
        );
        let tags = json!({"models": [
            {"name": "a:1", "size": 5_000_000_000u64, "details": {"parameter_size": "7B", "quantization_level": "Q4_0"}},
            {"model": "b:2"}, {"size": 1}, "junk"]});
        let served = |id: &str, detail: &str| Served { id: id.into(), detail: detail.into() };
        assert_eq!(parse_ollama(&tags), Some(vec![served("a:1", "7B Q4_0, 5.0 GB"), served("b:2", "")]));
        assert_eq!(parse_ollama(&json!({"data": []})), None, "not an Ollama list");
        let v1 = json!({"object": "list", "data": [{"id": "m1"}, {"object": "model"}, {"id": "m2", "owned_by": "x"}]});
        assert_eq!(parse_openai(&v1), Some(vec![served("m1", ""), served("m2", "")]));
        assert_eq!(parse_openai(&json!({"models": []})), None, "not an OpenAI list");
        assert!(is_local("ollama") && is_local("openai-compatible") && !is_local("openrouter") && !is_local("openai"));
    }
}
