//! The on-device speech networks through ONNX Runtime (`ort`, the `onnx`
//! feature): the encoders and decoders of the models `local_speech.rs`
//! installs, behind the traits of `speech.rs`, which holds the features and
//! the decoding rules.
//!
//! Input and output names come from each model's own metadata where the
//! exports differ; a state or cache input of unknown length starts empty.

use std::path::Path;

use ort::session::Session;
use ort::tensor::TensorElementType;
use ort::value::{DynValue, Tensor, ValueType};

use crate::local_speech::LocalModel;
use crate::speech::{
    self, CANARY_MAX_LEN, Features, NextToken, TdtJoint, Vocab, WHISPER_MAX_LEN, WhisperTokens, greedy, tdt_greedy,
};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn open(path: &Path) -> Result<Session, String> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    Session::builder()
        .map_err(err)?
        .with_intra_threads(threads)
        .map_err(err)?
        .with_log_level(ort::logging::LogLevel::Error)
        .map_err(err)?
        .commit_from_file(path)
        .map_err(|e| format!("cannot load {}: {e}", path.display()))
}

/// A tensor copied out of a run (outputs borrow their session).
#[derive(Clone)]
enum Owned {
    F32(Vec<i64>, Vec<f32>),
    I64(Vec<i64>, Vec<i64>),
    I32(Vec<i64>, Vec<i32>),
    Bool(Vec<i64>, Vec<bool>),
}

impl Owned {
    fn copy(v: &DynValue) -> Result<Owned, String> {
        if let Ok((s, d)) = v.try_extract_tensor::<f32>() {
            return Ok(Owned::F32(s.to_vec(), d.to_vec()));
        }
        if let Ok((s, d)) = v.try_extract_tensor::<i64>() {
            return Ok(Owned::I64(s.to_vec(), d.to_vec()));
        }
        if let Ok((s, d)) = v.try_extract_tensor::<i32>() {
            return Ok(Owned::I32(s.to_vec(), d.to_vec()));
        }
        if let Ok((s, d)) = v.try_extract_tensor::<bool>() {
            return Ok(Owned::Bool(s.to_vec(), d.to_vec()));
        }
        Err("an output of an unexpected type".into())
    }

    fn shape(&self) -> &[i64] {
        match self {
            Owned::F32(s, _) | Owned::I64(s, _) | Owned::I32(s, _) | Owned::Bool(s, _) => s,
        }
    }

    fn value(&self) -> Result<DynValue, String> {
        Ok(match self {
            Owned::F32(s, d) => Tensor::from_array((s.clone(), d.clone())).map_err(err)?.into_dyn(),
            Owned::I64(s, d) => Tensor::from_array((s.clone(), d.clone())).map_err(err)?.into_dyn(),
            Owned::I32(s, d) => Tensor::from_array((s.clone(), d.clone())).map_err(err)?.into_dyn(),
            Owned::Bool(s, d) => Tensor::from_array((s.clone(), d.clone())).map_err(err)?.into_dyn(),
        })
    }

    fn f32s(&self) -> Result<&[f32], String> {
        match self {
            Owned::F32(_, d) => Ok(d),
            _ => Err("expected a float tensor".into()),
        }
    }
}

/// An input's element type and declared shape.
fn meta(s: &Session, name: &str) -> Option<(TensorElementType, Vec<i64>)> {
    let i = s.inputs.iter().find(|i| i.name == name)?;
    match &i.input_type {
        ValueType::Tensor { ty, shape, .. } => Some((*ty, shape.to_vec())),
        _ => None,
    }
}

/// Integers as the input wants them (int32 or int64).
fn ints(s: &Session, name: &str, shape: Vec<i64>, v: Vec<i64>) -> Owned {
    match meta(s, name) {
        Some((TensorElementType::Int32, _)) => Owned::I32(shape, v.into_iter().map(|x| x as i32).collect()),
        _ => Owned::I64(shape, v),
    }
}

