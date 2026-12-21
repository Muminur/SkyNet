//! The on-device speech models, as on the Mac (`SpeechModel.swift`,
//! `SpeechInstall`): whether one is on this PC (from the files on disk, the
//! same folder the brain reads), and its download through the brain's own
//! installer, `skynet-brain speech-model install <id>`, which prints
//! "progress 0.42" lines, then "ready" or "error <why>". One download at a
//! time; nothing is downloaded until the user asks (or setup picked it).
//!
//! Settings > Voice's speech-to-text choices live here too.

use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// One on-device model: the brain's spec, its folder under the models
/// directory and its files' names and sizes (`local_speech::MODELS` in the
/// brain; a brain test checks they agree).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalModel {
    pub spec: &'static str,
    pub name: &'static str,
    /// The download, for the button ("≈ 670 MB").
    pub size: &'static str,
    pub folder: &'static str,
    pub files: &'static [(&'static str, u64)],
}

pub static MODELS: [LocalModel; 4] = [
    LocalModel {
        spec: "parakeet:v3",
        name: "Parakeet v3",
        size: "670 MB",
        folder: "parakeet-tdt-0.6b-v3-int8",
        files: &[
            ("config.json", 131),
            ("vocab.txt", 93939),
            ("decoder_joint-model.int8.onnx", 18202004),
            ("encoder-model.int8.onnx", 652183999),
        ],
    },
    LocalModel {
        spec: "canary:180m-flash",
        name: "Canary 180M Flash",
        size: "580 MB",
        folder: "canary-180m-flash-mix",
        files: &[
            ("config.json", 193),
            ("vocab.txt", 53555),
            ("decoder-model.mix.onnx", 85218444),
            ("encoder-model.mix.onnx", 497039619),
        ],
    },
    LocalModel {
        spec: "whisper:small",
        name: "Whisper Small",
        size: "250 MB",
        folder: "whisper-small-quantized",
        files: &[
            ("config.json", 2227),
            ("vocab.json", 1036584),
            ("added_tokens.json", 34604),
            ("encoder_model_quantized.onnx", 92326160),
            ("decoder_model_merged_quantized.onnx", 156750845),
        ],
    },
    LocalModel {
        spec: "whisper:turbo",
        name: "Whisper Turbo",
        size: "1.1 GB",
        folder: "whisper-large-v3-turbo-quantized",
        files: &[
            ("config.json", 1332),
            ("vocab.json", 1036558),
            ("added_tokens.json", 34648),
            ("encoder_model_quantized.onnx", 644822195),
            ("decoder_model_merged_quantized.onnx", 439936716),
        ],
    },
];

pub fn model(spec: &str) -> Option<&'static LocalModel> {
    MODELS.iter().find(|m| m.spec == spec.trim())
}

/// Settings > Voice's speech-to-text choices, in order: (label, spec).
/// "" is no voice. A saved value that is none of these is kept as one more
/// row ("Custom: …"), so a hand-edited spec survives a Save.
pub const STT_CHOICES: [(&str, &str); 6] = [
    ("On this computer (Parakeet)", "parakeet:v3"),
    ("On this computer (Whisper small)", "whisper:small"),
    ("OpenAI (cloud, needs its key)", "openai:gpt-4o-mini-transcribe"),
    ("Gemini (cloud, needs its key)", "gemini:gemini-3.5-flash-lite"),
    ("Groq (cloud, needs its key)", "groq:whisper-large-v3-turbo"),
    ("None (voice off)", ""),
];

/// The picker's rows for the saved `stt`, and which one is selected.
pub fn stt_rows(stt: &str) -> (Vec<String>, usize) {
    let stt = stt.trim();
    let mut rows: Vec<String> = STT_CHOICES.iter().map(|(l, _)| (*l).to_string()).collect();
    match STT_CHOICES.iter().position(|(_, s)| *s == stt) {
        Some(i) => (rows, i),
        None => {
            rows.push(format!("Custom: {stt}"));
            (rows, STT_CHOICES.len())
        }
    }
}

/// The spec the picker's row `index` stands for (`saved` for the custom row).
pub fn stt_at(index: usize, saved: &str) -> String {
    STT_CHOICES.get(index).map_or_else(|| saved.trim().to_string(), |(_, s)| (*s).to_string())
}

