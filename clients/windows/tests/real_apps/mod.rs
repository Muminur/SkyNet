//! Password fields in apps that are not SkyNet's own fixture: a page in each
//! browser that the PC has of Microsoft Edge, Google Chrome, Brave and
//! Mozilla Firefox ([`Browser`]), and a WPF window. As the rest of
//! `e2e_background.rs`, only on a desktop that is given to the test.
//! Firefox gets the first part of the test only ([`Told::ThePage`]): it does
//! not tell which field of its page has the focus.
//!
//! The passwords are made up. They must be in nothing SkyNet reads, tells the
//! brain, writes to its log or says in an error, for as long as the app shows
//! dots. Once the person has it shown ("show password") it is text on the
//! screen, and SkyNet may read it as any other.
//!
//! A browser that is not installed: its test says "skipped: ... is not
//! installed" and returns, also with `SKYNET_REQUIRE_E2E=1`, because no PC
//! has to have all four. Whoever sets that variable reads these lines:
//! `scripts/ci/rust_skips.py` fails CI for every such line but the one it
//! lists with its reason (GitHub's runner has no Brave), and
//! `clients/scripts/desktop-checks.ps1` writes each into its table.

use super::*;
use skynet_client_core::protocol::{FocusKind, SECURE_FIELD_ELEMENT};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationValuePattern,
    TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
    UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId, UIA_NamePropertyId, UIA_TextControlTypeId, UIA_ValuePatternId,
    UIA_ValueValuePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowTextW, LSFW_LOCK, LSFW_UNLOCK, LockSetForegroundWindow, SW_SHOWNOACTIVATE,
};
use windows::core::BSTR;

/// How long an app may take until its window, and then its page, is there.
const START: Duration = Duration::from_secs(30);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const NOT_SEEN: &str = "bad_command: the field is not on the screen";

/// A process and all that it starts: ended together, also when a test panics
/// or this process dies.
struct Job(HANDLE);

impl Job {
    /// `child` was started suspended: it is in the job before it can start
    /// anything itself, and runs from here on.
    fn of(child: &Child) -> Job {
        // SAFETY: a new job of this process, its limits, and a child it holds;
        // the threads of that child, each handle closed once.
        unsafe {
            let job = Job(CreateJobObjectW(None, None).expect("a job"));
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of_val(&limits) as u32;
            SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size)
                .expect("the job's limits");
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())).expect("the app in its job");
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).expect("the threads");
            let mut t = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut resumed = 0;
            let mut more = Thread32First(all, &mut t);
            while more.is_ok() {
                if t.th32OwnerProcessID == child.id() {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, false, t.th32ThreadID).expect("its thread");
                    assert_ne!(ResumeThread(thread), u32::MAX, "it runs");
                    let _ = CloseHandle(thread);
                    resumed += 1;
                }
                more = Thread32Next(all, &mut t);
            }
            let _ = CloseHandle(all);
            assert!(resumed > 0, "the app has no thread");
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

    /// The processes in it now: the one that was started and all it started.
    fn pids(&self) -> Vec<u32> {
        /// More than an app of these tests starts.
        const MOST: usize = 512;
        // The list's two counts, then its ids.
        let mut list = [0usize; MOST + 2];
        let head = list.as_mut_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
        // SAFETY: a valid out pointer of the size given, aligned as the list
        // is; what is read back lies inside it. (When more processes run than
        // fit, the call fails and has still filled in those that do.)
        unsafe {
            let size = size_of_val(&list) as u32;
            let _ = QueryInformationJobObject(Some(self.0), JobObjectBasicProcessIdList, head.cast(), size, None);
            let n = ((*head).NumberOfProcessIdsInList as usize).min(MOST);
            let ids = (&raw const (*head).ProcessIdList).cast::<usize>();
            (0..n).map(|i| *ids.add(i) as u32).collect()
        }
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
    /// The text field that shows it after "show password", by its id.
    shown: &'static str,
    /// The ids of the user name and of "Show or hide".
    user: &'static str,
    button: &'static str,
    /// What has the secret while nobody can see it, as [`Login::asked_directly`]
    /// names it.
    copies: &'static [&'static str],
    hwnd: HWND,
    target: TargetBinding,
}

