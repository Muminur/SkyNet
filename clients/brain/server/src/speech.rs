//! On-device speech recognition without the runtime: the parts of
//! `onnx-asr` that are plain arithmetic, so they test without ONNX Runtime.
//!
//! - Front ends: NeMo's log-mel features (Parakeet, Canary: pre-emphasis,
//!   512-point STFT of a 400-sample Hann window, Slaney mel filters, log,
//!   per-feature normalization) and Whisper's (30 s window, reflect padding,
//!   log10, dynamic range clamp).
//! - Tokens: NeMo `vocab.txt` (SentencePiece pieces), Whisper `vocab.json`
//!   and `added_tokens.json` (byte-level BPE).
//! - Greedy decoders over a model trait: Parakeet TDT (token and duration
//!   heads), Canary AED and Whisper (prompt, then argmax to end of text).
//!
//! `speech_onnx.rs` (the `onnx` feature) runs the networks behind these traits.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::ops::Range;

use regex::Regex;
use serde_json::Value;

use crate::audio::SILENCE_DBFS;

pub const RATE: u32 = 16_000;
pub const HOP: usize = 160;

// ---------------------------------------------------------------- FFT

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct C {
    re: f64,
    im: f64,
}

impl C {
    fn mul(self, o: C) -> C {
        C { re: self.re * o.re - self.im * o.im, im: self.re * o.im + self.im * o.re }
    }

    fn add(self, o: C) -> C {
        C { re: self.re + o.re, im: self.im + o.im }
    }
}

/// A mixed-radix FFT for any size (smallest prime factor first; a plain
/// DFT for a prime size). 512 and 400 are all the front ends use.
pub struct Fft {
    n: usize,
    twiddles: Vec<C>,
}

fn smallest_factor(n: usize) -> usize {
    (2..).take_while(|p| p * p <= n).find(|p| n % p == 0).unwrap_or(n)
}

impl Fft {
    pub fn new(n: usize) -> Fft {
        let twiddles = (0..n.max(1))
            .map(|k| {
                let a = -2.0 * PI * k as f64 / n as f64;
                C { re: a.cos(), im: a.sin() }
            })
            .collect();
        Fft { n, twiddles }
    }

    fn rec(&self, x: &[C], offset: usize, stride: usize, n: usize, out: &mut [C]) {
        if n == 1 {
            out[0] = x[offset];
            return;
        }
        let p = smallest_factor(n);
        let m = n / p;
        for k in 0..p {
            self.rec(x, offset + k * stride, stride * p, m, &mut out[k * m..(k + 1) * m]);
        }
        // W_n^e = twiddles[e * tw] with the table for size self.n.
        let tw = self.n / n;
        let mut tmp = vec![C::default(); p];
        for j in 0..m {
            for (q, t) in tmp.iter_mut().enumerate() {
                let mut acc = C::default();
                for k in 0..p {
                    let e = (k * (j + q * m)) % n;
                    acc = acc.add(out[k * m + j].mul(self.twiddles[e * tw]));
                }
                *t = acc;
            }
            for (q, t) in tmp.iter().enumerate() {
                out[q * m + j] = *t;
            }
        }
    }

    /// |X[k]|^2 for k in 0..=n/2 of a real frame of length n.
    pub fn power(&self, frame: &[f64]) -> Vec<f64> {
        let x: Vec<C> = frame.iter().map(|&re| C { re, im: 0.0 }).collect();
        let mut out = vec![C::default(); self.n];
        self.rec(&x, 0, 1, self.n, &mut out);
        out[..self.n / 2 + 1].iter().map(|c| c.re * c.re + c.im * c.im).collect()
    }
}

// ---------------------------------------------------------------- mel filters

fn hz_to_mel(f: f64) -> f64 {
    // Slaney: linear below 1 kHz, logarithmic above (librosa's default).
    let f_sp = 200.0 / 3.0;
    if f >= 1000.0 { 15.0 + (f / 1000.0).ln() / (6.4f64.ln() / 27.0) } else { f / f_sp }
}

fn mel_to_hz(m: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    if m >= 15.0 { 1000.0 * ((6.4f64.ln() / 27.0) * (m - 15.0)).exp() } else { f_sp * m }
}

/// `librosa.filters.mel(sr, n_fft, n_mels, fmin, fmax, norm="slaney")`:
/// n_mels rows of n_fft/2 + 1 weights.
pub fn mel_filters(sr: u32, n_fft: usize, n_mels: usize, fmin: f64, fmax: f64) -> Vec<Vec<f64>> {
    let bins = n_fft / 2 + 1;
    let fft_freqs: Vec<f64> = (0..bins).map(|i| i as f64 * sr as f64 / 2.0 / (bins - 1) as f64).collect();
    let (lo, hi) = (hz_to_mel(fmin), hz_to_mel(fmax));
    let mel_f: Vec<f64> = (0..n_mels + 2).map(|i| mel_to_hz(lo + (hi - lo) * i as f64 / (n_mels + 1) as f64)).collect();
    (0..n_mels)
        .map(|i| {
            let (f0, f1, f2) = (mel_f[i], mel_f[i + 1], mel_f[i + 2]);
            let enorm = 2.0 / (f2 - f0);
            fft_freqs
                .iter()
                .map(|&f| {
                    let lower = (f - f0) / (f1 - f0);
                    let upper = (f2 - f) / (f2 - f1);
                    lower.min(upper).max(0.0) * enorm
                })
                .collect()
        })
        .collect()
}

fn hann(n: usize, periodic: bool) -> Vec<f64> {
    let d = if periodic { n as f64 } else { (n - 1) as f64 };
    (0..n).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / d).cos()).collect()
}

