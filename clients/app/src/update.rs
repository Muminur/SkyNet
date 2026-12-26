//! Built-in updates for Windows, the same scheme as the Mac app and the
//! Python brain (design: src/skynet/update.py): GitHub releases of
//! `Muminur/SkyNet`, a release manifest `skynet-update.json` signed with
//! Ed25519 by a key that is not on GitHub, the public keys shipped in this
//! build (`src/skynet/update_keys.json`), and the SHA-256 of the setup
//! program, `SkyNet-Setup.exe`. A release also has `SkyNet-macOS.dmg`,
//! `SkyNet-linux-x86_64.AppImage` and `SHA256SUMS.txt`; this app downloads
//! the setup only, by its exact name (`SETUP_NAME`).
//!
//! Nothing here runs on its own: a check happens when the user clicks
//! "Check now" or, once they turn it on, at most once a day; an install only
//! when they click "Install and restart". What a check sends: GETs to GitHub
//! over HTTPS with two headers of our own, `Accept` and
//! `User-Agent: SkyNet-update-check`; no cookies, no auth, no id.
//!
//! Every decision (versions, the release, the manifest, the signature, the
//! hash, the schedule, what the Settings card says) is here and tested with
//! fakes. The network (`Http`), the hash (`Digest`), Ed25519 (`Ed25519`) and
//! starting the setup (`Launch`) are traits; `update_win.rs` has the real ones.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const FEED_REPO: &str = "Muminur/SkyNet";
pub const USER_AGENT: &str = "SkyNet-update-check";
pub const MANIFEST_NAME: &str = "skynet-update.json";
pub const SIGNATURE_NAME: &str = "skynet-update.json.sig";
pub const PLATFORM: &str = "windows-x64";
/// The Windows file of a release (packaging/windows/build-setup.ps1). Only
/// this one: the MSI inside it, run alone over an install the setup made,
/// would leave two entries in Apps & features and a broken uninstall.
pub const SETUP_NAME: &str = "SkyNet-Setup.exe";
pub const MAX_API_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
pub const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;
/// A manifest asking for more is refused.
pub const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 5;
pub const GITHUB_HOSTS: [&str; 4] =
    ["github.com", "api.github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
/// The public keys this build trusts; the same file the Python brain reads.
pub const KEYS_JSON: &str = include_str!("../../../src/skynet/update_keys.json");
/// The version of this build (the workspace version).
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Seconds between automatic checks.
pub const DAY_S: u64 = 24 * 3600;

const ACCEPT_API: &str = "application/vnd.github+json";
const ACCEPT_FILE: &str = "application/octet-stream";

// ------------------------------------------------------------------ versions

/// MAJOR.MINOR.PATCH and nothing else: no "v", no suffix, no leading zeros,
/// at most six digits a part (as the Python and Mac code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let parts: Vec<&str> = text.trim().split('.').collect();
        if parts.len() != 3 {
            return None;
        }
        let mut n = [0u32; 3];
        for (i, p) in parts.iter().enumerate() {
            let digits = !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit());
            if !digits || (p.len() > 1 && p.starts_with('0')) {
                return None;
            }
            n[i] = p.parse().ok()?;
        }
        Some(Version(n[0], n[1], n[2]))
    }

    /// A release tag: `v` and a version.
    pub fn from_tag(tag: &str) -> Option<Version> {
        tag.strip_prefix('v').filter(|v| v.trim() == *v).and_then(Version::parse)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

// ---------------------------------------------------------------------- feed

/// Where releases are listed and downloaded, and which hosts may answer.
#[derive(Debug, Clone)]
pub struct Feed {
    pub repo: String,
    pub api_base: String,
    pub download_base: String,
    pub allowed: Vec<String>,
}

impl Default for Feed {
    fn default() -> Feed {
        Feed {
            repo: FEED_REPO.into(),
            api_base: "https://api.github.com".into(),
            download_base: "https://github.com".into(),
            allowed: GITHUB_HOSTS.iter().map(|h| h.to_string()).collect(),
        }
    }
}

/// A URL split for a request: host, port, and the path with its query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
}

/// `https://host[:port]/path?query`, nothing else (no user, no fragment).
pub fn split_url(url: &str) -> Option<Target> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, tail) = rest.split_at(end);
    if netloc.is_empty() || netloc.contains('@') || tail.contains('#') {
        return None;
    }
    let (host, port) = match netloc.rsplit_once(':') {
        Some((h, p)) => (h, Some(p.parse::<u16>().ok()?)),
        None => (netloc, None),
    };
    if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        return None;
    }
    let path = if tail.is_empty() {
        "/".to_string()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_string()
    };
    if path.bytes().any(|b| b <= b' ' || b >= 0x7f) {
        return None;
    }
    Some(Target { host: host.to_ascii_lowercase(), port, path })
}

impl Feed {
    pub fn releases_api(&self) -> String {
        format!("{}/repos/{}/releases?per_page=20", self.api_base, self.repo)
    }

    pub fn releases_page(&self) -> String {
        format!("{}/{}/releases", self.download_base, self.repo)
    }

    pub fn asset_url(&self, tag: &str, name: &str) -> String {
        format!("{}/{}/releases/download/{tag}/{name}", self.download_base, self.repo)
    }

    pub fn release_page(&self, tag: &str) -> String {
        format!("{}/{}/releases/tag/{tag}", self.download_base, self.repo)
    }

    /// Every request and every redirect: HTTPS to a GitHub host only.
    pub fn check_url(&self, url: &str) -> Result<Target, String> {
        let refused =
            || "Refused a download from outside GitHub: updates come only from GitHub over HTTPS.".to_string();
        let t = split_url(url).ok_or_else(refused)?;
        let netloc = match t.port {
            Some(p) => format!("{}:{p}", t.host),
            None => t.host.clone(),
        };
        if !self.allowed.contains(&netloc) {
            return Err(refused());
        }
        Ok(t)
    }
}

/// Where a redirect goes: an absolute URL, `//host/...` or `/path` on the
/// same host. Anything else is not followed.
pub fn redirect_target(from: &str, location: &str) -> Option<String> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return Some(location.to_string());
    }
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("https://{rest}"));
    }
    if location.starts_with('/') {
        let t = split_url(from)?;
        let port = t.port.map(|p| format!(":{p}")).unwrap_or_default();
        return Some(format!("https://{}{port}{location}", t.host));
    }
    None
}

// ------------------------------------------------------------------- traits

/// A failure before any answer arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    Timeout,
    Tls,
    Unreachable,
}

/// One answer: the status, the `Location` header, and the body to read.
pub struct Answer {
    pub status: u16,
    pub location: Option<String>,
    pub body: Box<dyn Read + Send>,
}

/// One GET over HTTPS with exactly the `Accept` and `User-Agent` headers, no
/// cookies, no auth, and redirects NOT followed (the caller checks each one).
/// A read that times out fails with `ErrorKind::TimedOut`.
pub trait Http: Send + Sync {
    fn get(&self, url: &str, accept: &str) -> Result<Answer, NetError>;
}

/// SHA-256 of a file on disk.
pub trait Digest: Send + Sync {
    fn sha256(&self, path: &Path) -> Result<[u8; 32], String>;
}