impl Login {
    fn start(
        what: &'static str,
        secret: &'static str,
        shown: &'static str,
        [user, button]: [&'static str; 2],
        copies: &'static [&'static str],
        mut command: Command,
        folder: Option<Folder>,
    ) -> Login {
        let begun = Instant::now();
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // (Edge ignores the first: it has no console.)
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .unwrap_or_else(|e| panic!("start {what}: {e}"));
        let started = child.id();
        let job = Job::of(&child);
        let proc = Proc::new(child, what);
        // The window of the process that was started, or of one that it
        // started: Firefox's first process only starts the browser.
        let (hwnd, pid) = loop {
            let ours = job.pids();
            let titled = |w: &winlist::RawWindow| title(probe::hwnd(w.hwnd)).starts_with(TITLE);
            let shown = |w: &winlist::RawWindow| w.visible && ours.contains(&w.pid) && titled(w);
            if let Some(w) = probe::raw_windows().into_iter().find(shown) {
                break (probe::hwnd(w.hwnd), w.pid);
            }
            assert!(begun.elapsed() < START, "{what} showed no window; {} processes run", job.running());
            pump(20);
        };
        let target = TargetBinding { pid, start_time: probe::start_time(pid).expect("it runs") };
        let whose = if pid == started { String::new() } else { format!(", of a process that {started} started") };
        eprintln!("{what}: its window {}{whose} is there after {:?}", describe(hwnd), begun.elapsed());
        Login { job, _proc: proc, _folder: folder, what, secret, shown, user, button, copies, hwnd, target }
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
            if table.iter().any(|e| e.value.as_deref().is_some_and(|v| v.starts_with("someone"))) {
                eprintln!("{}: its elements are there after {:?}: {table:?}", self.what, begun.elapsed());
                return (tree, table);
            }
            assert!(begun.elapsed() < START, "{}: the user name is not listed: {tree:#?}", self.what);
            pump(100);
        }
    }

    /// While the secret is masked: in no element, and its field has no number.
    /// The place of that field.
    fn check_masked(&self, bg: &mut Bg) -> [i64; 4] {
        let (tree, table) = self.read_whole(bg);
        let mut all = Vec::new();
        walk(&tree, &mut all);
        let secure: Vec<&&AxNode> = all.iter().filter(|n| n.secure).collect();
        assert!(!secure.is_empty(), "{}: no password field was seen: {tree:#?}", self.what);
        for n in &secure {
            assert!(n.value.is_none() && n.children.is_empty(), "{n:?}");
            assert!(!table.iter().any(|e| [e.x, e.y, e.w, e.h] == n.rect), "it has a number: {table:?}");
        }
        // Its second text boxes, which nobody sees, may be listed: without
        // their text, and nothing is typed into them.
        for e in table.iter().filter(|e| self.is_hidden_copy(e)) {
            assert!(e.value.is_none() && e.unread == Some(true), "it is listed with its text: {e:?}");
            let typed = bg.b.ax.act(self.target, e, &AxAction::Insert("x".into()));
            eprintln!("{}: {:?} is listed at {:?} without its text; type #N: {typed:?}", self.what, e.id, [e.x, e.y, e.w, e.h]);
            assert_eq!(typed, Err(NOT_SEEN.to_string()));
        }
        secure[0].rect
    }

    /// A second text box of the secret, as the table lists it: by its id, also
    /// where it lost its name. (Firefox lists the words beside a field as a
    /// field of that name too, without an id: that is none.)
    fn is_hidden_copy(&self, e: &AxElement) -> bool {
        let named = [&e.title, &e.label].into_iter().flatten().any(|n| n.contains("Secret word"));
        e.role == "field" && e.id.as_deref().is_some_and(|id| named || self.copies.contains(&id))
    }

    /// What the app itself answers about its fields (id and value), asked the
    /// way SkyNet asked every plain one until this check was made, and about its
    /// texts ("text" and the name), with the place of each and whether it is
    /// called off-screen. (Firefox 127 calls a text an edit control, with
    /// neither id nor value: told as a text here.)
    fn asked_directly(&self) -> Vec<(String, String, [i32; 4], bool)> {
        // SAFETY: a client of UI Automation of this thread, and property reads.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let edit = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_EditControlTypeId.0)).unwrap();
            let text = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_TextControlTypeId.0)).unwrap();
            let either = uia.CreateOrCondition(&edit, &text).unwrap();
            let fields = uia.ElementFromHandle(self.hwnd).unwrap().FindAll(TreeScope_Descendants, &either).unwrap();
            let fields = (0..fields.Length().unwrap()).map(|i| fields.GetElement(i).unwrap());
            fields
                .filter(|e| !e.CurrentIsPassword().map_or(true, |b| b.as_bool()))
                .map(|e| {
                    let value = e.GetCurrentPropertyValue(UIA_ValueValuePropertyId).ok();
                    let value = value.and_then(|v| BSTR::try_from(&v).ok()).unwrap_or_default().to_string();
                    let r = e.CurrentBoundingRectangle().unwrap_or_default();
                    let id = e.CurrentAutomationId().unwrap_or_default().to_string();
                    let text = e.CurrentControlType().is_ok_and(|t| t == UIA_TextControlTypeId);
                    let (id, value) = if text || (id.is_empty() && value.is_empty()) {
                        ("text".to_string(), e.CurrentName().unwrap_or_default().to_string())
                    } else {
                        (id, value)
                    };
                    let place = [r.left, r.top, r.right - r.left, r.bottom - r.top];
                    (id, value, place, e.CurrentIsOffscreen().is_ok_and(|b| b.as_bool()))
                })
                .collect()
        }
    }

    /// Told, not required: as what the app reports the hidden text, and what
    /// it says has the focus. Versions of a browser differ in both, so the
    /// log says which answers the test ran against.
    fn tell_reports(&self, when: &str) {
        let what = |e: &IUIAutomationElement| {
            // SAFETY: property reads on an element UI Automation gave.
            unsafe {
                format!(
                    "control type {} of the framework {:?}, password {:?}, off-screen {:?}",
                    e.CurrentControlType().map_or(0, |t| t.0),
                    e.CurrentFrameworkId().unwrap_or_default().to_string(),
                    e.CurrentIsPassword().ok().map(|b| b.as_bool()),
                    e.CurrentIsOffscreen().ok().map(|b| b.as_bool()),
                )
            }
        };
        // SAFETY: a client of UI Automation of this thread, and searches.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let window = uia.ElementFromHandle(self.hwnd).unwrap();
            let all = |property, value: VARIANT| -> Vec<String> {
                let condition = uia.CreatePropertyCondition(property, &value).unwrap();
                let Ok(found) = window.FindAll(TreeScope_Descendants, &condition) else { return Vec::new() };
                (0..found.Length().unwrap_or(0)).filter_map(|i| found.GetElement(i).ok()).map(|e| what(&e)).collect()
            };
            let hidden = all(UIA_NamePropertyId, VARIANT::from(BSTR::from(self.secret)));
            eprintln!("{}, {when}: what it names by the secret itself: {hidden:?}", self.what);
            let focused = uia.GetFocusedElement().map(|e| what(&e)).map_err(|e| e.code());
            eprintln!("{}, {when}: the system's focused element: {focused:?}", self.what);
            let has = all(UIA_HasKeyboardFocusPropertyId, VARIANT::from(true));
            eprintln!("{}, {when}: what it says has the keyboard focus: {has:?}", self.what);
        }
    }

    /// Puts another window in front: the helper, of this test's process.
    fn behind(&self, helper: &Helper) {
        // Minimized, the next window comes to the front; shown again without
        // being activated, the app stays behind it. (This process may not take
        // the front from an app the person is in, and should not.)
        // SAFETY: the window of an app this test started.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWMINNOACTIVE);
            pump(300);
            helper.front();
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        pump(300);
        assert_ne!(root(foreground()), self.hwnd, "{} is still in front", self.what);
        eprintln!("{}: behind {}", self.what, describe(foreground()));
    }

    /// A line that types, with nobody's yes. Taken only where the keys go to
    /// something else (a button that was just pressed): the secret stays.
    fn check_unconfirmed(&self, bg: &mut Bg, when: &str) {
        let before = self.length();
        for line in ["type \"x\"", "press a"] {
            let kind = bg.b.input.focus_kind(Mode::Background, Some(self.target));
            let r = bg.run(line);
            eprintln!("{}, {when}: {line} at {kind:?}: {r:?}", self.what);
            assert!(r.is_ok() || r == secure_refusal() || r == unchecked(), "{r:?}");
            assert_eq!(r.is_ok(), kind == FocusKind::Plain, "{}, {when}", self.what);
        }
        pump(300);
        assert_eq!(self.length(), before, "{}, {when}: it reached the password field", self.what);
    }

    /// Presses "Show or hide" by its number and waits for `state`.
    fn show_or_hide(&self, bg: &mut Bg, state: &str) {
        let (_, table) = self.read(bg);
        let button = table
            .iter()
            .find(|e| e.role == "button" && e.title.as_deref() == Some("Show or hide"))
            .unwrap_or_else(|| panic!("{}: no button in {table:?}", self.what));
        let trace = FrontTrace::start();
        let via = bg.b.ax.act(self.target, button, &AxAction::Press);
        pump(300);
        // Told, not required: the press can bring the app forward, as filling a
        // field through UI Automation can.
        let front: Vec<String> =
            trace.finish().iter().map(|(at, h)| format!("{at:?} {}", describe(probe::hwnd(*h)))).collect();
        eprintln!("{}: press #N: {via:?}; in front meanwhile: {front:?}", self.what);
        assert_eq!(via, Ok("ax-press"), "{}", self.what);
        self.wait(state);
        pump(200); // the accessibility tree follows the page
    }

    /// Fills the user name and presses "Show or hide" by number while another
    /// program is in front: as SkyNet does it, and by the same UI Automation call
    /// with the foreground locked, as SkyNet has it for a click. Told, not
    /// required: on GitHub's runner the app came to the front each time, with the
    /// lock too, which is why SkyNet does not take it here.
    fn watch_front(&self, bg: &mut Bg, helper: &Helper) {
        let begun = Instant::now();
        let other = Fixture::shown(&[]);
        for (what, locked) in [("type", false), ("type", true), ("press", false), ("press", true)] {
            self.behind(helper);
            // SAFETY: a plain call, from the process that is in front, on its fixture.
            let _ = unsafe { SetForegroundWindow(other.hwnd) };
            pump(300);
            assert_eq!(root(foreground()), other.hwnd, "{}: another program is in front", self.what);
            let mut granted = None;
            let trace;
            if locked {
                let element = self.element(if what == "type" { self.user } else { self.button });
                trace = FrontTrace::start();
                // SAFETY: pattern calls on an element of the app this test
                // started, and the lock, let go of below.
                unsafe {
                    granted = Some(LockSetForegroundWindow(LSFW_LOCK).map_err(|e| e.code()));
                    if what == "type" {
                        let p: IUIAutomationValuePattern = element.GetCurrentPatternAs(UIA_ValuePatternId).unwrap();
                        p.SetValue(&BSTR::from("someone")).unwrap();
                    } else {
                        let p: IUIAutomationInvokePattern = element.GetCurrentPatternAs(UIA_InvokePatternId).unwrap();
                        p.Invoke().unwrap();
                    }
                }
            } else {
                let (_, table) = self.read(bg);
                let named = |e: &&AxElement| match what {
                    "type" => e.id.as_deref() == Some(self.user),
                    _ => e.role == "button" && e.id.as_deref() == Some(self.button),
                };
                let element = table.iter().find(named).unwrap_or_else(|| panic!("no {what} in {table:?}"));
                let action = if what == "type" { AxAction::Insert("+".into()) } else { AxAction::Press };
                trace = FrontTrace::start();
                let via = bg.b.ax.act(self.target, element, &action);
                assert!(via.is_ok(), "{}: {what}: {via:?}", self.what);
            }
            pump(400);
            if locked {
                // SAFETY: undoes the lock taken above.
                let _ = unsafe { LockSetForegroundWindow(LSFW_UNLOCK) };
            }
            let seen = trace.finish();
            let first = seen.iter().find(|(_, h)| probe::pid_of(probe::hwnd(*h)) == self.target.pid);
            eprintln!(
                "{}: {what} #N, {}; came to the front: {:?}",
                self.what,
                granted.map_or("as SkyNet does it".to_string(), |g| format!("the same call, the lock granted: {g:?}")),
                first.map(|(at, _)| at),
            );
        }
        eprintln!("{}: the front was watched in {:?}", self.what, begun.elapsed());
        self.behind(helper);
    }

    /// The element with this automation id, asked of the app directly.
    fn element(&self, id: &str) -> IUIAutomationElement {
        // SAFETY: a client of UI Automation of this thread, and one search.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let named = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(BSTR::from(id))).unwrap();
            let window = uia.ElementFromHandle(self.hwnd).unwrap();
            window.FindFirst(TreeScope_Descendants, &named).unwrap_or_else(|e| panic!("{}: no {id}: {e}", self.what))
        }
    }

    /// What a session of `mode` with this app sends to the brain with a
    /// request and for lines that type, and its log: nothing has the secret.
    /// The `client.state` told.
    /// `refused`: the password field has the focus, so the line is refused.
    fn check_session(&self, mode: Mode, refused: bool) -> Value {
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
            assert!(results[0]["ok"].is_boolean(), "the line has no result: {results}");
            assert!(!refused || results[0]["ok"] == false, "the line was not refused: {results}");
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

/// What an app tells UI Automation of the focus while its password field has
/// it.
#[derive(Clone, Copy, PartialEq)]
enum Told {
    /// The field: SkyNet knows that keys go to a password field.
    TheField,
    /// The page around it, as Firefox 127.0 did: SkyNet cannot know where
    /// keys go, and so may not type without a yes either.
    ThePage,
}

/// The first part, for every app: the password is never read, and no key is
/// typed without a yes, in front and behind another window. The window the
/// app is behind then, and how long the password is.
fn never_read_and_no_key_without_a_yes(login: &Login, bg: &mut Bg, told: Told) -> (Helper, usize) {
    let begun = Instant::now();
    // What a line without a yes gets while the password field has the focus.
    let refused = |r: &Result<&'static str, String>| match told {
        Told::TheField => *r == secure_refusal(),
        Told::ThePage => *r == secure_refusal() || *r == unchecked(),
    };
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
    // Nobody can see them, and the app hands their text to whoever asks.
    // (A browser builds its page's tree only once it is asked.)
    let asked = Instant::now();
    let fields = loop {
        let fields = login.asked_directly();
        // Each hidden copy, and a hidden text.
        let has = |copy: &&str| fields.iter().any(|(id, value, ..)| id == copy && value.contains(login.secret));
        if login.copies.iter().all(has) {
            break fields;
        }
        let late = asked.elapsed() > Duration::from_secs(10);
        assert!(!late, "{}: not all of {:?} have the password, so this proves nothing: {fields:?}", login.what, login.copies);
        pump(100);
    };
    eprintln!("{}: its fields that are no password fields, as it reports them: {fields:?}", login.what);
    login.check_masked(bg);

    // In front, the password field has the keyboard focus.
    login.front();
    login.tell_reports("in front");
    for mode in [Mode::Background, Mode::Drive] {
        let kind = bg.b.input.focus_kind(mode, Some(login.target));
        eprintln!("{}, in front: {mode:?} would type into {kind:?}", login.what);
        match told {
            Told::TheField => assert_eq!(kind, FocusKind::Password, "{}, {mode:?}", login.what),
            Told::ThePage => assert_ne!(kind, FocusKind::Plain, "{}, {mode:?}", login.what),
        }
    }
    for line in ["type \"x\"", "press a"] {
        let r = bg.run(line);
        assert!(refused(&r), "{}: {line}: {r:?}", login.what);
    }
    let state = login.check_session(Mode::Drive, true);
    // The role only. (Where only the page is told: that, or nothing.)
    let role_only = json!({"role": "password", "title": ""});
    let focus = &state["ax_focus"];
    assert!(*focus == role_only || (told == Told::ThePage && focus.is_null()), "{}: {focus}", login.what);
    login.check_session(Mode::Background, true);
    assert_eq!(login.length(), secret, "something was typed");

    // The person's yes, for one line.
    bg.b.input.confirm_secure_entry(true);
    let typed = bg.run("type \"y\"");
    bg.b.input.confirm_secure_entry(false);
    assert_eq!(typed, Ok("pid-events"), "{}", login.what);
    pump(500);
    let length = login.length();
    eprintln!("{}: the confirmed line made its {secret} characters {length}", login.what);
    if told == Told::ThePage {
        // So the password field was where the keys went, and is: the lines
        // above and below were refused there, whatever the app says of it.
        assert_eq!(length, secret + 1, "{}: the password field has not got the keys", login.what);
    }
    let again = bg.run("type \"y\"");
    assert!(refused(&again), "{}: that yes was for one line: {again:?}", login.what);

    // Behind another window: its focus may not be known, and that asks too.
    // Wholly under it: what it covers is still read and typed into.
    let r = rect_of(login.hwnd);
    let helper = Helper::new([r.left - 10, r.top - 10, r.right - r.left + 20, r.bottom - r.top + 20]);
    login.behind(&helper);
    for p in [inside(login.hwnd, 0.05, 0.1), center(login.hwnd), inside(login.hwnd, 0.95, 0.9)] {
        assert_eq!(root(window_at(p)), helper.hwnd, "{} is not covered", login.what);
    }
    match told {
        Told::TheField => {
            login.check_masked(bg);
        }
        // Wholly covered, Firefox 127.0 said that nothing of its page had a
        // place on the screen, and SkyNet then reads no field of it: so no
        // user name to wait for, and the secret is in nothing that is read.
        Told::ThePage => {
            let (tree, table) = login.read(bg);
            login.clean("the elements", &format!("{tree:?} {table:?}"));
            let read = table.iter().filter(|e| e.value.is_some()).count();
            eprintln!("{}, behind: {} elements are listed, {read} with their text", login.what, table.len());
        }
    }
    for line in ["type \"x\"", "press a"] {
        let r = bg.run(line);
        eprintln!("{}, behind: {line}: {r:?}", login.what);
        assert!(r == secure_refusal() || r == unchecked(), "{}, behind: {line}: {r:?}", login.what);
    }
    login.check_session(Mode::Background, true);
    assert_eq!(login.length(), length, "something was typed");
    eprintln!("{}: never read, and no key without a yes: checked in {:?}", login.what, begun.elapsed());
    (helper, length)
}