/// Features as [n_mels][frames], f32 for the encoder.
#[derive(Debug, Clone, PartialEq)]
pub struct Features {
    pub n_mels: usize,
    pub frames: usize,
    /// Row-major: mel 0's frames first.
    pub data: Vec<f32>,
}

impl Features {
    pub fn at(&self, mel: usize, frame: usize) -> f32 {
        self.data[mel * self.frames + frame]
    }
}

/// Power spectra of centred frames (`torch.stft` / numpy with center=True).
fn stft_power(x: &[f64], n_fft: usize, win: &[f64], reflect: bool) -> Vec<Vec<f64>> {
    let pad = n_fft / 2;
    let len = x.len();
    let sample = |i: isize| -> f64 {
        if i >= 0 && (i as usize) < len {
            return x[i as usize];
        }
        if !reflect || len < 2 {
            return 0.0;
        }
        // numpy "reflect": the edge sample is not repeated.
        let period = 2 * (len as isize - 1);
        let mut j = i.rem_euclid(period);
        if j >= len as isize {
            j = period - j;
        }
        x[j as usize]
    };
    // The window centred in the n_fft frame (torch pads a shorter window).
    let left = (n_fft - win.len()) / 2;
    let frames = 1 + len / HOP;
    let fft = Fft::new(n_fft);
    (0..frames)
        .map(|t| {
            let start = (t * HOP) as isize - pad as isize;
            let frame: Vec<f64> = (0..n_fft)
                .map(|i| {
                    let w = if i >= left && i < left + win.len() { win[i - left] } else { 0.0 };
                    if w == 0.0 { 0.0 } else { w * sample(start + i as isize) }
                })
                .collect();
            fft.power(&frame)
        })
        .collect()
}

/// NeMo's `AudioToMelSpectrogramPreprocessor` at inference (no dither):
/// 0.97 pre-emphasis, n_fft 512, window 400 (symmetric Hann), hop 160,
/// zero padding, power, Slaney mels to 8 kHz, ln(x + 2^-24), then each mel
/// normalized over time (mean, unbiased std + 1e-5).
pub fn nemo_features(wave: &[f32], n_mels: usize) -> Features {
    let mut x: Vec<f64> = wave.iter().map(|&v| v as f64).collect();
    for i in (1..x.len()).rev() {
        x[i] -= 0.97 * x[i - 1];
    }
    let spec = stft_power(&x, 512, &hann(400, false), false);
    let fb = mel_filters(RATE, 512, n_mels, 0.0, 8000.0);
    let frames = spec.len();
    let guard = 2f64.powi(-24);
    let mut rows: Vec<Vec<f64>> = fb
        .iter()
        .map(|w| spec.iter().map(|p| (w.iter().zip(p).map(|(a, b)| a * b).sum::<f64>() + guard).ln()).collect())
        .collect();
    let valid = wave.len() / HOP + 1;
    for row in rows.iter_mut() {
        let n = valid.min(frames);
        let mean = row[..n].iter().sum::<f64>() / n as f64;
        let var = if n > 1 { row[..n].iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1) as f64 } else { 0.0 };
        let std = var.sqrt() + 1e-5;
        for (t, v) in row.iter_mut().enumerate() {
            *v = if t < n { (*v - mean) / std } else { 0.0 };
        }
    }
    Features { n_mels, frames, data: rows.into_iter().flatten().map(|v| v as f32).collect() }
}

pub const WHISPER_SAMPLES: usize = 30 * RATE as usize;
pub const WHISPER_FRAMES: usize = 3000;

/// `WhisperFeatureExtractor`: the wave padded (or cut: `split_at_quiet` comes
/// first) to 30 s, n_fft 400
/// with a periodic Hann window, hop 160, reflect padding, power, Slaney
/// mels, log10(max(x, 1e-10)) without the last frame, clamped to 8 below
/// the peak, then (x + 4) / 4.
pub fn whisper_features(wave: &[f32], n_mels: usize) -> Features {
    let mut x: Vec<f64> = wave.iter().take(WHISPER_SAMPLES).map(|&v| v as f64).collect();
    x.resize(WHISPER_SAMPLES, 0.0);
    let spec = stft_power(&x, 400, &hann(400, true), true);
    let fb = mel_filters(RATE, 400, n_mels, 0.0, 8000.0);
    let frames = spec.len() - 1;
    let mut rows: Vec<Vec<f64>> = fb
        .iter()
        .map(|w| {
            spec[..frames].iter().map(|p| w.iter().zip(p).map(|(a, b)| a * b).sum::<f64>().max(1e-10).log10()).collect()
        })
        .collect();
    let peak = rows.iter().flatten().copied().fold(f64::MIN, f64::max);
    for row in rows.iter_mut() {
        for v in row.iter_mut() {
            *v = (v.max(peak - 8.0) + 4.0) / 4.0;
        }
    }
    Features { n_mels, frames, data: rows.into_iter().flatten().map(|v| v as f32).collect() }
}

const FRAME_MS: usize = 30;
/// 240 ms: longer than the stop in a "t" or a "k".
const PAUSE_FRAMES: usize = 8;
/// In frames.
const SECOND: usize = 1000 / FRAME_MS;
const DIGITAL_SILENCE_DBFS: f64 = -90.0;
/// How far the noise of a room rises above its quietest frame.
const ROOM_MARGIN_DB: f64 = 6.0;
/// How far the quietest 2 % of a room lie apart.
const ROOM_SPREAD_DB: f64 = 3.0;
/// Above this a quiet level needs proof: a soft voice may be no louder.
const PROOF_DBFS: f64 = -45.0;
/// A floor above this may as well be a soft voice.
const LOUD_ROOM_DBFS: f64 = -38.0;

/// RMS level of a frame in dBFS, at least -100.
fn frame_level(frame: &[f32]) -> f64 {
    let power = frame.iter().map(|&x| x as f64 * x as f64).sum::<f64>() / frame.len().max(1) as f64;
    (10.0 * power.log10()).max(-100.0)
}