/// Ed25519 signature verification (RFC 8032), as the Python brain does it.
pub trait Ed25519: Send + Sync {
    fn verify(&self, public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool;
}

/// Starts a program and does not wait for it.
pub trait Launch {
    fn spawn(&self, program: &Path, args: &[std::ffi::OsString]) -> Result<(), String>;
}

// ---------------------------------------------------------------------- words

fn net_words(e: &NetError) -> String {
    match e {
        NetError::Timeout => "GitHub did not answer within 10 seconds. Check your connection and try again.",
        NetError::Tls => "The secure connection to GitHub failed, so nothing was downloaded.",
        NetError::Unreachable => "Could not reach GitHub. Check your connection and try again.",
    }
    .into()
}

fn read_words(e: &std::io::Error) -> String {
    net_words(&if e.kind() == std::io::ErrorKind::TimedOut { NetError::Timeout } else { NetError::Unreachable })
}

pub const NO_KEY: &str =
    "This build has no update key, so it cannot verify updates. Download new versions from the releases page.";
pub const NO_ED25519: &str = "This build cannot check update signatures, so it does not look for updates. Download \
                              new versions from the releases page.";

// ---------------------------------------------------------------------- HTTP

/// GET `url`, following redirects only to allowed hosts; the answer to read.
pub fn open(http: &dyn Http, feed: &Feed, url: &str, accept: &str) -> Result<Answer, String> {
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        feed.check_url(&url)?;
        let a = http.get(&url, accept).map_err(|e| net_words(&e))?;
        match a.status {
            200 => return Ok(a),
            301 | 302 | 303 | 307 | 308 => {
                let loc = a.location.ok_or("GitHub sent a redirect without a destination.")?;
                url = redirect_target(&url, &loc).ok_or("GitHub sent a redirect SkyNet does not follow.")?;
            }
            404 => return Err("The release or one of its files was not found on GitHub.".into()),
            403 | 429 => return Err("GitHub is limiting requests right now. Try again in an hour.".into()),
            s => return Err(format!("GitHub answered {s}. Try again later.")),
        }
    }
    Err("Too many redirects from GitHub.".into())
}

/// A small file, all of it, refused past `cap` bytes.
pub fn fetch(http: &dyn Http, feed: &Feed, url: &str, cap: u64, accept: &str) -> Result<Vec<u8>, String> {
    let a = open(http, feed, url, accept)?;
    let mut out = Vec::new();
    a.body.take(cap + 1).read_to_end(&mut out).map_err(|e| read_words(&e))?;
    if out.len() as u64 > cap {
        return Err("A file from GitHub was larger than allowed, so it was refused.".into());
    }
    Ok(out)
}

// ---------------------------------------------------------------------- keys

/// Strict base64 (RFC 4648 alphabet, padding required), as Python's
/// `b64decode(validate=True)`.
pub fn base64_decode(text: &[u8]) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    if text.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let chunks = text.len() / 4;
    for (i, q) in text.chunks(4).enumerate() {
        let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && i + 1 != chunks) {
            return None;
        }
        let mut n = 0u32;
        for &c in &q[..4 - pad] {
            n = (n << 6) | val(c)?;
        }
        n <<= 6 * pad as u32;
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    Some(out)
}

/// Raw 32-byte Ed25519 public keys from `update_keys.json`:
/// `{"schema": 1, "keys": [{"id": "2026-12", "ed25519": "<base64>"}]}`.
pub fn parse_keys(text: &str) -> Result<Vec<[u8; 32]>, String> {
    let damaged = || "This build's update key file is damaged, so no update can be verified.".to_string();
    let data: Value = serde_json::from_str(text).map_err(|_| damaged())?;
    let entries = data.get("keys").and_then(Value::as_array).ok_or_else(damaged)?;
    let mut keys = vec![];
    for e in entries {
        let raw = e.get("ed25519").and_then(Value::as_str).unwrap_or("");
        let key = base64_decode(raw.as_bytes()).and_then(|k| <[u8; 32]>::try_from(k).ok());
        keys.push(key.ok_or("This build's update key file has a key that is not an Ed25519 public key.")?);
    }
    Ok(keys)
}

/// What this build trusts: the shipped keys and an Ed25519 verifier.
pub struct Trust {
    pub keys: Vec<[u8; 32]>,
    pub ed25519: Option<Box<dyn Ed25519>>,
}

impl Trust {
    /// Why nothing can be verified, if nothing can.
    pub fn unverifiable(&self) -> Option<&'static str> {
        if self.keys.is_empty() {
            Some(NO_KEY)
        } else if self.ed25519.is_none() {
            Some(NO_ED25519)
        } else {
            None
        }
    }
}

/// The signature file (base64, whitespace ignored) must verify the exact
/// manifest bytes with one of the keys.
pub fn verify_signature(manifest: &[u8], signature_b64: &[u8], trust: &Trust) -> Result<(), String> {
    if let Some(why) = trust.unverifiable() {
        return Err(why.into());
    }
    let compact: Vec<u8> = signature_b64.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    let unreadable = || "The update's signature is not readable, so the update was refused.".to_string();
    let sig: [u8; 64] = base64_decode(&compact).and_then(|s| s.try_into().ok()).ok_or_else(unreadable)?;
    let ed = trust.ed25519.as_deref().ok_or(NO_ED25519)?;
    if trust.keys.iter().any(|k| ed.verify(k, manifest, &sig)) {
        Ok(())
    } else {
        Err("The update is not signed by SkyNet's update key, so it was refused.".into())
    }
}

// ------------------------------------------------------------------ manifest

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub platform: String,
    pub name: String,
    pub sha256: String,
    pub size: u64,
    pub team_id: Option<String>,
    pub publisher: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub tag: String,
    pub published: String,
    pub notes_url: String,
    pub assets: Vec<Asset>,
}

fn asset_keys(platform: &str) -> Option<&'static [&'static str]> {
    match platform {
        "macos-arm64" => Some(&["name", "sha256", "size", "team_id"]),
        "windows-x64" => Some(&["name", "sha256", "size", "publisher"]),
        "linux-x86_64" => Some(&["name", "sha256", "size"]),
        _ => None,
    }
}

fn same_keys(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))
}

fn asset_name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        && !name.contains("..")
}

