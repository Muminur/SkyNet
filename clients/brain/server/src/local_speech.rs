//! Speech-to-text on this computer (`audio/local_speech.py`): a small
//! catalog of open models, pinned to one revision and checked against
//! these hashes; `skynet-brain speech-model install|status|remove`.
//!
//! Python runs them with ONNX Runtime through the onnx-asr package. The
//! Rust brain does with the `onnx` feature (`speech_onnx.rs`); without it a
//! model can be installed, checked and removed, but transcribing with it
//! reports NO_RUNTIME.
//!
//! A model is loaded on demand: from the first audio of the first push to talk
//! (`load_soon`, so it loads while the person talks), or by a transcription,
//! when the selected speech-to-text is that model, and never before. The
//! brain's startup, `speech-model status`, `doctor` and the Settings checks
//! only look at files; an online speech service never loads one, nor does a
//! failed one fall back to it. Once loaded it stays loaded for the life of
//! the process.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use crate::audio::clean_transcript;
use crate::sha256::Sha256;
use crate::speech::{CUT_SHORT, RATE, WHISPER_SAMPLES, split_at_quiet, wave_16k};
use crate::stt::{Stt, SttError, normalize_language};

pub struct LocalModel {
    pub spec: &'static str,
    pub folder: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    /// (saved name, name in the repo, bytes, sha256)
    pub files: &'static [(&'static str, &'static str, u64, &'static str)],
    /// The languages a model must be told (one of these); empty: it detects it.
    pub languages: &'static [&'static str],
}

pub const MODELS: &[LocalModel] = &[
    LocalModel {
        spec: "parakeet:v3",
        folder: "parakeet-tdt-0.6b-v3-int8",
        repo: "istupakov/parakeet-tdt-0.6b-v3-onnx",
        // The upstream history was rewritten on 2026-12-17; this commit still has
        // exactly the files (and SHA-256s) below.
        revision: "676e7dfc730a954fba4463b3c03611ab513fa273",
        files: &[
            ("config.json", "config.json", 131, "7bca5613d27a6afbd685bc7fed04a216e75370c5e62db1d14dbd97bbdc8b29cd"),
            ("vocab.txt", "vocab.txt", 93939, "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d"),
            (
                "decoder_joint-model.int8.onnx",
                "decoder_joint-model.int8.onnx",
                18202004,
                "eea7483ee3d1a30375daedc8ed83e3960c91b098812127a0d99d1c8977667a70",
            ),
            (
                "encoder-model.int8.onnx",
                "encoder-model.int8.onnx",
                652183999,
                "6139d2fa7e1b086097b277c7149725edbab89cc7c7ae64b23c741be4055aff09",
            ),
        ],
        languages: &[],
    },
    LocalModel {
        spec: "canary:180m-flash",
        folder: "canary-180m-flash-mix",
        repo: "istupakov/canary-180m-flash-onnx",
        revision: "a9b578f6113a23995e1e75224ead44db1582e74b",
        files: &[
            ("config.json", "config.json", 193, "9aaa81c1b2c812b338e9ad4fbe008ce5e8f0dea54adcf7730b5409af0e494734"),
            ("vocab.txt", "vocab.txt", 53555, "2dae6fc7815f9640645e0c765522b278ee0cef49b482d91f6913e334628d3e77"),
            (
                "decoder-model.mix.onnx",
                "decoder-model.int8.onnx",
                85218444,
                "e606b2a5560c1d6f2438c81bca47788ba2a23fa084d2175bb3671d164dc80a2a",
            ),
            (
                "encoder-model.mix.onnx",
                "encoder-model.onnx",
                497039619,
                "412ba7a5e2c8c4b925ac3a3d7c2447e631c4d19c7908311a0709c3db36eb051f",
            ),
        ],
        languages: &["en", "de", "es", "fr"],
    },
    LocalModel {
        spec: "whisper:small",
        folder: "whisper-small-quantized",
        repo: "onnx-community/whisper-small",
        revision: "36050c46d777d46dc4b5f43f6d90574fc38f8732",
        files: &[
            ("config.json", "config.json", 2227, "457854d452f17661e197d74aee12b8e74fb75ba30ebfaa7426d0d61ea1e08a18"),
            ("vocab.json", "vocab.json", 1036584, "50d6a919f0a0601d56a04eb583c780d18553aa388254ba3158eb6a00f13e2c1a"),
            (
                "added_tokens.json",
                "added_tokens.json",
                34604,
                "9715fd2243b6f06a5858b5e32950d2853f73dd5bc201aafcf76f5082a2d8acd1",
            ),
            (
                "encoder_model_quantized.onnx",
                "onnx/encoder_model_quantized.onnx",
                92326160,
                "a43a83f3c5361cd591cfa7c36f14b43cf7cb22f47a415cc14a8d557be800fa92",
            ),
            (
                "decoder_model_merged_quantized.onnx",
                "onnx/decoder_model_merged_quantized.onnx",
                156750845,
                "ec07c3cbb64172c39791e26ee870a65ac22b458c36722bfe2776b3dbf741e0c9",
            ),
        ],
        languages: &[],
    },
    LocalModel {
        spec: "whisper:turbo",
        folder: "whisper-large-v3-turbo-quantized",
        repo: "onnx-community/whisper-large-v3-turbo",
        revision: "360ebcde2559d60bb474678be3c1de9ef347d01a",
        files: &[
            ("config.json", "config.json", 1332, "35cd83669f75bc2867f3b3a4461850392d5e308cd6ea951c3700539883c28df1"),
            ("vocab.json", "vocab.json", 1036558, "e2aa043ef015641d363d8288e7c241c85e36a5c761fb303598e0710233344387"),
            (
                "added_tokens.json",
                "added_tokens.json",
                34648,
                "3c51f66c4c21f9e126970078f11ae77a78c74aee8df606ee9daba86e467108e0",
            ),
            (
                "encoder_model_quantized.onnx",
                "onnx/encoder_model_quantized.onnx",
                644822195,
                "d2f853dc3254fdc0079f55dd4433ea716ac98ec5574d3b475f288f2a77cebba9",
            ),
            (
                "decoder_model_merged_quantized.onnx",
                "onnx/decoder_model_merged_quantized.onnx",
                439936716,
                "61481bd3be3a445d5a4b9070e8f8b2c6cc4fbbbbdc9f0e7ed048a132b8b84e0d",
            ),
        ],
        languages: &[],
    },
];

