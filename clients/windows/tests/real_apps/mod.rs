//! Password fields in apps that are not SkyNet's own fixture: Microsoft Edge
//! with a page, and a WPF window. As the rest of `e2e_background.rs`, only on
//! a desktop that is given to the test.
//!
//! The passwords are made up. They must be in nothing SkyNet reads, tells the
//! brain, writes to its log or says in an error, for as long as the app shows
//! dots. Once the person has it shown ("show password") it is text on the
//! screen, and SkyNet may read it as any other.

use super::*;
use skynet_client_core::protocol::{FocusKind, SECURE_FIELD_ELEMENT};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

/// How long an app may take until its window, and then its page, is there.
const START: Duration = Duration::from_secs(30);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A process and all that it starts: ended together, also when a test panics
/// or this process dies.
struct Job(HANDLE);

impl Job {
    fn of(child: &Child) -> Job {
        // SAFETY: a new job of this process, its limits, and a child it holds.
        unsafe {
            let job = Job(CreateJobObjectW(None, None).expect("a job"));
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of_val(&limits) as u32;
            SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size)
                .expect("the job's limits");
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())).expect("the app in its job");
            job
        }
    }

    fn running(&self) -> u32 {
        let mut now = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: a valid out pointer of the size given.
        let asked = unsafe {
            let size = size_of_val(&now) as u32;
            QueryInformationJobObject(Some(self.0), JobObjectBasicAccountingInformation, (&raw mut now).cast(), size, None)
        };
        asked.map_or(0, |()| now.ActiveProcesses)
    }

    fn end(&self) {
        // SAFETY: this test's own job.
        let _ = unsafe { TerminateJobObject(self.0, 1) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.running() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        eprintln!("the app is ended; {} of its processes are left", self.running());
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.end();
        // SAFETY: the handle made in `of`, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A folder of its own under the temporary one, gone afterwards.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("skynet-e2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::remove_dir_all(&self.0).is_err() && self.0.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// An app with a login: a "User name", a "Secret word" that holds `secret`
/// and has the focus, and a button "Show or hide". Its title says how the
/// secret is shown, and its length.
struct Login {
    // Dropped in this order: the processes, then what they had open.
    job: Job,
    _proc: Proc,
    _folder: Option<Folder>,
    what: &'static str,
    secret: &'static str,
    hwnd: HWND,
    target: TargetBinding,
}

impl Login {
    fn start(what: &'static str, secret: &'static str, mut command: Command, folder: Option<Folder>) -> Login {
        let begun = Instant::now();
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("start {what}: {e}"));
        let pid = child.id();
        let job = Job::of(&child);
        let proc = Proc::new(child, what);
        let hwnd = loop {
            let titled = |w: &winlist::RawWindow| title(probe::hwnd(w.hwnd)).starts_with(TITLE);
            if let Some(w) = probe::raw_windows().into_iter().find(|w| w.pid == pid && w.visible && titled(w)) {
                break probe::hwnd(w.hwnd);
            }
            assert!(begun.elapsed() < START, "{what} showed no window; {} processes run", job.running());
            pump(20);
        };
        let target = TargetBinding { pid, start_time: probe::start_time(pid).expect("it runs") };
        eprintln!("{what}: its window {} is there after {:?}", describe(hwnd), begun.elapsed());
        Login { job, _proc: proc, _folder: folder, what, secret, hwnd, target }
    }

    /// Waits for the title to say `state`.
    fn wait(&self, state: &str) {
        let deadline = Instant::now() + START;
        let want = format!("{TITLE}{state}");
        while !title(self.hwnd).starts_with(&want) {
            assert!(Instant::now() < deadline, "{}: no {want:?} but {:?}", self.what, title(self.hwnd));
            pump(20);
        }
    }

    /// How many characters the app has as its secret now.
    fn length(&self) -> usize {
        let title = title(self.hwnd);
        title.split(' ').filter_map(|w| w.parse().ok()).next_back().unwrap_or_else(|| panic!("{title:?}"))
    }

    fn front(&self) {
        // SAFETY: a plain call on the app this test started.
        let _ = unsafe { SetForegroundWindow(self.hwnd) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while root(foreground()) != self.hwnd {
            assert!(Instant::now() < deadline, "{} is not in front but {}", self.what, describe(foreground()));
            pump(20);
        }
        pump(300); // its focus is set
    }

    /// The secret is not in `text`.
    fn clean(&self, what: &str, text: &str) {
        assert!(!text.contains(self.secret), "{}: the secret is in {what}: {text}", self.what);
    }

    /// The elements as the session reads them, and the table of them.
    fn read(&self, bg: &mut Bg) -> (Vec<AxNode>, Vec<AxElement>) {
        let m = mapping();
        let tree = bg.b.ax.tree(self.target, m.region, m.frame).unwrap_or_else(|e| panic!("{}: {e}", self.what));
        let (table, _) = privacy::element_table(&tree, self.target, m.frame);
        (tree, table)
    }

    /// [`Login::read`] once the user name is in it. The secret is in no read
    /// on the way there either.
    fn read_whole(&self, bg: &mut Bg) -> (Vec<AxNode>, Vec<AxElement>) {
        let begun = Instant::now();
        loop {
            let (tree, table) = self.read(bg);
            self.clean("the elements", &format!("{tree:?} {table:?}"));
            if table.iter().any(|e| e.value.as_deref() == Some("someone")) {
                eprintln!("{}: its elements are there after {:?}: {table:?}", self.what, begun.elapsed());
                return (tree, table);
            }
            assert!(begun.elapsed() < START, "{}: the user name is not listed: {tree:#?}", self.what);
            pump(100);
        }
    }

    /// While the secret is masked: in no element, and its field has no number.
    fn check_masked(&self, bg: &mut Bg) -> Vec<AxElement> {
        let (tree, table) = self.read_whole(bg);
        let mut all = Vec::new();
        walk(&tree, &mut all);
        let secure: Vec<&&AxNode> = all.iter().filter(|n| n.secure).collect();
        assert!(!secure.is_empty(), "{}: no password field was seen: {tree:#?}", self.what);
        for n in secure {
            assert!(n.value.is_none() && n.children.is_empty(), "{n:?}");
            assert!(!table.iter().any(|e| [e.x, e.y, e.w, e.h] == n.rect), "it has a number: {table:?}");
        }
        assert!(!table.iter().any(is_secret_field), "the password field is listed: {table:?}");
        table
    }

    /// Presses "Show or hide" by its number and waits for `state`.
    fn show_or_hide(&self, bg: &mut Bg, state: &str) {
        let (_, table) = self.read(bg);
        let button = table
            .iter()
            .find(|e| e.role == "button" && e.title.as_deref() == Some("Show or hide"))
            .unwrap_or_else(|| panic!("{}: no button in {table:?}", self.what));
        let via = bg.b.ax.act(self.target, button, &AxAction::Press);
        assert_eq!(via, Ok("ax-press"), "{}", self.what);
        self.wait(state);
        pump(200); // the accessibility tree follows the page
    }

    /// What a session of `mode` with this app sends to the brain with a
    /// request and for lines that type, and its log: nothing has the secret.
    /// The `client.state` told.
    fn check_session(&self, mode: Mode) -> Value {
        let (client_end, mut brain) = mem_pair();
        let created = json!({"session": "s_1", "brain": "test", "request_pointer": true, "expect_focus": true});
        brain.send_text(protocol::encode(protocol::ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        let mut cfg = ClientConfig::new("skynet-test/0.1");
        cfg.mode = mode;
        cfg.drive_consent = mode == Mode::Drive;
        cfg.scope = CaptureScope::Private { display: 1, binding: self.target, name: self.what.into() };
        let mut c = Client::new(cfg, client_end, win::backends(Some(self.target), mode == Mode::Background).unwrap());
        c.start(Duration::from_secs(5)).unwrap();
        let (mut state, mut results, mut frames, mut sent) = (Value::Null, Value::Null, 0, 0);
        // Twice: UI Automation has met the app by the second one.
        for round in 0..2 {
            let frame = c.capture_for_request();
            assert!(frame.is_ok(), "{frame:?}: {:?}", c.log);
            // Nothing of Drive's is sent to the desktop here.
            if round == 1 && mode == Mode::Background {
                let cmd = json!({"cmd_id": "c_0001", "line": "type \"x\"", "mode": mode});
                let cmds = json!({"cmds": [cmd]});
                brain.send_text(protocol::encode(protocol::ev::COMMANDS, Some("s_1"), 0.0, 2, &cmds)).unwrap();
            }
            let end = Instant::now() + Duration::from_millis(800);
            while Instant::now() < end {
                c.pump(Duration::from_millis(20)).unwrap();
            }
            while let Some(m) = brain.recv(Duration::from_millis(20)).unwrap() {
                match m {
                    Incoming::Text(t) => {
                        self.clean("a message to the brain", &t);
                        sent += 1;
                        let v: Value = serde_json::from_str(&t).unwrap();
                        match v["type"].as_str() {
                            Some("client.state") => state = v["data"].clone(),
                            Some("computer.command.results") => results = v["data"]["results"].clone(),
                            _ => {}
                        }
                    }
                    Incoming::Binary(b) => {
                        frames += 1;
                        let wide: Vec<u8> = self.secret.encode_utf16().flat_map(u16::to_le_bytes).collect();
                        for secret in [self.secret.as_bytes(), &wide] {
                            assert!(!b.windows(secret.len()).any(|w| w == secret), "the secret is in a frame's data");
                        }
                    }
                    _ => {}
                }
            }
        }
        self.clean("the log", &format!("{:?} {:?}", c.log, c.results));
        eprintln!("{}, {mode:?}: {sent} messages and {frames} frames to the brain; state {state}; {results}", self.what);
        assert!(sent > 0 && frames > 0, "nothing was sent to the brain");
        if mode == Mode::Background {
            assert_eq!(results[0]["ok"], false, "the line was not refused: {results}");
        }
        state
    }
}

const TITLE: &str = "SkyNet test login: ";

fn title(h: HWND) -> String {
    let mut buf = [0u16; 200];
    // SAFETY: a valid out buffer.
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn is_secret_field(e: &AxElement) -> bool {
    e.role == "field" && [&e.title, &e.label].into_iter().flatten().any(|n| n.contains("Secret word"))
}

/// The same for every app: what the plan of this check asks for.
fn a_password_is_never_read_and_keys_ask_first(login: &Login) {
    let begun = Instant::now();
    let mut bg = Bg::new(login.target);
    // From the first moment the field is there, also when the page is not in
    // the accessibility tree yet: never "plain".
    let mut kinds: Vec<FocusKind> = Vec::new();
    loop {
        let there = title(login.hwnd).starts_with(&format!("{TITLE}password "));
        kinds.push(bg.b.input.focus_kind(Mode::Background, Some(login.target)));
        if there {
            break;
        }
        assert!(begun.elapsed() < START, "{}: {:?}", login.what, title(login.hwnd));
    }
    eprintln!("{}: while it started, keys would have gone to {kinds:?}", login.what);
    assert_ne!(kinds.last(), Some(&FocusKind::Plain), "{}", login.what);
    let secret = login.secret.len();
    assert_eq!(login.length(), secret);
    login.check_masked(&mut bg);

    // In front, the password field has the keyboard focus.
    login.front();
    for mode in [Mode::Background, Mode::Drive] {
        let kind = bg.b.input.focus_kind(mode, Some(login.target));
        assert_eq!(kind, FocusKind::Password, "{}, {mode:?}", login.what);
    }
    for line in ["type \"x\"", "press a"] {
        assert_eq!(bg.run(line), secure_refusal(), "{}: {line}", login.what);
    }
    let state = login.check_session(Mode::Drive);
    assert_eq!(state["ax_focus"], json!({"role": "password", "title": ""}), "{}", login.what);
    login.check_session(Mode::Background);
    assert_eq!(login.length(), secret, "something was typed");

    // Behind another window: its focus may not be known, and that asks too.
    let helper = Helper::new([600, 420, 220, 120]);
    helper.front();
    pump(200);
    for line in ["type \"x\"", "press a"] {
        let r = bg.run(line);
        assert!(r == secure_refusal() || r == unchecked(), "{}, behind: {line}: {r:?}", login.what);
    }
    login.check_session(Mode::Background);
    assert_eq!(login.length(), secret, "something was typed");

    // "Show password": text on the screen, so an ordinary field.
    login.show_or_hide(&mut bg, "text ");
    let (_, table) = login.read(&mut bg);
    let shown = table.iter().find(|e| is_secret_field(e)).cloned();
    eprintln!("{}: the secret shown is listed as {shown:?}", login.what);
    if let Some(shown) = &shown {
        let trace = FrontTrace::start();
        let typed = bg.b.ax.act(login.target, shown, &AxAction::Insert("+1".into()));
        pump(300);
        // Told, not required: no classic edit, so UI Automation's SetValue.
        let front: Vec<String> = trace.finish().iter().map(|(at, h)| format!("{at:?} {}", describe(probe::hwnd(*h)))).collect();
        eprintln!("{}: type #N into it: {typed:?}; in front meanwhile: {front:?}", login.what);
        assert_eq!(typed, Ok("ax-value"), "{}", login.what);
        login.wait(&format!("text {}", secret + 2));
    }
    helper.front();

    // And masked again: gone from everything, and its old number is no way in.
    login.show_or_hide(&mut bg, "password ");
    let length = login.length();
    if let Some(shown) = &shown {
        // The element of the last read, taken while it was shown.
        for text in ["x", "a longer text"] {
            let typed = bg.b.ax.act(login.target, shown, &AxAction::Insert(text.into()));
            let refused = [Err(SECURE_FIELD_ELEMENT.to_string()), Err("stale_target".to_string())];
            eprintln!("{}: type #N once masked again: {typed:?}", login.what);
            assert!(refused.contains(&typed), "{}: {typed:?}", login.what);
        }
    }
    login.check_masked(&mut bg);
    login.check_session(Mode::Background);
    pump(200);
    assert_eq!(login.length(), length, "something was typed");

    // The person's yes, for one line.
    login.front();
    assert_eq!(bg.run("type \"y\""), secure_refusal(), "{}", login.what);
    bg.b.input.confirm_secure_entry(true);
    let typed = bg.run("type \"y\"");
    bg.b.input.confirm_secure_entry(false);
    assert_eq!(typed, Ok("pid-events"), "{}", login.what);
    pump(500);
    eprintln!("{}: the confirmed line made its {length} characters {}", login.what, login.length());
    assert_eq!(bg.run("type \"y\""), secure_refusal(), "{}: that yes was for one line", login.what);
    assert!(login.job.running() > 0);
    eprintln!("{}: checked in {:?}", login.what, begun.elapsed());
}

fn page(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("real_apps").join(name)
}

#[test]
fn a_password_input_in_edge_is_never_read_and_keys_ask_first() {
    let Some(_desktop) = enabled() else { return };
    let edge = ["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| Path::new(&dir).join("Microsoft").join("Edge").join("Application").join("msedge.exe"))
        .find(|exe| exe.exists());
    let Some(edge) = edge else {
        gated::skip("Microsoft Edge is not installed");
        return;
    };
    desktop();
    let profile = Folder::new("edge");
    let mut command = Command::new(edge);
    command
        .arg(format!("--app=file:///{}", page("login.html").display().to_string().replace('\\', "/")))
        .arg(format!("--user-data-dir={}", profile.0.display()))
        .args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--disable-extensions"])
        // No network: no name is found, and no address is reached.
        .args(["--host-resolver-rules=MAP * ~NOTFOUND", "--proxy-server=127.0.0.1:9"])
        .args(["--disable-background-networking", "--disable-component-update"])
        .args(["--window-position=60,60", "--window-size=520,420"]);
    let login = Login::start("Edge", "s3cret-edge", command, Some(profile));
    a_password_is_never_read_and_keys_ask_first(&login);
}

#[test]
fn a_password_box_in_a_wpf_window_is_never_read_and_keys_ask_first() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-STA", "-File"])
        .arg(page("wpf-login.ps1"))
        .creation_flags(CREATE_NO_WINDOW);
    let login = Login::start("the WPF window", "s3cret-wpf", command, None);
    a_password_is_never_read_and_keys_ask_first(&login);
}
