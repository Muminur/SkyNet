//! `skynet.exe`: the tray app. Draws what `skynet_app` decides: the tray
//! icon, the popover (ask field, mode switch, task list, Stop), Settings,
//! first-run onboarding and the confirm pill; starts the brain and the
//! session. `--tray` (launch at login) starts with the popover hidden.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("skynet: the tray app runs on Windows; on other systems use skynet-brain and the clients directly.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(e) = app::run() {
        eprintln!("skynet: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use std::rc::Rc;
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use skynet_app::pill::Pill;
    use skynet_app::secrets::{CredentialStore, KEYS, KeyStore};
    use skynet_app::session::{self, Cmd, Event, Parts, Target};
    use skynet_app::supervisor::{BrainConfig, ProcessSpawner, Supervisor, brain_exe};
    use skynet_app::onboarding::{self, Flow, Leave, Step};
    use skynet_app::{Settings, disclosure, login, mode_of, paths};
    use skynet_app::ui::{AgentRow, ConfirmPill, Disclosure, Onboarding, Popover, Row, SettingsWindow, Theme};
    use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

    /// What Windows reports about the screen and the theme.
    mod system {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
        use windows::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
        use windows::core::HSTRING;

        /// Apps in dark mode (Settings > Personalization > Colors).
        pub fn dark() -> bool {
            let mut v = 1u32;
            let mut size = 4u32;
            // SAFETY: reads one DWORD into `v`.
            let e = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                    &HSTRING::from("AppsUseLightTheme"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some((&mut v as *mut u32).cast()),
                    Some(&mut size),
                )
            };
            e.is_ok() && v == 0
        }

        /// The window titled `title` as it is on screen (PrintWindow), RGBA.
        pub fn capture(title: &str) -> Result<(u32, u32, Vec<u8>), String> {
            use windows::Win32::Graphics::Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
                DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
            };
            use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
            use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};
            // SAFETY: plain GDI calls on a window of this process; every
            // handle made here is released before returning.
            unsafe {
                let hwnd = FindWindowW(None, &HSTRING::from(title)).map_err(|e| e.to_string())?;
                let mut r = RECT::default();
                GetWindowRect(hwnd, &mut r).map_err(|e| e.to_string())?;
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                let screen = GetDC(None);
                let mem = CreateCompatibleDC(Some(screen));
                let bmp = CreateCompatibleBitmap(screen, w, h);
                let old = SelectObject(mem, bmp.into());
                let printed = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(2)).as_bool();
                let mut info = BITMAPINFO::default();
                info.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let mut px = vec![0u8; (w * h * 4) as usize];
                SelectObject(mem, old);
                let lines = GetDIBits(mem, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                if !printed || lines == 0 {
                    return Err("the window could not be captured".into());
                }
                for p in px.chunks_exact_mut(4) {
                    p.swap(0, 2); // BGRA to RGBA
                    p[3] = 255;
                }
                Ok((w as u32, h as u32, px))
            }
        }

        /// Bring this app's window titled `title` to the front. Windows
        /// allows it right after a click on our tray icon.
        pub fn to_front(title: &str) {
            use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, SetForegroundWindow};
            // SAFETY: looks a window up by title and activates it if it is ours.
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), &HSTRING::from(title)) {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    if pid == std::process::id() {
                        let _ = SetForegroundWindow(h);
                    }
                }
            }
        }

        /// The primary screen without the taskbar, in physical pixels.
        pub fn work_area() -> (i32, i32, i32, i32) {
            let mut r = RECT::default();
            // SAFETY: fills `r`.
            let ok = unsafe {
                SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut r as *mut RECT).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
            };
            if ok.is_ok() { (r.left, r.top, r.right, r.bottom) } else { (0, 0, 1280, 720) }
        }
    }

    /// The popover above the tray, at the bottom right of the work area.
    fn show_popover(p: &Popover) {
        p.global::<Theme>().set_dark(system::dark());
        let _ = p.show();
        let size = p.window().size();
        let margin = (12.0 * p.window().scale_factor()) as i32;
        let (_, _, right, bottom) = system::work_area();
        p.window().set_position(slint::PhysicalPosition::new(
            right - size.width as i32 - margin,
            bottom - size.height as i32 - margin,
        ));
        system::to_front("SkyNet");
    }

    /// The confirm pill at the bottom centre, above the taskbar.
    fn show_pill(w: &ConfirmPill) {
        w.global::<Theme>().set_dark(system::dark());
        w.window().set_size(slint::LogicalSize::new(460.0, 56.0));
        let _ = w.show();
        w.window().set_size(slint::LogicalSize::new(460.0, 56.0));
        let size = w.window().size();
        let (left, _, right, bottom) = system::work_area();
        let margin = (24.0 * w.window().scale_factor()) as i32;
        w.window().set_position(slint::PhysicalPosition::new(
            left + (right - left - size.width as i32) / 2,
            bottom - size.height as i32 - margin,
        ));
    }

    /// Onboarding as `f` stands.
    fn sync_onboarding(w: &Onboarding, f: &Flow, keys: &dyn KeyStore, s: &Settings) {
        let model = |v: Vec<SharedString>| ModelRc::new(VecModel::from(v));
        w.set_points(model(disclosure::POINTS.iter().map(|p| (*p).into()).collect()));
        w.set_providers(model(onboarding::PROVIDERS.iter().map(|p| p.label.into()).collect()));
        w.set_voices(model(onboarding::VOICES.iter().map(|v| (*v).into()).collect()));
        w.set_talk_keys(model(onboarding::TALK_KEYS.iter().map(|k| (*k).into()).collect()));
        w.set_steps(Step::ALL.len() as i32);
        w.set_step(f.step.index() as i32);
        w.set_heading(f.step.title().into());
        w.set_subtitle(f.step.subtitle().into());
        w.set_primary_text(f.step.primary().into());
        w.set_can_back(f.can_go_back());
        w.set_provider_index(f.provider_index());
        w.set_needs_key(f.chosen().env.is_some());
        w.set_demo_chosen(f.demo_chosen());
        let agents: Vec<AgentRow> = f
            .agent_cards()
            .into_iter()
            .map(|c| AgentRow {
                name: c.name.into(),
                line: c.line.into(),
                button: c.button.into(),
                selected: c.selected,
            })
            .collect();
        w.set_agents(ModelRc::new(VecModel::from(agents)));
        w.set_agents_note(f.agents_note().into());
        sync_trial(w, f);
        w.set_can_skip(f.can_skip_key());
        w.set_key_note(f.key_note(keys).into());
        w.set_voice_index(f.voice as i32);
        w.set_at_login(f.at_login);
        w.set_leave_note(
            if disclosure::needed(s.disclosure) {
                "Nothing has been shared. SkyNet quits, and setup comes back next time."
            } else if s.onboarding < onboarding::VERSION {
                "SkyNet starts with what you chose so far. Setup comes back next time."
            } else {
                "Your settings stay as they were."
            }
            .into(),
        );
    }

    /// Onboarding's Try it as it stands: the line and the planned steps.
    fn sync_trial(w: &Onboarding, f: &Flow) {
        w.set_trying(f.trial.running());
        w.set_try_line(f.trial.line().into());
        let planned: Vec<SharedString> = f.trial.planned.iter().take(8).map(|l| l.as_str().into()).collect();
        w.set_planned(ModelRc::new(VecModel::from(planned)));
    }

    thread_local! {
        /// Onboarding's Try it follows the session's events too (UI thread only).
        static TRY_EVENTS: std::cell::RefCell<Option<Box<dyn Fn(&Event)>>> = const { std::cell::RefCell::new(None) };
    }

    fn to_try(e: &Event) {
        TRY_EVENTS.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f(e);
            }
        });
    }

    /// What the last detection found, for the UI thread to pick up.
    type AgentsFound = Arc<Mutex<Option<Vec<(skynet_app::accounts::Cli, skynet_app::accounts::Account)>>>>;

    /// Ask the agent CLIs whether they are signed in, off the UI thread; the
    /// window shows "Looking..." meanwhile and is never held up. A missing
    /// CLI is simply not found.
    fn detect_agents(w: &Onboarding, found: &AgentsFound) {
        use skynet_app::accounts;
        let (weak, found) = (w.as_weak(), found.clone());
        let _ = std::thread::Builder::new().name("skynet-accounts".into()).spawn(move || {
            let r = accounts::detect(Arc::new(accounts::System::new()), accounts::TIMEOUT, accounts::GRACE);
            *found.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            let _ = weak.upgrade_in_event_loop(|w| w.invoke_agents_ready());
        });
    }

    /// Save a window as a PNG (`--shots`).
    fn snapshot(w: &slint::Window, path: &std::path::Path) -> Result<(), String> {
        let buf = w.take_snapshot().map_err(|e| e.to_string())?;
        let png = skynet_app::png::encode_rgba(buf.width(), buf.height(), buf.as_bytes());
        std::fs::write(path, png).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// `--shots DIR`: every window with sample content, light then dark,
    /// saved as PNGs; then quit. Nothing is started or sent.
    fn shots(dir: std::path::PathBuf) -> Result<(), String> {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let popover = Popover::new().map_err(|e| e.to_string())?;
        popover.set_status("Waiting for you".into());
        popover.set_mode_index(1);
        popover.set_app_name("Notepad".into());
        let rows = vec![
            Row { title: "Search for Jev in the directory".into(), state: "active".into() },
            Row { title: "Open the Downloads folder".into(), state: "done".into() },
            Row { title: "Rename the report to Q4 final".into(), state: "stopped".into() },
        ];
        popover.set_tasks(ModelRc::new(VecModel::from(rows)));
        let pill = ConfirmPill::new().map_err(|e| e.to_string())?;
        pill.set_summary("Press Send in Mail".into());
        pill.set_seconds(3);
        pill.set_fraction(0.62);
        pill.window().set_size(slint::LogicalSize::new(460.0, 56.0));
        let settings = SettingsWindow::new().map_err(|e| e.to_string())?;
        let names: Vec<SharedString> = KEYS.iter().map(|(l, _)| (*l).into()).collect();
        settings.set_key_names(ModelRc::new(VecModel::from(names)));
        settings.set_provider("anthropic:claude-sonnet-5-5".into());
        settings.set_decider("local".into());
        settings.set_key_status("Saved: Anthropic".into());
        settings.set_key_index(2);
        let disclosure_w = Disclosure::new().map_err(|e| e.to_string())?;
        disclosure_w.set_heading(disclosure::TITLE.into());
        let points: Vec<SharedString> = disclosure::POINTS.iter().map(|p| (*p).into()).collect();
        disclosure_w.set_points(ModelRc::new(VecModel::from(points)));
        let onboard = Onboarding::new().map_err(|e| e.to_string())?;

        type Step = Box<dyn Fn() -> Result<(), String>>;
        let mut steps: Vec<Step> = vec![];
        for (dark, theme) in [(false, "light"), (true, "dark")] {
            macro_rules! shot {
                ($w:expr, $name:expr) => {{
                    let (w, path) = ($w.as_weak(), dir.join(format!("{}-{theme}.png", $name)));
                    let w2 = w.clone();
                    steps.push(Box::new(move || {
                        let w = w2.upgrade().ok_or("gone")?;
                        w.global::<Theme>().set_dark(dark);
                        w.show().map_err(|e| e.to_string())
                    }));
                    steps.push(Box::new(move || {
                        let w = w.upgrade().ok_or("gone")?;
                        snapshot(w.window(), &path)?;
                        w.hide().map_err(|e| e.to_string())
                    }));
                }};
            }
            shot!(popover, "popover");
            {
                let (w, path) = (pill.as_weak(), dir.join(format!("confirm-pill-{theme}.png")));
                let w2 = w.clone();
                steps.push(Box::new(move || {
                    let w = w2.upgrade().ok_or("gone")?;
                    show_pill(&w);
                    w.global::<Theme>().set_dark(dark);
                    Ok(())
                }));
                steps.push(Box::new(move || {
                    let (pw, ph, px) = system::capture("SkyNet asks")?;
                    std::fs::write(&path, skynet_app::png::encode_rgba(pw, ph, &px)).map_err(|e| e.to_string())?;
                    w.upgrade().ok_or("gone")?.hide().map_err(|e| e.to_string())
                }));
            }
            shot!(settings, "settings");
            shot!(disclosure_w, "disclosure");
            for step in onboarding::Step::ALL {
                let (w, path) = (onboard.as_weak(), dir.join(format!("onboarding-{}-{theme}.png", step.index() + 1)));
                let w2 = w.clone();
                steps.push(Box::new(move || {
                    let w = w2.upgrade().ok_or("gone")?;
                    let s = Settings::default();
                    let mut f = Flow { step, ..Flow::new(&s) };
                    {
                        use skynet_app::accounts::{Account, Cli};
                        f.agents = Some(vec![(Cli::Codex, Account::SignedIn), (Cli::Claude, Account::SignedIn)]);
                        f.trial.state = onboarding::TrialState::Done;
                        f.trial.planned = vec!["move 960 1050".into(), "click 960 1050".into()];
                    }
                    sync_onboarding(&w, &f, &skynet_app::secrets::MemoryStore::default(), &s);
                    w.global::<Theme>().set_dark(dark);
                    w.show().map_err(|e| e.to_string())
                }));
                steps.push(Box::new(move || {
                    let w = w.upgrade().ok_or("gone")?;
                    snapshot(w.window(), &path)?;
                    w.hide().map_err(|e| e.to_string())
                }));
            }
        }
        // The overlay's drawings, offscreen over a neutral backdrop.
        {
            use skynet_client_core::draw::{Scene, parse};
            let mut scene = Scene::default();
            for line in [
                "box 60 60 260 44 \"Search field\" color=orange",
                "step 1 90 82",
                "arrow 520 220 340 90 \"Click Search\"",
                "circle 420 300 34 color=blue",
                "label 470 290 \"This one\" color=blue",
                "marker 80 200 60 0 60 0 60 0",
                "card 80 260 \"Type the name, then press Enter.\nSkyNet waits for you.\" color=green",
            ] {
                let el = |_| None;
                if let Some(Ok(l)) = parse(line, &el) {
                    let _ = scene.apply(l, 0.0);
                }
            }
            let px = skynet_windows::win::overlay::render_rgba(&scene, 3.0, 0, 0, 640, 380)?;
            std::fs::write(dir.join("overlay-drawings.png"), skynet_app::png::encode_rgba(640, 380, &px))
                .map_err(|e| e.to_string())?;
        }
        let steps = Rc::new(std::cell::RefCell::new(steps.into_iter()));
        let failed: Rc<std::cell::RefCell<Option<String>>> = Rc::default();
        let timer = slint::Timer::default();
        {
            let (steps, failed) = (steps.clone(), failed.clone());
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
                match steps.borrow_mut().next() {
                    Some(step) => {
                        if let Err(e) = step() {
                            *failed.borrow_mut() = Some(e);
                            let _ = slint::quit_event_loop();
                        }
                    }
                    None => {
                        let _ = slint::quit_event_loop();
                    }
                }
            });
        }
        slint::run_event_loop_until_quit().map_err(|e| e.to_string())?;
        match failed.borrow_mut().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    const MODES: [&str; 3] = ["dry-run", "background", "guide"];

    /// The brain for the current settings and keys, then a session on it.
    fn reconnect(sup: &Arc<Mutex<Supervisor>>, keys: &Arc<dyn KeyStore>, s: &Settings, cmds: &Sender<Cmd>) -> Result<(), String> {
        let env = skynet_app::brain_env(s, keys.as_ref())?;
        let cfg = BrainConfig { exe: brain_exe(), env, log: paths::logs_dir().join("brain.log") };
        let port = sup.lock().unwrap_or_else(|e| e.into_inner()).ensure(&cfg)?;
        let target = Target {
            url: format!("ws://127.0.0.1:{port}/v1/session"),
            mode: mode_of(&s.mode),
            app: (s.mode == "background" && !s.app.trim().is_empty()).then(|| s.app.trim().to_string()),
            countdown_s: s.countdown_s as f64,
        };
        cmds.send(Cmd::Connect(target)).map_err(|_| "the session has ended".to_string())
    }

    /// Real connections: WebSocket to the brain, the Windows backends, the
    /// Esc-twice monitor, and the Private-mode app when one is set.
    fn connect(t: &Target) -> Result<Parts<skynet_client_core::transport::WsTransport>, String> {
        use skynet_windows::win;
        win::init()?;
        let binding = t.app.as_deref().map(win::find_target).transpose()?;
        let backends = win::backends(binding, t.mode == skynet_client_core::protocol::Mode::Background)?;
        let monitor = win::monitor::Monitor::start()?;
        let transport = skynet_client_core::transport::WsTransport::connect(&t.url, Duration::from_secs(5))?;
        // The overlay is a nicety: without it the session runs, just without drawings.
        let overlay = win::overlay::WinOverlay::start()
            .ok()
            .map(|o| Box::new(o) as Box<dyn skynet_client_core::draw::Overlay>);
        Ok(Parts { transport, backends, monitor: Some(Box::new(move || monitor.drain())), binding, overlay })
    }

    fn icon() -> tray_icon::Icon {
        tray_icon::Icon::from_rgba(skynet_app::icon::drop_rgba(32), 32, 32).expect("a valid icon")
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--overlay-demo") {
            // The live overlay for five seconds: sample drawings and the companion.
            use skynet_client_core::draw::{Companion, Overlay, Scene, parse};
            let mut o = skynet_windows::win::overlay::WinOverlay::start()?;
            let mut scene = Scene::default();
            for line in ["box 200 200 300 50 \"SkyNet overlay demo\"", "arrow 700 450 520 230", "step 1 230 225"] {
                if let Some(Ok(l)) = parse(line, &|_| None) {
                    let _ = scene.apply(l, 0.0);
                }
            }
            o.update(&scene, 0.0, Companion::Working, None);
            std::thread::sleep(Duration::from_millis(1500));
            o.update(&scene, 1.5, Companion::Waiting, Some((520.0, 230.0)));
            std::thread::sleep(Duration::from_millis(3500));
            return Ok(());
        }
        if let Some(i) = args.iter().position(|a| a == "--shots") {
            let dir = args.get(i + 1).cloned().unwrap_or_else(|| "shots".into());
            return shots(dir.into());
        }
        let tray_only = args.iter().any(|a| a == "--tray");
        let settings_path = paths::settings_file();
        let settings = Rc::new(std::cell::RefCell::new(Settings::load(&settings_path)?));
        let keys: Arc<dyn KeyStore> = Arc::new(CredentialStore);
        let pill = Pill::default();

        let popover = Popover::new().map_err(|e| e.to_string())?;
        let pill_win = ConfirmPill::new().map_err(|e| e.to_string())?;
        let settings_win = SettingsWindow::new().map_err(|e| e.to_string())?;
        let tasks_model = Rc::new(VecModel::<Row>::default());
        popover.set_tasks(ModelRc::from(tasks_model.clone()));
        popover.set_mode_index(MODES.iter().position(|m| *m == settings.borrow().mode).unwrap_or(0) as i32);
        popover.set_app_name(settings.borrow().app.clone().into());
        {
            let pw = popover.as_weak();
            popover.on_hide_me(move || {
                if let Some(p) = pw.upgrade() {
                    let _ = p.hide();
                }
            });
        }

        // The session thread; its events come back on the UI thread.
        let (cmds, rx) = channel::<Cmd>();
        let weak = popover.as_weak();
        let notify: session::Notify = Arc::new(move |e: Event| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                to_try(&e);
                let Some(p) = weak.upgrade() else { return };
                match e {
                    Event::Connected { .. } => {
                        p.set_status("Ready".into());
                        p.set_message("".into());
                    }
                    Event::Disconnected(m) => {
                        p.set_status("Offline".into());
                        p.set_message(m.into());
                    }
                    Event::Label(l) => p.set_status(l.into()),
                    Event::Said(s) | Event::Error(s) => p.set_message(s.into()),
                    Event::Tasks(rows) => {
                        let rows: Vec<Row> =
                            rows.into_iter().map(|r| Row { title: r.title.into(), state: r.state.into() }).collect();
                        p.set_tasks(ModelRc::new(VecModel::from(rows)));
                    }
                    Event::Confirm | Event::Planned(_) => {}
                }
            });
        });
        let session_pill = pill.clone();
        std::thread::Builder::new()
            .name("skynet-session".into())
            .spawn(move || session::run(rx, notify, session_pill, connect))
            .map_err(|e| e.to_string())?;
        let sup = Arc::new(Mutex::new(Supervisor::new(Box::new(ProcessSpawner))));

        // Start (or restart) the brain off the UI thread: it can take seconds.
        let start = {
            let (sup, keys, cmds, weak) = (sup.clone(), keys.clone(), cmds.clone(), popover.as_weak());
            Rc::new(move |s: Settings| {
                let (sup, keys, cmds, weak) = (sup.clone(), keys.clone(), cmds.clone(), weak.clone());
                if let Some(problem) = s.mode_problem()
                    && let Some(p) = weak.upgrade()
                {
                    p.set_message(problem.into());
                    return;
                }
                std::thread::spawn(move || {
                    if let Err(e) = reconnect(&sup, &keys, &s, &cmds) {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(p) = weak.upgrade() {
                                p.set_status("Offline".into());
                                p.set_message(e.into());
                            }
                        });
                    }
                });
            })
        };

        {
            let cmds = cmds.clone();
            popover.on_ask(move |text| {
                if !text.trim().is_empty() {
                    let _ = cmds.send(Cmd::Ask(text.to_string()));
                }
            });
        }
        {
            let (cmds, pill) = (cmds.clone(), pill.clone());
            popover.on_stop(move || {
                pill.dismiss(); // a waiting confirmation is a no
                let _ = cmds.send(Cmd::Stop);
            });
        }
        {
            let (settings, start, path) = (settings.clone(), start.clone(), settings_path.clone());
            popover.on_mode_changed(move |i| {
                let mut s = settings.borrow_mut();
                s.mode = MODES.get(i as usize).copied().unwrap_or("dry-run").to_string();
                let _ = s.save(&path);
                start(s.clone());
            });
        }
        {
            let (settings, start, path) = (settings.clone(), start.clone(), settings_path.clone());
            popover.on_app_changed(move |name| {
                let mut s = settings.borrow_mut();
                s.app = name.trim().to_string();
                let _ = s.save(&path);
                start(s.clone());
            });
        }

        // Settings.
        let key_names: Vec<SharedString> = KEYS.iter().map(|(label, _)| (*label).into()).collect();
        settings_win.set_key_names(ModelRc::new(VecModel::from(key_names)));
        let fill_settings = {
            let (w, settings, keys) = (settings_win.as_weak(), settings.clone(), keys.clone());
            move || {
                let Some(w) = w.upgrade() else { return };
                let s = settings.borrow();
                w.set_provider(s.provider.clone().into());
                w.set_decider(s.decider.clone().into());
                w.set_countdown(s.countdown_s as i32);
                w.set_confirmations(s.confirmations);
                w.set_at_login(s.launch_at_login);
                let saved: Vec<&str> =
                    KEYS.iter().filter(|(_, env)| keys.get(env).ok().flatten().is_some()).map(|(l, _)| *l).collect();
                w.set_key_status(if saved.is_empty() { "No keys saved.".into() } else { format!("Saved: {}", saved.join(", ")).into() });
            }
        };
        {
            let (sw, fill) = (settings_win.as_weak(), fill_settings.clone());
            popover.on_open_settings(move || {
                fill();
                if let Some(w) = sw.upgrade() {
                    w.global::<Theme>().set_dark(system::dark());
                    let _ = w.show();
                    system::to_front("SkyNet Settings");
                }
            });
        }
        {
            let (sw, settings, start, path) = (settings_win.as_weak(), settings.clone(), start.clone(), settings_path.clone());
            settings_win.on_save(move || {
                let Some(w) = sw.upgrade() else { return };
                let mut s = settings.borrow_mut();
                s.provider = w.get_provider().trim().to_string();
                s.decider = w.get_decider().trim().to_string();
                s.countdown_s = w.get_countdown().clamp(1, 10) as u32;
                s.confirmations = w.get_confirmations();
                s.launch_at_login = w.get_at_login();
                *s = s.clone().clamped();
                let exe = std::env::current_exe().unwrap_or_default();
                let note = match (s.save(&path), login::apply(&login::Registry, s.launch_at_login, &exe)) {
                    (Err(e), _) | (_, Err(e)) => e,
                    _ => "Saved. The brain restarts with the new settings.".into(),
                };
                w.set_key_status(note.into());
                start(s.clone());
            });
        }
        {
            let (keys, settings, start, fill) = (keys.clone(), settings.clone(), start.clone(), fill_settings.clone());
            let sw = settings_win.as_weak();
            settings_win.on_save_key(move |i, value| {
                let Some((_, env)) = KEYS.get(i as usize) else { return };
                match keys.set(env, &value) {
                    Ok(()) => {
                        fill();
                        start(settings.borrow().clone()); // a new key restarts the brain
                    }
                    Err(e) => {
                        if let Some(w) = sw.upgrade() {
                            w.set_key_status(e.into());
                        }
                    }
                }
            });
        }
        {
            let (keys, settings, start, fill) = (keys.clone(), settings.clone(), start.clone(), fill_settings.clone());
            settings_win.on_delete_key(move |i| {
                if let Some((_, env)) = KEYS.get(i as usize)
                    && keys.delete(env).is_ok()
                {
                    fill();
                    start(settings.borrow().clone());
                }
            });
        }

        // The confirm pill follows the shared state.
        {
            let p = pill.clone();
            pill_win.on_cancel(move || {
                if let Some(s) = p.shown() {
                    p.answer(s.id, false);
                }
            });
            let p = pill.clone();
            pill_win.on_now(move || {
                if let Some(s) = p.shown() {
                    p.answer(s.id, true);
                }
            });
            let p = pill.clone();
            pill_win.on_hover(move |inside| p.hover(inside));
        }

        // The tray icon: a left click shows or hides the popover, a right
        // click opens the menu. Both arrive on the tray's own window; the
        // handlers pass them to the UI thread, which wakes for them.
        use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
        const MODE_LABELS: [&str; 3] = ["Dry-run", "Background", "Guide"];
        let mode_items: Vec<CheckMenuItem> = MODE_LABELS
            .iter()
            .enumerate()
            .map(|(i, l)| CheckMenuItem::with_id(format!("mode:{i}"), l, true, popover.get_mode_index() == i as i32, None))
            .collect();
        let mode_menu = Submenu::with_id_and_items("mode", "Mode", true, &[&mode_items[0], &mode_items[1], &mode_items[2]])
            .map_err(|e| e.to_string())?;
        let menu = Menu::with_items(&[
            &MenuItem::with_id("open", "Open SkyNet", true, None),
            &MenuItem::with_id("settings", "Settings…", true, None),
            &PredefinedMenuItem::separator(),
            &mode_menu,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Quit SkyNet", true, None),
        ])
        .map_err(|e| e.to_string())?;
        let (tray_tx, tray_rx) = channel::<String>();
        {
            let tx = Mutex::new(tray_tx.clone());
            tray_icon::TrayIconEvent::set_event_handler(Some(move |ev: tray_icon::TrayIconEvent| {
                if let tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } = ev
                {
                    let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send("toggle".into());
                    let _ = slint::invoke_from_event_loop(|| {});
                }
            }));
            let tx = Mutex::new(tray_tx);
            MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
                let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(ev.id.0);
                let _ = slint::invoke_from_event_loop(|| {});
            })));
        }
        let _tray = tray_icon::TrayIconBuilder::new()
            .with_icon(icon())
            .with_tooltip("SkyNet")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| e.to_string())?;
        let timer = slint::Timer::default();
        {
            let (pw, pillw, pill) = (popover.as_weak(), pill_win.as_weak(), pill.clone());
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
                while let Ok(id) = tray_rx.try_recv() {
                    let Some(p) = pw.upgrade() else { continue };
                    match id.as_str() {
                        "toggle" if p.window().is_visible() => {
                            let _ = p.hide();
                        }
                        "toggle" | "open" => show_popover(&p),
                        "settings" => p.invoke_open_settings(),
                        "quit" => {
                            let _ = slint::quit_event_loop();
                        }
                        m => {
                            if let Some(i) = m.strip_prefix("mode:").and_then(|i| i.parse::<i32>().ok()) {
                                p.set_mode_index(i);
                                p.invoke_mode_changed(i);
                            }
                        }
                    }
                }
                if let Some(p) = pw.upgrade() {
                    for (i, item) in mode_items.iter().enumerate() {
                        item.set_checked(p.get_mode_index() == i as i32);
                    }
                }
                if let Some(w) = pillw.upgrade() {
                    match pill.shown() {
                        Some(s) => {
                            w.set_summary(s.summary.into());
                            w.set_seconds(s.remaining_s.ceil() as i32);
                            w.set_fraction((s.remaining_s / s.total_s.max(0.001)) as f32);
                            if !w.window().is_visible() {
                                show_pill(&w);
                            }
                        }
                        None if w.window().is_visible() => {
                            let _ = w.hide();
                        }
                        None => {}
                    }
                }
            });
        }

        // Onboarding (with the disclosure) on a first run or a newer
        // version, and from Settings > Run setup again; then the brain.
        let onboard = Onboarding::new().map_err(|e| e.to_string())?;
        let flow = Rc::new(std::cell::RefCell::new(Flow::new(&settings.borrow())));
        let agents_found: AgentsFound = Arc::default();
        let open_onboarding = {
            let (w, flow, settings, keys) = (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone());
            let found = agents_found.clone();
            Rc::new(move || {
                let Some(w) = w.upgrade() else { return };
                let s = settings.borrow();
                *flow.borrow_mut() = Flow::new(&s);
                w.set_key_value("".into());
                w.set_error("".into());
                w.set_confirm_leave(false);
                detect_agents(&w, &found);
                sync_onboarding(&w, &flow.borrow(), keys.as_ref(), &s);
                w.global::<Theme>().set_dark(system::dark());
                let _ = w.show();
                system::to_front("Set up SkyNet");
            })
        };
        // The UI's choices into the flow, before any move.
        fn read_back(w: &Onboarding, f: &mut Flow) {
            f.voice = w.get_voice_index().clamp(0, 1) as usize;
            f.at_login = w.get_at_login();
        }
        {
            let (w, flow, settings, keys, start, path) =
                (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone(), start.clone(), settings_path.clone());
            let pw = popover.as_weak();
            onboard.on_next(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                let mut s = settings.borrow_mut();
                read_back(&w, &mut f);
                w.set_error("".into());
                if f.step == Step::Finish {
                    let exe = std::env::current_exe().unwrap_or_default();
                    let done = f.finish(&mut s, &path, keys.as_ref(), &login::Registry, &exe);
                    let _ = w.hide();
                    start(s.clone());
                    if let Some(p) = pw.upgrade() {
                        if let Err(e) = done {
                            p.set_message(e.into());
                        }
                        show_popover(&p);
                    }
                    return;
                }
                f.key = w.get_key_value().to_string();
                match f.next(&mut s, keys.as_ref()) {
                    Ok(()) => {
                        w.set_key_value("".into());
                        if let Err(e) = s.save(&path) {
                            w.set_error(e.into());
                        }
                    }
                    Err(e) => {
                        f.key.clear();
                        w.set_error(e.into());
                    }
                }
                sync_onboarding(&w, &f, keys.as_ref(), &s);
            });
        }
        {
            let (w, flow, settings, keys) = (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone());
            onboard.on_back(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                read_back(&w, &mut f);
                f.back();
                w.set_error("".into());
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow());
            });
        }
        {
            let (w, flow, settings, keys) = (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone());
            onboard.on_skip_key(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                f.skip_key();
                w.set_key_value("".into());
                w.set_error("".into());
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow());
            });
        }
        {
            let (w, flow, settings, keys) = (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone());
            onboard.on_provider_picked(move |i| {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                f.pick_provider(i.max(0) as usize);
                w.set_key_value("".into());
                w.set_error("".into());
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow());
            });
        }
        {
            let (w, flow, settings, start) = (onboard.as_weak(), flow.clone(), settings.clone(), start.clone());
            let pw = popover.as_weak();
            onboard.on_leave(move || {
                let Some(w) = w.upgrade() else { return };
                w.set_key_value("".into());
                let s = settings.borrow().clone();
                match flow.borrow_mut().leave(&s) {
                    Leave::Quit => {
                        let _ = slint::quit_event_loop();
                    }
                    Leave::Close => {
                        let _ = w.hide();
                        start(s); // a no-op when the brain already runs these settings
                        if let Some(p) = pw.upgrade() {
                            show_popover(&p);
                        }
                    }
                }
            });
        }
        {
            let (w, flow, settings, keys, found) =
                (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone(), agents_found.clone());
            onboard.on_agents_ready(move || {
                let Some(w) = w.upgrade() else { return };
                let Some(r) = found.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
                let mut f = flow.borrow_mut();
                f.agents = Some(r);
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow());
            });
        }
        {
            let (w, flow, settings, keys, found) =
                (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone(), agents_found.clone());
            onboard.on_check_agents(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                f.agents = None;
                detect_agents(&w, &found);
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow());
            });
        }
        {
            let (w, flow, settings, keys) = (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone());
            onboard.on_use_agent(move |i| {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                if let Some(card) = f.agent_cards().get(i.max(0) as usize) {
                    f.use_agent(card.cli);
                }
                w.set_key_value("".into());
                w.set_error("".into());
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow());
            });
        }
        {
            let (w, flow, settings, keys) = (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone());
            onboard.on_use_demo(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                f.use_demo();
                w.set_key_value("".into());
                w.set_error("".into());
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow());
            });
        }
        // Try it: save the choices, then one dry-run task through the session
        // (nothing is clicked); its events come back through TRY_EVENTS, and
        // when it ends the session returns to the mode the user picked.
        {
            let (w, flow, settings, keys, path) =
                (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone(), settings_path.clone());
            let (sup, cmds) = (sup.clone(), cmds.clone());
            onboard.on_try_it(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                if f.trial.running() {
                    return;
                }
                read_back(&w, &mut f);
                w.set_error("".into());
                let mut s = settings.borrow_mut();
                let exe = std::env::current_exe().unwrap_or_default();
                if let Err(e) = f.finish(&mut s, &path, keys.as_ref(), &login::Registry, &exe) {
                    w.set_error(e.into());
                }
                if f.trial.start(&s, keys.as_ref()) {
                    let mut dry = s.clone();
                    dry.mode = "dry-run".into();
                    let (sup, keys, cmds) = (sup.clone(), keys.clone(), cmds.clone());
                    std::thread::spawn(move || {
                        let sent = reconnect(&sup, &keys, &dry, &cmds).and_then(|_| {
                            let ask = Cmd::Ask(onboarding::TRY_TEXT.into());
                            cmds.send(ask).map_err(|_| "the session has ended".to_string())
                        });
                        if let Err(e) = sent {
                            let _ = slint::invoke_from_event_loop(move || to_try(&Event::Error(e)));
                        }
                    });
                }
                sync_trial(&w, &f);
            });
        }
        {
            let (w, flow, settings, start) = (onboard.as_weak(), flow.clone(), settings.clone(), start.clone());
            TRY_EVENTS.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |e: &Event| {
                    let Some(w) = w.upgrade() else { return };
                    let Ok(mut f) = flow.try_borrow_mut() else { return };
                    if f.trial.on_event(e)
                        && let Ok(s) = settings.try_borrow()
                    {
                        start(s.clone()); // back to the mode the user picked
                    }
                    sync_trial(&w, &f);
                }));
            });
        }
        {
            let w = onboard.as_weak();
            onboard.window().on_close_requested(move || {
                if let Some(w) = w.upgrade() {
                    w.set_confirm_leave(true);
                }
                slint::CloseRequestResponse::KeepWindowShown
            });
        }
        {
            let (sw, open) = (settings_win.as_weak(), open_onboarding.clone());
            settings_win.on_run_setup(move || {
                if let Some(w) = sw.upgrade() {
                    let _ = w.hide();
                }
                open();
            });
        }
        if onboarding::needed(&settings.borrow()) {
            open_onboarding();
        } else {
            start(settings.borrow().clone());
            if !tray_only {
                show_popover(&popover);
            }
        }
        slint::run_event_loop_until_quit().map_err(|e| e.to_string())?;
        let _ = cmds.send(Cmd::Quit);
        sup.lock().unwrap_or_else(|e| e.into_inner()).stop();
        Ok(())
    }
}