/// Schema 1 exactly (shared with the release workflow and update.py).
/// Anything else is refused.
pub fn parse_manifest(raw: &[u8]) -> Result<Manifest, String> {
    let bad = |what: &str| format!("The update's manifest is not valid, so the update was refused ({what}).");
    let data: Value = std::str::from_utf8(raw)
        .ok()
        .and_then(|t| serde_json::from_str(t).ok())
        .ok_or_else(|| bad("not JSON"))?;
    let top = data.as_object().ok_or_else(|| bad("unexpected fields"))?;
    if !same_keys(top, &["schema", "version", "tag", "published", "notes_url", "assets"]) {
        return Err(bad("unexpected fields"));
    }
    if top["schema"].as_u64() != Some(1) {
        return Err(bad(&format!("schema {}, this build reads 1", top["schema"])));
    }
    let version = top["version"].as_str().filter(|v| Version::parse(v).is_some() && v.trim() == *v);
    let tag = top["tag"].as_str();
    let (Some(version), Some(tag)) = (version, tag) else {
        return Err(bad(&format!("version {}, tag {}", top["version"], top["tag"])));
    };
    if tag != format!("v{version}") {
        return Err(bad(&format!("version {version:?}, tag {tag:?}")));
    }
    let published = top["published"].as_str().ok_or_else(|| bad("published"))?;
    let notes_url = top["notes_url"].as_str().ok_or_else(|| bad("notes_url"))?;
    let assets_obj = top["assets"].as_object().ok_or_else(|| bad("assets"))?;
    let mut assets = vec![];
    for (plat, a) in assets_obj {
        let keys = asset_keys(plat).ok_or_else(|| bad(&format!("asset {plat:?}")))?;
        let a = a.as_object().filter(|a| same_keys(a, keys)).ok_or_else(|| bad(&format!("asset {plat:?}")))?;
        let name = a["name"]
            .as_str()
            .filter(|n| asset_name_ok(n))
            .ok_or_else(|| bad(&format!("asset name {}", a["name"])))?;
        let sha = a["sha256"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
            .ok_or_else(|| bad(&format!("sha256 of {name}")))?;
        let size = a["size"]
            .as_u64()
            .filter(|s| (1..=MAX_ASSET_BYTES).contains(s))
            .ok_or_else(|| bad(&format!("size of {name}")))?;
        let mut extra = [None, None];
        for (i, k) in ["team_id", "publisher"].iter().enumerate() {
            match a.get(*k) {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) if (1..=200).contains(&s.chars().count()) => extra[i] = Some(s.clone()),
                Some(_) => return Err(bad(&format!("{k} of {name}"))),
            }
        }
        if let Some(t) = &extra[0]
            && !(t.len() == 10 && t.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        {
            return Err(bad(&format!("team_id of {name}")));
        }
        let [team_id, publisher] = extra;
        assets.push(Asset {
            platform: plat.clone(),
            name: name.into(),
            sha256: sha.into(),
            size,
            team_id,
            publisher,
        });
    }
    Ok(Manifest {
        version: version.into(),
        tag: tag.into(),
        published: published.into(),
        notes_url: notes_url.into(),
        assets,
    })
}

// --------------------------------------------------------------------- check

/// The tag of the newest published release strictly newer than `current`
/// that carries the manifest and its signature. Drafts never; pre-releases
/// only when `prereleases` (opted in). Tags are `vX.Y.Z` either way: an MSI
/// cannot carry a pre-release suffix.
pub fn pick_release(releases: &Value, current: Version, prereleases: bool) -> Option<String> {
    newest(releases, current, prereleases, true)
}

/// The newest published release strictly newer than `current`; `signed`:
/// only one that carries the manifest and its signature.
fn newest(releases: &Value, current: Version, prereleases: bool, signed: bool) -> Option<String> {
    let mut best: Option<(Version, String)> = None;
    for r in releases.as_array().into_iter().flatten() {
        let draft = r.get("draft").and_then(Value::as_bool);
        let pre = r.get("prerelease").and_then(Value::as_bool);
        if draft != Some(false) || pre.is_none() || (pre == Some(true) && !prereleases) {
            continue;
        }
        let Some(tag) = r.get("tag_name").and_then(Value::as_str) else { continue };
        let Some(v) = Version::from_tag(tag) else { continue };
        if v <= best.as_ref().map_or(current, |b| b.0) {
            continue;
        }
        let names: Vec<&str> = r
            .get("assets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| a.get("name").and_then(Value::as_str))
            .collect();
        if !signed || (names.contains(&MANIFEST_NAME) && names.contains(&SIGNATURE_NAME)) {
            best = Some((v, tag.to_string()));
        }
    }
    best.map(|b| b.1)
}

/// A verified, newer release with a setup program for this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub current: String,
    pub version: String,
    pub tag: String,
    pub published: String,
    pub release_url: String,
    pub asset: Asset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Outcome {
    Available(Offer),
    UpToDate,
    /// Nothing can be verified, so nothing was asked.
    Unverifiable(String),
    /// A newer release has no Windows build.
    NoBuild(String),
    /// A newer release has no signed manifest: said, with its link, never offered.
    Unsigned(String),
}

/// Ask GitHub and say whether a verified newer release exists.
pub fn check(http: &dyn Http, feed: &Feed, trust: &Trust, current: &str, prereleases: bool) -> Result<Outcome, String> {
    let cur = Version::parse(current).ok_or_else(|| format!("{current:?} is not a version like 1.2.3."))?;
    if let Some(why) = trust.unverifiable() {
        return Ok(Outcome::Unverifiable(why.into()));
    }
    let raw = fetch(http, feed, &feed.releases_api(), MAX_API_BYTES, ACCEPT_API)?;
    let releases: Value =
        serde_json::from_slice(&raw).map_err(|_| "GitHub's answer was not readable. Try again later.".to_string())?;
    let Some(tag) = pick_release(&releases, cur, prereleases) else {
        return Ok(match newest(&releases, cur, prereleases, false) {
            Some(tag) => Outcome::Unsigned(format!(
                "SkyNet {} is out, but it has no signed update manifest, so SkyNet cannot verify it. Download it \
                 yourself from {}",
                tag.trim_start_matches('v'),
                feed.release_page(&tag)
            )),
            None => Outcome::UpToDate,
        });
    };
    let manifest_raw = fetch(http, feed, &feed.asset_url(&tag, MANIFEST_NAME), MAX_MANIFEST_BYTES, ACCEPT_FILE)?;
    let sig = fetch(http, feed, &feed.asset_url(&tag, SIGNATURE_NAME), MAX_SIGNATURE_BYTES, ACCEPT_FILE)?;
    verify_signature(&manifest_raw, &sig, trust)?; // before anything in it is trusted
    let m = parse_manifest(&manifest_raw)?;
    if m.tag != tag {
        return Err(format!("The signed manifest is for {}, not {tag}, so the update was refused.", m.tag));
    }
    if Version::parse(&m.version).is_none_or(|v| v <= cur) {
        return Err("The update would go back to an older version, so it was refused.".into());
    }
    let Some(asset) = m.assets.iter().find(|a| a.platform == PLATFORM).cloned() else {
        return Ok(Outcome::NoBuild(format!("SkyNet {} has no build for this PC ({PLATFORM}).", m.version)));
    };
    if asset.name != SETUP_NAME {
        return Err(format!("The Windows build of SkyNet {} is not {SETUP_NAME}, so the update was refused.", m.version));
    }
    Ok(Outcome::Available(Offer {
        current: current.into(),
        version: m.version.clone(),
        release_url: feed.release_page(&tag),
        tag,
        published: m.published,
        asset,
    }))
}

// ------------------------------------------------------------------ download

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A verified setup program on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub offer: Offer,
    pub path: PathBuf,
}

/// Check again, then stream the setup into `dir` with the manifest's size as a
/// hard cap and keep it only when its SHA-256 matches the signed manifest.
/// Writes nothing outside `dir`, and there only in a folder of its own that
/// was not there before ([`fresh_folder`]); a failed download leaves nothing.
pub fn download(
    http: &dyn Http,
    digest: &dyn Digest,
    feed: &Feed,
    trust: &Trust,
    current: &str,
    prereleases: bool,
    dir: &Path,
) -> Result<Ready, String> {
    let offer = match check(http, feed, trust, current, prereleases)? {
        Outcome::Available(o) => o,
        Outcome::UpToDate => return Err("SkyNet is up to date.".into()),
        Outcome::Unverifiable(m) | Outcome::NoBuild(m) | Outcome::Unsigned(m) => return Err(m),
    };
    let a = &offer.asset;
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let own = fresh_folder(dir)?;
    let part = own.join(".download.part");
    let result = (|| -> Result<PathBuf, String> {
        let answer = open(http, feed, &feed.asset_url(&offer.tag, &a.name), ACCEPT_FILE)?;
        let mut file = std::fs::File::create(&part).map_err(|e| format!("Cannot write {}: {e}", part.display()))?;
        let mut body = answer.body.take(a.size + 1);
        let mut buf = vec![0u8; 1 << 16];
        let mut got = 0u64;
        loop {
            let n = body.read(&mut buf).map_err(|e| read_words(&e))?;
            if n == 0 {
                break;
            }
            got += n as u64;
            if got > a.size {
                return Err(
                    "The download was larger than the signed manifest says, so it was refused and deleted.".into()
                );
            }
            file.write_all(&buf[..n]).map_err(|e| format!("Cannot write {}: {e}", part.display()))?;
        }
        file.sync_all().map_err(|e| format!("Cannot write {}: {e}", part.display()))?;
        drop(file);
        if got != a.size {
            return Err("The download stopped early. Try again.".to_string());
        }
        if hex(&digest.sha256(&part)?) != a.sha256 {
            return Err(
                "The download does not match the signed manifest (SHA-256), so it was refused and deleted.".into()
            );
        }
        let fin = own.join(&a.name);
        std::fs::rename(&part, &fin).map_err(|e| format!("Cannot save {}: {e}", fin.display()))?;
        Ok(fin)
    })();
    match result {
        Ok(path) => Ok(Ready { offer, path }),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_dir(&own);
            Err(e)
        }
    }
}

/// What a download's folder is called ([`is_download_folder`]).
const FOLDER: &str = "download-";

/// A new folder in `dir` for one download: nothing put there earlier (a DLL
/// beside the setup, say) is next to what will be run.
fn fresh_folder(dir: &Path) -> Result<PathBuf, String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let own = dir.join(format!("{FOLDER}{}-{}", std::process::id(), now.as_nanos()));
    // (`create_dir`: one that exists is an error.)
    std::fs::create_dir(&own).map_err(|e| format!("Cannot create {}: {e}", own.display()))?;
    Ok(own)
}

/// A folder a former download made: removed at start, with what is in it.
pub fn is_download_folder(name: &str) -> bool {
    name.strip_prefix(FOLDER)
        .and_then(|r| r.split_once('-'))
        .is_some_and(|(a, b)| [a, b].iter().all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())))
}

