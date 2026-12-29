//! Voice, OS-neutral and tested with fakes: push to talk (hold Ctrl+Space;
//! a tap is not a request), the microphone stream into the session, the
//! microphone picker's rows, and what talks back (the agent's voice and
//! spoken replies), hushed by Stop, Esc and a new push to talk. `main.rs`
//! plugs in the real microphone, speaker and voice.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skynet_client_core::backend::PointerAt;

use crate::session::{Cmd, Event};

/// Shorter than this, Ctrl+Space was a tap: nothing is sent.
pub const MIN_HOLD: Duration = Duration::from_millis(250);

/// The most a microphone that was closed may take for each chunk of its last
/// words (not for all of them together); one that hangs hands over none, so it
/// holds the request back this long once.
const LAST_WORDS: Duration = Duration::from_millis(100);

/// Shown instead of listening when speech to text is off.
pub const VOICE_OFF: &str =
    "Voice is off, so SkyNet is not listening. Turn on speech to text in Settings > Voice, then hold Ctrl+Space to talk.";

/// Push to talk with speech to text set to `stt`: None to listen, or why
/// not (the microphone stays closed: nothing could turn it into words).
pub fn talk_blocked(stt: &str) -> Option<&'static str> {
    stt.trim().is_empty().then_some(VOICE_OFF)
}

/// Push to talk's first chunks wait here until the hold is long enough to
/// be meant; after that they pass straight through.
#[derive(Debug, Default)]
pub struct Gate {
    held: Vec<Vec<u8>>,
    open: bool,
}

impl Gate {
    /// A chunk heard `held_for` after the keys went down: what to send now.
    pub fn chunk(&mut self, held_for: Duration, pcm: Vec<u8>) -> Vec<Vec<u8>> {
        self.held.push(pcm);
        if held_for >= MIN_HOLD {
            self.open = true;
        }
        if self.open { std::mem::take(&mut self.held) } else { vec![] }
    }

    /// The keys came up after `held_for`: the rest to send before the end,
    /// or None for a tap (nothing was sent, nothing is).
    pub fn end(self, held_for: Duration) -> Option<Vec<Vec<u8>>> {
        (self.open || held_for >= MIN_HOLD).then_some(self.held)
    }
}

/// Where microphone chunks come from: the real microphone, or a fake.
pub trait Chunks: Send + 'static {
    fn recv(&mut self, wait: Duration) -> Result<Vec<u8>, RecvTimeoutError>;

    /// Closes the source, from any thread: `recv` then gives what was heard
    /// up to that moment and `Disconnected`. None: it cannot be told.
    fn closer(&self) -> Option<Box<dyn Fn() + Send>> {
        None
    }
}

impl Chunks for Receiver<Vec<u8>> {
    fn recv(&mut self, wait: Duration) -> Result<Vec<u8>, RecvTimeoutError> {
        self.recv_timeout(wait)
    }
}

/// The microphone streaming into the session (`Cmd::Said`, Live's
/// `Cmd::Audio`) on a thread of its own, until `finish` or `cancel`. The source is dropped (the
/// microphone closed) when the thread ends.
pub struct Listening {
    /// Whether what was heard goes out, and where the pointer was then.
    end: Sender<(bool, Option<PointerAt>)>,
    close: Option<Box<dyn Fn() + Send>>,
    thread: Option<JoinHandle<bool>>,
}