/// Zeros for a state or cache input: the batch (first unknown dim) is 1,
/// any other unknown dim (a past length) is 0.
fn zeros(s: &Session, name: &str) -> Result<Owned, String> {
    let (ty, shape) = meta(s, name).ok_or_else(|| format!("the model has no input {name}"))?;
    let mut first = true;
    let shape: Vec<i64> = shape
        .into_iter()
        .map(|d| {
            if d >= 0 {
                d
            } else if std::mem::take(&mut first) {
                1
            } else {
                0
            }
        })
        .collect();
    let n = shape.iter().product::<i64>().max(0) as usize;
    Ok(match ty {
        TensorElementType::Int64 => Owned::I64(shape, vec![0; n]),
        TensorElementType::Int32 => Owned::I32(shape, vec![0; n]),
        TensorElementType::Bool => Owned::Bool(shape, vec![false; n]),
        _ => Owned::F32(shape, vec![0.0; n]),
    })
}

/// Run with named inputs; every output copied, in the model's order.
fn run(s: &mut Session, inputs: Vec<(String, Owned)>) -> Result<Vec<Owned>, String> {
    let names: Vec<String> = s.outputs.iter().map(|o| o.name.clone()).collect();
    let mut values = vec![];
    for (k, v) in inputs {
        values.push((k, v.value()?));
    }
    let out = s.run(values).map_err(err)?;
    names.iter().map(|n| out.get(n).ok_or_else(|| format!("no output {n}")).and_then(Owned::copy)).collect()
}

fn features_input(f: &Features) -> Owned {
    Owned::F32(vec![1, f.n_mels as i64, f.frames as i64], f.data.clone())
}

fn input_name(s: &Session, i: usize) -> Result<String, String> {
    s.inputs.get(i).map(|x| x.name.clone()).ok_or_else(|| "the model has too few inputs".into())
}

// ---------------------------------------------------------------- NeMo

/// The NeMo encoder: features [1, mels, T] and their length.
fn nemo_encode(enc: &mut Session, f: &Features) -> Result<Vec<Owned>, String> {
    let (a, b) = (input_name(enc, 0)?, input_name(enc, 1)?);
    let len = ints(enc, &b, vec![1], vec![f.frames as i64]);
    run(enc, vec![(a, features_input(f)), (b, len)])
}

struct Joint<'a> {
    s: &'a mut Session,
}

impl TdtJoint for Joint<'_> {
    type State = (Owned, Owned);

    fn initial(&mut self) -> Result<Self::State, String> {
        Ok((zeros(self.s, "input_states_1")?, zeros(self.s, "input_states_2")?))
    }

    fn step(&mut self, frame: &[f32], token: i64, state: &Self::State) -> Result<(Vec<f32>, Self::State), String> {
        let enc = Owned::F32(vec![1, frame.len() as i64, 1], frame.to_vec());
        let targets = ints(self.s, "targets", vec![1, 1], vec![token]);
        let target_length = ints(self.s, "target_length", vec![1], vec![1]);
        let out = run(
            self.s,
            vec![
                ("encoder_outputs".into(), enc),
                ("targets".into(), targets),
                ("target_length".into(), target_length),
                ("input_states_1".into(), state.0.clone()),
                ("input_states_2".into(), state.1.clone()),
            ],
        )?;
        let logits = out.first().ok_or("no joint output")?.f32s()?.to_vec();
        let n = out.len();
        if n < 3 {
            return Err("the joint network returned no states".into());
        }
        Ok((logits, (out[n - 2].clone(), out[n - 1].clone())))
    }
}

/// [1, D, T] -> T frames of D.
fn frames_dt(o: &Owned, len: usize) -> Result<Vec<Vec<f32>>, String> {
    let s = o.shape();
    let (d, t) = (s[1] as usize, s[2] as usize);
    let data = o.f32s()?;
    Ok((0..len.min(t)).map(|j| (0..d).map(|i| data[i * t + j]).collect()).collect())
}