/// Where the brain keeps its models: SKYNET_MODELS_DIR, else
/// `<home>\.skynet\models` (the brain's `local_speech::models_root`, with
/// the same home: USERPROFILE, else HOME). The supervisor passes the app's
/// own environment on, so both read the same folder.
pub fn models_root(dir: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> PathBuf {
    match dir {
        Some(d) if !d.to_string_lossy().trim().is_empty() => PathBuf::from(d),
        _ => home.map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join(".skynet").join("models"),
    }
}

/// [`models_root`] from this process's environment.
pub fn models_root_now() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    models_root(std::env::var_os("SKYNET_MODELS_DIR"), home)
}

/// Every file there at its size (the brain checked the hashes as it wrote them).
pub fn installed(root: &Path, m: &LocalModel) -> bool {
    let d = root.join(m.folder);
    m.files.iter().all(|(n, size)| std::fs::metadata(d.join(n)).is_ok_and(|md| md.is_file() && md.len() == *size))
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Missing,
    Ready,
    /// 0..1.
    Downloading(f64),
    Failed(String),
}

impl State {
    /// One line of `speech-model install` output; None for any other line.
    pub fn from_line(line: &str) -> Option<State> {
        let (head, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        match head {
            "ready" => Some(State::Ready),
            "missing" => Some(State::Missing),
            "progress" => rest.trim().parse::<f64>().ok().map(|p| State::Downloading(p.clamp(0.0, 1.0))),
            "error" if !rest.trim().is_empty() => Some(State::Failed(rest.trim().to_string())),
            "error" => Some(State::Failed("The speech model could not be downloaded.".into())),
            _ => None,
        }
    }
}

/// The download as a state machine (the Mac's `SpeechInstall`): one model
/// at a time; a download that ends before "ready" failed, a cancelled one
/// is missing again.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Downloads {
    states: BTreeMap<&'static str, State>,
    /// The model being downloaded.
    pub working: Option<&'static str>,
}

impl Downloads {
    /// What the disk says, for every model but the one downloading.
    pub fn refresh(&mut self, root: &Path) {
        self.refresh_with(|m| installed(root, m));
    }

    /// The same, with `here` telling whether a model is on disk.
    pub fn refresh_with(&mut self, here: impl Fn(&LocalModel) -> bool) {
        for m in &MODELS {
            if Some(m.spec) != self.working {
                let failed = matches!(self.states.get(m.spec), Some(State::Failed(_)));
                let here = here(m);
                if here || !failed {
                    self.states.insert(m.spec, if here { State::Ready } else { State::Missing });
                }
            }
        }
    }

    pub fn state(&self, spec: &str) -> State {
        model(spec).and_then(|m| self.states.get(m.spec).cloned()).unwrap_or(State::Missing)
    }

    /// Start downloading `spec`: refused while another one downloads, for
    /// an unknown model, or one already here.
    pub fn begin(&mut self, spec: &str) -> bool {
        let Some(m) = model(spec) else { return false };
        if self.working.is_some() || self.states.get(m.spec) == Some(&State::Ready) {
            return false;
        }
        self.working = Some(m.spec);
        self.states.insert(m.spec, State::Downloading(0.0));
        true
    }

    /// One line of the installer's output. Progress never goes back.
    pub fn line(&mut self, line: &str) {
        let (Some(spec), Some(s)) = (self.working, State::from_line(line)) else { return };
        if let (State::Downloading(p), Some(State::Downloading(before))) = (&s, self.states.get(spec))
            && p < before
        {
            return;
        }
        self.states.insert(spec, s);
    }

    /// The installer ended. Returns the model when it is ready.
    pub fn ended(&mut self) -> Option<&'static str> {
        let spec = self.working.take()?;
        match self.states.get(spec).cloned() {
            Some(State::Ready) => Some(spec),
            Some(State::Failed(_)) => None,
            _ => {
                self.states.insert(spec, State::Failed("The download stopped. Try again.".into()));
                None
            }
        }
    }

    /// The user cancelled: the brain keeps no partial file; missing again.
    pub fn cancel(&mut self) {
        if let Some(spec) = self.working.take() {
            self.states.insert(spec, State::Missing);
        }
    }
}

