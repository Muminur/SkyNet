//! Live model catalogs (`catalog.py`): the public model lists of OpenRouter
//! and Vercel AI Gateway, filtered to models that can drive the agent (they
//! take images and call tools). A plain GET with no key, cookie, prompt or
//! screen; cached in `<data dir>/catalog/<vendor>.json` for 24 hours, and the
//! stale cache is used (with its date) when the network fails.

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
        return Err(format!("no public catalog for {vendor:?}; pick one of: {}", CATALOG_VENDORS.join(", ")));
    }
    Ok(format!("{}/models", cfg.base_url(vendor)?))
}

pub fn fetch(url: &str) -> Result<Value, String> {
    let host = crate::config::parse_url(url).map(|u| u.host).unwrap_or_default();
    let resp = http::get(url, &[("accept", "application/json".into())], Some(Duration::from_secs(15)))?;
    if resp.status >= 400 {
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
}