pub const DEFAULT: &str = "parakeet:v3";
pub const NO_RUNTIME: &str = "On-device speech is not part of this SkyNet Rust brain yet (it needs an ONNX runtime). \
                              Use whisper-local or a cloud speech-to-text for now.";
const CHUNK: usize = 1 << 20;

pub fn is_local(spec: &str) -> bool {
    MODELS.iter().any(|m| m.spec == spec)
}

pub fn model(spec: &str) -> Option<&'static LocalModel> {
    MODELS.iter().find(|m| m.spec == spec)
}

/// SKYNET_MODELS_DIR, else ~/.skynet/models.
pub fn models_root() -> PathBuf {
    match std::env::var("SKYNET_MODELS_DIR") {
        Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
        _ => crate::config::home().join(".skynet").join("models"),
    }
}

pub fn model_dir(m: &LocalModel) -> PathBuf {
    models_root().join(m.folder)
}

/// Sizes only: hashes were checked when the files were written.
pub fn installed(m: &LocalModel) -> bool {
    engine().installed(m)
}

fn files_in_place(m: &LocalModel) -> bool {
    let d = model_dir(m);
    m.files
        .iter()
        .all(|(n, _, size, _)| std::fs::metadata(d.join(n)).is_ok_and(|md| md.is_file() && md.len() == *size))
}

/// Whether an inference runtime is built in (the `onnx` feature).
pub fn runtime_available() -> bool {
    engine().available()
}

/// A model in memory, ready to transcribe: one utterance at a time.
pub trait Loaded: Send {
    /// Text for 16 kHz samples. `language`: the language to transcribe
    /// (Canary must be told; Whisper detects it when None).
    fn transcribe(&mut self, wave: &[f32], language: Option<&str>) -> Result<String, String>;

