//! On-device speech against a real model and a real recording. Ignored by
//! default: it needs `--features onnx` (MSVC), a downloaded model and a WAV.
//!
//! ```text
//! skynet-brain speech-model install whisper:small
//! SKYNET_SPEECH_MODEL=whisper:small SKYNET_SPEECH_WAV=sample.wav \
//!   cargo +stable-x86_64-pc-windows-msvc test -p skynet-brain --features onnx --test local_speech_live -- --ignored --nocapture
//! ```

use skynet_brain::stt::Stt;

/// PCM16 mono samples and the rate of a plain WAV file.
fn read_wav(bytes: &[u8]) -> (Vec<u8>, u32) {
    assert_eq!(&bytes[..4], b"RIFF");
    let (mut i, mut rate, mut data) = (12, 0u32, vec![]);
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let n = u32::from_le_bytes(bytes[i + 4..i + 8].try_into().unwrap()) as usize;
        let body = &bytes[i + 8..(i + 8 + n).min(bytes.len())];
        if id == b"fmt " {
            assert_eq!(u16::from_le_bytes([body[2], body[3]]), 1, "mono");
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            assert_eq!(u16::from_le_bytes([body[14], body[15]]), 16, "16-bit");
        } else if id == b"data" {
            data = body.to_vec();
        }
        i += 8 + n + (n & 1);
    }
    (data, rate)
}

#[test]
#[ignore]
fn transcribes_a_recording() {
    let spec = std::env::var("SKYNET_SPEECH_MODEL").unwrap_or_else(|_| "whisper:small".into());
    let wav = std::env::var("SKYNET_SPEECH_WAV").expect("SKYNET_SPEECH_WAV=path/to/file.wav");
    let (pcm, rate) = read_wav(&std::fs::read(wav).unwrap());
    let stt = skynet_brain::local_speech::LocalTranscription { spec: spec.clone(), language: String::new() };
    let t0 = std::time::Instant::now();
    let first = stt.transcribe(&pcm, rate).expect("a transcript");
    let cold = t0.elapsed();
    let t1 = std::time::Instant::now();
    let again = stt.transcribe(&pcm, rate).expect("a transcript");
    let warm = t1.elapsed();
    println!("{spec}: {:.1} s of audio", pcm.len() as f64 / 2.0 / rate as f64);
    println!("transcript: {first:?}");
    println!("first run (loads the model): {:.2} s; second run: {:.2} s", cold.as_secs_f64(), warm.as_secs_f64());
    assert!(!first.trim().is_empty());
    assert_eq!(first, again, "the same audio, the same words");
}
