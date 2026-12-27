//! What a push-to-talk recording holds before anything is planned
//! (`audio/vad.py`, `audio/utterance.py`, `audio/sources.py`,
//! `audio/early.py`): levels, silence, noise tags, stop words, resampling,
//! WAV, the energy VAD and early transcription.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use regex::Regex;

use crate::stt::{Stt, SttError};

/// RMS level of PCM16 in dBFS (-120 for silence).
pub fn rms_dbfs(pcm: &[u8]) -> f64 {
    let n = pcm.len() / 2;
    if n == 0 {
        return -120.0;
    }
    let acc: f64 = pcm
        .chunks_exact(2)
        .map(|c| {
            let x = i16::from_le_bytes([c[0], c[1]]) as f64;
            x * x
        })
        .sum::<f64>()
        / n as f64;
    if acc <= 0.0 {
        return -120.0;
    }
    20.0 * (acc.sqrt() / 32768.0).log10()
}

/// Quieter than this in every 30 ms window: digital or near silence.
pub const SILENCE_DBFS: f64 = -55.0;

/// False for a recording without one loud enough 30 ms window.
pub fn heard_speech(pcm: &[u8], rate: u32) -> bool {
    let step = 2usize.max((rate as f64 * 0.03) as usize * 2);
    pcm.chunks(step).any(|w| rms_dbfs(w) > SILENCE_DBFS)
}

fn tags() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)|\*[^*]*\*|[♪♫]+").expect("compiles"))
}

/// The spoken words only; "" when the transcript holds nothing but noise
/// tags ("[BLANK_AUDIO]", "(coughing)", "♪").
pub fn clean_transcript(text: &str) -> String {
    let words = tags().replace_all(text, " ");
    if !words.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    skynet_pycompat::text::split(&words).join(" ")
}

/// Unicode punctuation (category P*), for the scripts the stop words use.
fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation() && !matches!(c, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~')
        || matches!(c as u32, 0xA1 | 0xA7 | 0xAB | 0xB6 | 0xB7 | 0xBB | 0xBF | 0x2010..=0x2027 | 0x2030..=0x205E
            | 0x3001..=0x3003 | 0x3008..=0x3011 | 0x3014..=0x301F | 0x30FB | 0xFF01..=0xFF03 | 0xFF05..=0xFF0A
            | 0xFF0C..=0xFF0F | 0xFF1A | 0xFF1B | 0xFF1F | 0xFF20 | 0xFF3B..=0xFF3D | 0xFF3F | 0xFF5B | 0xFF5D
            | 0x60C | 0x61B | 0x61F | 0x66A..=0x66D | 0x6D4 | 0x964 | 0x965)
}

fn is_nonspacing_mark(c: char) -> bool {
    matches!(c as u32, 0x300..=0x36F | 0x483..=0x487 | 0x591..=0x5BD | 0x610..=0x61A | 0x64B..=0x65F | 0x670
        | 0x900..=0x902 | 0x93A | 0x93C | 0x941..=0x948 | 0x94D | 0x951..=0x957 | 0x962 | 0x963 | 0x3099 | 0x309A)
}

/// Lower case, no punctuation but ' and -, no combining marks, single spaces.
pub fn norm(text: &str) -> String {
    let lowered = text.replace('\u{2019}', "'").to_lowercase();
    let s: String = crate::risky::strip_marks(&lowered)
        .chars()
        .filter(|c| !is_nonspacing_mark(*c))
        .map(|c| if is_punct(c) && c != '\'' && c != '-' { ' ' } else { c })
        .collect();
    skynet_pycompat::text::split(&s).join(" ").trim_matches([' ', '\'', '-']).to_string()
}