    /// The language of the last transcription, where the model finds it out
    /// itself (Whisper).
    fn language(&self) -> Option<String> {
        None
    }
}

/// What runs the on-device models: ONNX Runtime when the `onnx` feature is
/// built in, nothing otherwise. A test stands in for it with [`use_engine`],
/// to count what loads and when.
pub trait Engine: Send + Sync {
    /// Whether an inference runtime is built in.
    fn available(&self) -> bool;

    /// Whether `m`'s files are in place: sizes only, nothing is read.
    fn installed(&self, m: &LocalModel) -> bool {
        files_in_place(m)
    }

    /// Read `m` into memory: seconds, and most of a gigabyte. The one place a
    /// model is loaded.
    fn load(&self, m: &'static LocalModel) -> Result<Box<dyn Loaded>, String>;
}

/// ONNX Runtime (the `onnx` feature), or nothing.
struct Builtin;

impl Engine for Builtin {
    fn available(&self) -> bool {
        cfg!(feature = "onnx")
    }

    fn load(&self, m: &'static LocalModel) -> Result<Box<dyn Loaded>, String> {
        #[cfg(feature = "onnx")]
        {
            let dir = model_dir(m);
            let loaded = crate::speech_onnx::load(m, &dir).map_err(|e| {
                // Files of the right size can still be damaged (a power cut
                // while they were written): then the model is not here any
                // more, and Settings offers the download again.
                match remove_damaged(m, &dir).as_slice() {
                    [] => e,
                    bad => format!(
                        "{} on this computer was damaged and is removed. Download the model again in Settings > Voice.",
                        bad.join(", ")
                    ),
                }
            })?;
            Ok(Box::new(loaded))
        }
        #[cfg(not(feature = "onnx"))]
        {
            let _ = m;
            Err(NO_RUNTIME.into())
        }
    }
}

/// What a test installed in place of the built-in engine.
static ENGINE: RwLock<Option<Arc<dyn Engine>>> = RwLock::new(None);

/// Tests that stand in for the engine take turns.
static STAND_IN_TURN: Mutex<()> = Mutex::new(());

fn engine() -> Arc<dyn Engine> {
    ENGINE.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| Arc::new(Builtin))
}

/// For tests: run on-device speech on `engine` until the guard drops, with no
/// model loaded now or after. One stand-in at a time (the others wait).
pub fn use_engine(engine: Arc<dyn Engine>) -> StandIn {
    let turn = STAND_IN_TURN.lock().unwrap_or_else(|e| e.into_inner());
    LOADED.unload();
    *recording() = (0, "", None);
    *ENGINE.write().unwrap_or_else(|e| e.into_inner()) = Some(engine);
    StandIn { _turn: turn }
}

/// Holds [`use_engine`]'s turn; dropping it restores the built-in engine.
pub struct StandIn {
    _turn: MutexGuard<'static, ()>,
}

impl Drop for StandIn {
    fn drop(&mut self) {
        *ENGINE.write().unwrap_or_else(|e| e.into_inner()) = None;
        LOADED.unload();
    }
}

/// Why this model cannot run now, or None.
pub fn problem(m: &LocalModel) -> Option<String> {
    if !runtime_available() {
        return Some(NO_RUNTIME.into());
    }
    if !installed(m) {
        return Some(format!(
            "The speech model {} is not downloaded. Download it in Settings > Voice, or run: skynet-brain \
             speech-model install {}",
            m.spec, m.spec
        ));
    }
    None
}

/// Remove the files of `m` in `folder` that are not the pinned ones: their
/// names.
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
fn remove_damaged(m: &LocalModel, folder: &Path) -> Vec<&'static str> {
    let damaged = |p: &Path, sha: &str| -> bool {
        let mut digest = Sha256::new();
        let Ok(chunks) = file_chunks(p) else { return false };
        for chunk in chunks {
            match chunk {
                Ok(c) => digest.update(&c),
                Err(_) => return false, // not read: not known to be damaged
            }
        }
        digest.hex() != sha
    };
    let bad = m.files.iter().filter(|(name, _, _, sha)| {
        let p = folder.join(name);
        damaged(&p, sha) && std::fs::remove_file(&p).is_ok()
    });
    bad.map(|f| f.0).collect()
}