/// Settings > Voice's line under the picker for `stt`: None when it is not
/// an on-device model (nothing to download).
pub fn status_text(stt: &str, d: &Downloads) -> Option<String> {
    let m = model(stt)?;
    Some(match d.state(m.spec) {
        State::Ready => format!(
            "{} is on this computer. Your voice stays here; the text of what you say still goes to your model.",
            m.name
        ),
        State::Missing => {
            format!("{} is not downloaded yet (≈ {}, from Hugging Face). Push to talk needs it.", m.name, m.size)
        }
        State::Downloading(p) => format!("Downloading {}… {} %", m.name, (p * 100.0).floor() as u32),
        State::Failed(why) => format!("The download of {} failed: {why}", m.name),
    })
}

/// The button next to it: "" (none), "Download (≈ 670 MB)", "Cancel" or
/// "Try again (≈ 670 MB)". Another model downloading: none.
pub fn button_text(stt: &str, d: &Downloads) -> String {
    let Some(m) = model(stt) else { return String::new() };
    match d.state(m.spec) {
        State::Ready => String::new(),
        State::Downloading(_) if d.working == Some(m.spec) => "Cancel".into(),
        _ if d.working.is_some() => String::new(),
        State::Failed(_) => format!("Try again (≈ {})", m.size),
        _ => format!("Download (≈ {})", m.size),
    }
}

/// The brain's installer for `spec`: the program and its arguments.
pub fn install_command(brain: &Path, spec: &str) -> (PathBuf, Vec<String>) {
    (brain.to_path_buf(), vec!["speech-model".into(), "install".into(), spec.trim().to_string()])
}

/// Every line `out` gives, to `line`, until it ends or `stop` is set.
pub fn read_lines(out: impl BufRead, stop: &AtomicBool, mut line: impl FnMut(String)) {
    for l in out.lines() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match l {
            Ok(l) => line(l),
            Err(_) => return,
        }
    }
}

/// Delete the `.part` files a killed download left in `folder` (hundreds
/// of megabytes). One that another download is writing cannot be deleted:
/// Windows refuses (the brain opens it so).
pub fn clear_parts(folder: &Path) {
    for e in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if e.path().extension().is_some_and(|x| x == "part") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A running installer: Cancel kills it (the brain renames a file into
/// place only once its hash matched, so nothing half-written stays) and
/// deletes what it had downloaded so far.
pub struct Job {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<std::process::Child>>>,
    thread: std::thread::JoinHandle<()>,
}

/// Wait for the installer without holding its lock, so a cancel gets it.
fn wait_for(child: &Mutex<Option<std::process::Child>>) -> bool {
    loop {
        let ended = match child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(c) => c.try_wait(),
            None => return false,
        };
        match ended {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(_) => return false,
        }
    }
}

impl Job {
    /// Run `skynet-brain speech-model install <spec>` with no window, on a
    /// thread of its own: each output line to `line`, then `end` once it
    /// exits (not after a cancel).
    pub fn start(
        brain: &Path,
        spec: &str,
        line: impl FnMut(String) + Send + 'static,
        end: impl FnOnce(bool) + Send + 'static,
    ) -> Result<Job, String> {
        use std::process::{Command, Stdio};
        let (exe, args) = install_command(brain, spec);
        let mut cmd = Command::new(&exe);
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|e| format!("The speech model installer did not start: {e}"))?;
        let out = child.stdout.take().ok_or("no installer output")?;
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(Some(child)));
        let (s2, c2) = (stop.clone(), child.clone());
        let folder = model(spec).map(|m| models_root_now().join(m.folder));
        let thread = std::thread::Builder::new()
            .name("skynet-speech-model".into())
            .spawn(move || {
                read_lines(std::io::BufReader::new(out), &s2, line);
                let ok = wait_for(&c2);
                if !s2.load(Ordering::SeqCst) {
                    end(ok);
                } else if let Some(folder) = folder {
                    clear_parts(&folder);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Job { stop, child, thread })
    }

    /// Cancel, and wait up to `limit` until its files are gone too: for the
    /// app's own exit, which takes the thread that deletes them along.
    pub fn cancel_and_wait(&self, limit: std::time::Duration) {
        self.cancel();
        let end = std::time::Instant::now() + limit;
        while !self.thread.is_finished() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = c.kill();
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // Quitting the app ends the download too (it starts over next time).
        self.cancel();
    }
}

/// Setup finished with `stt`: the on-device model to download now, if it
/// is one and is not on this computer yet.
pub fn after_setup(stt: &str, root: &Path) -> Option<&'static LocalModel> {
    model(stt).filter(|m| !installed(root, m))
}