/// The same for every app that tells the field its focus is in: what the
/// plan of this check asks for.
fn a_password_is_never_read_and_keys_ask_first(login: &Login) {
    let begun = Instant::now();
    let mut bg = Bg::new(login.target);
    let (helper, length) = never_read_and_no_key_without_a_yes(login, &mut bg, Told::TheField);

    // (Last here: filling a field may move the app's focus to it.)
    let user = |bg: &mut Bg| {
        let (_, table) = login.read(bg);
        let user = table.into_iter().find(|e| e.value.as_deref().is_some_and(|v| v.starts_with("someone")));
        user.unwrap_or_else(|| panic!("{}: covered, the user name is not read", login.what))
    };
    let covered = user(&mut bg);
    let trace = FrontTrace::start();
    let typed = bg.b.ax.act(login.target, &covered, &AxAction::Insert(" else".into()));
    pump(300);
    let front: Vec<String> =
        trace.finish().iter().map(|(at, h)| format!("{at:?} {}", describe(probe::hwnd(*h)))).collect();
    eprintln!("{}: type #N into the covered user name: {typed:?}; in front meanwhile: {front:?}", login.what);
    assert_eq!(typed, Ok("ax-value"), "{}", login.what);
    assert_eq!(user(&mut bg).value.as_deref(), Some("someone else"), "{}", login.what);
    // That was behind a window of this process, which is also the one that asks
    // UI Automation. For a person it is another program's window.
    login.watch_front(&mut bg, &helper);
    assert_eq!(login.length(), length, "the password changed");

    // "Show password": text on the screen, so an ordinary field.
    login.show_or_hide(&mut bg, "text ");
    let (_, table) = login.read(&mut bg);
    let shown = table.iter().find(|e| e.id.as_deref() == Some(login.shown)).cloned();
    eprintln!("{}: the secret shown is listed as {shown:?}", login.what);
    let shown = shown.expect("what the screen shows is listed");
    assert!(shown.value.is_some(), "{}: it is on the screen now", login.what);
    let trace = FrontTrace::start();
    let typed = bg.b.ax.act(login.target, &shown, &AxAction::Insert("+1".into()));
    pump(300);
    // Told, not required: no classic edit, so UI Automation's SetValue.
    let front: Vec<String> =
        trace.finish().iter().map(|(at, h)| format!("{at:?} {}", describe(probe::hwnd(*h)))).collect();
    eprintln!("{}: type #N into it: {typed:?}; in front meanwhile: {front:?}", login.what);
    assert_eq!(typed, Ok("ax-value"), "{}", login.what);
    login.wait(&format!("text {}", length + 2));

    // And masked again: gone from everything, and its old number is no way in.
    login.show_or_hide(&mut bg, "password ");
    let length = login.length();
    // The element of the last read, taken while it was shown.
    let typed = bg.b.ax.act(login.target, &shown, &AxAction::Insert("x".into()));
    eprintln!("{}: type #N once masked again: {typed:?}", login.what);
    // (In the WPF window another field takes its place.)
    let refused = [SECURE_FIELD_ELEMENT, "stale_target", NOT_SEEN].map(|e| Err(e.to_string()));
    assert!(refused.contains(&typed), "{}: {typed:?}", login.what);
    let place = login.check_masked(&mut bg);
    // The button that was pressed may have the focus, not the password field.
    login.check_unconfirmed(&mut bg, "masked again");
    login.check_session(Mode::Background, false);
    // Clicked by its position, as the model would to type into it.
    let clicked = bg.run(&format!("click {} {}", place[0] + place[2] / 2, place[1] + place[3] / 2));
    eprintln!("{}: a click on it: {clicked:?}", login.what);
    pump(300);
    login.check_unconfirmed(&mut bg, "clicked");
    login.check_session(Mode::Background, false);
    login.check_masked(&mut bg);
    assert_eq!(login.length(), length, "something was typed");
    assert!(login.job.running() > 0);
    eprintln!("{}: checked in {:?}", login.what, begun.elapsed());
}