/// A new `.part` file. On Windows nobody else may delete it while it is
/// open, so `clear_parts` never takes a running download's.
fn create_part(p: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(1); // FILE_SHARE_READ
    }
    o.open(p)
}

/// Delete what cancelled downloads left in `folder` (hundreds of megabytes
/// each), but not what another process is writing now.
fn clear_parts(folder: &Path) {
    for e in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "part") {
            continue;
        }
        // Elsewhere an open file can be deleted: one written lately is kept.
        let lately = || {
            let at = e.metadata().and_then(|m| m.modified()).ok();
            at.and_then(|t| t.elapsed().ok()).is_none_or(|age| age.as_secs() < 600)
        };
        if cfg!(windows) || !lately() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Write `chunks` to a temp file and rename it into place only when the
/// size and hash match, so a stopped download never looks installed.
fn save(
    folder: &Path,
    target: &Path,
    size: u64,
    sha: &str,
    chunks: &mut dyn Iterator<Item = Result<Vec<u8>, String>>,
    progress: &mut dyn FnMut(u64),
) -> Result<bool, String> {
    use std::io::Write;
    let part = folder.join(format!(
        "{}.{}.part",
        target.file_name().unwrap_or_default().to_string_lossy(),
        crate::ids::hex128()
    ));
    let result = (|| -> Result<bool, String> {
        let mut f = create_part(&part).map_err(|e| e.to_string())?;
        let (mut digest, mut got) = (Sha256::new(), 0u64);
        for chunk in chunks {
            let chunk = chunk?;
            got += chunk.len() as u64;
            if got > size {
                return Ok(false);
            }
            f.write_all(&chunk).map_err(|e| e.to_string())?;
            digest.update(&chunk);
            progress(got);
        }
        if got != size || digest.hex() != sha {
            return Ok(false);
        }
        // On the disk before it has its name: a power cut leaves no file of
        // the right size with holes in it.
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(&part, target).map_err(|e| e.to_string())?;
        Ok(true)
    })();
    let _ = std::fs::remove_file(&part);
    result
}

#[allow(clippy::type_complexity)]
fn file_chunks(p: &Path) -> Result<Box<dyn Iterator<Item = Result<Vec<u8>, String>>>, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(p).map_err(|e| e.to_string())?;
    Ok(Box::new(std::iter::from_fn(move || {
        let mut buf = vec![0u8; CHUNK];
        match f.read(&mut buf) {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some(Ok(buf))
            }
            Err(e) => Some(Err(e.to_string())),
        }
    })))
}

/// Copy (from `copies`, folders that may hold the same files) or download
/// the model. `progress` gets 0..1.
/// Where a redirect points: absolute https only, or a path on huggingface.co.
pub fn redirect_target(location: &str) -> Option<String> {
    if location.starts_with('/') {
        return Some(format!("https://huggingface.co{location}"));
    }
    location.starts_with("https://").then(|| location.to_string())
}

/// GET a model file, following Hugging Face's redirects (to its resolve
/// cache and CDN), at most five, https only. Every file is still checked
/// against its pinned SHA-256, wherever it came from.
fn fetch(url: &str) -> Result<crate::http::Response, String> {
    let mut url = url.to_string();
    for _ in 0..=5 {
        let resp = crate::http::get(&url, &[], Some(std::time::Duration::from_secs(30)))?;
        if !(300..400).contains(&resp.status) {
            return Ok(resp);
        }
        let location = resp.header("location").ok_or("a redirect without a location")?;
        url = redirect_target(location).ok_or("a redirect away from https")?;
    }
    Err("too many redirects".into())
}