impl Listening {
    /// `talk`: a push to talk (gated); otherwise Live's open stream. The
    /// session knows of a push to talk from here on, so a stop ends it at any
    /// moment, and is told its end by the thread that sends its audio, after
    /// the last of it: `Cmd::AudioEnd`, or `Cmd::Unsaid` when it is no request.
    pub fn start(mut source: impl Chunks, out: Sender<Cmd>, talk: bool) -> Result<Listening, String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if talk {
            let _ = out.send(crate::session::asked_now(Cmd::Talk(id)));
        }
        // However this ends, also when the thread does not start.
        let over = Over { out: out.clone(), id: talk.then_some(id) };
        let (end, ended) = channel();
        let close = source.closer();
        // What a source that was closed still says, and then that it is over.
        let last = if close.is_some() { LAST_WORDS } else { Duration::ZERO };
        let thread = std::thread::Builder::new()
            .name("skynet-listen".into())
            .spawn(move || {
                let over = over; // (dropped before the microphone)
                let start = Instant::now();
                let mut gate = Gate::default();
                let send = |chunks: Vec<Vec<u8>>| {
                    chunks.into_iter().all(|c| out.send(if talk { Cmd::Said(id, c) } else { Cmd::Audio(c) }).is_ok())
                };
                let pass = |gate: &mut Gate, pcm: Vec<u8>| {
                    if talk { send(gate.chunk(start.elapsed(), pcm)) } else { send(vec![pcm]) }
                };
                let (keep, pointer) = loop {
                    match ended.try_recv() {
                        Ok(end) => break end,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => break (false, None),
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    }
                    match source.recv(Duration::from_millis(20)) {
                        Ok(pcm) => {
                            if !pass(&mut gate, pcm) {
                                return false; // the session is gone
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        // The microphone went away mid-sentence: what was said still counts.
                        Err(RecvTimeoutError::Disconnected) => break ended.recv().unwrap_or((false, None)),
                    }
                };
                if !keep {
                    return false;
                }
                // What the microphone already heard, then the end.
                while let Ok(pcm) = source.recv(last) {
                    if !pass(&mut gate, pcm) {
                        return false;
                    }
                }
                if !talk {
                    return true;
                }
                // The microphone closes after the end is on its way, not before.
                match gate.end(start.elapsed()) {
                    Some(rest) => send(rest) && over.asked(pointer),
                    None => false,
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Listening { end, close, thread: Some(thread) })
    }

    /// The keys came up (or Live went off): what was heard goes out, then
    /// the end. False when nothing went to the brain (a tap, no session).
    pub fn finish(self) -> bool {
        self.finish_at(None)
    }

    /// [`Listening::finish`], with where the pointer was when the keys came up.
    pub fn finish_at(mut self, pointer: Option<PointerAt>) -> bool {
        let _ = self.end.send((true, pointer));
        if let Some(close) = &self.close {
            close();
        }
        self.thread.take().is_some_and(|t| t.join().unwrap_or(false))
    }

    /// Stop, or the talk was cut off (`hotkey::Talk::Cancel`): the microphone
    /// closes, nothing more is sent, and what was is no request.
    pub fn cancel(self) {
        let _ = self.end.send((false, None));
    }
}

/// Tells the session that a push to talk is over: no request, unless `asked`.
struct Over {
    out: Sender<Cmd>,
    id: Option<u64>,
}

impl Over {
    fn asked(mut self, pointer: Option<PointerAt>) -> bool {
        self.id.take().is_none_or(|id| self.out.send(crate::session::pointing(pointer, Cmd::AudioEnd(id))).is_ok())
    }
}

impl Drop for Over {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            let _ = self.out.send(Cmd::Unsaid(id));
        }
    }
}

/// The push to talk that is open, if any, ends unsent (`Event::EndTalk`).
/// Whether there was one.
pub fn end_talk(talking: &std::cell::RefCell<Option<Listening>>) -> bool {
    let open = talking.borrow_mut().take();
    open.map(Listening::cancel).is_some()
}

impl Drop for Listening {
    fn drop(&mut self) {
        let _ = self.end.send((false, None));
    }
}

/// The waits before each try to open a microphone again.
const REOPEN: [Duration; 4] =
    [Duration::ZERO, Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(2)];
/// A microphone that worked this long was a good one: the tries start over.
const GOOD: Duration = Duration::from_secs(10);

/// Live's microphone: one that goes away (unplugged, disabled) is opened
/// again (`open` falls back to the default one), and when none opens `lost`
/// is told once, so Live never stays on without hearing anybody.
pub struct Steady<S, O, L> {
    source: Option<S>,
    open: O,
    lost: Option<L>,
    since: Instant,
    tries: usize,
    last_error: String,
}

impl<S, O, L> Steady<S, O, L> {
    pub fn new(source: S, open: O, lost: L) -> Self {
        Steady { source: Some(source), open, lost: Some(lost), since: Instant::now(), tries: 0, last_error: String::new() }
    }
}

impl<S, O, L> Chunks for Steady<S, O, L>
where
    S: Chunks,
    O: FnMut() -> Result<S, String> + Send + 'static,
    L: FnOnce(String) + Send + 'static,
{
    fn recv(&mut self, wait: Duration) -> Result<Vec<u8>, RecvTimeoutError> {
        if let Some(s) = &mut self.source {
            let r = s.recv(wait);
            if r != Err(RecvTimeoutError::Disconnected) {
                return r;
            }
            if self.since.elapsed() >= GOOD {
                self.tries = 0;
            }
            (self.source, self.since) = (None, Instant::now());
        }
        let Some(pause) = REOPEN.get(self.tries) else {
            if let Some(lost) = self.lost.take() {
                lost(std::mem::take(&mut self.last_error));
            }
            return Err(RecvTimeoutError::Disconnected);
        };
        if self.since.elapsed() < *pause {
            std::thread::sleep(wait);
            return Err(RecvTimeoutError::Timeout);
        }
        self.tries += 1;
        match (self.open)() {
            Ok(s) => self.source = Some(s),
            Err(e) => self.last_error = e,
        }
        self.since = Instant::now();
        // One look at a time: a Live turned off meanwhile ends between two.
        Err(RecvTimeoutError::Timeout)
    }
}

/// How loud a PCM16 chunk is, 0..1 for a level meter: its RMS in dBFS with
/// -60 dB and below as 0 and full scale as 1.
pub fn level(pcm: &[u8]) -> f32 {
    let n = pcm.len() / 2;
    if n == 0 {
        return 0.0;
    }
    let sum: f64 = pcm
        .chunks_exact(2)
        .map(|b| f64::from(i16::from_le_bytes([b[0], b[1]])).powi(2))
        .sum();
    let rms = (sum / n as f64).sqrt() / 32768.0;
    if rms <= 0.0 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 60.0) / 60.0).clamp(0.0, 1.0) as f32
}

