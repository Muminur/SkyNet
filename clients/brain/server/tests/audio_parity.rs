//! Audio handling against Python (`fixtures/python.json`, `audio`): levels,
//! silence, noise tags, stop words, resampling, WAV bytes, the VAD's events
//! on the same signal, and the speech-to-text request details.

use serde_json::Value;
use skynet_brain::audio::{EnergyVad, VadEvent, clean_transcript, heard_speech, is_stop, pcm_to_wav, resample, rms_dbfs};

fn audio() -> Value {
    let f: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    f["audio"].clone()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[test]
fn levels_tags_and_stop_words_match_python() {
    let a = audio();
    for c in a["dbfs"].as_array().unwrap() {
        let got = rms_dbfs(&unhex(c[0].as_str().unwrap()));
        assert!((got - c[1].as_f64().unwrap()).abs() < 1e-9, "{c}: {got}");
    }
    let speechy = unhex(a["speechy"].as_str().unwrap());
    for c in a["heard"].as_array().unwrap() {
        let pcm = if c[0] == "speechy" { speechy.clone() } else { unhex(c[0].as_str().unwrap()) };
        assert_eq!(heard_speech(&pcm, 16000), c[1].as_bool().unwrap(), "{c}");
    }
    for c in a["clean"].as_array().unwrap() {
        assert_eq!(clean_transcript(c[0].as_str().unwrap()), c[1].as_str().unwrap(), "{c}");
    }
    for c in a["stop"].as_array().unwrap() {
        assert_eq!(is_stop(c[0].as_str().unwrap()), c[1].as_bool().unwrap(), "{c}");
    }
}

#[test]
fn resampling_and_wav_match_python() {
    let a = audio();
    let src = unhex(a["resample_src"].as_str().unwrap());
    for c in a["resample"].as_array().unwrap() {
        let (s, d) = (c[0].as_u64().unwrap() as u32, c[1].as_u64().unwrap() as u32);
        assert_eq!(hex(&resample(&src, s, d)), c[2].as_str().unwrap(), "{s} -> {d}");
    }
    assert_eq!(hex(&pcm_to_wav(&[1, 0, 0xff, 0x7f], 24000)), a["wav"].as_str().unwrap());
    let (pcm, rate) = skynet_brain::audio::read_wav(&pcm_to_wav(&src, 24000)).unwrap();
    assert_eq!((pcm, rate), (src, 24000));
}

#[test]
fn the_vad_cuts_the_same_utterances() {
    let a = audio();
    let speechy = unhex(a["speechy"].as_str().unwrap());
    let mut v = EnergyVad::new(16000);
    let mut got = vec![];
    for (i, chunk) in speechy.chunks(960).enumerate() {
        for ev in v.feed(chunk, i % 5 == 0) {
            got.push(match ev {
                VadEvent::Start => serde_json::json!(["start", 0]),
                VadEvent::Speech(p) => serde_json::json!(["speech", p.len()]),
                VadEvent::End(p) => serde_json::json!(["end", p.len()]),
            });
        }
    }
    for ev in v.flush() {
        if let VadEvent::End(p) = ev {
            got.push(serde_json::json!(["end", p.len()]));
        }
    }
    assert_eq!(Value::Array(got), a["vad_events"]);
}

#[test]
fn stt_requests_match_python() {
    let a = audio();
    let mut cfg = skynet_brain::Config { stt_language: "fr-CA".into(), ..Default::default() };
    let gem = skynet_brain::stt::make_stt("gemini:models/gemini-3.5-flash-lite", &cfg).unwrap();
    assert_eq!(gem.name(), a["gemini_model"].as_str().unwrap());
    let g = skynet_brain::stt::GeminiTranscription::prompt_for("fr-CA");
    assert_eq!(g, a["gemini_prompt"].as_str().unwrap());
    cfg.stt_language = "pt_BR".into();
    let form = skynet_brain::stt::openai_form("whisper-1", &skynet_brain::stt::normalize_language(&cfg.stt_language).unwrap());
    let want: Vec<(String, String)> = a["openai_form"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let mut got: Vec<(String, String)> = form.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    got.sort();
    let mut want = want;
    want.sort();
    assert_eq!(got, want);
}