/// At or below this level a frame holds the room and no voice. It is measured
/// from the quietest frame, so that no cough, click or shout moves it. The
/// quietest frames of speech without a pause are speech: where they may be a
/// voice, only silence is quiet.
fn quiet_level(levels: &[f64]) -> f64 {
    // Digital silence (a microphone that starts) says nothing about the room,
    // nor does a frame beside it, which may be half of each.
    let digital = |l: &f64| *l <= DIGITAL_SILENCE_DBFS;
    let heard = |i: &usize| !levels[i.saturating_sub(1)..(i + 2).min(levels.len())].iter().any(digital);
    let Some(lowest) = (0..levels.len()).filter(heard).map(|i| levels[i]).min_by(f64::total_cmp) else {
        return SILENCE_DBFS;
    };
    let levels = &levels[levels.iter().position(|l| !digital(l)).unwrap_or(0)..];
    let mut sorted = levels.to_vec();
    sorted.sort_by(f64::total_cmp);
    let floor = sorted[sorted.len() * 2 / 100];
    let quiet = lowest + ROOM_MARGIN_DB;
    if floor <= DIGITAL_SILENCE_DBFS || quiet <= SILENCE_DBFS {
        return SILENCE_DBFS;
    }
    if floor > lowest + ROOM_SPREAD_DB {
        return SILENCE_DBFS; // the room is heard so seldom that the floor may be a soft voice
    }
    if quiet > PROOF_DBFS {
        // A loud room shows in several pauses, a tenth of the time at least.
        let below = levels.iter().filter(|l| **l <= quiet).count();
        let pauses = levels.split(|l| *l > quiet).filter(|run| run.len() >= PAUSE_FRAMES).count();
        if below * 10 < levels.len() {
            return SILENCE_DBFS;
        }
        // Most of the time: a long hold, or a soft voice.
        if lowest >= LOUD_ROOM_DBFS || pauses < 3 || below * 2 > levels.len() {
            return if lowest < PROOF_DBFS { PROOF_DBFS } else { SILENCE_DBFS };
        }
    }
    quiet
}

/// The last pause in the frames `low..high`, to its real end.
fn pause(quiet: &[bool], low: usize, high: usize) -> Option<Range<usize>> {
    let at = (low..(high + 1).saturating_sub(PAUSE_FRAMES)).rev().find(|&i| !quiet[i..i + PAUSE_FRAMES].contains(&false))?;
    let (mut start, mut end) = (at, at + PAUSE_FRAMES);
    while start > low && quiet[start - 1] {
        start -= 1;
    }
    while end < quiet.len() && quiet[end] {
        end += 1;
    }
    Some(start..end)
}

/// `split_at_quiet` in frames: the level of each, and at most `span` in a
/// part. `cut_at_quiet` in the Python brain (local_speech.py) is the same:
/// `tests/speech_split_parity.rs`.
pub fn cut_at_quiet(levels: &[f64], span: usize) -> Option<Vec<Range<usize>>> {
    let level = quiet_level(levels);
    let quiet: Vec<bool> = levels.iter().map(|l| *l <= level).collect();
    // None: steady noise, or a voice as steady, not known which. What follows
    // the last frame above it may be left out.
    let last = quiet.iter().rposition(|q| !q)? + 1;
    let (mut start, mut out) = (0, vec![]);
    while quiet.len() - start > span {
        let (low, end) = (start + SECOND, start + span);
        if !quiet[end..].contains(&false) {
            out.push(start..end); // nothing but the room follows
            start = quiet.len();
            break;
        }
        let mut found = pause(&quiet, low, end)?;
        let mut cut = (found.start + found.end.min(end)) / 2;
        // What is left may be a click (the key let go) and no words: then cut
        // at a pause before, so that it comes with some speech.
        while quiet[cut..].iter().filter(|q| !**q).count() < SECOND {
            let Some(before) = pause(&quiet, low, found.start) else { break };
            let earlier = (before.start + before.end) / 2;
            if last.saturating_sub(earlier) > span {
                break;
            }
            (found, cut) = (before, earlier);
        }
        out.push(start..cut);
        start = cut;
    }
    if start < quiet.len() {
        out.push(start..quiet.len());
    }
    out.retain(|p| quiet[p.clone()].contains(&false));
    Some(out)
}

/// `wave` in parts of at most `longest` samples, each cut in the middle of a
/// pause. Only the room is left out: a part that holds nothing else (Whisper
/// makes up words for it) and what follows the last word. None when there is
/// no clear pause to cut in: a cut could go through a word.
pub fn split_at_quiet(wave: &[f32], rate: u32, longest: usize) -> Option<Vec<Range<usize>>> {
    if wave.len() <= longest {
        return Some(std::iter::once(0..wave.len()).collect());
    }
    let step = (rate as usize * FRAME_MS / 1000).max(1);
    let mut levels: Vec<f64> = wave.chunks(step).map(frame_level).collect();
    // A few samples at the end may lie near zero by chance: with those before.
    let end = levels.len() - 1;
    levels[end] = levels[end].max(frame_level(&wave[wave.len().saturating_sub(step)..]));
    let cuts = cut_at_quiet(&levels, longest / step)?;
    Some(cuts.into_iter().map(|p| p.start * step..(p.end * step).min(wave.len())).collect())
}

/// PCM16LE at `rate` -> f32 samples at 16 kHz, linearly interpolated like
/// the Python brain's `np.interp`.
pub fn wave_16k(pcm: &[u8], rate: u32) -> Vec<f32> {
    let w: Vec<f32> = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
    if rate == RATE || w.is_empty() {
        return w;
    }
    let n = (w.len() as f64 * RATE as f64 / rate as f64) as usize;
    (0..n)
        .map(|i| {
            let at = i as f64 * rate as f64 / RATE as f64;
            let j = at as usize;
            let f = (at - j as f64) as f32;
            let a = w[j.min(w.len() - 1)];
            let b = w[(j + 1).min(w.len() - 1)];
            a + (b - a) * f
        })
        .collect()
}

