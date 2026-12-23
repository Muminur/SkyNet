//! Sound on Windows: the microphone (WASAPI, shared mode, converted by
//! Windows to PCM16 mono 24 kHz, what the brain takes), the agent's voice
//! out (the same format, played back), and spoken replies with the
//! on-device voice (SAPI). Each runs on a thread of its own with its own
//! COM apartment; dropping the handle stops it.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IAudioRenderClient,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_PURGEBEFORESPEAK, SpVoice};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::core::HSTRING;

use crate::playout;

pub const RATE: u32 = 24_000;

/// The most opening a microphone may take.
const MIC_START: Duration = Duration::from_secs(3);

/// How much the microphone hears before it is handed on.
const MIC_CHUNK: Duration = Duration::from_millis(40);

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// A microphone Windows has: its endpoint id (what settings keep) and the
/// name people see ("Microphone (USB Audio)").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// The microphones plugged in and enabled now, on a thread of its own (the
/// caller's COM apartment, if any, is left alone).
pub fn microphones() -> Result<Vec<Device>, String> {
    std::thread::spawn(|| {
        // SAFETY: COM for this short thread; every string is freed.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let r = (|| -> windows::core::Result<Vec<Device>> {
                let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let all = devices.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
                let mut out = vec![];
                for i in 0..all.GetCount()? {
                    let d = all.Item(i)?;
                    let raw = d.GetId()?;
                    let id = raw.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(raw.0 as *const _));
                    let name = d
                        .OpenPropertyStore(STGM_READ)
                        .and_then(|p| p.GetValue(&PKEY_Device_FriendlyName))
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    let name = if name.trim().is_empty() { "Microphone".to_string() } else { name };
                    out.push(Device { id, name });
                }
                Ok(out)
            })();
            CoUninitialize();
            r.map_err(|e| format!("microphones: {e}"))
        }
    })
    .join()
    .map_err(|_| "the microphone list failed".to_string())?
}

/// The endpoint `id` when it is there and enabled; otherwise (or with no
/// id) the default one. An unplugged microphone falls back to the default.
unsafe fn device(devices: &IMMDeviceEnumerator, capture: bool, id: Option<&str>) -> windows::core::Result<IMMDevice> {
    // SAFETY: plain COM calls on this thread's apartment.
    unsafe {
        if let Some(id) = id.filter(|i| !i.is_empty())
            && let Ok(d) = devices.GetDevice(&HSTRING::from(id))
            && d.GetState().is_ok_and(|s| s == DEVICE_STATE_ACTIVE)
        {
            return Ok(d);
        }
        devices.GetDefaultAudioEndpoint(if capture { eCapture } else { eRender }, eConsole)
    }
}

/// A shared-mode client converting to `format()`, on `id` or the default.
unsafe fn client(capture: bool, id: Option<&str>) -> windows::core::Result<IAudioClient> {
    // SAFETY: plain COM calls on this thread's apartment.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let client: IAudioClient = device(&devices, capture, id)?.Activate(CLSCTX_ALL, None)?;
        let fmt = format();
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            2_000_000, // 200 ms buffer (100 ns units)
            0,
            &fmt,
            None,
        )?;
        Ok(client)
    }
}