pub fn install(m: &LocalModel, copies: &[PathBuf], mut progress: impl FnMut(f64)) -> Result<PathBuf, String> {
    let folder = model_dir(m);
    std::fs::create_dir_all(&folder).map_err(|e| format!("Cannot create the speech model folder: {e}"))?;
    clear_parts(&folder);
    let total: u64 = m.files.iter().map(|f| f.2).sum();
    let mut done = 0u64;
    for (name, remote, size, sha) in m.files {
        let target = folder.join(name);
        let mut report = |got: u64| progress(((done + got) as f64 / total as f64).min(1.0));
        let mut sources: Vec<PathBuf> = vec![target.clone()];
        sources.extend(copies.iter().map(|d| d.join(m.folder).join(remote)));
        let mut ok = false;
        for p in sources {
            if std::fs::metadata(&p).is_ok_and(|md| md.is_file() && md.len() == *size) {
                let mut chunks = file_chunks(&p)?;
                if save(&folder, &target, *size, sha, &mut chunks, &mut report)? {
                    ok = true;
                    break;
                }
            }
        }
        if !ok {
            let url = format!("https://huggingface.co/{}/resolve/{}/{}", m.repo, m.revision, remote);
            let mut resp =
                fetch(&url).map_err(|e| format!("Download failed ({e}). Check your connection and try again."))?;
            if resp.status >= 400 {
                return Err(format!("Download failed (HTTP {}). Check your connection and try again.", resp.status));
            }
            let mut chunks = std::iter::from_fn(move || match resp.read_chunk(CHUNK) {
                Ok(c) if c.is_empty() => None,
                Ok(c) => Some(Ok(c)),
                Err(e) => Some(Err(e)),
            });
            ok = save(&folder, &target, *size, sha, &mut chunks, &mut report)?;
        }
        if !ok {
            return Err(format!("The downloaded file {name} is not the expected one. Try again."));
        }
        done += size;
    }
    Ok(folder)
}

pub fn remove(m: &LocalModel) -> Result<(), String> {
    let folder = model_dir(m);
    match std::fs::remove_dir_all(&folder) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Cannot remove the speech model: {e}")),
    }
}

/// An on-device model as speech-to-text: reports NO_RUNTIME (or the
/// missing download) until a runtime is built in. Making one loads nothing;
/// push to talk (`load_soon`) or its first `transcribe` of audio long enough to
/// hold a word does.
pub struct LocalTranscription {
    pub spec: String,
    pub language: String,
}

impl Stt for LocalTranscription {
    fn name(&self) -> &str {
        &self.spec
    }

    fn transcribe(&self, pcm: &[u8], rate: u32) -> Result<String, SttError> {
        let m = model(&self.spec).ok_or_else(|| SttError::Local(format!("unknown speech model {}", self.spec)))?;
        if let Some(p) = failed(m).or_else(|| problem(m)) {
            return Err(SttError::Local(p));
        }
        run(m, &self.language, pcm, rate)
    }
}

/// The language to tell a model that must be told: the user's speech
/// language when the model knows it, else SKYNET_SPEECH_LANGUAGE or LANG,
/// else the model's first (`language`).
pub fn language_for(m: &LocalModel, hint: &str) -> Option<String> {
    if m.languages.is_empty() {
        return None;
    }
    let wanted = [hint.to_string(), std::env::var("SKYNET_SPEECH_LANGUAGE").unwrap_or_default(), std::env::var("LANG").unwrap_or_default()];
    for tag in wanted {
        let code = tag.replace('_', "-").split('-').next().unwrap_or_default().to_lowercase();
        if m.languages.contains(&code.as_str()) {
            return Some(code);
        }
    }
    Some(m.languages[0].to_string())
}

/// One loaded model at a time, shared, one load and one utterance at a
/// time (Python's `_run` and its lock): a request that comes while the
/// model loads waits for that load instead of starting another.
pub struct ModelSlot<T> {
    slot: std::sync::Mutex<Option<(&'static str, T)>>,
}

impl<T> ModelSlot<T> {
    pub const fn new() -> Self {
        ModelSlot { slot: std::sync::Mutex::new(None) }
    }

    /// `run` on the model `spec`, loaded with `load` first unless it is the
    /// one already loaded (the other one is freed first).
    pub fn with<R>(
        &self,
        spec: &'static str,
        load: impl FnOnce() -> Result<T, String>,
        run: impl FnOnce(&mut T) -> R,
    ) -> Result<R, String> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_none_or(|(s, _)| *s != spec) {
            *slot = None;
            *slot = Some((spec, load()?));
        }
        let (_, loaded) = slot.as_mut().expect("loaded above");
        Ok(run(loaded))
    }

