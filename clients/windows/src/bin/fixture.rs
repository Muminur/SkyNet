//! FixtureApp for Windows: the end-to-end test's target. A borderless window
//! (no title bar, so its accessibility tree holds only these controls) with
//! a Name field, a Password field holding a known secret, and a button.
//! It prints `ready pid=N` once shown, `pressed name=TEXT` on every press of
//! the button, and exits by itself after two minutes.
//!
//! Flags for the Background end-to-end test (e2e_background.rs); without
//! them the fixture is exactly as above:
//! - `--report`: also prints `changed name=TEXT` (\r \n \t escaped) when the
//!   Name field changes, `changed password` (never its text) when the
//!   Password field does, `clicked radio=a|b`, and the mouse messages its
//!   own window gets as `mouse down|up|dblclk|drag X Y` (client pixels; its
//!   class takes double clicks).
//! - `--report-input`: also prints the keys and wheel messages its own window
//!   gets, as `key down|up VK` and `wheel DELTA`.
//! - `--close-on-tab`: a Tab that its own window gets closes it.
//! - `--multiline`: the Name field is a multi-line edit (Return and Tab type
//!   a line break and a tab).
//! - `--read-only`: the Name field is read-only.
//! - `--limit=N`: the Name field holds at most N characters.
//! - `--focus-on-change`: the button takes the focus whenever the Name field's
//!   text changes, as a form does that goes on to the next field by itself.
//! - `--group`: a group box with two radio buttons inside it, the group box
//!   above them in the z-order (as a dialog lists it first).
//! - `--maximized`: shown maximized (so minimizing it later keeps
//!   "restore to maximized", as a person's maximized window does).
//! - `--topmost`: above the person's windows, so a test that cannot take
//!   the foreground still has it uncovered.
//! - `--inactive`: the foreground is given back to the window that had it
//!   as soon as the fixture is shown, as when a person starts an app and
//!   goes back to their own window. (Shown without activating, a new
//!   process keeps its right to take the foreground until the person's next
//!   input, and the first click SkyNet posts to it would use that right:
//!   not what a real app that was shown active at launch can do.)
//! - `--no-password`: no Password field (and no label for it): a window with
//!   no password field in it at all.
//! - `--controls=N`: N more small labels in the window (below its visible
//!   part), for how a search of its UI Automation tree grows with its size.
//! - `--hang-uia`: the window does not answer an accessibility client (its
//!   thread sleeps 20 s in WM_GETOBJECT): an app that is hung as far as UI
//!   Automation can tell. Nothing else of it is changed.
//! - `--clock=MS`: a strip at the bottom of the window (client y 160 to 200)
//!   is painted every 15 ms or so for MS ms, in the gray that tells the time:
//!   the performance counter in units of 8 ms, modulo 256. After that it is
//!   painted green once, and `settled` is printed.
//! - `--unpainted=MS`: a second window, owned by the first, over its lower
//!   right corner (200 x 200 at 500, 200). It is on screen as far as every
//!   call can tell, but nothing of it shows: a layered window that never said
//!   how it looks. Windows Server 2022 has no picture of it, Windows 11 has
//!   one with nothing in it. After MS ms it says so (white); 0: never.
//! - `--focus=ID`: the control with this id takes the keyboard focus of the
//!   fixture's thread (1 the Name field, 2 the Password field, 3 the button).
//! - `--list`: a list box with two items (id 7), the first one selected.
//! - WM_APP posted to it opens one more window with an OK button that takes the
//!   focus, as an app does by itself (wParam 1: a dialog, 2: a window the main
//!   one owns, 3: a top-level window of its own, 4: as 2, with a text field
//!   instead), and prints `opened`. From 10 on it opens nothing: the control
//!   with the id wParam - 10 of the main window takes the focus (`moved`).
//! - `--dialog-keys`: Tab moves the focus to the next field, as in a
//!   dialog or a login form (the message loop goes through
//!   IsDialogMessage), so a Tab typed in the Name field lands the focus in
//!   the Password field.

