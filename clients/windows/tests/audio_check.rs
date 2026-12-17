//! The real microphone on this PC: about a second of PCM16 24 kHz mono comes
//! in (the audio is counted, never kept). Ignored by default; run with
//! `cargo test -p skynet-windows --test audio_check -- --ignored --nocapture`.

#[cfg(windows)]
#[test]
#[ignore]
fn the_microphone_delivers_24_khz_pcm16() {
    use std::time::{Duration, Instant};
    let mic = skynet_windows::win::audio::Mic::start().expect("a microphone");
    let start = Instant::now();
    let mut bytes = 0usize;
    while start.elapsed() < Duration::from_millis(1000) {
        if let Ok(c) = mic.chunks.recv_timeout(Duration::from_millis(100)) {
            assert_eq!(c.len() % 2, 0, "whole samples");
            bytes += c.len();
        }
    }
    let seconds = bytes as f64 / 2.0 / 24_000.0;
    println!("{bytes} bytes in {:.2} s: {seconds:.2} s of audio", start.elapsed().as_secs_f64());
    assert!(seconds > 0.7 && seconds < 1.3, "about real time");
}

/// The microphones Windows lists, by name; the first one opens by its id,
/// and an id that is not there falls back to the default.
#[cfg(windows)]
#[test]
#[ignore]
fn microphones_are_listed_and_open_by_id() {
    use std::time::Duration;
    use skynet_windows::win::audio::{Mic, microphones};
    let list = microphones().expect("the list");
    for d in &list {
        println!("{}  ({})", d.name, d.id);
    }
    let first = list.first().expect("a microphone");
    let mic = Mic::start_on(&first.id).expect("the first one opens");
    assert!(mic.chunks.recv_timeout(Duration::from_secs(1)).is_ok());
    drop(mic);
    let mic = Mic::start_on("{not-a-device}").expect("the default instead");
    assert!(mic.chunks.recv_timeout(Duration::from_secs(1)).is_ok());
}

/// Out loud on this PC: half a second of a quiet tone, cut short by a hush,
/// then a spoken line cut short the same way.
#[cfg(windows)]
#[test]
#[ignore]
fn the_speaker_and_the_voice_hush() {
    use std::time::Duration;
    use skynet_windows::win::audio::{RATE, Speaker, Voice};
    let speaker = Speaker::start().expect("a speaker");
    let tone: Vec<u8> = (0..RATE)
        .flat_map(|i| (((i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 3000.0) as i16).to_le_bytes())
        .collect();
    speaker.play(tone);
    std::thread::sleep(Duration::from_millis(500));
    speaker.flush();
    let voice = Voice::start().expect("the Windows voice");
    voice.say("SkyNet is checking its voice. This sentence stops early.");
    std::thread::sleep(Duration::from_millis(1200));
    voice.hush();
    std::thread::sleep(Duration::from_millis(300));
}