    /// Whether `spec` is known to be loaded, without waiting: false while a
    /// load or an utterance is under way.
    pub fn has(&self, spec: &str) -> bool {
        self.slot.try_lock().is_ok_and(|s| s.as_ref().is_some_and(|(loaded, _)| *loaded == spec))
    }

    /// The spec loaded now, if any (waits for a load under way).
    pub fn loaded(&self) -> Option<&'static str> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(s, _)| *s)
    }

    /// Free the loaded model, if any (waits for a load or an utterance under way).
    pub fn unload(&self) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// What a panic said, for a message.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "it panicked".into())
}

impl<T> Default for ModelSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// The model loaded now, if any: one for the whole brain. Nothing puts a
/// model here but push to talk ([`load_soon`]) and a transcription that needs
/// it ([`run`]): not startup, not `speech-model status`, not `doctor`, not a
/// Settings check.
static LOADED: ModelSlot<Box<dyn Loaded>> = ModelSlot::new();

/// The on-device model in memory now, if any.
pub fn loaded() -> Option<&'static str> {
    LOADED.loaded()
}

/// At startup: what to say when the selected speech-to-text is an on-device
/// model that cannot run (not downloaded, or no runtime). Files are looked at
/// and nothing is loaded: the model loads on the first push to talk that
/// needs it, so a brain set to an online service, or never used by voice,
/// holds no model in memory.
pub fn at_startup(spec: &str) -> Option<String> {
    model(spec).and_then(problem).map(|why| format!("note: push to talk will not work yet. {why}"))
}

/// The recording that began last with an on-device model: its number, the
/// model, and why that did not load, once it did not. The early transcription
/// and the last one of a recording are then told the same, and the files
/// (hundreds of megabytes) are not read again before the next recording.
static RECORDING: Mutex<(u64, &'static str, Option<String>)> = Mutex::new((0, "", None));

fn recording() -> MutexGuard<'static, (u64, &'static str, Option<String>)> {
    RECORDING.lock().unwrap_or_else(|e| e.into_inner())
}

fn failed(m: &LocalModel) -> Option<String> {
    let (_, spec, why) = &*recording();
    why.clone().filter(|_| *spec == m.spec)
}

/// Push to talk began with the speech-to-text `spec`: when that is an
/// on-device model that is not in memory, load it on a thread of its own, so
/// the transcription waits less. A load that fails is logged, and the
/// transcription tells the person.
pub fn load_soon(spec: &str) {
    let Some(m) = model(spec) else { return };
    {
        let mut now = recording();
        *now = (now.0 + 1, m.spec, None);
    }
    if LOADED.has(m.spec) {
        return;
    }
    let _ = std::thread::Builder::new().name("skynet-speech-load".into()).spawn(move || {
        let _ = LOADED.with(m.spec, || load_model(m), |_| ());
    });
}

/// What the person is told when Whisper cannot take their speech whole.
const NO_PAUSE: &str = "SkyNet found no clear pause in more than 30 s of speech (steady noise can hide one), and \
                        Whisper takes 30 s at a time, so nothing was started. Say it in shorter parts, or type it.";

