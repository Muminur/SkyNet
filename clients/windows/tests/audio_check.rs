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