fn first_int(o: &Owned) -> usize {
    match o {
        Owned::I64(_, d) => d.first().copied().unwrap_or(0) as usize,
        Owned::I32(_, d) => d.first().copied().unwrap_or(0) as usize,
        Owned::F32(_, d) => d.first().copied().unwrap_or(0.0) as usize,
        Owned::Bool(..) => 0,
    }
}

struct Aed<'a> {
    s: &'a mut Session,
    embeddings: Owned,
    mask: Owned,
    mems: Option<Owned>,
}

impl NextToken for Aed<'_> {
    fn next(&mut self, tokens: &[i64]) -> Result<Vec<f32>, String> {
        let mems = match self.mems.take() {
            Some(m) => m,
            None => zeros(self.s, "decoder_mems")?,
        };
        // With a cache, only the newest token goes in.
        let fresh = mems.shape().get(2).copied().unwrap_or(0) == 0;
        let feed: Vec<i64> = if fresh { tokens.to_vec() } else { tokens[tokens.len() - 1..].to_vec() };
        let ids = ints(self.s, "input_ids", vec![1, feed.len() as i64], feed);
        let out = run(
            self.s,
            vec![
                ("input_ids".into(), ids),
                ("encoder_embeddings".into(), self.embeddings.clone()),
                ("encoder_mask".into(), self.mask.clone()),
                ("decoder_mems".into(), mems),
            ],
        )?;
        let logits = last_row(&out[0])?;
        self.mems = out.get(1).cloned();
        Ok(logits)
    }
}

/// The last position of [1, n, V] logits.
fn last_row(o: &Owned) -> Result<Vec<f32>, String> {
    let v = *o.shape().last().ok_or("empty logits")? as usize;
    let data = o.f32s()?;
    Ok(data[data.len() - v..].to_vec())
}

// ---------------------------------------------------------------- Whisper

struct WhisperDec<'a> {
    s: &'a mut Session,
    hidden: Owned,
}

impl NextToken for WhisperDec<'_> {
    /// The merged decoder without its cache: the whole prefix each step.
    fn next(&mut self, tokens: &[i64]) -> Result<Vec<f32>, String> {
        let mut inputs = vec![
            ("input_ids".to_string(), ints(self.s, "input_ids", vec![1, tokens.len() as i64], tokens.to_vec())),
            ("encoder_hidden_states".to_string(), self.hidden.clone()),
        ];
        let names: Vec<String> = self.s.inputs.iter().map(|i| i.name.clone()).collect();
        for n in names {
            if n.starts_with("past_key_values.") {
                inputs.push((n.clone(), zeros(self.s, &n)?));
            } else if n == "use_cache_branch" {
                inputs.push((n, Owned::Bool(vec![1], vec![false])));
            }
        }
        let out = run(self.s, inputs)?;
        last_row(&out[0])
    }
}

// ---------------------------------------------------------------- models

pub enum Loaded {
    Tdt { encoder: Session, joint: Session, vocab: Vocab, n_mels: usize },
    Aed { encoder: Session, decoder: Session, vocab: Vocab, n_mels: usize },
    Whisper { encoder: Session, decoder: Session, tokens: WhisperTokens, n_mels: usize },
}

fn read(folder: &Path, name: &str) -> Result<String, String> {
    std::fs::read_to_string(folder.join(name)).map_err(|e| format!("cannot read {name}: {e}"))
}

fn config_int(folder: &Path, keys: &[&str], default: usize) -> usize {
    let cfg: serde_json::Value = read(folder, "config.json").ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    keys.iter().find_map(|k| cfg.get(*k).and_then(serde_json::Value::as_u64)).map_or(default, |v| v as usize)
}