/// Transcribe with `m`, loading it first when it is not the loaded model. A
/// request that comes while another one loads it waits for that load (the
/// slot's lock), so it loads once. This runs on the thread of the
/// transcription (a session's `skynet-listen`, or an early transcription's),
/// never on the one that reads the socket. One cancelled meanwhile
/// (`cancel::scope`) gives the model up without using it.
fn run(m: &'static LocalModel, hint: &str, pcm: &[u8], rate: u32) -> Result<String, SttError> {
    let wave = wave_16k(pcm, rate);
    if wave.len() < (RATE / 10) as usize {
        return Ok(String::new());
    }
    let whisper = m.spec.starts_with("whisper:");
    // Whisper hears 30 s at a time and drops the rest without a word.
    let parts = if whisper && wave.len() > WHISPER_SAMPLES {
        split_at_quiet(&wave, RATE, WHISPER_SAMPLES).ok_or_else(|| SttError::Local(NO_PAUSE.into()))?
    } else {
        std::iter::once(0..wave.len()).collect()
    };
    let mut lang = if whisper {
        normalize_language(hint).ok().filter(|l| !l.is_empty())
    } else {
        language_for(m, hint)
    };
    let stop = crate::cancel::current();
    let hear = |loaded: &mut Box<dyn Loaded>| -> Result<String, String> {
        let mut texts = vec![];
        for p in parts {
            if crate::cancel::is_set(&stop) {
                return Err(crate::cancel::STOPPED.into());
            }
            texts.push(loaded.transcribe(&wave[p], lang.as_deref())?.trim().to_string());
            // One recording, one language: the first part's, also when this
            // Whisper does not know the one it was told.
            lang = loaded.language().or(lang);
        }
        // A part holds a voice: no words for it means that they are missing.
        let silent = texts.iter().filter(|t| clean_transcript(t).is_empty()).count();
        match silent {
            0 => Ok(texts.join(" ")),
            n if n == texts.len() => Ok(String::new()),
            _ => Err(CUT_SHORT.into()),
        }
    };
    LOADED.with(m.spec, || load_model(m), hear).and_then(|r| r).map_err(SttError::Local)
}

/// The engine's load of `m`, once it is this one's turn: a load just before
/// may have found the files damaged and removed them, and then the person is
/// told to download them. A load that fails, or whose loader panics, is an
/// error for the person who asked to talk (and a line in the log), not a
/// dead thread that never answers.
fn load_model(m: &'static LocalModel) -> Result<Box<dyn Loaded>, String> {
    if let Some(why) = failed(m).or_else(|| problem(m)) {
        return Err(why);
    }
    let (engine, begun) = (engine(), recording().0);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.load(m)))
        .unwrap_or_else(|p| Err(format!("it stopped: {}", panic_text(&*p))))
        .map_err(|e| {
            let why = format!("The speech model {} did not load: {e}", m.spec);
            eprintln!("skynet-brain: {why}");
            // A recording that began meanwhile tries for itself.
            let mut now = recording();
            if (now.0, now.1) == (begun, m.spec) {
                now.2 = Some(why.clone());
            }
            why
        })
}

#[cfg(test)]
mod slot_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn two_first_requests_at_once_load_once_and_another_model_replaces_it() {
        static SLOT: ModelSlot<String> = ModelSlot::new();
        static LOADS: AtomicUsize = AtomicUsize::new(0);
        let load = |spec: &'static str| {
            LOADS.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            Ok::<_, String>(format!("model {spec}"))
        };
        // The first request loads; the second comes meanwhile, waits for that
        // load and uses the same model.
        let t0 = Instant::now();
        let first = std::thread::spawn(move || SLOT.with("parakeet:v3", || load("parakeet:v3"), |m| format!("{m} heard it")));
        while LOADS.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
        let second = SLOT.with("parakeet:v3", || load("again"), |m| format!("{m} heard it")).unwrap();
        assert_eq!(second, "model parakeet:v3 heard it");
        assert!(t0.elapsed() >= Duration::from_millis(250), "it waited for the load");
        assert_eq!(LOADS.load(Ordering::SeqCst), 1);
        assert_eq!(first.join().unwrap().unwrap(), "model parakeet:v3 heard it");
        // Another model frees this one and loads its own.
        SLOT.with("whisper:small", || load("whisper:small"), |_| ()).unwrap();
        assert_eq!((SLOT.loaded(), LOADS.load(Ordering::SeqCst)), (Some("whisper:small"), 2));
        // A load that fails leaves nothing loaded, and says why.
        let e = SLOT.with("parakeet:v3", || Err::<String, _>("bad file".into()), |_| ()).unwrap_err();
        assert_eq!((e.as_str(), SLOT.loaded()), ("bad file", None));
        // Unloading frees it.
        SLOT.with("parakeet:v3", || load("parakeet:v3"), |_| ()).unwrap();
        SLOT.unload();
        assert_eq!(SLOT.loaded(), None);
    }

    #[test]
    fn startup_loads_nothing_whatever_is_selected() {
        for spec in MODELS.iter().map(|m| m.spec).chain(["openai:gpt-4o-mini-transcribe", "whisper-local", "nope:1"]) {
            let _ = at_startup(spec);
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(loaded(), None, "only a transcription loads a model");
    }
}