#[cfg(not(windows))]
fn main() {
    eprintln!("skynet-fixture is a Win32 app; it runs on Windows only");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(e) = app::run() {
        eprintln!("fixture: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        COLOR_WINDOW, CreateSolidBrush, DeleteObject, FillRect, GdiFlush, GetDC, HBRUSH, InvalidateRect, ReleaseDC,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        BN_CLICKED, BS_AUTORADIOBUTTON, BS_GROUPBOX, BS_PUSHBUTTON, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_PASSWORD, ES_READONLY, ES_WANTRETURN, GetDlgItem,
        GetForegroundWindow, GetMessageW, GetWindowTextW, HMENU, IDC_ARROW, IsDialogMessageW, KillTimer, LoadCursorW, MSG,
        GetClientRect, LWA_ALPHA, SetLayeredWindowAttributes, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        PostQuitMessage, RegisterClassW, SW_SHOW, SW_SHOWMAXIMIZED, SetForegroundWindow, SetTimer, ShowWindow,
        TranslateMessage, WINDOW_EX_STYLE, WM_APP, LB_ADDSTRING, LB_SETCURSEL, SendMessageW,
        WINDOW_STYLE, WM_COMMAND, WM_DESTROY, WM_GETOBJECT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_MOUSEWHEEL,
        WM_TIMER,
        WNDCLASS_STYLES, WNDCLASSW, WS_BORDER, WS_CHILD, WS_EX_TOPMOST, WS_GROUP, WS_MAXIMIZE, WS_POPUP, WS_TABSTOP,
        WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    pub const NAME_ID: i32 = 1;
    pub const PASSWORD_ID: i32 = 2;
    pub const BUTTON_ID: i32 = 3;
    pub const GROUP_ID: i32 = 4;
    pub const RADIO_A_ID: i32 = 5;
    pub const RADIO_B_ID: i32 = 6;
    pub const LIST_ID: i32 = 7;
    /// EN_CHANGE (CommCtrl.h): an edit control's text changed.
    const EN_CHANGE: u32 = 0x0300;
    const EM_LIMITTEXT: u32 = 0x00C5;
    const MK_LBUTTON: usize = 0x0001;
    /// `--report`: say what changed and which mouse messages arrived.
    static REPORT: AtomicBool = AtomicBool::new(false);
    /// `--report-input` and `--close-on-tab`.
    static REPORT_INPUT: AtomicBool = AtomicBool::new(false);
    static CLOSE_ON_TAB: AtomicBool = AtomicBool::new(false);
    static FOCUS_ON_CHANGE: AtomicBool = AtomicBool::new(false);
    /// `--hang-uia`: an accessibility client waits for the answer, in vain.
    static HANG_UIA: AtomicBool = AtomicBool::new(false);
    const HANG_UIA_MS: u64 = 20_000;
    /// The fixture's secret: the test checks it never leaves the client.
    pub const SECRET: &str = "fixture-secret-7f3a";
    const LIFETIME_MS: u32 = 120_000;
    /// The timers: the end of the fixture, a step of `--clock`, the end of
    /// `--clock`, and `--unpainted` getting its picture (its own window's).
    const END: usize = 1;
    const TICK: usize = 2;
    const SETTLE: usize = 3;
    const SHOW: usize = 4;

    /// `--clock`: paints the strip in `color`.
    fn strip(hwnd: HWND, color: u32) {
        // SAFETY: painting in our own window; every object is released.
        unsafe {
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            let dc = GetDC(Some(hwnd));
            let brush = CreateSolidBrush(COLORREF(color));
            FillRect(dc, &RECT { top: 160, bottom: 200, ..r }, brush);
            let _ = DeleteObject(brush.into());
            ReleaseDC(Some(hwnd), dc);
            let _ = GdiFlush();
        }
    }

    /// The performance counter in ms: one clock for every process.
    fn now_ms() -> i64 {
        let (mut count, mut per_s) = (0i64, 1i64);
        // SAFETY: valid out pointers.
        unsafe {
            let _ = QueryPerformanceCounter(&mut count);
            let _ = QueryPerformanceFrequency(&mut per_s);
        }
        (count as i128 * 1000 / per_s as i128) as i64
    }

    fn text(hwnd: HWND, id: i32) -> String {
        // SAFETY: a child of our own window; the buffer outlives the call.
        unsafe {
            let Ok(child) = GetDlgItem(Some(hwnd), id) else {
                return String::new();
            };
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(child, &mut buf);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    fn say(line: &str) {
        println!("{line}");
        let _ = std::io::stdout().flush();
    }

    /// One line per message: control characters written out.
    fn escaped(s: &str) -> String {
        s.replace('\\', "\\\\")
            .replace('\r', "\\r")
            .replace('\n', "\\n")
            .replace('\t', "\\t")
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let (id, code) = ((wparam.0 & 0xFFFF) as i32, ((wparam.0 >> 16) & 0xFFFF) as u32);
        let report = REPORT.load(Ordering::Relaxed);
        let (x, y) = ((lparam.0 & 0xFFFF) as u16 as i16, ((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
        match msg {
            WM_COMMAND if id == BUTTON_ID && code == BN_CLICKED => {
                say(&format!("pressed name={}", text(hwnd, NAME_ID)));
                LRESULT(0)
            }
            WM_COMMAND if report && id == NAME_ID && code == EN_CHANGE => {
                say(&format!("changed name={}", escaped(&text(hwnd, NAME_ID))));
                if FOCUS_ON_CHANGE.load(Ordering::Relaxed) {
                    // SAFETY: a control of our own window.
                    unsafe {
                        let _ = GetDlgItem(Some(hwnd), BUTTON_ID).and_then(|h| SetFocus(Some(h)));
                    }
                }
                LRESULT(0)
            }
            WM_COMMAND if report && id == PASSWORD_ID && code == EN_CHANGE => {
                say("changed password");
                LRESULT(0)
            }
            WM_COMMAND if report && (id == RADIO_A_ID || id == RADIO_B_ID) && code == BN_CLICKED => {
                say(&format!("clicked radio={}", if id == RADIO_A_ID { "a" } else { "b" }));
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK if report => {
                let what = match msg {
                    WM_LBUTTONDOWN => "down",
                    WM_LBUTTONUP => "up",
                    _ => "dblclk",
                };
                say(&format!("mouse {what} {x} {y}"));
                LRESULT(0)
            }
            WM_MOUSEMOVE if report && wparam.0 & MK_LBUTTON != 0 => {
                say(&format!("mouse drag {x} {y}"));
                LRESULT(0)
            }
            WM_KEYDOWN if wparam.0 == 0x09 && CLOSE_ON_TAB.load(Ordering::Relaxed) => {
                say("closed by a tab");
                // SAFETY: our own window.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_KEYUP if REPORT_INPUT.load(Ordering::Relaxed) => {
                say(&format!("key {} {}", if msg == WM_KEYDOWN { "down" } else { "up" }, wparam.0));
                LRESULT(0)
            }
            WM_MOUSEWHEEL if REPORT_INPUT.load(Ordering::Relaxed) => {
                say(&format!("wheel {}", (wparam.0 >> 16) as u16 as i16));
                LRESULT(0)
            }
            WM_GETOBJECT if HANG_UIA.load(Ordering::Relaxed) => {
                std::thread::sleep(std::time::Duration::from_millis(HANG_UIA_MS));
                // SAFETY: default handling, after the wait.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_APP if wparam.0 >= 10 => {
                // SAFETY: a control of our own window.
                unsafe {
                    if let Ok(h) = GetDlgItem(Some(hwnd), wparam.0 as i32 - 10) {
                        let _ = SetFocus(Some(h));
                        say("moved");
                    }
                }
                LRESULT(0)
            }
            WM_APP => {
                match open_window(hwnd, wparam.0) {
                    Ok(()) => say("opened"),
                    Err(e) => say(&format!("not opened: {e}")),
                }
                LRESULT(0)
            }
            WM_TIMER => {
                // SAFETY: our own windows and timers.
                unsafe {
                    match wparam.0 {
                        TICK => {
                            let gray = (now_ms() / 8).rem_euclid(256) as u32;
                            strip(hwnd, gray * 0x01_01_01);
                        }
                        SETTLE => {
                            let _ = KillTimer(Some(hwnd), TICK);
                            let _ = KillTimer(Some(hwnd), SETTLE);
                            strip(hwnd, 0x00_FF_00);
                            say("settled");
                        }
                        SHOW => {
                            let _ = KillTimer(Some(hwnd), SHOW);
                            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                            let _ = InvalidateRect(Some(hwnd), None, true);
                            say("painted");
                        }
                        _ => {
                            let _ = KillTimer(Some(hwnd), END);
                            PostQuitMessage(0);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // SAFETY: default handling for everything else.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// The window WM_APP asks for (`kind`, see the module doc).
    fn open_window(main: HWND, kind: usize) -> windows::core::Result<()> {
        // SAFETY: a plain window of this thread, and its button.
        unsafe {
            let h = CreateWindowExW(
                WS_EX_TOPMOST,
                if kind == 1 { w!("#32770") } else { w!("SkyNetFixture") },
                w!("Delete everything?"),
                WS_POPUP | WS_BORDER | WS_VISIBLE,
                200,
                160,
                260,
                120,
                matches!(kind, 2 | 4).then_some(main),
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?;
            let at = [20, 40, 220, 34];
            let part = if kind == 4 {
                child(h, w!("EDIT"), w!(""), (WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32, NAME_ID, at)?
            } else {
                child(h, w!("BUTTON"), w!("OK"), WS_TABSTOP.0 | BS_PUSHBUTTON as u32, BUTTON_ID, at)?
            };
            let _ = SetForegroundWindow(h);
            let _ = SetFocus(Some(part));
            Ok(())
        }
    }

    fn child(
        parent: HWND,
        class: PCWSTR,
        title: PCWSTR,
        style: u32,
        id: i32,
        rect: [i32; 4],
    ) -> windows::core::Result<HWND> {
        // SAFETY: a child window of our own top-level window.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                title,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                rect[0],
                rect[1],
                rect[2],
                rect[3],
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
        }
    }

    pub fn run() -> windows::core::Result<()> {
        let flag = |f: &str| std::env::args().skip(1).any(|a| a == f);
        let report = flag("--report");
        let multiline = if flag("--multiline") {
            (ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32
        } else {
            0
        };
        let read_only = if flag("--read-only") { ES_READONLY as u32 } else { 0 };
        let inactive = flag("--inactive");
        let maximized = if flag("--maximized") { WS_MAXIMIZE } else { WINDOW_STYLE(0) };
        // SAFETY: a plain Win32 window on this thread with its message loop.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = w!("SkyNetFixture");
            let wc = WNDCLASSW {
                style: if report { CS_DBLCLKS } else { WNDCLASS_STYLES(0) },
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                if flag("--topmost") { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) },
                class,
                w!("SkyNet Fixture"),
                WS_POPUP | WS_BORDER | if inactive { WINDOW_STYLE(0) } else { WS_VISIBLE } | maximized,
                120,
                120,
                440,
                200,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            child(hwnd, w!("STATIC"), w!("Name"), 0, 100, [12, 16, 80, 20])?;
            child(
                hwnd,
                w!("EDIT"),
                w!(""),
                (WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32 | multiline | read_only,
                NAME_ID,
                [100, 12, 300, 26],
            )?;
            if !flag("--no-password") {
                child(hwnd, w!("STATIC"), w!("Password"), 0, 101, [12, 56, 80, 20])?;
                let secret: Vec<u16> = SECRET.encode_utf16().chain(Some(0)).collect();
                child(
                    hwnd,
                    w!("EDIT"),
                    PCWSTR(secret.as_ptr()),
                    (WS_BORDER | WS_TABSTOP).0 | (ES_PASSWORD | ES_AUTOHSCROLL) as u32,
                    PASSWORD_ID,
                    [100, 52, 300, 26],
                )?;
            }
            child(
                hwnd,
                w!("BUTTON"),
                w!("Press me"),
                WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
                BUTTON_ID,
                [100, 110, 140, 34],
            )?;
            if flag("--list") {
                let list = child(hwnd, w!("LISTBOX"), w!(""), (WS_BORDER | WS_TABSTOP).0, LIST_ID, [252, 92, 180, 100])?;
                for item in [w!("hello world"), w!("hello there")] {
                    SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(item.as_ptr() as isize)));
                }
                SendMessageW(list, LB_SETCURSEL, Some(WPARAM(0)), None);
            }
            if flag("--group") {
                // Created first, so it sits above the radio buttons in the
                // z-order, as a dialog that lists it first has it.
                child(hwnd, w!("BUTTON"), w!("Choice"), BS_GROUPBOX as u32, GROUP_ID, [252, 92, 180, 100])?;
                child(
                    hwnd,
                    w!("BUTTON"),
                    w!("Option A"),
                    (WS_GROUP | WS_TABSTOP).0 | BS_AUTORADIOBUTTON as u32,
                    RADIO_A_ID,
                    [266, 116, 150, 24],
                )?;
                child(
                    hwnd,
                    w!("BUTTON"),
                    w!("Option B"),
                    BS_AUTORADIOBUTTON as u32,
                    RADIO_B_ID,
                    [266, 150, 150, 24],
                )?;
            }
            let number = |flag: &str| -> Option<i32> {
                std::env::args().skip(1).find_map(|a| a.strip_prefix(flag).and_then(|n| n.parse().ok()))
            };
            if let Some(most) = number("--limit=") {
                SendMessageW(GetDlgItem(Some(hwnd), NAME_ID)?, EM_LIMITTEXT, Some(WPARAM(most as usize)), None);
            }
            for i in 0..number("--controls=").unwrap_or(0).clamp(0, 5000) {
                child(hwnd, w!("STATIC"), w!("x"), 0, 1000 + i, [0, 400, 10, 10])?;
            }
            // From here on (the fields' initial text is no change to report).
            REPORT.store(report, Ordering::Relaxed);
            REPORT_INPUT.store(flag("--report-input"), Ordering::Relaxed);
            CLOSE_ON_TAB.store(flag("--close-on-tab"), Ordering::Relaxed);
            HANG_UIA.store(flag("--hang-uia"), Ordering::Relaxed);
            FOCUS_ON_CHANGE.store(flag("--focus-on-change"), Ordering::Relaxed);
            let front = GetForegroundWindow();
            let shown = if maximized.0 != 0 { SW_SHOWMAXIMIZED } else { SW_SHOW };
            let _ = ShowWindow(hwnd, shown);
            if inactive && GetForegroundWindow() == hwnd && !front.0.is_null() {
                // Shown active, which uses up the right to take the
                // foreground a new process has; given back at once.
                let _ = SetForegroundWindow(front);
            }
            if let Some(id) = number("--focus=") {
                let _ = SetFocus(Some(GetDlgItem(Some(hwnd), id)?));
            }
            SetTimer(Some(hwnd), END, LIFETIME_MS, None);
            if let Some(ms) = number("--clock=") {
                SetTimer(Some(hwnd), TICK, 10, None);
                SetTimer(Some(hwnd), SETTLE, ms.max(0) as u32, None);
            }
            if let Some(ms) = number("--unpainted=") {
                let class = w!("SkyNetFixtureUnpainted");
                RegisterClassW(&WNDCLASSW { lpszClassName: class, ..wc });
                let second = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE,
                    class,
                    w!("SkyNet Fixture"),
                    WS_POPUP | WS_VISIBLE,
                    500,
                    200,
                    200,
                    200,
                    Some(hwnd),
                    None,
                    Some(instance.into()),
                    None,
                )?;
                if ms > 0 {
                    SetTimer(Some(second), SHOW, ms as u32, None);
                }
            }
            println!("ready pid={}", std::process::id());
            let _ = std::io::stdout().flush();
            let dialog_keys = flag("--dialog-keys");
            let mut msg = MSG::default();
            // 0 is WM_QUIT and -1 an error: both end the loop (never spin on -1).
            while skynet_windows::hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0)
                == skynet_windows::hooks::Pumped::Message
            {
                if dialog_keys && IsDialogMessageW(hwnd, &msg).as_bool() {
                    continue; // Tab moved the focus (handled as a dialog does)
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}