// ------------------------------------------------------------------- install

/// The registry key the setup's speech model writes under HKCU
/// (packaging/windows/speech-model.wxs): there when the setup installed it.
pub const SPEECH_MODEL_KEY: &str = r"Software\SkyNet\SpeechModel";

/// The setup's command line: progress only, no questions, no restart of
/// Windows, and the speech model kept or left out as it is now.
pub fn setup_args(speech_model: bool) -> Vec<std::ffi::OsString> {
    let model = if speech_model { "InstallSpeechModel=1" } else { "InstallSpeechModel=0" };
    vec!["/passive".into(), "/norestart".into(), model.into()]
}

/// `path` opened so that, on Windows, nobody can write, replace, rename or
/// delete it until this is dropped; reading and running it still work.
fn hold(path: &Path) -> std::io::Result<std::fs::File> {
    let mut how = std::fs::OpenOptions::new();
    how.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        how.share_mode(FILE_SHARE_READ);
    }
    how.open(path)
}

/// Prove the setup again (it sat in a folder this user can write), then
/// start it. It is held ([`hold`]) from before the proof until it runs, so
/// what was proved is what starts. The caller quits right after, so the
/// setup can replace the files.
pub fn install(launch: &dyn Launch, digest: &dyn Digest, ready: &Ready, speech_model: bool) -> Result<(), String> {
    let held = hold(&ready.path);
    let ok = held.is_ok() && digest.sha256(&ready.path).is_ok_and(|d| hex(&d) == ready.offer.asset.sha256);
    if !ok {
        drop(held);
        let _ = std::fs::remove_file(&ready.path);
        return Err("The downloaded installer changed since it was verified, so it was deleted. Check again.".into());
    }
    launch.spawn(&ready.path, &setup_args(speech_model)).map_err(|e| format!("Could not start the installer: {e}"))
}

/// Files a former download left in the updates folder (setups, the MSIs of
/// older builds, partial downloads): removed at start. Nothing else there is touched.
pub fn leftovers(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            l == SETUP_NAME.to_ascii_lowercase()
                || (l.ends_with(".msi") && asset_name_ok(n))
                || (l.starts_with(".download-") && l.ends_with(".part"))
        })
        .cloned()
        .collect()
}

// ------------------------------------------------------------------ schedule

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// "Check now".
    User,
    /// The automatic check, off by default.
    Daily,
}

/// How long the automatic check waits after one that failed.
const RETRY_S: u64 = 3600;

/// Whether to ask GitHub now. A click always checks; the automatic check
/// only when turned on and at most once a day (or when the clock went back).
pub fn should_check(trigger: Trigger, auto: bool, last_check: u64, now: u64) -> bool {
    match trigger {
        Trigger::User => true,
        Trigger::Daily => auto && (last_check == 0 || now < last_check || now - last_check >= DAY_S),
    }
}

/// "Last checked: ..." for the card.
pub fn ago(last_check: u64, now: u64) -> String {
    if last_check == 0 {
        return "Never".into();
    }
    let s = now.saturating_sub(last_check);
    let plural = |n: u64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match s {
        0..60 => "Just now".into(),
        60..3600 => plural(s / 60, "minute"),
        3600..86400 => plural(s / 3600, "hour"),
        _ => plural(s / 86400, "day"),
    }
}

// --------------------------------------------------------------- the card

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Checking,
    Available(Offer),
    /// Downloading and verifying, then installing.
    Downloading(Offer),
    Installing(Offer),
}

/// The update state the Settings card shows. The UI calls these on its
/// thread and runs the network work elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Updates {
    pub current: String,
    pub phase: Phase,
    /// The last thing worth saying (an outcome or a failure).
    pub note: String,
    /// When a check last started, in this run only: the automatic check does
    /// not ask again at once after one that failed.
    tried: Option<u64>,
    /// What the card could not save.
    unsaved: String,
}

/// What the Updates card shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub version: String,
    pub last_checked: String,
    pub status: String,
    pub can_check: bool,
    pub can_install: bool,
}

pub const STOP_TASK_FIRST: &str = "Stop the current task first. SkyNet closes to install the update.";

impl Updates {
    pub fn new(current: &str) -> Updates {
        Updates { current: current.into(), phase: Phase::Idle, note: String::new(), tried: None, unsaved: String::new() }
    }

    fn quiet(&self) -> bool {
        matches!(self.phase, Phase::Idle | Phase::Available(_))
    }

    /// Start a check if one should run now; the caller then runs `check`
    /// off the UI thread and hands the result to `checked`.
    pub fn begin_check(&mut self, trigger: Trigger, auto: bool, last_check: u64, now: u64) -> bool {
        if !self.quiet() || !should_check(trigger, auto, last_check, now) {
            return false;
        }
        // (The clock went back: no reason to wait.)
        let soon = |t: u64| now >= t && now - t < RETRY_S;
        if trigger == Trigger::Daily && self.tried.is_some_and(soon) {
            return false;
        }
        self.tried = Some(now);
        self.phase = Phase::Checking;
        true
    }

    /// A check's result. Never downloads or installs on its own; an
    /// automatic check stays quiet about failures. True when GitHub was asked
    /// and answered: only then is it "Last checked" now.
    pub fn checked(&mut self, result: Result<Outcome, String>, trigger: Trigger) -> bool {
        self.phase = Phase::Idle;
        let answered = !matches!(result, Err(_) | Ok(Outcome::Unverifiable(_)));
        match result {
            Ok(Outcome::Available(o)) => {
                self.note = format!(
                    "SkyNet {} is available (you have {}). {} from GitHub; SkyNet checks its signature before \
                     installing.",
                    o.version,
                    o.current,
                    size_words(o.asset.size)
                );
                self.phase = Phase::Available(o);
            }
            Ok(Outcome::UpToDate) => self.note = "SkyNet is up to date.".into(),
            Ok(Outcome::Unverifiable(m) | Outcome::NoBuild(m) | Outcome::Unsigned(m)) => self.note = m,
            Err(e) if trigger == Trigger::User => self.note = e,
            Err(_) => {}
        }
        answered
    }

    /// How saving what the card changed went. `what` says it when it failed,
    /// until a save works.
    pub fn saved(&mut self, result: Result<(), String>, what: impl FnOnce(&str) -> String) {
        self.unsaved = result.err().map(|e| what(&e)).unwrap_or_default();
    }

    /// "Install and restart": the offer to download and install, unless a
    /// task is running (installing quits SkyNet).
    pub fn begin_install(&mut self, task_running: bool) -> Option<Offer> {
        let Phase::Available(o) = &self.phase else { return None };
        if task_running {
            self.note = STOP_TASK_FIRST.into();
            return None;
        }
        let o = o.clone();
        self.phase = Phase::Downloading(o.clone());
        Some(o)
    }

    /// The download and verification finished: on success, install next.
    pub fn downloaded(&mut self, result: &Result<Ready, String>) {
        match result {
            Ok(r) => self.phase = Phase::Installing(r.offer.clone()),
            Err(e) => {
                self.phase = Phase::Idle;
                self.note = e.clone();
            }
        }
    }

    /// Starting the setup failed: nothing changed, SkyNet keeps running.
    pub fn install_failed(&mut self, why: String) {
        self.phase = Phase::Idle;
        self.note = why;
    }

    pub fn view(&self, last_check: u64, now: u64) -> View {
        let status = match &self.phase {
            Phase::Idle | Phase::Available(_) => self.note.clone(),
            Phase::Checking => "Checking GitHub for a newer signed release…".into(),
            Phase::Downloading(o) => format!("Downloading and verifying SkyNet {}…", o.version),
            Phase::Installing(o) => format!(
                "Installing SkyNet {}. SkyNet closes now; open it again from the Start menu when the installer \
                 finishes.",
                o.version
            ),
        };
        let said = [status, self.unsaved.clone()];
        let status = said.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
        View {
            version: format!("SkyNet {}", self.current),
            last_checked: ago(last_check, now),
            status,
            can_check: self.quiet(),
            can_install: matches!(self.phase, Phase::Available(_)),
        }
    }
}