#[cfg(test)]
mod redirect_tests {
    #[test]
    fn hugging_face_redirects_stay_on_https() {
        assert_eq!(
            super::redirect_target("/api/resolve-cache/models/x/y").as_deref(),
            Some("https://huggingface.co/api/resolve-cache/models/x/y")
        );
        assert!(super::redirect_target("https://cdn-lfs.hf.co/x").is_some());
        assert!(super::redirect_target("http://example.com/x").is_none());
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("skynet-model-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(windows)]
    #[test]
    fn leftover_parts_go_but_not_one_being_written() {
        let d = temp("parts");
        std::fs::write(d.join("a.onnx.1.part"), b"left behind").unwrap();
        std::fs::write(d.join("a.onnx"), b"the model").unwrap();
        let running = create_part(&d.join("a.onnx.2.part")).unwrap();
        clear_parts(&d);
        assert!(!d.join("a.onnx.1.part").exists());
        assert!(d.join("a.onnx.2.part").exists(), "another download writes it");
        assert!(d.join("a.onnx").exists());
        drop(running);
        clear_parts(&d);
        assert!(!d.join("a.onnx.2.part").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_file_of_the_right_size_is_removed() {
        const SHA_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        const M: LocalModel = LocalModel {
            spec: "tiny:x",
            folder: "tiny",
            repo: "",
            revision: "",
            files: &[("good", "good", 3, SHA_ABC), ("bad", "bad", 3, SHA_ABC), ("missing", "missing", 3, SHA_ABC)],
            languages: &[],
        };
        let d = temp("damaged");
        std::fs::write(d.join("good"), b"abc").unwrap();
        std::fs::write(d.join("bad"), b"ab\0").unwrap();
        assert_eq!(remove_damaged(&M, &d), ["bad"]);
        assert!(d.join("good").exists() && !d.join("bad").exists());
        assert!(remove_damaged(&M, &d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod language_tests {
    use super::*;

    #[test]
    fn canary_is_told_a_language_it_knows() {
        let canary = model("canary:180m-flash").unwrap();
        assert_eq!(language_for(canary, "fr-CA").as_deref(), Some("fr"));
        assert!(language_for(canary, "ja").is_some_and(|l| canary.languages.contains(&l.as_str())));
        assert_eq!(language_for(model("parakeet:v3").unwrap(), "fr"), None);
    }
}

/// `speech-model` output lines (the app reads them): status prints
/// "needs-runtime" then "<spec> ready|missing"; install prints "progress
/// 0.42" lines then "ready" or "error <why>"; remove prints "missing".
pub fn command(action: &str, spec: &str, out: &mut dyn FnMut(String)) -> i32 {
    let Some(m) = model(spec) else {
        out(format!("error unknown model {spec}"));
        return 2;
    };
    match action {
        "remove" => match remove(m) {
            Ok(()) => {
                out("missing".into());
                0
            }
            Err(e) => {
                out(format!("error {e}"));
                1
            }
        },
        "status" => {
            if !runtime_available() {
                out("needs-runtime".into());
            }
            for x in MODELS {
                let ready = runtime_available() && installed(x);
                out(format!("{} {}", x.spec, if ready { "ready" } else { "missing" }));
            }
            0
        }
        "install" => {
            if !runtime_available() {
                // As in Python: no model without the runtime that reads it.
                out(format!("error {NO_RUNTIME}"));
                return 1;
            }
            let mut shown = -1i64;
            let res = install(m, &[], |p| {
                let pct = (p * 100.0) as i64;
                if pct > shown {
                    shown = pct;
                    out(format!("progress {p:.2}"));
                }
            });
            match res {
                Ok(_) => {
                    out("ready".into());
                    0
                }
                Err(e) => {
                    out(format!("error {e}"));
                    1
                }
            }
        }
        _ => {
            out(format!("error unknown action {action}"));
            2
        }
    }
}