const STOP_WORDS: &[&str] = &[
    "stop", "stop it", "stop now", "stop that", "stop stop", "cancel", "cancel that", "cancel it", "abort", "halt",
    "never mind", "nevermind", "freeze", "arrête", "arrete", "arrêtez", "arretez", "arrête-toi", "arrête toi",
    "arrête ça", "stoppe", "annule", "annuler", "para", "pare", "detente", "alto", "cancela", "basta", "parar", "stopp",
    "abbrechen", "aufhören", "hör auf", "توقف", "وقف", "قف", "أوقف", "اوقف", "كفى", "إلغاء", "الغاء", "ألغ", "الغ", "रुको",
    "बंद करो", "रुक जाओ", "停", "停止", "停下", "别动", "取消", "止めて", "やめて", "ストップ", "止まれ", "멈춰", "그만",
    "정지", "стоп", "остановись", "хватит", "отмена",
];

fn polite() -> &'static (Regex, Regex) {
    static R: std::sync::OnceLock<(Regex, Regex)> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        let p = "hey|ok|okay|please|skynet|s'il te plait|por favor|bitte|من فضلك";
        (
            Regex::new(&format!(r"^(?:(?:{p})\s+)+")).expect("compiles"),
            Regex::new(&format!(r"(?:\s+(?:{p}))+$")).expect("compiles"),
        )
    })
}

/// True when the whole utterance is a stop word ("stop", "arrête", "توقف"
/// ...): the session stops the running task instead of starting one.
pub fn is_stop(text: &str) -> bool {
    let words: Vec<String> = STOP_WORDS.iter().map(|w| norm(w)).collect();
    let (lead, trail) = polite();
    let s = norm(&clean_transcript(text));
    let s = trail.replace(&lead.replace(&s, ""), "").trim().to_string();
    if words.contains(&s) {
        return true;
    }
    let parts: Vec<&str> = s.split(' ').filter(|p| !p.is_empty()).collect();
    (parts.len() == 2 || parts.len() == 3) && parts.iter().all(|p| *p == parts[0]) && words.iter().any(|w| w == parts[0])
}

fn samples(pcm: &[u8]) -> Vec<i16> {
    pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
}