// ---------------------------------------------------------------- tokens

/// NeMo's `vocab.txt`: one `piece id` per line.
#[derive(Debug, Clone, Default)]
pub struct Vocab {
    pub pieces: Vec<String>,
    pub ids: HashMap<String, i64>,
}

impl Vocab {
    pub fn parse(text: &str) -> Result<Vocab, String> {
        let mut v = Vocab::default();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let (piece, id) = line.rsplit_once(' ').ok_or_else(|| format!("bad vocab line {line:?}"))?;
            let id: usize = id.trim().parse().map_err(|_| format!("bad vocab id in {line:?}"))?;
            if v.pieces.len() <= id {
                v.pieces.resize(id + 1, String::new());
            }
            v.pieces[id] = piece.to_string();
            v.ids.insert(piece.to_string(), id as i64);
        }
        Ok(v)
    }

    pub fn id(&self, piece: &str) -> Result<i64, String> {
        self.ids.get(piece).copied().ok_or_else(|| format!("the vocabulary has no {piece}"))
    }

    /// SentencePiece pieces to text: `▁` is a space; no space at the start
    /// or before punctuation (onnx-asr's DECODE_SPACE_PATTERN).
    pub fn decode(&self, tokens: &[i64]) -> String {
        let joined: String = tokens
            .iter()
            .filter_map(|&t| self.pieces.get(t as usize))
            .filter(|p| !(p.starts_with("<|") && p.ends_with("|>")) && p.as_str() != "<blk>")
            .map(|p| p.replace('\u{2581}', " "))
            .collect();
        space_pattern()
            .replace_all(&joined, |c: &regex::Captures| if c.get(1).is_some() { " " } else { "" })
            .into_owned()
    }
}

fn space_pattern() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| Regex::new(r"\A\s|\s\B|(\s)\b").unwrap())
}

/// GPT-2's byte <-> printable character table (`bytes_to_unicode`).
fn byte_decoder() -> HashMap<char, u8> {
    let mut bs: Vec<u32> = (b'!' as u32..=b'~' as u32).chain(0xA1..=0xAC).chain(0xAE..=0xFF).collect();
    let mut cs = bs.clone();
    let mut n = 0;
    for b in 0..256u32 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(256 + n);
            n += 1;
        }
    }
    bs.into_iter().zip(cs).map(|(b, c)| (char::from_u32(c).unwrap(), b as u8)).collect()
}

/// Whisper's tokenizer: `vocab.json` and `added_tokens.json`.
#[derive(Debug, Clone, Default)]
pub struct WhisperTokens {
    pub tokens: HashMap<i64, String>,
    pub special: HashMap<String, i64>,
}

impl WhisperTokens {
    pub fn parse(vocab_json: &str, added_json: &str) -> Result<WhisperTokens, String> {
        let table = |text: &str| -> Result<Vec<(String, i64)>, String> {
            let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
            Ok(v.as_object().ok_or("not a JSON object")?.iter().filter_map(|(k, v)| Some((k.clone(), v.as_i64()?))).collect())
        };
        let mut t = WhisperTokens::default();
        for (k, id) in table(vocab_json)? {
            t.tokens.insert(id, k);
        }
        for (k, id) in table(added_json)? {
            t.special.insert(k, id);
        }
        Ok(t)
    }

    /// A special token's id: `added_tokens.json`, else `vocab.json` (where
    /// `<|endoftext|>` lives).
    pub fn id(&self, name: &str) -> Result<i64, String> {
        self.special
            .get(name)
            .copied()
            .or_else(|| self.tokens.iter().find(|(_, t)| t.as_str() == name).map(|(id, _)| *id))
            .ok_or_else(|| format!("the tokenizer has no {name}"))
    }

    /// Language tokens (`<|en|>` ...): id -> code.
    pub fn languages(&self) -> Vec<(i64, String)> {
        let mut v: Vec<(i64, String)> = self
            .special
            .iter()
            .filter_map(|(k, &id)| {
                let code = k.strip_prefix("<|")?.strip_suffix("|>")?;
                (code.len() <= 3 && code.chars().all(|c| c.is_ascii_lowercase()) || code == "haw" || code == "yue")
                    .then(|| (id, code.to_string()))
            })
            .collect();
        v.sort();
        v
    }

    /// Byte-level BPE to text, special tokens dropped.
    pub fn decode(&self, ids: &[i64]) -> String {
        let eot = self.id("<|endoftext|>").unwrap_or(i64::MAX);
        let table = byte_decoder();
        let bytes: Vec<u8> = ids
            .iter()
            .filter(|&&id| id < eot)
            .filter_map(|id| self.tokens.get(id))
            .flat_map(|t| t.chars().filter_map(|c| table.get(&c).copied()).collect::<Vec<_>>())
            .collect();
        String::from_utf8_lossy(&bytes).trim().to_string()
    }
}

// ---------------------------------------------------------------- decoders

fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for (i, x) in v.iter().enumerate() {
        if *x > v[best] {
            best = i;
        }
    }
    best
}

/// The TDT prediction and joint network for one encoder frame.
pub trait TdtJoint {
    type State: Clone;
    fn initial(&mut self) -> Result<Self::State, String>;
    /// Logits over the vocabulary (blank included) then the durations, and
    /// the state after feeding `token`.
    fn step(&mut self, frame: &[f32], token: i64, state: &Self::State) -> Result<(Vec<f32>, Self::State), String>;
}