fn page(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("real_apps").join(name)
}

/// The secret word of `login.html`, the same in every browser.
const PAGE_SECRET: &str = "s3cret-page";

/// Which program draws the page, and so how the browser is started.
enum Engine {
    /// Edge, Chrome, Brave: the same switches.
    Chromium,
    /// Firefox: its own switches, and its settings in a file of the profile.
    Gecko,
}

/// A browser that `login.html` is shown in.
struct Browser {
    /// As its maker calls it.
    name: &'static str,
    /// Short, as the test calls it in what it says.
    what: &'static str,
    /// Its program, below each of the folders programs are installed in.
    program: &'static str,
    engine: Engine,
}

const EDGE: Browser = Browser {
    name: "Microsoft Edge",
    what: "Edge",
    program: r"Microsoft\Edge\Application\msedge.exe",
    engine: Engine::Chromium,
};
const CHROME: Browser = Browser {
    name: "Google Chrome",
    what: "Chrome",
    program: r"Google\Chrome\Application\chrome.exe",
    engine: Engine::Chromium,
};
const BRAVE: Browser = Browser {
    name: "Brave",
    what: "Brave",
    program: r"BraveSoftware\Brave-Browser\Application\brave.exe",
    engine: Engine::Chromium,
};
const FIREFOX: Browser = Browser {
    name: "Mozilla Firefox",
    what: "Firefox",
    program: r"Mozilla Firefox\firefox.exe",
    engine: Engine::Gecko,
};