fn bytes(s: &[i16]) -> Vec<u8> {
    s.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Linear resampling of mono PCM16 (`sources.resample`, same rounding).
pub fn resample(pcm: &[u8], src: u32, dst: u32) -> Vec<u8> {
    if src == dst {
        return pcm.to_vec();
    }
    let s = samples(pcm);
    let n = (s.len() as f64 * dst as f64 / src as f64) as usize;
    if src > dst && dst > 0 && src % dst == 0 {
        let step = (src / dst) as usize;
        return bytes(&s.iter().step_by(step).take(n).copied().collect::<Vec<_>>());
    }
    let mut out = vec![0i16; n];
    if 2 * src == 3 * dst {
        // 24 kHz to 16 kHz: each triple gives its first sample and the midpoint of the other two.
        for (k, i) in (0..n).step_by(2).enumerate() {
            if let Some(v) = s.get(3 * k).filter(|_| 3 * k < s.len().saturating_sub(1)) {
                out[i] = *v;
            }
        }
        for (k, i) in (1..n).step_by(2).enumerate() {
            if let (Some(a), Some(b)) = (s.get(3 * k + 1), s.get(3 * k + 2)) {
                out[i] = ((*a as f64 + *b as f64) / 2.0).trunc() as i16;
            }
        }
        return bytes(&out);
    }
    for (i, o) in out.iter_mut().enumerate() {
        let pos = i as f64 * src as f64 / dst as f64;
        let j = pos as usize;
        let frac = pos - j as f64;
        let a = *s.get(j).unwrap_or(&0) as f64;
        let b = s.get(j + 1).map_or(a, |v| *v as f64);
        *o = (a + (b - a) * frac).trunc() as i16;
    }
    bytes(&out)
}

/// A mono PCM16 WAV file.
pub fn pcm_to_wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let mut w = Vec::with_capacity(44 + pcm.len());
    let len = pcm.len() as u32;
    w.extend(b"RIFF");
    w.extend((36 + len).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend(rate.to_le_bytes());
    w.extend((rate * 2).to_le_bytes());
    w.extend(2u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend(len.to_le_bytes());
    w.extend_from_slice(pcm);
    w
}

/// (mono PCM16, rate) of a 16-bit PCM WAV; channels are averaged.
pub fn read_wav(data: &[u8]) -> Result<(Vec<u8>, u32), String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let (mut i, mut fmt, mut pcm) = (12, None, None);
    while i + 8 <= data.len() {
        let id = &data[i..i + 4];
        let len = u32::from_le_bytes(data[i + 4..i + 8].try_into().unwrap()) as usize;
        let body = data.get(i + 8..i + 8 + len).ok_or("truncated PCM WAV: audio ends before the declared frame count")?;
        match id {
            b"fmt " if len >= 16 => {
                let format = u16::from_le_bytes([body[0], body[1]]);
                let ch = u16::from_le_bytes([body[2], body[3]]);
                let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
                let bits = u16::from_le_bytes([body[14], body[15]]);
                if format != 1 || bits != 16 {
                    return Err("only 16-bit PCM WAV is supported".into());
                }
                fmt = Some((ch.max(1) as usize, rate));
            }
            b"data" => pcm = Some(body.to_vec()),
            _ => {}
        }
        i += 8 + len + len % 2;
    }
    let ((ch, rate), pcm) = (fmt.ok_or("no WAV format chunk")?, pcm.ok_or("no WAV data")?);
    if pcm.len() % (2 * ch) != 0 {
        return Err("truncated PCM WAV: incomplete final frame".into());
    }
    if ch == 1 {
        return Ok((pcm, rate));
    }
    let s = samples(&pcm);
    let mono: Vec<i16> = s
        .chunks(ch)
        .map(|f| (f.iter().map(|x| *x as i64).sum::<i64>().div_euclid(ch as i64)) as i16)
        .collect();
    Ok((bytes(&mono), rate))
}

// ------------------------------------------------------------------ VAD

#[derive(Debug, Clone, PartialEq)]
pub enum VadEvent {
    Start,
    /// The whole utterance so far.
    Speech(Vec<u8>),
    End(Vec<u8>),
}

/// Energy VAD with an adaptive noise floor, hangover and noise escape (`EnergyVAD`).
#[derive(Debug, Clone)]
pub struct EnergyVad {
    pub rate: u32,
    pub margin_db: f64,
    pub min_db: f64,
    pub start_ms: u64,
    pub hangover_ms: u64,
    pub noise_escape_ms: u64,
    pub noise_escape_db: f64,
    pub noise_steady_db: f64,
    pub max_utterance_s: f64,
    pub noise_db: f64,
    voiced: u64,
    silent: u64,
    steady: u64,
    steady_lo: f64,
    steady_hi: f64,
    peak_db: f64,
    active: bool,
    buf: Vec<u8>,
    pre: Vec<Vec<u8>>,
}

impl EnergyVad {
    pub fn new(rate: u32) -> EnergyVad {
        EnergyVad {
            rate,
            margin_db: 12.0,
            min_db: -45.0,
            start_ms: 90,
            hangover_ms: 500,
            noise_escape_ms: 750,
            noise_escape_db: 10.0,
            noise_steady_db: 6.0,
            max_utterance_s: 20.0,
            noise_db: -60.0,
            voiced: 0,
            silent: 0,
            steady: 0,
            steady_lo: 0.0,
            steady_hi: 0.0,
            peak_db: -120.0,
            active: false,
            buf: vec![],
            pre: vec![],
        }
    }

    pub fn feed(&mut self, pcm: &[u8], emit_speech: bool) -> Vec<VadEvent> {
        if pcm.is_empty() {
            return vec![];
        }
        let n = (pcm.len() / 2) as u64;
        let db = rms_dbfs(pcm);
        let voiced = db > self.min_db.max(self.noise_db + self.margin_db);
        if !voiced && !self.active {
            self.noise_db = 0.95 * self.noise_db + 0.05 * db;
        }
        let mut out = vec![];
        let rate = self.rate as u64;
        if !self.active {
            self.pre.push(pcm.to_vec());
            if self.pre.len() > 10 {
                self.pre.remove(0);
            }
            self.voiced = if voiced { self.voiced + n } else { 0 };
            self.peak_db = if voiced { self.peak_db.max(db) } else { -120.0 };
            if self.voiced * 1000 >= self.start_ms * rate {
                self.active = true;
                self.silent = 0;
                self.steady = 0;
                self.buf = self.pre.concat();
                out.push(VadEvent::Start);
            }
            return out;
        }
        self.buf.extend_from_slice(pcm);
        if voiced {
            self.peak_db = self.peak_db.max(db);
        }
        self.silent = if voiced { 0 } else { self.silent + n };
        if voiced {
            if db > self.peak_db - self.noise_escape_db {
                self.steady = 0;
            } else {
                let (lo, hi) = (self.steady_lo.min(db), self.steady_hi.max(db));
                if self.steady > 0 && hi - lo <= self.noise_steady_db {
                    (self.steady_lo, self.steady_hi) = (lo, hi);
                    self.steady += n;
                } else {
                    (self.steady_lo, self.steady_hi) = (db, db);
                    self.steady = n;
                }
            }
        }
        if emit_speech {
            out.push(VadEvent::Speech(self.buf.clone()));
        }
        let escaped = self.noise_escape_ms > 0 && self.steady * 1000 >= self.noise_escape_ms * rate;
        if escaped {
            self.noise_db = self.noise_db.max(self.steady_hi);
        }
        if self.silent * 1000 >= self.hangover_ms * rate
            || escaped
            || self.buf.len() as f64 / 2.0 / self.rate as f64 >= self.max_utterance_s
        {
            out.push(VadEvent::End(std::mem::take(&mut self.buf)));
            self.active = false;
            self.voiced = 0;
            self.peak_db = -120.0;
            self.pre.clear();
        }
        out
    }

    /// The open utterance so far, or empty between utterances.
    pub fn utterance(&self) -> Vec<u8> {
        if self.active { self.buf.clone() } else { vec![] }
    }

    pub fn flush(&mut self) -> Vec<VadEvent> {
        if self.active && !self.buf.is_empty() {
            self.active = false;
            return vec![VadEvent::End(std::mem::take(&mut self.buf))];
        }
        vec![]
    }
}

// ------------------------------------------------------------------ early transcription

/// Transcribe a push-to-talk recording in the pause before it ends
/// (`audio/early.py`): once the speaker has been quiet for `pause_ms`, what
/// was said so far goes to speech-to-text on a thread; if only quiet follows,
/// that transcript is the answer when the recording ends. If they go on, it is
/// cancelled.
pub struct EarlyTranscriber {
    stt: Arc<dyn Stt>,
    rate: u32,
    pub pause_ms: u64,
    pub margin_db: f64,
    pub min_db: f64,
    pub after_margin_db: f64,
    pub after_min_db: f64,
    pub noise_db: f64,
    pub started: u32,
    pub used: u32,
    pub discarded: u32,
    pub wait_ms: f64,
    heard: bool,
    silent: u64,
    valid: bool,
    task: Option<EarlyRun>,
    rest: Vec<u8>,
    /// Set once nobody wants the recording any more: its transcription ends.
    pub stop: Arc<AtomicBool>,
}

/// One early transcription at work.
struct EarlyRun {
    handle: JoinHandle<()>,
    text: Receiver<Result<String, SttError>>,
    /// Ends this run alone: the speaker went on, so nobody wants it.
    stop: Arc<AtomicBool>,
}

impl EarlyTranscriber {
    pub fn new(stt: Arc<dyn Stt>, rate: u32) -> EarlyTranscriber {
        EarlyTranscriber {
            stt,
            rate,
            pause_ms: 250,
            margin_db: 12.0,
            min_db: -45.0,
            after_margin_db: 6.0,
            after_min_db: SILENCE_DBFS + 3.0,
            noise_db: -60.0,
            started: 0,
            used: 0,
            discarded: 0,
            wait_ms: 0.0,
            heard: false,
            silent: 0,
            valid: false,
            task: None,
            rest: vec![],
            stop: Arc::default(),
        }
    }

    fn window_bytes(&self) -> usize {
        2usize.max((self.rate as u64 * 30 / 1000) as usize * 2)
    }

    fn level(&mut self, w: &[u8]) -> u8 {
        let db = rms_dbfs(w);
        if db > self.min_db.max(self.noise_db + self.margin_db) {
            return 2; // voice
        }
        let sound = db > self.after_min_db.max(self.noise_db + self.after_margin_db);
        if !self.heard || !sound {
            self.noise_db = 0.95 * self.noise_db + 0.05 * db;
        }
        u8::from(sound)
    }

    /// After appending `chunk` to the recording; `audio` gives the whole
    /// recording so far, called only when an early run starts.
    pub fn feed(&mut self, chunk: &[u8], audio: impl FnOnce() -> Vec<u8>) {
        let mut data = std::mem::take(&mut self.rest);
        data.extend_from_slice(chunk);
        let step = self.window_bytes();
        let whole = data.len() - data.len() % step;
        self.rest = data[whole..].to_vec();
        for i in (0..whole).step_by(step) {
            let level = self.level(&data[i..i + step]);
            if level == 0 || (level == 1 && !self.heard) {
                self.silent += (step / 2) as u64;
                continue;
            }
            if level == 2 {
                self.heard = true;
            }
            self.silent = 0;
            if let Some(run) = self.task.as_ref().filter(|_| self.valid) {
                // They went on talking: the early transcript is incomplete.
                // It ends, so the whole recording's does not wait for it.
                run.stop.store(true, Ordering::SeqCst);
                self.valid = false;
                self.discarded += 1;
            }
        }
        let idle = self.task.as_ref().is_none_or(|run| run.handle.is_finished());
        if self.heard && self.silent * 1000 >= self.pause_ms * self.rate as u64 && !self.valid && idle {
            let pcm = audio();
            let (stt, rate, stop) = (self.stt.clone(), self.rate, Arc::new(AtomicBool::new(false)));
            let (tx, text) = channel();
            self.valid = true;
            self.started += 1;
            let flag = stop.clone();
            let handle = std::thread::spawn(move || {
                let _scope = crate::cancel::scope(flag);
                let _ = tx.send(stt.transcribe(&pcm, rate));
            });
            self.task = Some(EarlyRun { handle, text, stop });
        }
    }

    /// The early transcript when it covers everything said, else None (the
    /// caller then transcribes the whole recording).
    pub fn take(&mut self) -> Option<String> {
        let (task, valid) = (self.task.take(), self.valid);
        self.valid = false;
        let task = task?;
        if !valid {
            return None; // superseded: it ends on its own thread, unread
        }
        let t0 = Instant::now();
        let Some(text) = crate::cancel::recv(&task.text, Duration::MAX, &Some(self.stop.clone())).ok()? else {
            task.stop.store(true, Ordering::SeqCst); // stopped: nobody wants the recording
            return None;
        };
        let text = text.ok()?;
        if text.trim().is_empty() {
            return None;
        }
        self.used += 1;
        self.wait_ms = t0.elapsed().as_secs_f64() * 1000.0;
        Some(text)
    }

    /// Drop any early run (the recording was discarded).
    pub fn cancel(&mut self) {
        std::mem::take(&mut self.stop).store(true, Ordering::SeqCst);
        if let Some(run) = self.task.take() {
            run.stop.store(true, Ordering::SeqCst);
        }
        self.valid = false;
    }
}

/// `stt_early`: "auto" only for speech-to-text that stays on this computer.
pub fn early_enabled(mode: &str, voice_local: bool) -> bool {
    match mode.trim().to_lowercase().as_str() {
        "off" => false,
        "on" => true,
        _ => voice_local,
    }
}

/// Shared by a session and its transcription thread.
pub type Recording = Arc<Mutex<Vec<u8>>>;