pub const TDT_MAX_TOKENS_PER_STEP: usize = 10;

/// Greedy TDT decoding (`NemoConformerTdt._decoding`): at each frame emit
/// the best token (the state moves on only for a real token), then jump by
/// the best duration; a blank or ten tokens at one frame move one frame.
/// `frames`: encoder frames, each of the encoder's width. Returns (token, frame).
pub fn tdt_greedy<J: TdtJoint>(
    joint: &mut J,
    frames: &[Vec<f32>],
    vocab_size: usize,
    blank: i64,
) -> Result<Vec<(i64, usize)>, String> {
    let mut state = joint.initial()?;
    let mut out: Vec<(i64, usize)> = vec![];
    let (mut t, mut emitted) = (0usize, 0usize);
    let stop = crate::cancel::current();
    while t < frames.len() {
        if crate::cancel::is_set(&stop) {
            return Err(crate::cancel::STOPPED.into());
        }
        let last = out.last().map_or(blank, |(tok, _)| *tok);
        let (logits, next) = joint.step(&frames[t], last, &state)?;
        if logits.len() < vocab_size {
            return Err("the joint network returned too few logits".into());
        }
        let token = argmax(&logits[..vocab_size]) as i64;
        let step = if logits.len() > vocab_size { argmax(&logits[vocab_size..]) } else { 0 };
        if token != blank {
            state = next;
            out.push((token, t));
            emitted += 1;
        }
        if step > 0 {
            t += step;
            emitted = 0;
        } else if token == blank || emitted == TDT_MAX_TOKENS_PER_STEP {
            t += 1;
            emitted = 0;
        }
    }
    Ok(out)
}

/// An autoregressive decoder: logits for the next token after `tokens`
/// (the model may cache everything but the last one).
pub trait NextToken {
    fn next(&mut self, tokens: &[i64]) -> Result<Vec<f32>, String>;
}

/// What the person is told when the decoder ran out of room.
pub const CUT_SHORT: &str =
    "Only part of your speech was understood, so nothing was started. Say it in shorter parts, or type it.";

/// Argmax until `eos`; the prompt is not returned. `max_len` tokens in all
/// without it are only the start of a transcript: an error. So is a cancelled
/// transcription (`cancel::scope`), which ends between two tokens.
pub fn greedy<D: NextToken>(dec: &mut D, prompt: &[i64], eos: i64, max_len: usize) -> Result<Vec<i64>, String> {
    let stop = crate::cancel::current();
    let mut tokens = prompt.to_vec();
    while tokens.len() < max_len {
        if crate::cancel::is_set(&stop) {
            return Err(crate::cancel::STOPPED.into());
        }
        let logits = dec.next(&tokens)?;
        let t = argmax(&logits) as i64;
        if t == eos {
            return Ok(tokens[prompt.len()..].to_vec());
        }
        tokens.push(t);
    }
    Err(CUT_SHORT.into())
}

/// Canary's decoder prompt: transcribe `lang` to `lang`, punctuation and
/// capitals on, no ITN, no timestamps, no diarization.
pub fn canary_prompt(v: &Vocab, lang: &str) -> Result<Vec<i64>, String> {
    [
        "<|startofcontext|>",
        "<|startoftranscript|>",
        "<|emo:undefined|>",
        &format!("<|{lang}|>"),
        &format!("<|{lang}|>"),
        "<|pnc|>",
        "<|noitn|>",
        "<|notimestamp|>",
        "<|nodiarize|>",
    ]
    .iter()
    .map(|p| v.id(p))
    .collect()
}

pub const CANARY_MAX_LEN: usize = 1024;
pub const WHISPER_MAX_LEN: usize = 448;