/// The version in a program's file, as "126.0.1.2"; "?" when it has none.
fn version(program: &Path) -> String {
    let path = windows::core::HSTRING::from(program.as_os_str());
    // SAFETY: the size asked for is the size given; the fixed part is read
    // from inside the block it was found in, wherever that block lies.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        let mut block = vec![0u8; size as usize];
        if size == 0 || GetFileVersionInfoW(&path, None, size, block.as_mut_ptr().cast()).is_err() {
            return "?".into();
        }
        let (mut fixed, mut length) = (std::ptr::null_mut::<core::ffi::c_void>(), 0u32);
        let found = VerQueryValueW(block.as_ptr().cast(), w!("\\"), &mut fixed, &mut length);
        if !found.as_bool() || fixed.is_null() || (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return "?".into();
        }
        let fixed = fixed.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let (high, low) = (fixed.dwProductVersionMS, fixed.dwProductVersionLS);
        format!("{}.{}.{}.{}", high >> 16, high & 0xffff, low >> 16, low & 0xffff)
    }
}

impl Browser {
    /// Where it is installed: for every user of the PC (64-bit or 32-bit), or
    /// for this one only.
    fn installed(&self) -> Option<PathBuf> {
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|folder| Path::new(&folder).join(self.program))
            .find(|program| program.is_file())
    }

    /// Started with a profile of its own in the new, empty folder `profile`:
    /// no first-run pages, no questions, no network, and `login.html`.
    fn command(&self, program: &Path, profile: &Path) -> Command {
        let url = format!("file:///{}", page("login.html").display().to_string().replace('\\', "/"));
        let mut command = Command::new(program);
        match self.engine {
            Engine::Chromium => command
                .arg(format!("--app={url}"))
                .arg(format!("--user-data-dir={}", profile.display()))
                .args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--disable-extensions"])
                // No network: no name is found, and no address is reached.
                .args(["--host-resolver-rules=MAP * ~NOTFOUND", "--proxy-server=127.0.0.1:9"])
                .args(["--disable-background-networking", "--disable-component-update"])
                .args(["--window-position=60,60", "--window-size=520,420"]),
            Engine::Gecko => {
                // Its switches for the first run and the network are settings.
                std::fs::copy(page("firefox-user.js"), profile.join("user.js")).expect("the settings of the profile");
                // Never the Firefox the person has open: a process of its own.
                command.args(["-no-remote", "-profile"]).arg(profile).args(["-width", "520", "-height", "420"]).arg(url)
            }
        };
        command
    }

    /// Its window with `login.html`, and the desktop for as long as the test
    /// keeps both. None where the test does not run.
    fn start(&self) -> Option<(MutexGuard<'static, ()>, Login)> {
        let desktop_kept = enabled()?;
        let Some(program) = self.installed() else {
            // Not `gated::skip`, which fails where tests are required: see the
            // top of this file for who reads this line.
            eprintln!("skipped: {} is not installed", self.name);
            return None;
        };
        desktop();
        eprintln!("{}: {} {}", self.what, self.name, version(&program));
        let profile = Folder::new(&self.what.to_ascii_lowercase());
        let command = self.command(&program, &profile.0);
        let copies: &[&str] = &["outside", "text"];
        let login = Login::start(self.what, PAGE_SECRET, "secret", ["user", "show"], copies, command, Some(profile));
        Some((desktop_kept, login))
    }

    /// The test of a browser that tells the field its focus is in: the same
    /// for each of them.
    fn check(&self) {
        let Some((_desktop, login)) = self.start() else { return };
        a_password_is_never_read_and_keys_ask_first(&login);
    }
}