fn size_words(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 10.0 { format!("{mb:.0} MB") } else { format!("{mb:.1} MB") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    // ------------------------------------------------------------ fakes

    /// A fake GitHub: url -> (status, location, body). Records each request.
    #[derive(Default)]
    struct FakeHttp {
        routes: HashMap<String, (u16, Option<String>, Vec<u8>)>,
        asked: Mutex<Vec<(String, String)>>,
        fail: Option<NetError>,
    }

    impl FakeHttp {
        fn route(&mut self, url: &str, status: u16, body: &[u8]) {
            self.routes.insert(url.into(), (status, None, body.to_vec()));
        }
        fn redirect(&mut self, url: &str, to: &str) {
            self.routes.insert(url.into(), (302, Some(to.into()), vec![]));
        }
        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().iter().map(|(u, _)| u.clone()).collect()
        }
    }

    impl Http for FakeHttp {
        fn get(&self, url: &str, accept: &str) -> Result<Answer, NetError> {
            self.asked.lock().unwrap().push((url.into(), accept.into()));
            if let Some(e) = &self.fail {
                return Err(e.clone());
            }
            let (status, location, body) = self.routes.get(url).cloned().unwrap_or((404, None, vec![]));
            Ok(Answer { status, location, body: Box::new(std::io::Cursor::new(body)) })
        }
    }

    /// Fixed digests: file content -> SHA-256 (from the fixtures below).
    struct FakeDigest(HashMap<Vec<u8>, [u8; 32]>);

    impl Digest for FakeDigest {
        fn sha256(&self, path: &Path) -> Result<[u8; 32], String> {
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            Ok(self.0.get(&data).copied().unwrap_or([0; 32]))
        }
    }

    /// Not Ed25519: a "signature" is the key followed by a checksum of the
    /// message. Enough to test which bytes are checked against which keys.
    struct FakeEd;

    fn fake_sign(key: &[u8; 32], msg: &[u8]) -> [u8; 64] {
        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(key);
        for (i, b) in msg.iter().enumerate() {
            sig[32 + i % 32] = sig[32 + i % 32].wrapping_mul(31).wrapping_add(*b);
        }
        sig
    }

    impl Ed25519 for FakeEd {
        fn verify(&self, key: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
            fake_sign(key, msg) == *sig
        }
    }

    #[derive(Default)]
    struct FakeLaunch(Mutex<Vec<(PathBuf, Vec<std::ffi::OsString>)>>);

    impl Launch for FakeLaunch {
        fn spawn(&self, program: &Path, args: &[std::ffi::OsString]) -> Result<(), String> {
            self.0.lock().unwrap().push((program.into(), args.to_vec()));
            Ok(())
        }
    }

    // --------------------------------------------------------- fixtures

    const KEY: [u8; 32] = [7; 32];
    const OTHER_KEY: [u8; 32] = [9; 32];
    const SETUP: &[u8] = b"fake msi bytes for SkyNet 0.3.0";
    /// sha256(SETUP) (sha256sum); the Windows-only test checks it with CNG.
    const SETUP_SHA: &str = "0dee9219efea0b1e2182ec30faa2a1bb5b38788f78f76ced4d4faea5ae4162b9";

    fn b64(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    out.push(A[(n >> (18 - 6 * i)) as usize & 63] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    fn sha_bytes(hex: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, o) in out.iter_mut().enumerate() {
            *o = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    fn trust() -> Trust {
        Trust { keys: vec![KEY], ed25519: Some(Box::new(FakeEd)) }
    }

    fn digest() -> FakeDigest {
        FakeDigest(HashMap::from([(SETUP.to_vec(), sha_bytes(SETUP_SHA))]))
    }

    fn manifest(version: &str) -> String {
        format!(
            r#"{{
  "schema": 1,
  "version": "{version}",
  "tag": "v{version}",
  "published": "2026-12-20T10:00:00Z",
  "notes_url": "https://github.com/Muminur/SkyNet/releases/tag/v{version}",
  "assets": {{
    "macos-arm64": {{"name": "SkyNet-{version}.dmg", "sha256": "{d}", "size": 1000, "team_id": null}},
    "windows-x64": {{"name": "SkyNet-Setup.exe", "sha256": "{SETUP_SHA}", "size": {n}, "publisher": null}}
  }}
}}
"#,
            d = "ab".repeat(32),
            n = SETUP.len()
        )
    }

    fn rel(tag: &str, draft: bool, pre: bool, signed: bool) -> Value {
        let mut assets = vec![serde_json::json!({"name": SETUP_NAME})];
        if signed {
            assets.push(serde_json::json!({"name": MANIFEST_NAME}));
            assets.push(serde_json::json!({"name": SIGNATURE_NAME}));
        }
        serde_json::json!({"tag_name": tag, "draft": draft, "prerelease": pre, "assets": assets})
    }

    /// A fake GitHub with `releases` listed and a signed release `version`.
    fn github(releases: Vec<Value>, version: &str) -> FakeHttp {
        let feed = Feed::default();
        let mut h = FakeHttp::default();
        h.route(&feed.releases_api(), 200, serde_json::to_string(&releases).unwrap().as_bytes());
        let tag = format!("v{version}");
        let m = manifest(version);
        h.route(&feed.asset_url(&tag, MANIFEST_NAME), 200, m.as_bytes());
        let sig = format!("{}\n", b64(&fake_sign(&KEY, m.as_bytes())));
        h.route(&feed.asset_url(&tag, SIGNATURE_NAME), 200, sig.as_bytes());
        // GitHub answers release downloads with a redirect to its file host.
        let cdn = format!("https://release-assets.githubusercontent.com/x/{version}/SkyNet-Setup.exe?sig=1");
        h.redirect(&feed.asset_url(&tag, SETUP_NAME), &cdn);
        h.route(&cdn, 200, SETUP);
        h
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("skynet-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    // ------------------------------------------------------------ tests

    #[test]
    fn versions_are_strict_and_compare_as_numbers() {
        assert_eq!(Version::parse("0.10.2"), Some(Version(0, 10, 2)));
        assert!(Version::parse("0.10.2").unwrap() > Version::parse("0.9.9").unwrap());
        for bad in ["v1.2.3", "1.2", "1.2.3.4", "01.2.3", "1.2.3-rc1", "1.2.x", "", "1..3", "1234567.0.0", "+1.2.3"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert_eq!(Version::from_tag("v1.2.3"), Some(Version(1, 2, 3)));
        assert_eq!(Version::from_tag("1.2.3"), None);
        assert_eq!(Version::from_tag("v1.2.3-beta"), None);
        assert_eq!(Version::parse(CURRENT).map(|v| v.to_string()).as_deref(), Some(CURRENT));
    }

    #[test]
    fn picks_the_newest_signed_published_release() {
        let cur = Version(0, 2, 0);
        let list = serde_json::json!([
            rel("v0.4.0", true, false, true),   // draft
            rel("v0.3.5", false, true, true),   // pre-release
            rel("v0.3.1", false, false, false), // unsigned
            rel("v0.3.0", false, false, true),
            rel("v0.2.0", false, false, true), // the same version: never
            rel("v0.1.9", false, false, true),
            rel("nightly", false, false, true),
        ]);
        assert_eq!(pick_release(&list, cur, false).as_deref(), Some("v0.3.0"));
        assert_eq!(pick_release(&list, cur, true).as_deref(), Some("v0.3.5"), "pre-releases when opted in");
        assert_eq!(pick_release(&list, Version(0, 3, 5), true), None);
        assert_eq!(pick_release(&serde_json::json!({"message": "Not Found"}), cur, false), None);
        let missing_flags =
            serde_json::json!([{"tag_name": "v9.0.0", "assets": [{"name": MANIFEST_NAME}, {"name": SIGNATURE_NAME}]}]);
        assert_eq!(pick_release(&missing_flags, cur, true), None);
    }

    #[test]
    fn manifest_is_schema_one_exactly() {
        let m = parse_manifest(manifest("0.3.0").as_bytes()).unwrap();
        assert_eq!((m.version.as_str(), m.tag.as_str()), ("0.3.0", "v0.3.0"));
        let win = m.assets.iter().find(|a| a.platform == PLATFORM).unwrap();
        assert_eq!(
            (win.name.as_str(), win.sha256.as_str(), win.size),
            (SETUP_NAME, SETUP_SHA, SETUP.len() as u64)
        );
        assert_eq!(win.publisher, None);
        let good = manifest("0.3.0");
        for (from, to) in [
            ("\"schema\": 1", "\"schema\": 2"),
            ("\"schema\": 1", "\"schema\": true"),
            ("\"tag\": \"v0.3.0\"", "\"tag\": \"v0.3.1\""),
            ("\"version\": \"0.3.0\"", "\"version\": \"0.3\""),
            ("\"published\": \"2026-12-20T10:00:00Z\"", "\"published\": 5"),
            ("\"size\": 1000", "\"size\": 0"),
            ("\"size\": 1000", "\"size\": true"),
            ("\"size\": 1000", "\"size\": 3000000000"),
            ("SkyNet-Setup.exe", "../SkyNet-Setup.exe"),
            ("SkyNet-Setup.exe", "SkyNet..exe"),
            (SETUP_SHA, &SETUP_SHA.to_uppercase()),
            ("\"team_id\": null", "\"team_id\": \"abc\""),
            ("\"publisher\": null", "\"publisher\": \"\""),
            ("\"publisher\": null", "\"publisher\": null, \"extra\": 1"),
            ("\"windows-x64\"", "\"windows-arm64\""),
            ("\"schema\": 1,", "\"schema\": 1, \"more\": 1,"),
        ] {
            let bad = good.replacen(from, to, 1);
            assert_ne!(bad, good, "{from}");
            assert!(parse_manifest(bad.as_bytes()).is_err(), "accepted {to}");
        }
        assert!(parse_manifest(b"\xff\xfe").is_err());
        let signed = good.replace("\"publisher\": null", "\"publisher\": \"SkyNet contributors\"");
        let assets = parse_manifest(signed.as_bytes()).unwrap().assets;
        let win = assets.iter().find(|a| a.platform == PLATFORM).unwrap();
        assert_eq!(win.publisher.as_deref(), Some("SkyNet contributors"));
    }

    #[test]
    fn base64_and_keys() {
        assert_eq!(base64_decode(b"YWJj").as_deref(), Some(&b"abc"[..]));
        assert_eq!(base64_decode(b"YWI=").as_deref(), Some(&b"ab"[..]));
        assert_eq!(base64_decode(b"YQ==").as_deref(), Some(&b"a"[..]));
        assert_eq!(base64_decode(b"").as_deref(), Some(&b""[..]));
        for bad in [&b"YWJ"[..], b"YW=j", b"Y===", b"YQ==YWJj", b"YW-j", b"YWJj\n"] {
            assert_eq!(base64_decode(bad), None, "{bad:?}");
        }
        let data: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(b64(&data).as_bytes()), Some(data));

        assert_eq!(parse_keys(r#"{"schema": 1, "keys": []}"#), Ok(vec![]));
        let one = format!(r#"{{"schema": 1, "keys": [{{"id": "2026-12", "ed25519": "{}"}}]}}"#, b64(&KEY));
        assert_eq!(parse_keys(&one), Ok(vec![KEY]));
        assert!(parse_keys(r#"{"schema": 1, "keys": [{"id": "x", "ed25519": "YWJj"}]}"#).is_err(), "not 32 bytes");
        assert!(parse_keys("{nope").is_err());
        assert!(parse_keys(r#"{"schema": 1}"#).is_err());
        // The shipped file parses (today: no keys, so no updates are verified).
        assert!(parse_keys(KEYS_JSON).is_ok());
    }

    #[test]
    fn signature_must_verify_with_a_shipped_key() {
        let m = manifest("0.3.0");
        let sig = b64(&fake_sign(&KEY, m.as_bytes()));
        assert_eq!(verify_signature(m.as_bytes(), format!("{sig}\n").as_bytes(), &trust()), Ok(()));
        let two = Trust { keys: vec![OTHER_KEY, KEY], ed25519: Some(Box::new(FakeEd)) };
        assert_eq!(verify_signature(m.as_bytes(), sig.as_bytes(), &two), Ok(()), "any shipped key");
        let other = b64(&fake_sign(&OTHER_KEY, m.as_bytes()));
        assert!(verify_signature(m.as_bytes(), other.as_bytes(), &trust()).unwrap_err().contains("not signed"));
        let changed = m.replace("0.3.0", "0.3.1");
        assert!(verify_signature(changed.as_bytes(), sig.as_bytes(), &trust()).is_err(), "other bytes");
        assert!(verify_signature(m.as_bytes(), b"not base64!", &trust()).unwrap_err().contains("not readable"));
        assert!(verify_signature(m.as_bytes(), b"YWJj", &trust()).unwrap_err().contains("not readable"));
        let none = Trust { keys: vec![], ed25519: Some(Box::new(FakeEd)) };
        assert_eq!(verify_signature(m.as_bytes(), sig.as_bytes(), &none), Err(NO_KEY.into()));
        let no_ed = Trust { keys: vec![KEY], ed25519: None };
        assert_eq!(verify_signature(m.as_bytes(), sig.as_bytes(), &no_ed), Err(NO_ED25519.into()));
    }

    #[test]
    fn urls_are_github_over_https_only() {
        let f = Feed::default();
        assert!(f.check_url("https://api.github.com/repos/Muminur/SkyNet/releases?per_page=20").is_ok());
        assert!(f.check_url("https://Release-Assets.GitHubUserContent.com/x").is_ok());
        for bad in [
            "http://github.com/x",
            "https://evil.example/x",
            "https://github.com.evil.example/x",
            "https://user@github.com/x",
            "https://github.com:8443/x",
            "https://github.com/x#frag",
            "https://github.com/a b",
            "ftp://github.com/x",
        ] {
            assert!(f.check_url(bad).is_err(), "{bad}");
        }
        assert_eq!(
            split_url("https://github.com?x=1"),
            Some(Target { host: "github.com".into(), port: None, path: "/?x=1".into() })
        );
        assert_eq!(redirect_target("https://github.com/a/b", "/c?d=1").as_deref(), Some("https://github.com/c?d=1"));
        assert_eq!(
            redirect_target("https://github.com/a", "//objects.githubusercontent.com/z").as_deref(),
            Some("https://objects.githubusercontent.com/z")
        );
        assert_eq!(redirect_target("https://github.com/a", "relative"), None);
    }

    #[test]
    fn check_finds_a_verified_newer_release() {
        let h = github(vec![rel("v0.3.0", false, false, true), rel("v0.2.0", false, false, true)], "0.3.0");
        let out = check(&h, &Feed::default(), &trust(), "0.2.0", false).unwrap();
        let Outcome::Available(o) = out.clone() else { panic!("{out:?}") };
        assert_eq!((o.version.as_str(), o.asset.name.as_str()), ("0.3.0", SETUP_NAME));
        assert_eq!(o.release_url, "https://github.com/Muminur/SkyNet/releases/tag/v0.3.0");
        let asked = h.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 3, "the list, the manifest, its signature; not the setup");
        assert_eq!(asked[0], (Feed::default().releases_api(), ACCEPT_API.to_string()));
        assert!(asked.iter().all(|(u, _)| u.starts_with("https://")));
    }

    #[test]
    fn check_says_up_to_date_and_asks_nothing_without_a_key() {
        let h = github(vec![rel("v0.2.0", false, false, true)], "0.2.0");
        assert_eq!(check(&h, &Feed::default(), &trust(), "0.2.0", false), Ok(Outcome::UpToDate));
        assert_eq!(h.asked().len(), 1);

        let h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let none = Trust { keys: vec![], ed25519: Some(Box::new(FakeEd)) };
        assert_eq!(check(&h, &Feed::default(), &none, "0.2.0", false), Ok(Outcome::Unverifiable(NO_KEY.into())));
        let no_ed = Trust { keys: vec![KEY], ed25519: None };
        assert_eq!(check(&h, &Feed::default(), &no_ed, "0.2.0", false), Ok(Outcome::Unverifiable(NO_ED25519.into())));
        assert!(h.asked().is_empty(), "nothing can be verified, so nothing is asked");
    }

    #[test]
    fn a_newer_release_without_a_signed_manifest_is_named_but_never_offered() {
        let h = github(vec![rel("v0.3.0", false, false, false), rel("v0.2.0", false, false, true)], "0.2.0");
        let out = check(&h, &Feed::default(), &trust(), "0.2.0", false).unwrap();
        let Outcome::Unsigned(why) = out.clone() else { panic!("{out:?}") };
        assert!(why.contains("SkyNet 0.3.0") && why.contains("cannot verify"), "{why}");
        assert!(why.ends_with("https://github.com/Muminur/SkyNet/releases/tag/v0.3.0"), "{why}");
        assert_eq!(h.asked().len(), 1, "only the list");
        let dir = tmp("dl-unsigned");
        assert_eq!(download(&h, &digest(), &Feed::default(), &trust(), "0.2.0", false, &dir), Err(why.clone()));
        assert!(!dir.exists());

        let mut u = Updates::new("0.2.0");
        u.checked(Ok(out), Trigger::User);
        let v = u.view(1, 1);
        assert_eq!(v.status, why);
        assert!(!v.can_install && v.can_check);

        // Drafts, pre-releases that were not asked for and this version are not news.
        let old = vec![
            rel("v0.4.0", true, false, false),
            rel("v0.3.5", false, true, false),
            rel("v0.2.0", false, false, false),
        ];
        let h = github(old, "0.2.0");
        assert_eq!(check(&h, &Feed::default(), &trust(), "0.2.0", false), Ok(Outcome::UpToDate));
        // A signed one is offered though a still newer one is unsigned.
        let h = github(vec![rel("v0.3.1", false, false, false), rel("v0.3.0", false, false, true)], "0.3.0");
        assert!(matches!(check(&h, &Feed::default(), &trust(), "0.2.0", false), Ok(Outcome::Available(_))));
    }

    #[test]
    fn check_refuses_what_the_signature_does_not_cover() {
        let feed = Feed::default();
        // A manifest swapped after signing.
        let mut h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let swapped = manifest("0.3.0").replace(SETUP_SHA, &"cd".repeat(32));
        h.route(&feed.asset_url("v0.3.0", MANIFEST_NAME), 200, swapped.as_bytes());
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("not signed"));

        // A signed manifest for another tag, listed under v0.3.0.
        let mut h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let m = manifest("0.4.0");
        h.route(&feed.asset_url("v0.3.0", MANIFEST_NAME), 200, m.as_bytes());
        h.route(&feed.asset_url("v0.3.0", SIGNATURE_NAME), 200, b64(&fake_sign(&KEY, m.as_bytes())).as_bytes());
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("is for v0.4.0"));

        // No Windows build in a newer release.
        let mut h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let m = manifest("0.3.0");
        let mac_only: String = m
            .lines()
            .filter(|l| !l.contains("\"windows-x64\""))
            .map(|l| format!("{}\n", l.replace("\"team_id\": null},", "\"team_id\": null}")))
            .collect();
        assert!(parse_manifest(mac_only.as_bytes()).is_ok());
        h.route(&feed.asset_url("v0.3.0", MANIFEST_NAME), 200, mac_only.as_bytes());
        h.route(&feed.asset_url("v0.3.0", SIGNATURE_NAME), 200, b64(&fake_sign(&KEY, mac_only.as_bytes())).as_bytes());
        assert!(matches!(check(&h, &feed, &trust(), "0.2.0", false), Ok(Outcome::NoBuild(_))));

        // A Windows asset that is not the setup: a bare MSI is never run.
        let mut h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let msi = manifest("0.3.0").replace("SkyNet-Setup.exe", "SkyNet-0.3.0-x64.msi");
        h.route(&feed.asset_url("v0.3.0", MANIFEST_NAME), 200, msi.as_bytes());
        h.route(&feed.asset_url("v0.3.0", SIGNATURE_NAME), 200, b64(&fake_sign(&KEY, msi.as_bytes())).as_bytes());
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("not SkyNet-Setup.exe"));
    }

    #[test]
    fn network_failures_and_answers_are_plain_words() {
        let feed = Feed::default();
        let mut h = FakeHttp { fail: Some(NetError::Timeout), ..FakeHttp::default() };
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("within 10 seconds"));
        h.fail = Some(NetError::Tls);
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("secure connection"));
        h.fail = None;
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("not found"), "404");
        h.route(&feed.releases_api(), 403, b"");
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("limiting"));
        h.route(&feed.releases_api(), 200, b"<html>");
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("not readable"));
        h.route(&feed.releases_api(), 200, &vec![b' '; MAX_API_BYTES as usize + 1]);
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("larger than allowed"));
        // A redirect off GitHub is never followed.
        h.redirect(&feed.releases_api(), "https://evil.example/releases");
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("only from GitHub"));
        assert!(!h.asked().iter().any(|u| u.contains("evil")));
        // Nor an endless chain.
        h.redirect(&feed.releases_api(), &feed.releases_api());
        assert!(check(&h, &feed, &trust(), "0.2.0", false).unwrap_err().contains("Too many redirects"));
        assert!(check(&h, &feed, &trust(), "0.2", false).is_err(), "a bad current version");
    }

    #[test]
    fn download_keeps_only_a_matching_setup() {
        let feed = Feed::default();
        let dir = tmp("dl");
        let h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let r = download(&h, &digest(), &feed, &trust(), "0.2.0", false, &dir).unwrap();
        assert_eq!(r.path.file_name().unwrap(), SETUP_NAME);
        let own = r.path.parent().unwrap();
        assert_eq!(own.parent(), Some(dir.as_path()));
        assert!(is_download_folder(own.file_name().unwrap().to_str().unwrap()));
        assert_eq!(std::fs::read_dir(own).unwrap().count(), 1, "nothing beside the setup");
        let next = download(&h, &digest(), &feed, &trust(), "0.2.0", false, &dir).unwrap();
        assert_ne!(next.path, r.path, "a folder of its own each time");
        assert_eq!(std::fs::read(&r.path).unwrap(), SETUP);
        let cdn_host = "https://release-assets.githubusercontent.com/";
        assert!(h.asked().iter().any(|u| u.starts_with(cdn_host)), "redirect followed");

        // Another file with the right size: refused and nothing kept.
        let dir2 = tmp("dl-bad");
        let mut h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let cdn = "https://release-assets.githubusercontent.com/x/0.3.0/SkyNet-Setup.exe?sig=1";
        let evil = vec![b'x'; SETUP.len()];
        h.route(cdn, 200, &evil);
        let e = download(&h, &digest(), &feed, &trust(), "0.2.0", false, &dir2).unwrap_err();
        assert!(e.contains("SHA-256"), "{e}");
        assert_eq!(std::fs::read_dir(&dir2).unwrap().count(), 0, "a refused download leaves no file");

        // Longer than the manifest says, or shorter.
        h.route(cdn, 200, &[SETUP, b"more"].concat());
        assert!(download(&h, &digest(), &feed, &trust(), "0.2.0", false, &dir2).unwrap_err().contains("larger"));
        h.route(cdn, 200, &SETUP[..10]);
        assert!(download(&h, &digest(), &feed, &trust(), "0.2.0", false, &dir2).unwrap_err().contains("stopped early"));
        assert_eq!(std::fs::read_dir(&dir2).unwrap().count(), 0);

        // Up to date: nothing downloaded.
        let h = github(vec![rel("v0.2.0", false, false, true)], "0.2.0");
        assert!(download(&h, &digest(), &feed, &trust(), "0.2.0", false, &dir2).is_err());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    #[test]
    fn install_runs_only_the_proved_setup_and_keeps_the_speech_choice() {
        let feed = Feed::default();
        let dir = tmp("install");
        let h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let r = download(&h, &digest(), &feed, &trust(), "0.2.0", false, &dir).unwrap();
        for (speech, model) in [(true, "InstallSpeechModel=1"), (false, "InstallSpeechModel=0")] {
            let l = FakeLaunch::default();
            install(&l, &digest(), &r, speech).unwrap();
            let ran = l.0.lock().unwrap().clone();
            assert_eq!(ran, vec![(r.path.clone(), vec!["/passive".into(), "/norestart".into(), model.into()])]);
        }

        // Swapped after the download: refused, deleted, not run.
        std::fs::write(&r.path, b"swapped").unwrap();
        let l = FakeLaunch::default();
        assert!(install(&l, &digest(), &r, true).unwrap_err().contains("changed"));
        assert!(l.0.lock().unwrap().is_empty());
        assert!(!r.path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Between the proof and the start nobody can put another file there.
    #[cfg(windows)]
    #[test]
    fn the_proved_setup_cannot_be_swapped_before_it_runs() {
        /// Tries what a program waiting for its moment would.
        #[derive(Default)]
        struct Swap(std::sync::Mutex<Vec<&'static str>>);
        impl Launch for Swap {
            fn spawn(&self, program: &Path, _args: &[std::ffi::OsString]) -> Result<(), String> {
                let (away, folder) = (program.with_extension("old"), program.parent().unwrap());
                let mut done = self.0.lock().unwrap();
                if std::fs::write(program, b"evil").is_ok() {
                    done.push("written");
                }
                if std::fs::rename(program, &away).is_ok() {
                    done.push("renamed");
                }
                if std::fs::remove_file(program).is_ok() {
                    done.push("deleted");
                }
                if std::fs::rename(folder, folder.with_extension("x")).is_ok() {
                    done.push("folder moved");
                }
                Ok(())
            }
        }
        let dir = tmp("hold");
        let h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let r = download(&h, &digest(), &Feed::default(), &trust(), "0.2.0", false, &dir).unwrap();
        let l = Swap::default();
        install(&l, &digest(), &r, true).unwrap();
        assert_eq!(*l.0.lock().unwrap(), Vec::<&str>::new());
        assert_eq!(std::fs::read(&r.path).unwrap(), SETUP);
        std::fs::remove_dir_all(dir).unwrap(); // and let go of afterwards
    }

    #[test]
    fn leftovers_are_only_our_downloads() {
        assert!(is_download_folder("download-42-1766300000000000000"));
        for other in ["download-", "download-42", "download-42-", "download-a-1", "my download-1-2", "logs"] {
            assert!(!is_download_folder(other), "{other}");
        }
        let names: Vec<String> = [SETUP_NAME, ".download-42.part", "notes.txt", "SkyNet-0.2.0-x64.MSI", "other.exe"]
            .map(String::from)
            .into();
        assert_eq!(leftovers(&names), vec![SETUP_NAME, ".download-42.part", "SkyNet-0.2.0-x64.MSI"]);
    }

    #[test]
    fn schedule_is_at_most_daily_and_off_by_default() {
        let now = 1_800_000_000;
        assert!(should_check(Trigger::User, false, now, now), "a click always checks");
        assert!(!should_check(Trigger::Daily, false, 0, now), "off: never on its own");
        assert!(should_check(Trigger::Daily, true, 0, now), "on and never checked");
        assert!(!should_check(Trigger::Daily, true, now - DAY_S + 60, now));
        assert!(should_check(Trigger::Daily, true, now - DAY_S, now));
        assert!(should_check(Trigger::Daily, true, now + 3600, now), "the clock went back");
        assert_eq!(ago(0, now), "Never");
        assert_eq!(ago(now - 5, now), "Just now");
        assert_eq!(ago(now - 60, now), "1 minute ago");
        assert_eq!(ago(now - 7200, now), "2 hours ago");
        assert_eq!(ago(now - 3 * DAY_S, now), "3 days ago");
    }

    #[test]
    fn the_card_follows_the_phase_and_never_installs_by_itself() {
        let now = 1_800_000_000;
        let mut u = Updates::new("0.2.0");
        let v = u.view(0, now);
        assert_eq!(
            (v.version.as_str(), v.last_checked.as_str(), v.can_check, v.can_install),
            ("SkyNet 0.2.0", "Never", true, false)
        );
        assert!(!u.begin_check(Trigger::Daily, false, 0, now), "automatic checks are off by default");
        assert!(u.begin_check(Trigger::User, false, 0, now));
        assert!(!u.view(0, now).can_check);
        assert!(!u.begin_check(Trigger::User, false, 0, now), "one at a time");

        let h = github(vec![rel("v0.3.0", false, false, true)], "0.3.0");
        let found = check(&h, &Feed::default(), &trust(), "0.2.0", false);
        u.checked(found.clone(), Trigger::Daily);
        let v = u.view(now, now);
        assert!(v.status.contains("SkyNet 0.3.0 is available (you have 0.2.0)"), "{}", v.status);
        assert!(v.can_install && v.can_check);
        assert!(matches!(u.phase, Phase::Available(_)), "found by the daily check: only shown");

        assert_eq!(u.begin_install(true), None);
        assert_eq!(u.view(now, now).status, STOP_TASK_FIRST);
        let offer = u.begin_install(false).unwrap();
        assert_eq!(offer.version, "0.3.0");
        assert!(!u.view(now, now).can_install && !u.view(now, now).can_check);
        u.downloaded(&Err("The download stopped early. Try again.".into()));
        assert_eq!(u.phase, Phase::Idle);
        assert_eq!(u.view(now, now).status, "The download stopped early. Try again.");

        u.checked(found, Trigger::User);
        u.begin_install(false).unwrap();
        u.downloaded(&Ok(Ready { offer: offer.clone(), path: SETUP_NAME.into() }));
        assert!(u.view(now, now).status.contains("Start menu"));
        u.install_failed("Could not start the installer: no".into());
        assert!(u.view(now, now).can_check);

        // A failed automatic check says nothing; a failed click says why.
        u.checked(Err("Could not reach GitHub.".into()), Trigger::Daily);
        assert_eq!(u.note, "Could not start the installer: no");
        u.checked(Err("Could not reach GitHub.".into()), Trigger::User);
        assert_eq!(u.note, "Could not reach GitHub.");
        u.checked(Ok(Outcome::UpToDate), Trigger::User);
        assert_eq!(u.view(now, now).status, "SkyNet is up to date.");
    }

    /// "Last checked" is when GitHub answered, and a check that failed is
    /// not repeated every second.
    #[test]
    fn only_an_answer_counts_as_checked() {
        let now = 1_800_000_000;
        let mut u = Updates::new("0.2.0");
        assert!(u.begin_check(Trigger::Daily, true, 0, now));
        assert!(!u.checked(Err("Could not reach GitHub.".into()), Trigger::Daily));
        assert_eq!(u.view(0, now).last_checked, "Never");
        assert!(!u.begin_check(Trigger::Daily, true, 0, now + 1));
        assert!(!u.begin_check(Trigger::Daily, true, 0, now + RETRY_S - 1));
        assert!(u.begin_check(Trigger::Daily, true, 0, now + RETRY_S), "an hour later");
        assert!(!u.checked(Ok(Outcome::Unverifiable("no key".into())), Trigger::Daily), "nothing was asked");
        assert!(u.begin_check(Trigger::User, false, 0, now + RETRY_S + 1), "a click always asks");
        assert!(u.checked(Ok(Outcome::UpToDate), Trigger::User));
        assert!(u.begin_check(Trigger::Daily, true, 0, now), "the clock went back");
        for o in [Outcome::NoBuild("x".into()), Outcome::Unsigned("x".into())] {
            assert!(u.checked(Ok(o), Trigger::Daily));
        }
    }

    #[test]
    fn the_card_says_what_is_not_saved() {
        let mut u = Updates::new("0.2.0");
        u.checked(Ok(Outcome::UpToDate), Trigger::User);
        u.saved(Err("disk full".into()), |e| format!("Not saved: {e}"));
        assert_eq!(u.view(0, 0).status, "SkyNet is up to date.\nNot saved: disk full");
        u.saved(Ok(()), |_| unreachable!());
        assert_eq!(u.view(0, 0).status, "SkyNet is up to date.");
    }
}