/// The model's file whose saved name ends with `suffix`.
fn file(m: &LocalModel, folder: &Path, suffix: &str) -> Result<std::path::PathBuf, String> {
    m.files
        .iter()
        .find(|f| f.0.ends_with(suffix) || (f.0.starts_with(suffix.trim_end_matches(".onnx")) && f.0.ends_with(".onnx")))
        .map(|f| folder.join(f.0))
        .ok_or_else(|| format!("{} has no {suffix}", m.spec))
}

pub fn load(m: &LocalModel, folder: &Path) -> Result<Loaded, String> {
    let kind = m.spec.split(':').next().unwrap_or_default();
    Ok(match kind {
        "parakeet" => Loaded::Tdt {
            encoder: open(&file(m, folder, "encoder-model")?)?,
            joint: open(&file(m, folder, "decoder_joint-model")?)?,
            vocab: Vocab::parse(&read(folder, "vocab.txt")?)?,
            n_mels: config_int(folder, &["features_size", "num_mel_bins"], 128),
        },
        "canary" => Loaded::Aed {
            encoder: open(&file(m, folder, "encoder-model")?)?,
            decoder: open(&file(m, folder, "decoder-model")?)?,
            vocab: Vocab::parse(&read(folder, "vocab.txt")?)?,
            n_mels: config_int(folder, &["features_size", "num_mel_bins"], 128),
        },
        "whisper" => Loaded::Whisper {
            encoder: open(&file(m, folder, "encoder_model_quantized.onnx")?)?,
            decoder: open(&file(m, folder, "decoder_model_merged_quantized.onnx")?)?,
            tokens: WhisperTokens::parse(&read(folder, "vocab.json")?, &read(folder, "added_tokens.json")?)?,
            n_mels: config_int(folder, &["num_mel_bins"], 80),
        },
        other => return Err(format!("no runtime for {other} models")),
    })
}

impl Loaded {
    /// Text for 16 kHz samples. `lang`: the language to transcribe (Canary
    /// must be told; Whisper detects it when None).
    pub fn transcribe(&mut self, wave: &[f32], lang: Option<&str>) -> Result<String, String> {
        match self {
            Loaded::Tdt { encoder, joint, vocab, n_mels } => {
                let f = speech::nemo_features(wave, *n_mels);
                let out = nemo_encode(encoder, &f)?;
                let len = out.get(1).map(first_int).unwrap_or(usize::MAX);
                let frames = frames_dt(&out[0], len)?;
                let blank = vocab.id("<blk>")?;
                let tokens = tdt_greedy(&mut Joint { s: joint }, &frames, vocab.pieces.len(), blank)?;
                Ok(vocab.decode(&tokens.iter().map(|t| t.0).collect::<Vec<_>>()))
            }
            Loaded::Aed { encoder, decoder, vocab, n_mels } => {
                let f = speech::nemo_features(wave, *n_mels);
                let out = nemo_encode(encoder, &f)?;
                let prompt = speech::canary_prompt(vocab, lang.unwrap_or("en"))?;
                let eos = vocab.id("<|endoftext|>")?;
                let mut dec = Aed {
                    s: decoder,
                    embeddings: out.first().cloned().ok_or("no encoder output")?,
                    mask: out.get(1).cloned().ok_or("no encoder mask")?,
                    mems: None,
                };
                let tokens = greedy(&mut dec, &prompt, eos, CANARY_MAX_LEN)?;
                Ok(vocab.decode(&tokens))
            }
            Loaded::Whisper { encoder, decoder, tokens, n_mels } => {
                let f = speech::whisper_features(wave, *n_mels);
                let name = input_name(encoder, 0)?;
                let out = run(encoder, vec![(name, features_input(&f))])?;
                let mut dec = WhisperDec { s: decoder, hidden: out.first().cloned().ok_or("no encoder output")? };
                let prompt = speech::whisper_prompt(tokens, &mut dec, lang)?;
                let eot = tokens.id("<|endoftext|>")?;
                Ok(tokens.decode(&greedy(&mut dec, &prompt, eot, WHISPER_MAX_LEN)?))
            }
        }
    }
}