#[test]
fn a_password_input_in_edge_is_never_read_and_keys_ask_first() {
    EDGE.check();
}

#[test]
fn a_password_input_in_chrome_is_never_read_and_keys_ask_first() {
    CHROME.check();
}

#[test]
fn a_password_input_in_brave_is_never_read_and_keys_ask_first() {
    BRAVE.check();
}

/// Firefox has no test as the three above. Firefox 127.0 told UI Automation
/// that its page had the focus while the page's password input had it (a
/// Windows 11 PC, 2027-01-02). SkyNet cannot name that field there, so
/// `FIREFOX.check()` stops where it expects "password": `Firefox, Background:
/// left: Unknown, right: Password`. What must hold there too is checked
/// here: the password is never read, and no key is typed without a yes.
#[test]
fn a_password_input_in_firefox_is_never_read_and_no_key_is_typed_without_a_yes() {
    let Some((_desktop, login)) = FIREFOX.start() else { return };
    let mut bg = Bg::new(login.target);
    never_read_and_no_key_without_a_yes(&login, &mut bg, Told::ThePage);
}

#[test]
fn a_password_box_in_a_wpf_window_is_never_read_and_keys_ask_first() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-STA", "-File"])
        .arg(page("wpf-login.ps1"));
    let login = Login::start("the WPF window", "s3cret-wpf", "Shown", ["User", "Show"], &["Shown", "Kept", "text"], command, None);
    a_password_is_never_read_and_keys_ask_first(&login);
}