/// The microphone test asked for while something else listens.
pub const MIC_IN_USE: &str = "The microphone is in use (push to talk or Live). Try again when it ends.";

/// A test that ended early: push to talk or Live needed the microphone.
pub const MIC_TEST_STOPPED: &str = "The microphone test was stopped.";

/// The microphone test that runs, as the UI knows it: never beside push to
/// talk or Live, and never once Settings is closed.
#[derive(Default)]
pub struct MicTest {
    stop: Option<Arc<AtomicBool>>,
}

impl MicTest {
    /// May one start now? Its stop flag (for [`mic_test`]), or why not.
    pub fn begin(&mut self, in_use: bool) -> Result<Arc<AtomicBool>, &'static str> {
        if in_use {
            return Err(MIC_IN_USE);
        }
        let stop: Arc<AtomicBool> = Arc::default();
        self.stop = Some(stop.clone());
        Ok(stop)
    }

    /// Asked all the time: ends the test once Settings is gone (`shown`) or
    /// push to talk or Live listens (`in_use`).
    pub fn watch(&mut self, shown: bool, in_use: bool) {
        if (!shown || in_use)
            && let Some(stop) = self.stop.take()
        {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

/// The test itself: `show` gets the level of each chunk for `time`, or until
/// `stop`. What it found, in words. Nothing is kept.
pub fn mic_test(chunks: &Receiver<Vec<u8>>, stop: &AtomicBool, time: Duration, mut show: impl FnMut(f32)) -> &'static str {
    let (end, mut peak) = (Instant::now() + time, 0f32);
    while Instant::now() < end {
        if stop.load(Ordering::SeqCst) {
            return MIC_TEST_STOPPED;
        }
        match chunks.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                let l = level(&chunk);
                peak = peak.max(l);
                show(l);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return "The microphone went away (unplugged or turned off).",
        }
    }
    mic_test_note(peak)
}

/// What the microphone test says once it ends, from its loudest level.
pub fn mic_test_note(peak: f32) -> &'static str {
    if peak < 0.15 {
        "Nothing heard. Check the microphone picked above, that it is not muted, and Windows Settings > Privacy > Microphone."
    } else if peak < 0.4 {
        "Heard, but quietly. Speak closer, or raise its level in Windows Sound settings."
    } else {
        "The microphone works."
    }
}

/// The microphone picker: "System default" first, then each microphone
/// plugged in (`(id, name)`), and a saved one that is not plugged in kept
/// as "Not connected (system default)" so the choice is not lost. Returns
/// the rows as `(id, label)` and the row of `saved`.
pub fn mic_rows(saved: &str, devices: &[(String, String)]) -> (Vec<(String, String)>, usize) {
    let mut rows = vec![(String::new(), "System default".to_string())];
    rows.extend(devices.iter().cloned());
    if saved.is_empty() {
        return (rows, 0);
    }
    match rows.iter().position(|(id, _)| id == saved) {
        Some(i) => (rows, i),
        None => {
            rows.push((saved.to_string(), "Not connected (system default)".to_string()));
            let i = rows.len() - 1;
            (rows, i)
        }
    }
}