/// Whisper's prompt: start, the language (given and known to this Whisper,
/// else the decoder's best language token after the start), transcribe, no
/// timestamps.
pub fn whisper_prompt<D: NextToken>(t: &WhisperTokens, dec: &mut D, lang: Option<&str>) -> Result<Vec<i64>, String> {
    let sot = t.id("<|startoftranscript|>")?;
    let lang_id = match lang.and_then(|l| t.id(&format!("<|{l}|>")).ok()) {
        Some(id) => id,
        None => {
            let logits = dec.next(&[sot])?;
            t.languages()
                .into_iter()
                .filter(|(id, _)| (*id as usize) < logits.len())
                .max_by(|a, b| logits[a.0 as usize].total_cmp(&logits[b.0 as usize]))
                .map(|(id, _)| id)
                .ok_or("no language tokens")?
        }
    };
    Ok(vec![sot, lang_id, t.id("<|transcribe|>")?, t.id("<|notimestamps|>")?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_matches_a_plain_dft() {
        for n in [8usize, 12, 400, 512, 7] {
            let frame: Vec<f64> = (0..n).map(|i| ((i * 7 % 13) as f64 - 6.0) / 3.0).collect();
            let fast = Fft::new(n).power(&frame);
            for (k, p) in fast.iter().enumerate() {
                let (mut re, mut im) = (0.0, 0.0);
                for (i, x) in frame.iter().enumerate() {
                    let a = -2.0 * PI * (k * i) as f64 / n as f64;
                    re += x * a.cos();
                    im += x * a.sin();
                }
                assert!((p - (re * re + im * im)).abs() < 1e-6 * (1.0 + p.abs()), "n {n} bin {k}");
            }
        }
    }

    #[test]
    fn slaney_mel_filters() {
        let fb = mel_filters(16_000, 400, 80, 0.0, 8000.0);
        assert_eq!((fb.len(), fb[0].len()), (80, 201));
        // By hand: 8 kHz is 45.245 Slaney mels, so the first triangle spans
        // 0, 37.24 and 74.48 Hz; bin 1 (40 Hz) sits on its falling edge:
        // (74.48 - 40) / 37.24 * 2 / 74.48 = 0.02486.
        assert!((fb[0][1] - 0.024_86).abs() < 2e-5, "{}", fb[0][1]);
        assert_eq!(fb[0][0], 0.0);
        // Slaney area normalization: wider filters are lower.
        let peak = |r: &Vec<f64>| r.iter().copied().fold(0.0, f64::max);
        assert!(peak(&fb[79]) < peak(&fb[10]));
        assert!((hz_to_mel(mel_to_hz(30.0)) - 30.0).abs() < 1e-9 && (hz_to_mel(1000.0) - 15.0).abs() < 1e-12);
    }

    #[test]
    fn nemo_features_shape_and_normalization() {
        let wave: Vec<f32> = (0..16_000).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let f = nemo_features(&wave, 128);
        assert_eq!((f.n_mels, f.frames), (128, 101));
        for m in [0, 40, 127] {
            let row: Vec<f64> = (0..f.frames).map(|t| f.at(m, t) as f64).collect();
            let mean = row.iter().sum::<f64>() / row.len() as f64;
            assert!(mean.abs() < 1e-4, "mel {m} mean {mean}");
        }
        assert!(f.data.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn whisper_features_fill_thirty_seconds() {
        let wave: Vec<f32> = (0..8_000).map(|i| (i as f32 * 0.2).sin() * 0.5).collect();
        let f = whisper_features(&wave, 80);
        assert_eq!((f.n_mels, f.frames), (80, 3000));
        let max = f.data.iter().copied().fold(f32::MIN, f32::max);
        let min = f.data.iter().copied().fold(f32::MAX, f32::min);
        assert!(max - min <= 2.0 + 1e-5, "clamped to 8 below the peak: {min}..{max}");
        // Silence after the speech sits at the floor.
        assert!((f.at(0, 2999) - min).abs() < 1e-6);
    }

    #[test]
    fn reflect_padding_mirrors_without_the_edge() {
        let x = [1.0, 2.0, 3.0, 4.0];
        let power = stft_power(&x, 4, &[1.0, 1.0, 1.0, 1.0], true);
        // Frame 0 centred at 0: [3, 2, 1, 2] -> DC = 8.
        assert!((power[0][0] - 64.0).abs() < 1e-9);
        let zero = stft_power(&x, 4, &[1.0, 1.0, 1.0, 1.0], false);
        assert!((zero[0][0] - 9.0).abs() < 1e-9, "[0, 0, 1, 2]");
    }

    #[test]
    fn sentencepiece_text() {
        let v = Vocab::parse("<unk> 0\n\u{2581}Hello 1\n, 2\n\u{2581}world 3\n! 4\n<|en|> 5\n<blk> 6\n").unwrap();
        assert_eq!(v.decode(&[1, 2, 3, 4]), "Hello, world!");
        assert_eq!(v.decode(&[5, 1, 6]), "Hello");
        assert_eq!(v.id("<blk>").unwrap(), 6);
    }

    #[test]
    fn whisper_byte_level_text() {
        let vocab = r#"{"Hello": 0, "Ġworld": 1, "Ã©": 2}"#;
        let added = r#"{"<|endoftext|>": 50257, "<|startoftranscript|>": 50258, "<|en|>": 50259, "<|fr|>": 50260,
                        "<|transcribe|>": 50359, "<|notimestamps|>": 50363}"#;
        let t = WhisperTokens::parse(vocab, added).unwrap();
        assert_eq!(t.decode(&[0, 1, 2, 50257]), "Hello worldé");
        assert_eq!(t.languages().iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>(), ["en", "fr"]);
    }

    struct Script(Vec<Vec<f32>>, usize);

    impl NextToken for Script {
        fn next(&mut self, _tokens: &[i64]) -> Result<Vec<f32>, String> {
            self.1 += 1;
            Ok(self.0[(self.1 - 1).min(self.0.len() - 1)].clone())
        }
    }

    fn onehot(n: usize, i: usize) -> Vec<f32> {
        (0..n).map(|j| if j == i { 1.0 } else { 0.0 }).collect()
    }

    #[test]
    fn greedy_stops_at_end_of_text_and_detects_the_language() {
        let mut d = Script(vec![onehot(8, 3), onehot(8, 4), onehot(8, 7)], 0);
        assert_eq!(greedy(&mut d, &[1, 2], 7, 100).unwrap(), [3, 4]);
        let mut d = Script(vec![onehot(8, 3); 10], 0);
        assert_eq!(greedy(&mut d, &[1], 7, 4), Err(CUT_SHORT.into()), "no room: not the whole transcript");
        let _stopped = crate::cancel::scope(std::sync::Arc::new(true.into()));
        let mut d = Script(vec![onehot(8, 3); 10], 0);
        assert_eq!((greedy(&mut d, &[1], 7, 100), d.1), (Err(crate::cancel::STOPPED.into()), 0));
        drop(_stopped);
        let added = r#"{"<|endoftext|>": 5, "<|startoftranscript|>": 6, "<|en|>": 2, "<|fr|>": 3, "<|transcribe|>": 7, "<|notimestamps|>": 8}"#;
        let t = WhisperTokens::parse("{}", added).unwrap();
        let mut d = Script(vec![onehot(9, 3)], 0);
        assert_eq!(whisper_prompt(&t, &mut d, None).unwrap(), [6, 3, 7, 8], "detected fr");
        assert_eq!(whisper_prompt(&t, &mut d, Some("en")).unwrap(), [6, 2, 7, 8]);
        assert_eq!(whisper_prompt(&t, &mut d, Some("xx")).unwrap(), [6, 3, 7, 8], "unknown to this Whisper: detected");
    }

    /// (seconds, level) parts as samples at 1 kHz, each a square wave: its RMS is its level.
    fn speech(parts: &[(f64, f32)]) -> Vec<f32> {
        parts
            .iter()
            .flat_map(|(s, level)| (0..(s * 1000.0).round() as usize).map(move |i| if i % 2 == 0 { -level } else { *level }))
            .collect()
    }

    fn db(level: f64) -> f32 {
        10f64.powf(level / 20.0) as f32
    }

    /// Words of 0.7 s with pauses of 0.4 s between them.
    fn words(seconds: f64, level: f64, room: f64) -> Vec<(f64, f32)> {
        [(0.7, db(level)), (0.4, db(room))].repeat((seconds / 1.1).round() as usize)
    }

    /// The split of `parts`, after checking what always holds: each sample
    /// above the room is inside exactly one part, no part is too long for
    /// Whisper, and no cut touches a sample above the room.
    fn checked(parts: &[(f64, f32)], room: f64) -> Option<Vec<Range<usize>>> {
        let wave = speech(parts);
        let cuts = split_at_quiet(&wave, 1000, 30_000)?;
        let voice: Vec<bool> = wave.iter().map(|x| x.abs() > db(room) * 1.1).collect();
        let mut held = vec![0; wave.len()];
        for p in &cuts {
            assert!(!p.is_empty() && p.len() <= 30_000, "{cuts:?}");
            held[p.clone()].iter_mut().for_each(|n| *n += 1);
            let near = p.start.saturating_sub(100)..p.start + 100;
            assert!(p.start == 0 || !voice[near].contains(&true), "a cut in a word: {cuts:?}");
        }
        assert!(held.iter().zip(&voice).all(|(n, v)| *n == 1 || (*n == 0 && !v)), "speech lost or twice: {cuts:?}");
        Some(cuts)
    }

    #[test]
    fn long_audio_is_split_inside_its_pauses_and_nothing_is_lost() {
        // 110 s of words, in rooms from silent to loud.
        for room in [-90.0, -60.0, -50.0, -40.0] {
            let parts = checked(&words(110.0, -20.0, room), room).unwrap();
            assert!((4..=8).contains(&parts.len()), "{room}: {parts:?}");
        }
        // The only pause is early: that is where it is cut.
        let parts = checked(&[(5.0, 0.3), (0.5, 0.0), (29.0, 0.3)], -60.0).unwrap();
        assert!(parts.len() == 2 && (5001..5500).contains(&parts[0].end), "{parts:?}");
        // What comes after the last word is no part of its own.
        assert_eq!(checked(&[(27.0, 0.3), (8.0, 0.002)], -53.0).as_deref(), Some(std::slice::from_ref(&(0..30_000))));
        // Short enough: whole.
        assert_eq!(checked(&[(30.0, 0.3)], -60.0).as_deref(), Some(std::slice::from_ref(&(0..30_000))));
        // One short request in a long hold, in a room at -50 dBFS.
        assert_eq!(checked(&[(2.0, 0.003), (1.0, 0.3), (33.0, 0.003)], -50.0).unwrap().len(), 1);
        // A minute of thinking: the room between is no part.
        let think = checked(&[(5.0, 0.3), (60.0, 0.003), (5.0, 0.3)], -50.0).unwrap();
        assert!(think.len() == 2 && think[0].end < think[1].start, "{think:?}");
    }

    #[test]
    fn a_loud_noise_or_a_soft_voice_loses_no_speech() {
        for room in [-60.0, -50.0, -40.0] {
            let mut talk = vec![(0.4, db(-2.0))]; // a cough
            talk.extend(words(13.0, -20.0, room));
            talk.extend([(18.0, db(-20.0)), (0.4, db(room))]);
            talk.extend(words(13.0, -20.0, room));
            assert!(checked(&talk, room).is_some(), "a cough, then speech over {room} dBFS");
        }
        // Four soft words at the end, over a room at -40 dBFS: split or refused.
        for soft in [-32.0, -30.0] {
            let mut talk = vec![(28.0, db(-10.0)), (0.5, db(-40.0))];
            talk.extend(words(4.4, soft, -40.0));
            checked(&talk, -40.0);
        }
        // A soft stretch in the middle.
        for soft in [-32.0, -36.0, -40.0] {
            let talk = [words(20.0, -20.0, -60.0), words(22.0, soft, -60.0), words(20.0, -20.0, -60.0)].concat();
            assert!(checked(&talk, -60.0).is_some(), "{soft}");
        }
    }

    #[test]
    fn the_end_of_a_long_hold_costs_no_request() {
        // The click of the key that is let go is no part of its own: Whisper
        // would find no words in it, or make some up.
        let mut click = words(29.0, -20.0, -60.0);
        click.extend([(2.0, db(-60.0)), (0.06, db(-15.0)), (0.3, db(-60.0))]);
        let parts = checked(&click, -60.0).unwrap();
        assert!(parts.last().unwrap().start < 28_000, "{parts:?}");
        // Nor when the key is held on for long after a click.
        click.push((29.0, db(-60.0)));
        let parts = checked(&click, -60.0).unwrap();
        assert!(parts.last().unwrap().start < 28_000, "{parts:?}");
        // The words end just before Whisper's 30 s.
        let late = [(29.9, db(-20.0)), (2.3, db(-60.0))];
        assert_eq!(checked(&late, -60.0).as_deref(), Some(std::slice::from_ref(&(0..30_000))));
        // A microphone that starts with zeros says nothing about the room.
        // nor when they end, or the recording does, inside a frame.
        for zeros in [0.9, 0.08, 0.11] {
            let talk = [vec![(zeros, 0.0)], words(39.0, -20.0, -50.0)].concat();
            assert!(checked(&talk, -50.0).is_some(), "{zeros}");
        }
        let end = [words(39.0, -20.0, -50.0), vec![(0.02, db(-50.0)), (0.005, db(-65.0))]].concat();
        assert!(checked(&end, -50.0).is_some());
    }

    #[test]
    fn a_voice_near_the_level_of_the_room_is_not_dropped() {
        // Turned away from the microphone: 30 s at -42 dBFS. Split or refused.
        let mut talk = vec![(10.0, db(-20.0)), (1.2, db(-46.0))];
        talk.extend([(0.7, db(-42.0)), (0.3, db(-44.0))].repeat(30));
        checked(&talk, -46.0);
        // Soft stretches at -40 dBFS look like a loud room; the 0.5 s at -65
        // show that they are not.
        for room in [-65.0, -48.5, -45.5] {
            let mut talk = [(4.3, db(-20.0)), (0.3, db(-40.0))].repeat(6);
            talk.extend([(0.5, db(room)), (1.5, db(-20.0)), (4.0, db(-40.0))]);
            // At -65 the half second is a real pause to cut in.
            assert_eq!(checked(&talk, room).is_some(), room == -65.0, "{room}");
        }
        // The same with a soft voice that rises and falls.
        let mut talk = [(4.3, db(-20.0)), (0.3, db(-43.0))].repeat(6);
        talk.extend([(0.5, db(-48.5)), (1.5, db(-20.0))]);
        talk.extend([(0.39, db(-43.0)), (0.39, db(-38.0))].repeat(5));
        assert_eq!(checked(&talk, -48.5), None);
    }

    #[test]
    fn speech_without_a_clear_pause_is_refused() {
        let loud = db(-20.0);
        let mut three = [(10.0, loud), (0.5, db(-36.0))].repeat(3);
        three.push((10.0, loud));
        let six = |level: f64| [[(5.0, loud), (0.35, db(level))].repeat(6), vec![(5.0, loud)]].concat();
        for (why, parts) in [
            ("no pause", vec![(31.0, loud)]),
            ("a dip as short as a t or a k", [(0.7, loud), (0.12, 0.0)].repeat(50)),
            ("softer words", [(0.7, loud), (0.5, loud / 3.0)].repeat(50)),
            ("one word 16 dB softer", vec![(20.0, loud), (0.5, db(-36.0)), (20.0, loud)]),
            ("three words 16 dB softer", three),
            ("six words at -44 dBFS", six(-44.0)),
            ("six words at -47 dBFS", six(-47.0)),
            ("a cough, then no pause", vec![(0.4, db(-2.0)), (40.0, loud)]),
            ("a quiet voice without a pause", vec![(0.4, db(-2.0)), (40.0, db(-38.0))]),
            ("steady noise and no voice", vec![(40.0, db(-48.0))]),
            ("one pause, then more than Whisper takes", vec![(5.0, loud), (0.5, 0.0), (31.0, loud)]),
        ] {
            assert_eq!(checked(&parts, -90.0), None, "{why}");
        }
    }

    #[test]
    fn whatever_is_said_every_sample_of_speech_is_in_one_part() {
        // xorshift: the same recordings each time.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut between = move |low: f64, high: f64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            low + (high - low) * ((seed >> 11) as f64 / (1u64 << 53) as f64)
        };
        let mut split = 0;
        for _ in 0..300 {
            let room = [-90.0, -60.0, -50.0, -42.0, -38.0][between(0.0, 5.0) as usize];
            let mut parts = vec![];
            if between(0.0, 1.0) < 0.5 {
                parts.push((between(0.05, 0.6), db(-1.0)));
            }
            while parts.iter().map(|p| p.0).sum::<f64>() < 70.0 {
                let level = between((room + 8.0f64).max(-50.0), -8.0);
                parts.push(([0.3, 0.7, 2.0, 9.0][between(0.0, 4.0) as usize] * between(0.7, 1.3), db(level)));
                if between(0.0, 1.0) < 0.8 {
                    parts.push(([0.1, 0.4, 0.8, 12.0][between(0.0, 4.0) as usize] * between(0.8, 1.2), db(room)));
                }
            }
            split += checked(&parts, room).is_some() as usize;
        }
        assert!(split > 150, "most are split, not refused: {split}");
    }

    /// A joint that reads its decision from the frame: [token, duration].
    struct Joint {
        calls: usize,
    }

    impl TdtJoint for Joint {
        type State = i64;

        fn initial(&mut self) -> Result<i64, String> {
            Ok(0)
        }

        fn step(&mut self, frame: &[f32], token: i64, state: &i64) -> Result<(Vec<f32>, i64), String> {
            self.calls += 1;
            let mut logits = onehot(5, frame[0] as usize);
            logits.extend(onehot(5, frame[1] as usize));
            Ok((logits, state + token + 1))
        }
    }

    #[test]
    fn tdt_jumps_by_durations_and_skips_blanks() {
        // vocab 5 with blank 4; durations 0..4.
        let frames = vec![
            vec![1.0, 0.0], // token 1, stay: the next call is still frame 0
            vec![4.0, 0.0],
            vec![2.0, 2.0], // token 2, jump 2
            vec![4.0, 1.0],
            vec![3.0, 1.0],
        ];
        let mut frames = frames;
        // Frame 0 answers token 1 then (after the state moves) blank.
        frames[0] = vec![1.0, 1.0];
        let mut j = Joint { calls: 0 };
        let out = tdt_greedy(&mut j, &frames, 5, 4).unwrap();
        assert_eq!(out, [(1, 0), (4, 1)].iter().filter(|(t, _)| *t != 4).copied().chain([(2, 2), (3, 4)]).collect::<Vec<_>>());
        // Ten tokens at one frame move on by one.
        let mut j = Joint { calls: 0 };
        let out = tdt_greedy(&mut j, &[vec![1.0, 0.0]], 5, 4).unwrap();
        assert_eq!(out.len(), TDT_MAX_TOKENS_PER_STEP);
    }
}