/// What the popover says when setup's choice starts the download, and when
/// it ends.
pub fn started_note(m: &LocalModel) -> String {
    format!(
        "Downloading the speech model {} (≈ {}) so you can talk to SkyNet. Push to talk works once it is done; \
         Settings > Voice shows the progress.",
        m.name, m.size
    )
}

pub fn ended_note(m: &LocalModel, ready: bool, d: &Downloads) -> String {
    if ready {
        format!("{} is ready: hold Ctrl+Space and talk.", m.name)
    } else {
        match d.state(m.spec) {
            State::Failed(why) => format!("The speech model did not download: {why} Try again in Settings > Voice."),
            _ => "The speech model did not download. Try again in Settings > Voice.".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("skynet-speech-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A small model of the same shape, so no test writes 670 MB.
    const TINY: LocalModel = LocalModel {
        spec: "parakeet:v3",
        name: "Parakeet v3",
        size: "1 KB",
        folder: "tiny-model",
        files: &[("config.json", 131), ("encoder.onnx", 900)],
    };

    fn put(root: &Path, m: &LocalModel, skip_last: bool) {
        let d = root.join(m.folder);
        std::fs::create_dir_all(&d).unwrap();
        let n = if skip_last { m.files.len() - 1 } else { m.files.len() };
        for (name, size) in &m.files[..n] {
            std::fs::write(d.join(name), vec![0u8; *size as usize]).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_cancel_never_waits_for_the_installer() {
        use std::process::{Command, Stdio};
        // A program that closed its output but runs on: `wait_for` waits.
        let child = Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
        let child = Arc::new(Mutex::new(Some(child)));
        let c2 = child.clone();
        let thread = std::thread::spawn(move || { wait_for(&c2); });
        std::thread::sleep(std::time::Duration::from_millis(100));
        let job = Job { stop: Arc::default(), child, thread };
        let t0 = std::time::Instant::now();
        job.cancel_and_wait(std::time::Duration::from_secs(10));
        assert!(job.thread.is_finished());
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_cancelled_download_leaves_no_partial_files() {
        let d = temp("parts");
        for name in ["encoder.onnx", "encoder.onnx.71.part"] {
            std::fs::write(d.join(name), b"x").unwrap();
        }
        clear_parts(&d);
        assert!(d.join("encoder.onnx").exists() && !d.join("encoder.onnx.71.part").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_models_folder_is_the_brains() {
        let p = models_root(None, Some("C:\\Users\\ana".into()));
        assert_eq!(p, PathBuf::from("C:\\Users\\ana").join(".skynet").join("models"));
        assert_eq!(models_root(Some("D:\\m".into()), Some("C:\\Users\\ana".into())), PathBuf::from("D:\\m"));
        assert_eq!(models_root(Some(" ".into()), Some("h".into())), PathBuf::from("h").join(".skynet").join("models"));
    }

    #[test]
    fn status_comes_from_the_files_on_disk() {
        let root = temp("disk");
        let mut d = Downloads::default();
        d.refresh(&root);
        assert_eq!(d.state("parakeet:v3"), State::Missing, "an empty folder");
        assert!(!installed(&root, &TINY));
        put(&root, &TINY, true);
        assert!(!installed(&root, &TINY), "a file short: not installed");
        put(&root, &TINY, false);
        assert!(installed(&root, &TINY));
        // A wrong size is not the model.
        std::fs::write(root.join(TINY.folder).join("config.json"), b"{}").unwrap();
        assert!(!installed(&root, &TINY));
        d.refresh_with(|m| m.spec == "parakeet:v3");
        assert_eq!((d.state("parakeet:v3"), d.state("whisper:small")), (State::Ready, State::Missing));
        assert!(status_text("parakeet:v3", &d).unwrap().contains("is on this computer"));
        assert_eq!(button_text("parakeet:v3", &d), "");
        assert_eq!(status_text("openai:gpt-4o-mini-transcribe", &d), None, "a cloud model: nothing to download");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_download_goes_through_its_states() {
        let root = temp("states");
        let mut d = Downloads::default();
        d.refresh(&root);
        assert_eq!(button_text("parakeet:v3", &d), "Download (≈ 670 MB)");
        assert!(status_text("parakeet:v3", &d).unwrap().contains("not downloaded yet"));
        assert!(d.begin("parakeet:v3"));
        assert!(!d.begin("whisper:small"), "one at a time");
        assert_eq!(button_text("parakeet:v3", &d), "Cancel");
        assert_eq!(button_text("whisper:small", &d), "", "no second download meanwhile");
        d.line("progress 0.42");
        d.line("progress 0.30"); // never backwards
        d.line("some other line");
        assert_eq!(d.state("parakeet:v3"), State::Downloading(0.42));
        assert_eq!(status_text("parakeet:v3", &d).unwrap(), "Downloading Parakeet v3… 42 %");
        d.refresh(&root);
        assert_eq!(d.state("parakeet:v3"), State::Downloading(0.42), "the disk does not undo a download");
        d.line("ready");
        assert_eq!(d.ended(), Some("parakeet:v3"));
        assert_eq!(d.state("parakeet:v3"), State::Ready);
        assert!(!d.begin("parakeet:v3"), "already here");

        // Ends without "ready": failed, and may be tried again.
        assert!(d.begin("whisper:small"));
        d.line("progress 0.1");
        assert_eq!(d.ended(), None);
        assert_eq!(d.state("whisper:small"), State::Failed("The download stopped. Try again.".into()));
        assert_eq!(button_text("whisper:small", &d), "Try again (≈ 250 MB)");
        d.refresh(&root);
        assert!(matches!(d.state("whisper:small"), State::Failed(_)), "the failure stays shown");
        assert!(d.begin("whisper:small"));
        d.line("error Download failed (HTTP 503). Check your connection and try again.");
        assert_eq!(d.ended(), None);
        let m = model("whisper:small").unwrap();
        assert!(ended_note(m, false, &d).contains("HTTP 503"));
        // Cancelled: missing again.
        assert!(d.begin("whisper:small"));
        d.cancel();
        assert_eq!((d.state("whisper:small"), d.working), (State::Missing, None));
        assert!(!d.begin("fake:x"), "only the catalog's models");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn setup_downloads_only_a_missing_on_device_model() {
        let root = temp("setup");
        assert_eq!(after_setup("parakeet:v3", &root).map(|m| m.spec), Some("parakeet:v3"));
        assert_eq!(after_setup("openai:gpt-4o-mini-transcribe", &root), None);
        assert_eq!(after_setup("", &root), None, "no voice");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_brains_installer_runs_the_model_asked_for() {
        let (exe, args) = install_command(Path::new("C:\\Program Files\\SkyNet\\skynet-brain.exe"), "parakeet:v3 ");
        assert_eq!(exe, PathBuf::from("C:\\Program Files\\SkyNet\\skynet-brain.exe"));
        assert_eq!(args, ["speech-model", "install", "parakeet:v3"]);
        let stop = AtomicBool::new(false);
        let mut got = vec![];
        read_lines(std::io::Cursor::new("progress 0.00\nprogress 0.50\nready\n"), &stop, |l| got.push(l));
        assert_eq!(got, ["progress 0.00", "progress 0.50", "ready"]);
        stop.store(true, Ordering::SeqCst);
        let mut none = vec![];
        read_lines(std::io::Cursor::new("progress 0.10\n"), &stop, |l| none.push(l));
        assert!(none.is_empty(), "nothing after a cancel");
        assert!(started_note(model("parakeet:v3").unwrap()).contains("670 MB"));
    }

    #[test]
    fn speech_to_text_is_a_choice_and_a_custom_value_stays() {
        let (rows, i) = stt_rows("parakeet:v3");
        assert_eq!((rows.len(), i), (STT_CHOICES.len(), 0));
        assert_eq!(rows[0], "On this computer (Parakeet)");
        assert_eq!(stt_rows("").1, 5, "none: voice off");
        assert_eq!(stt_at(5, "parakeet:v3"), "");
        assert_eq!(stt_at(2, ""), "openai:gpt-4o-mini-transcribe");
        let (rows, i) = stt_rows("whisper-local:large");
        assert_eq!((rows.last().unwrap().as_str(), i), ("Custom: whisper-local:large", 6));
        assert_eq!(stt_at(i, "whisper-local:large"), "whisper-local:large", "kept as it was");
        let local = STT_CHOICES.iter().filter(|(l, _)| l.starts_with("On this computer"));
        for (_, spec) in local {
            assert!(model(spec).is_some(), "{spec} is an on-device model");
        }
    }
}