/// What talks back: the agent's voice (PCM16 24 kHz) and spoken replies.
pub trait Sound: Send + Sync {
    fn play(&self, pcm: Vec<u8>);
    fn say(&self, text: &str);
    /// Silence both at once.
    fn hush(&self);
}

/// Routes the session's events to the sound: the agent's voice always
/// plays; replies are spoken only with Speak replies on and Live off (Live
/// answers in its own voice); Stop, Esc twice, Live ending and the person
/// talking over SkyNet (barge-in) hush it.
pub struct Replies {
    sound: Box<dyn Sound>,
    speak: AtomicBool,
    live: AtomicBool,
}

impl Replies {
    pub fn new(sound: Box<dyn Sound>, speak: bool) -> Replies {
        Replies { sound, speak: AtomicBool::new(speak), live: AtomicBool::new(false) }
    }

    /// Settings > Speak replies changed. Off also stops a reply mid-way.
    pub fn set_speak(&self, on: bool) {
        if self.speak.swap(on, Ordering::SeqCst) && !on {
            self.sound.hush();
        }
    }

    /// Stop, Esc or a new push to talk: quiet now.
    pub fn hush(&self) {
        self.sound.hush();
    }

    /// One event from the session. True when it was only sound (nothing to
    /// draw).
    pub fn on_event(&self, e: &Event) -> bool {
        match e {
            Event::Voice(pcm) => {
                self.sound.play(pcm.clone());
                return true;
            }
            Event::Said(text) if self.speak.load(Ordering::SeqCst) && !self.live.load(Ordering::SeqCst) => {
                self.sound.say(text)
            }
            Event::Live { on, .. } => {
                if !self.live.swap(*on, Ordering::SeqCst) || *on {
                    return false;
                }
                self.sound.hush(); // what Live was saying ends with it
            }
            Event::Activity { interrupted: true, .. } => self.sound.hush(),
            Event::Stopped => self.sound.hush(),
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn the_level_follows_loudness() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&pcm(&[0; 480])), 0.0, "silence");
        assert!(level(&pcm(&[10; 480])) < 0.05, "a hiss");
        let loud = level(&pcm(&[16000, -16000].repeat(240)));
        assert!(loud > 0.85 && loud <= 1.0, "{loud}");
        assert!(level(&pcm(&[i16::MAX, i16::MIN].repeat(240))) > 0.999, "full scale");
    }

    #[test]
    fn the_test_note_says_what_was_heard() {
        assert!(mic_test_note(0.0).starts_with("Nothing heard"));
        assert!(mic_test_note(0.3).starts_with("Heard, but quietly"));
        assert_eq!(mic_test_note(0.7), "The microphone works.");
    }

    #[test]
    fn the_microphone_test_runs_alone_and_ends_with_settings() {
        let mut t = MicTest::default();
        assert_eq!(t.begin(true).unwrap_err(), MIC_IN_USE);
        for (shown, in_use) in [(false, false), (true, true)] {
            let stop = t.begin(false).unwrap();
            t.watch(true, false);
            assert!(!stop.load(Ordering::SeqCst), "it goes on");
            t.watch(shown, in_use);
            assert!(stop.load(Ordering::SeqCst), "shown {shown}, in use {in_use}");
            let (_tx, rx) = std::sync::mpsc::channel();
            let t0 = Instant::now();
            assert_eq!(mic_test(&rx, &stop, Duration::from_secs(5), |_| {}), MIC_TEST_STOPPED);
            assert!(t0.elapsed() < Duration::from_secs(1));
        }
        // Left alone it tells the level, and what it heard.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(pcm(&[16000, -16000].repeat(240))).unwrap();
        let mut levels = vec![];
        let go = AtomicBool::new(false);
        assert_eq!(mic_test(&rx, &go, Duration::from_millis(200), |l| levels.push(l)), mic_test_note(1.0));
        assert_eq!(levels.len(), 1);
        drop(tx);
        assert!(mic_test(&rx, &go, Duration::from_secs(5), |_| {}).contains("went away"));
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn push_to_talk_needs_speech_to_text() {
        assert_eq!(talk_blocked(""), Some(VOICE_OFF), "voice off: the microphone stays closed");
        assert_eq!(talk_blocked("  "), Some(VOICE_OFF));
        assert!(VOICE_OFF.contains("Settings > Voice"), "it says where to turn voice on");
        assert_eq!(talk_blocked("parakeet:v3"), None);
        assert_eq!(talk_blocked("openai:gpt-4o-mini-transcribe"), None);
    }

    #[test]
    fn a_tap_sends_nothing() {
        let mut g = Gate::default();
        assert!(g.chunk(40 * MS, vec![1, 0]).is_empty());
        assert!(g.chunk(80 * MS, vec![2, 0]).is_empty());
        assert_eq!(g.end(120 * MS), None);
    }

    #[test]
    fn a_hold_sends_everything_in_order() {
        let mut g = Gate::default();
        assert!(g.chunk(100 * MS, vec![1, 0]).is_empty());
        assert_eq!(g.chunk(260 * MS, vec![2, 0]), vec![vec![1, 0], vec![2, 0]], "held chunks first");
        assert_eq!(g.chunk(300 * MS, vec![3, 0]), vec![vec![3, 0]]);
        assert_eq!(g.end(310 * MS), Some(vec![]));
        let mut g = Gate::default();
        assert!(g.chunk(200 * MS, vec![1, 0]).is_empty());
        assert_eq!(g.end(MIN_HOLD), Some(vec![vec![1, 0]]), "long enough, no chunk since: the rest goes out");
    }

    /// A hold well past a tap: on a busy PC the listening thread, which has the
    /// clock, may start much later than the test asks it to.
    const HOLD: Duration = Duration::from_millis(750);

    fn drain(rx: &Receiver<Cmd>) -> Vec<String> {
        let mut seen = vec![];
        while let Ok(c) = rx.recv_timeout(Duration::from_millis(500)) {
            let c = if let Cmd::At(_, c) = c { *c } else { c };
            seen.push(match c {
                Cmd::Said(_, pcm) | Cmd::Audio(pcm) => format!("audio {}", pcm[0]),
                Cmd::AudioEnd(_) => "end".into(),
                Cmd::Talk(_) => "talk".into(),
                Cmd::Unsaid(_) => "no request".into(),
                _ => "other".into(),
            });
        }
        seen
    }

    /// The pointer goes with the end of the talk it was sampled for.
    #[test]
    fn a_talk_ends_with_where_the_pointer_was() {
        let at = PointerAt { x: -5.0, y: 7.0, owner: None };
        let (mic, chunks) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(chunks, out, true).unwrap();
        mic.send(vec![1, 0]).unwrap();
        std::thread::sleep(HOLD);
        assert!(l.finish_at(Some(at)));
        let last = cmds.try_iter().last().unwrap();
        assert!(matches!(last, Cmd::Pointing(p, c) if p == at && matches!(*c, Cmd::AudioEnd(_))));
    }

    #[test]
    fn push_to_talk_streams_then_ends() {
        let (mic, chunks) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(chunks, out, true).unwrap();
        mic.send(vec![1, 0]).unwrap();
        std::thread::sleep(HOLD);
        mic.send(vec![2, 0]).unwrap();
        std::thread::sleep(50 * MS);
        mic.send(vec![3, 0]).unwrap();
        assert!(l.finish(), "a hold reaches the brain");
        assert_eq!(drain(&cmds), ["talk", "audio 1", "audio 2", "audio 3", "end"]);
    }

    /// A microphone that keeps what it hears until it is closed, and takes
    /// `slow` to go away.
    struct FakeMic {
        chunks: Receiver<Vec<u8>>,
        close: Sender<()>,
        slow: Duration,
    }

    impl Chunks for FakeMic {
        fn recv(&mut self, wait: Duration) -> Result<Vec<u8>, RecvTimeoutError> {
            self.chunks.recv_timeout(wait)
        }

        fn closer(&self) -> Option<Box<dyn Fn() + Send>> {
            let close = self.close.clone();
            Some(Box::new(move || {
                let _ = close.send(());
            }))
        }
    }

    impl Drop for FakeMic {
        fn drop(&mut self) {
            std::thread::sleep(self.slow);
        }
    }

    #[test]
    fn the_last_words_go_out_and_the_end_waits_for_no_closing_microphone() {
        let (mic, chunks) = channel();
        let (close, closed) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(FakeMic { chunks, close, slow: 600 * MS }, out, true).unwrap();
        mic.send(vec![1, 0]).unwrap();
        std::thread::spawn(move || {
            let _ = closed.recv();
            let _ = mic.send(vec![2, 0]); // heard since the last chunk
        });
        std::thread::sleep(HOLD);
        let t0 = Instant::now();
        let keys_up = std::thread::spawn(move || l.finish());
        let mut seen = vec![];
        while !matches!(seen.last(), Some(Cmd::AudioEnd(_))) {
            seen.push(cmds.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        let took = t0.elapsed();
        let audio: Vec<u8> = seen.iter().filter_map(|c| if let Cmd::Said(_, pcm) = c { Some(pcm[0]) } else { None }).collect();
        assert_eq!((audio, seen.len()), (vec![1, 2], 4), "all of it, then the end");
        assert!(took < 300 * MS, "the end came {took:?} after the keys came up");
        assert!(keys_up.join().unwrap());
    }

    #[test]
    fn a_microphone_that_hangs_does_not_hold_the_end_back() {
        let (mic, chunks) = channel();
        let (close, _never) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(FakeMic { chunks, close, slow: Duration::ZERO }, out, true).unwrap();
        mic.send(vec![1, 0]).unwrap();
        std::thread::sleep(HOLD);
        let t0 = Instant::now();
        assert!(l.finish());
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        assert_eq!(drain(&cmds), ["talk", "audio 1", "end"]);
    }

    #[test]
    fn a_tap_never_reaches_the_brain() {
        let (mic, chunks) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(chunks, out, true).unwrap();
        mic.send(vec![1, 0]).unwrap();
        assert!(!l.finish());
        assert_eq!(drain(&cmds), ["talk", "no request"], "no audio, no end");
    }

    /// The session has to know that this end belongs to a new talk.
    #[test]
    fn a_hold_without_a_sound_is_still_a_new_talk() {
        let (_mic, chunks) = channel::<Vec<u8>>();
        let (out, cmds) = channel();
        let l = Listening::start(chunks, out, true).unwrap();
        std::thread::sleep(HOLD);
        assert!(l.finish());
        assert_eq!(drain(&cmds), ["talk", "end"]);
    }

    #[test]
    fn cancel_sends_nothing_more() {
        let (mic, chunks) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(chunks, out, true).unwrap();
        std::thread::sleep(HOLD);
        l.cancel();
        let _ = mic.send(vec![1, 0]);
        assert!(!drain(&cmds).contains(&"end".to_string()), "Stop is not a request");
    }

    /// Known to the session as soon as the keys are down, and over, in the
    /// session's own order, once nothing more of it can come.
    #[test]
    fn an_open_talk_is_known_at_once_and_can_be_ended_unsent() {
        let (mic, chunks) = channel();
        let (out, cmds) = channel();
        let talking = std::cell::RefCell::new(Some(Listening::start(chunks, out, true).unwrap()));
        let Ok(Cmd::At(_, talk)) = cmds.try_recv() else { panic!("told when the keys go down, not with the first words") };
        let Cmd::Talk(id) = *talk else { panic!("not a talk") };
        mic.send(vec![1, 0]).unwrap();
        std::thread::sleep(HOLD);
        assert!(end_talk(&talking));
        assert!(talking.borrow().is_none() && !end_talk(&talking), "once");
        let mut rest = vec![];
        while let Ok(c) = cmds.recv_timeout(Duration::from_secs(5)) {
            rest.push(c);
        }
        assert!(matches!(rest.pop(), Some(Cmd::Unsaid(n)) if n == id));
        assert!(rest.iter().all(|c| matches!(c, Cmd::Said(n, _) if *n == id)));
    }

    #[test]
    fn an_unplugged_microphone_still_ends_the_request() {
        let (mic, chunks) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(chunks, out, true).unwrap();
        mic.send(vec![1, 0]).unwrap();
        std::thread::sleep(HOLD);
        drop(mic);
        std::thread::sleep(50 * MS);
        assert!(l.finish());
        assert_eq!(drain(&cmds), ["talk", "audio 1", "end"]);
    }

    #[test]
    fn live_streams_without_an_end() {
        let (mic, chunks) = channel();
        let (out, cmds) = channel();
        let l = Listening::start(chunks, out, false).unwrap();
        mic.send(vec![7, 0]).unwrap();
        assert!(l.finish());
        assert_eq!(drain(&cmds), ["audio 7"], "even a short one; Live has no end of request");
    }

    #[test]
    fn live_goes_on_with_the_next_microphone() {
        let (mic, first) = channel();
        let (mic2, second) = channel();
        let (out, cmds) = channel();
        let (lost, told) = channel();
        let mut next = Some(second);
        let open = move || next.take().ok_or("Microphone unavailable: none".to_string());
        let l = Listening::start(Steady::new(first, open, move |e| lost.send(e).unwrap()), out, false).unwrap();
        mic.send(vec![1, 0]).unwrap();
        drop(mic); // unplugged
        mic2.send(vec![2, 0]).unwrap(); // the default one
        for want in [1, 2] {
            match cmds.recv_timeout(Duration::from_secs(5)) {
                Ok(Cmd::Audio(pcm)) => assert_eq!(pcm[0], want),
                _ => panic!("chunk {want} never came"),
            }
        }
        assert!(told.try_recv().is_err(), "nothing was lost");
        drop(mic2); // and now there is none
        assert_eq!(told.recv_timeout(Duration::from_secs(10)).unwrap(), "Microphone unavailable: none");
        l.cancel();
    }

    #[test]
    fn a_live_turned_off_hears_of_no_lost_microphone() {
        let (mic, first) = channel::<Vec<u8>>();
        let (out, _cmds) = channel();
        let (lost, told) = channel();
        let open = || Err::<Receiver<Vec<u8>>, _>("none".to_string());
        let l = Listening::start(Steady::new(first, open, move |e| lost.send(e).unwrap()), out, false).unwrap();
        drop(mic);
        std::thread::sleep(100 * MS);
        l.cancel();
        assert_eq!(told.recv_timeout(Duration::from_secs(6)), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn the_microphone_picker() {
        let devices = vec![("{a}".to_string(), "Microphone (USB)".to_string()), ("{b}".into(), "Headset".into())];
        let (rows, i) = mic_rows("", &devices);
        assert_eq!((rows.len(), i, rows[0].1.as_str()), (3, 0, "System default"));
        let (rows, i) = mic_rows("{b}", &devices);
        assert_eq!((rows[i].0.as_str(), rows[i].1.as_str()), ("{b}", "Headset"));
        let (rows, i) = mic_rows("{gone}", &devices);
        assert_eq!((rows.len(), i), (4, 3));
        assert_eq!(rows[3], ("{gone}".to_string(), "Not connected (system default)".to_string()), "kept, not lost");
        assert_eq!(mic_rows("", &[]).0.len(), 1, "no microphone: the default only");
    }

    #[derive(Default)]
    struct FakeSound(Arc<Mutex<Vec<String>>>);

    impl Sound for FakeSound {
        fn play(&self, pcm: Vec<u8>) {
            self.0.lock().unwrap().push(format!("play {}", pcm.len()));
        }
        fn say(&self, text: &str) {
            self.0.lock().unwrap().push(format!("say {text}"));
        }
        fn hush(&self) {
            self.0.lock().unwrap().push("hush".into());
        }
    }

    #[test]
    fn replies_are_spoken_only_when_asked() {
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let r = Replies::new(Box::new(FakeSound(log.clone())), false);
        assert!(!r.on_event(&Event::Said("Done.".into())));
        r.set_speak(true);
        r.on_event(&Event::Said("Opened Notepad.".into()));
        assert!(r.on_event(&Event::Voice(vec![0; 4])), "voice is sound only");
        r.on_event(&Event::Live { on: true, error: None });
        r.on_event(&Event::Said("Live answers in its own voice.".into()));
        let cut = Event::Activity { who: "agent".into(), active: false, interrupted: true };
        assert!(!r.on_event(&cut), "barge-in: the transcript shows it too");
        r.on_event(&Event::Activity { who: "user".into(), active: true, interrupted: false });
        r.on_event(&Event::Live { on: false, error: None });
        r.on_event(&Event::Live { on: false, error: None });
        r.on_event(&Event::Stopped);
        r.hush();
        r.set_speak(false);
        assert_eq!(
            *log.lock().unwrap(),
            ["say Opened Notepad.", "play 4", "hush", "hush", "hush", "hush", "hush"],
            "barge-in, Live ending (once), Stop, Esc, Speak replies off"
        );
    }
}