/// The microphone while it lives: PCM16 24 kHz chunks of about 40 ms. The
/// channel closes when the device goes away (unplugged, disabled).
pub struct Mic {
    stop: Sender<()>,
    pub chunks: Receiver<Vec<u8>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Mic {
    /// The default microphone.
    pub fn start() -> Result<Mic, String> {
        Mic::start_on("")
    }

    /// The microphone with endpoint `id` (empty: the default; one that is
    /// not there: the default too).
    pub fn start_on(id: &str) -> Result<Mic, String> {
        let id = id.to_string();
        let (stop, stopped) = channel();
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let thread = std::thread::Builder::new()
            .name("skynet-mic".into())
            .spawn(move || {
                // SAFETY: COM for this thread; the client lives on it.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let r = (|| -> windows::core::Result<()> {
                        let c = client(true, Some(&id))?;
                        let cap: IAudioCaptureClient = c.GetService()?;
                        c.Start()?;
                        let _ = ready_tx.send(Ok(()));
                        let heard = || -> windows::core::Result<Vec<u8>> {
                            let mut chunk = vec![];
                            while cap.GetNextPacketSize()? > 0 {
                                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                                cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                                let n = frames as usize * 2;
                                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                                    chunk.extend(std::iter::repeat_n(0u8, n));
                                } else {
                                    chunk.extend_from_slice(std::slice::from_raw_parts(data, n));
                                }
                                cap.ReleaseBuffer(frames)?;
                            }
                            Ok(chunk)
                        };
                        pump(heard, &stopped, MIC_CHUNK, tx)?;
                        c.Stop()
                    })();
                    if let Err(e) = r {
                        let _ = ready_tx.send(Err(format!("microphone: {e}")));
                    }
                    CoUninitialize();
                }
            })
            .map_err(|e| e.to_string())?;
        // A driver that hangs does not take the caller (the UI) with it.
        match ready_rx.recv_timeout(MIC_START) {
            Ok(started) => started?,
            Err(_) => {
                let _ = stop.send(()); // it closes should it start after all
                return Err("the microphone did not start".into());
            }
        }
        Ok(Mic { stop, chunks: rx, thread: Some(thread) })
    }

    /// Stops the microphone, from any thread: `chunks` gets what it heard up
    /// to now and closes. Dropping the `Mic` waits until the device is let go.
    pub fn closer(&self) -> impl Fn() + Send + use<> {
        let stop = self.stop.clone();
        move || {
            let _ = stop.send(());
        }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Hands on what was `heard` about every `every`, and at once, for the last
/// time, on `stop`; `out` then closes, before the device takes its time to.
fn pump<E>(
    mut heard: impl FnMut() -> Result<Vec<u8>, E>,
    stop: &Receiver<()>,
    every: Duration,
    out: Sender<Vec<u8>>,
) -> Result<(), E> {
    loop {
        let last = stop.recv_timeout(every) != Err(RecvTimeoutError::Timeout);
        let chunk = heard()?;
        if (!chunk.is_empty() && out.send(chunk).is_err()) || last {
            return Ok(());
        }
    }
}

/// The default sound device, playing.
struct Playing {
    c: IAudioClient,
    out: IAudioRenderClient,
    size: u32,
}

impl Playing {
    unsafe fn open() -> windows::core::Result<Playing> {
        // SAFETY: plain COM calls on this thread's apartment.
        unsafe {
            let c = client(false, None)?;
            let out: IAudioRenderClient = c.GetService()?;
            let size = c.GetBufferSize()?;
            c.Start()?;
            Ok(Playing { c, out, size })
        }
    }

    /// Hand over what fits of `pending`. True when all has been played and
    /// the device may go.
    unsafe fn feed(&self, pending: &mut VecDeque<u8>, quiet: Duration) -> windows::core::Result<bool> {
        // SAFETY: the buffer holds the `frames` it was asked for.
        unsafe {
            let queued = self.c.GetCurrentPadding()?;
            let waiting = (pending.len() / 2) as u32;
            let frames = playout::frames_to_write(self.size - queued, waiting, queued, quiet);
            if frames > 0 {
                let buf = self.out.GetBuffer(frames)?;
                let dst = std::slice::from_raw_parts_mut(buf, frames as usize * 2);
                for (d, s) in dst.iter_mut().zip(pending.drain(..frames as usize * 2)) {
                    *d = s;
                }
                self.out.ReleaseBuffer(frames, 0)?;
            }
            Ok(playout::done(waiting, queued, quiet))
        }
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        // SAFETY: the client is alive; what it still holds is dropped.
        let _ = unsafe { self.c.Stop() };
    }
}

/// Plays PCM16 24 kHz chunks as they come (the agent's voice), with a
/// small cushion so a voice that arrives in bursts does not stutter. The
/// device is open only while there is something to play (`playout::done`), so
/// a PC without one at the start, or whose headphones went away, is heard
/// again with the next words.
pub struct Speaker {
    tx: Option<Sender<Option<Vec<u8>>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Speaker {
    pub fn start() -> Result<Speaker, String> {
        let (tx, rx) = channel::<Option<Vec<u8>>>();
        let thread = std::thread::Builder::new()
            .name("skynet-speaker".into())
            .spawn(move || {
                // SAFETY: COM for this thread; the client lives on it.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let mut device: Option<Playing> = None;
                    let mut failed: Option<Instant> = None;
                    let mut pending: VecDeque<u8> = VecDeque::new();
                    let mut last_in = Instant::now();
                    'run: loop {
                        // Everything that came in, not one chunk per turn. With
                        // nothing to play it just waits for the next words.
                        let mut next = if device.is_none() && pending.is_empty() {
                            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                        } else {
                            rx.recv_timeout(Duration::from_millis(10))
                        };
                        loop {
                            match next {
                                Ok(Some(pcm)) => {
                                    pending.extend(pcm);
                                    last_in = Instant::now();
                                }
                                Ok(None) => {
                                    // Hush: what waits here and what the device holds.
                                    pending.clear();
                                    device = None;
                                }
                                Err(RecvTimeoutError::Disconnected) => break 'run,
                                Err(RecvTimeoutError::Timeout) => break,
                            }
                            next = rx.try_recv().map_err(|e| match e {
                                std::sync::mpsc::TryRecvError::Empty => RecvTimeoutError::Timeout,
                                std::sync::mpsc::TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                            });
                        }
                        if device.is_none() && playout::opens((pending.len() / 2) as u32, failed.map(|t| t.elapsed())) {
                            device = Playing::open().ok();
                            if device.is_none() {
                                // No sound device: these words are lost, later ones try again.
                                pending.clear();
                                failed = Some(Instant::now());
                            }
                        }
                        match device.as_ref().map(|d| d.feed(&mut pending, last_in.elapsed())) {
                            Some(Ok(true)) => device = None,
                            // Unplugged or changed: the rest plays on the next one.
                            Some(Err(_)) => {
                                device = None;
                                failed = Some(Instant::now());
                            }
                            Some(Ok(false)) | None => {}
                        }
                    }
                    drop(device); // before its COM apartment goes
                    CoUninitialize();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Speaker { tx: Some(tx), thread: Some(thread) })
    }

    pub fn play(&self, pcm: Vec<u8>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Some(pcm));
        }
    }

    /// Stop the voice now: drop whatever has not played yet.
    pub fn flush(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(None);
        }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Spoken replies with the voice Windows has (SAPI), never blocking.
pub struct Voice {
    tx: Option<Sender<Option<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Voice {
    pub fn start() -> Result<Voice, String> {
        let (tx, rx) = channel::<Option<String>>();
        let (ready_tx, ready_rx) = channel();
        let thread = std::thread::Builder::new()
            .name("skynet-voice".into())
            .spawn(move || {
                // SAFETY: COM for this thread; the voice lives on it.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    match CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_ALL) {
                        Ok(v) => {
                            let _ = ready_tx.send(Ok(()));
                            while let Ok(msg) = rx.recv() {
                                match msg {
                                    Some(text) => {
                                        let _ = v.Speak(&HSTRING::from(text), SPF_ASYNC.0 as u32, None);
                                    }
                                    None => {
                                        let _ = v.Speak(&HSTRING::from(""), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("voice: {e}")));
                        }
                    }
                    CoUninitialize();
                }
            })
            .map_err(|e| e.to_string())?;
        ready_rx.recv().map_err(|_| "the voice did not start".to_string())??;
        Ok(Voice { tx: Some(tx), thread: Some(thread) })
    }

    pub fn say(&self, text: &str) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Some(text.to_string()));
        }
    }

    /// Stop speaking now (Esc, a stop).
    pub fn hush(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(None);
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No real microphone: `pump` with a fake one.
    #[test]
    fn a_stopped_microphone_hands_on_its_last_words_at_once() {
        let (stop, stopped) = channel();
        let (tx, rx) = channel();
        let mut n = 0u8;
        let heard = move || {
            n += 1;
            Ok::<_, ()>(vec![n, 0])
        };
        let t = std::thread::spawn(move || pump(heard, &stopped, Duration::from_millis(700), tx));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(vec![1, 0]), "one at a time");
        std::thread::sleep(Duration::from_millis(50));
        let t0 = Instant::now();
        stop.send(()).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(vec![2, 0]), "heard since the last chunk");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Err(RecvTimeoutError::Disconnected), "and no more");
        assert!(t0.elapsed() < Duration::from_millis(300), "{:?}", t0.elapsed());
        assert_eq!(t.join().unwrap(), Ok(()));
    }

    #[test]
    fn a_microphone_that_goes_away_or_is_not_heard_ends() {
        let (_stop, stopped) = channel();
        let (tx, rx) = channel();
        assert_eq!(pump(|| Err("unplugged"), &stopped, Duration::ZERO, tx), Err("unplugged"));
        assert_eq!(rx.recv(), Err(std::sync::mpsc::RecvError));
        let (tx, rx) = channel();
        drop(rx);
        assert_eq!(pump(|| Ok::<_, ()>(vec![1, 0]), &stopped, Duration::ZERO, tx), Ok(()));
    }
}
