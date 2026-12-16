//! `skynet.exe`: the tray app. Draws what `skynet_app` decides: the tray
//! icon, the popover (ask field, mode switch, task list, Stop), Settings,
//! the one-time disclosure and the confirm pill; starts the brain and the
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
    use skynet_app::{Settings, disclosure, login, mode_of, paths};
    use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

    slint::slint! {
        import { Button, LineEdit, ComboBox, ListView, CheckBox, SpinBox, VerticalBox, HorizontalBox } from "std-widgets.slint";

        export struct Row { title: string, state: string }

        export component Popover inherits Window {
            title: "SkyNet";
            width: 380px;
            min-height: 440px;
            always-on-top: true;
            in property <string> status: "Starting";
            in property <string> message;
            in property <[Row]> tasks;
            in-out property <int> mode-index: 0;
            in-out property <string> app-name;
            callback ask(string);
            callback stop();
            callback mode-changed(int);
            callback app-changed(string);
            callback open-settings();
            VerticalBox {
                HorizontalBox {
                    Text { text: "SkyNet"; font-size: 18px; font-weight: 700; vertical-alignment: center; }
                    Text { text: root.status; horizontal-alignment: right; vertical-alignment: center; color: #6b7280; }
                }
                ask-field := LineEdit {
                    placeholder-text: "Ask SkyNet to do something";
                    accepted(text) => { root.ask(text); self.text = ""; }
                }
                HorizontalBox {
                    ComboBox {
                        model: ["Dry-run", "Background", "Guide"];
                        current-index <=> root.mode-index;
                        selected(v) => { root.mode-changed(self.current-index); }
                    }
                    if root.mode-index == 1: LineEdit {
                        placeholder-text: "App (e.g. Notepad)";
                        text: root.app-name;
                        accepted(t) => { root.app-changed(t); }
                    }
                }
                if root.message != "": Text { text: root.message; wrap: word-wrap; color: #b45309; }
                ListView {
                    min-height: 200px;
                    for t in root.tasks: HorizontalBox {
                        Text { text: t.title; overflow: elide; }
                        Text { text: t.state; color: #6b7280; horizontal-alignment: right; }
                    }
                }
                HorizontalBox {
                    Button { text: "Stop"; clicked => { root.stop(); } }
                    Button { text: "Settings"; clicked => { root.open-settings(); } }
                }
                Text { text: "Esc twice stops everything."; font-size: 11px; color: #6b7280; }
            }
        }

        export component ConfirmPill inherits Window {
            title: "SkyNet asks";
            width: 420px;
            height: 64px;
            always-on-top: true;
            no-frame: true;
            in property <string> summary;
            in property <int> seconds;
            callback cancel();
            callback now();
            callback hover(bool);
            ta := TouchArea {
                changed has-hover => { root.hover(self.has-hover); }
                HorizontalBox {
                    Text { text: root.seconds; font-weight: 700; vertical-alignment: center; }
                    Text { text: root.summary + " in " + root.seconds + " s"; vertical-alignment: center; overflow: elide; }
                    Button { text: "Cancel"; primary: true; clicked => { root.cancel(); } }
                    Button { text: "Now"; clicked => { root.now(); } }
                }
            }
        }

        export component Disclosure inherits Window {
            title: "SkyNet";
            width: 520px;
            in property <string> heading;
            in property <[string]> points;
            callback accept();
            callback quit();
            VerticalBox {
                Text { text: root.heading; font-size: 18px; font-weight: 700; }
                for p in root.points: Text { text: "• " + p; wrap: word-wrap; }
                HorizontalBox {
                    Button { text: "Quit"; clicked => { root.quit(); } }
                    Button { text: "I understand, continue"; primary: true; clicked => { root.accept(); } }
                }
            }
        }

        export component SettingsWindow inherits Window {
            title: "SkyNet Settings";
            width: 460px;
            in-out property <string> provider;
            in-out property <string> decider;
            in-out property <int> countdown: 3;
            in-out property <bool> confirmations: true;
            in-out property <bool> at-login;
            in property <[string]> key-names;
            in property <string> key-status;
            in-out property <int> key-index: 0;
            callback save();
            callback save-key(int, string);
            callback delete-key(int);
            VerticalBox {
                Text { text: "Model"; font-weight: 700; }
                LineEdit { text <=> root.provider; placeholder-text: "vendor:model, e.g. openrouter:google/gemini-3.1-flash-lite"; }
                LineEdit { text <=> root.decider; placeholder-text: "Safety checker, e.g. local"; }
                Text { text: "Keys (stored in Windows Credential Manager)"; font-weight: 700; }
                HorizontalBox {
                    ComboBox { model: root.key-names; current-index <=> root.key-index; }
                    key := LineEdit { input-type: password; placeholder-text: "Paste the key"; }
                }
                HorizontalBox {
                    Button { text: "Save key"; clicked => { root.save-key(root.key-index, key.text); key.text = ""; } }
                    Button { text: "Remove key"; clicked => { root.delete-key(root.key-index); } }
                }
                Text { text: root.key-status; color: #6b7280; }
                Text { text: "Safety"; font-weight: 700; }
                CheckBox { text: "Ask before sending, deleting, paying or entering credentials"; checked <=> root.confirmations; }
                HorizontalBox { Text { text: "Countdown (s)"; vertical-alignment: center; } SpinBox { minimum: 1; maximum: 10; value <=> root.countdown; } }
                CheckBox { text: "Start SkyNet when I sign in"; checked <=> root.at-login; }
                Button { text: "Save"; primary: true; clicked => { root.save(); } }
                Text { text: "Built with Slint (royalty-free license)."; font-size: 10px; color: #9ca3af; }
            }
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
        Ok(Parts { transport, backends, monitor: Some(Box::new(move || monitor.drain())), binding })
    }

    fn icon() -> tray_icon::Icon {
        // A filled circle in SkyNet blue, 32x32, drawn here (no image file).
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for y in 0..32 {
            for x in 0..32 {
                let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
                if dx * dx + dy * dy <= 14.0 * 14.0 {
                    let i = (y * 32 + x) * 4;
                    rgba[i..i + 4].copy_from_slice(&[0x25, 0x63, 0xeb, 0xff]);
                }
            }
        }
        tray_icon::Icon::from_rgba(rgba, 32, 32).expect("a valid icon")
    }

    pub fn run() -> Result<(), String> {
        let tray_only = std::env::args().any(|a| a == "--tray");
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

        // The session thread; its events come back on the UI thread.
        let (cmds, rx) = channel::<Cmd>();
        let weak = popover.as_weak();
        let notify: session::Notify = Arc::new(move |e: Event| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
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
                    Event::Confirm => {}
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
                    let _ = w.show();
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

        // The tray icon: a click shows or hides the popover.
        let _tray = tray_icon::TrayIconBuilder::new()
            .with_icon(icon())
            .with_tooltip("SkyNet")
            .build()
            .map_err(|e| e.to_string())?;
        let timer = slint::Timer::default();
        {
            let (pw, pillw, pill) = (popover.as_weak(), pill_win.as_weak(), pill.clone());
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
                while let Ok(ev) = tray_icon::TrayIconEvent::receiver().try_recv() {
                    if let tray_icon::TrayIconEvent::Click {
                        button_state: tray_icon::MouseButtonState::Up, ..
                    } = ev
                        && let Some(p) = pw.upgrade()
                    {
                        if p.window().is_visible() {
                            let _ = p.hide();
                        } else {
                            let _ = p.show();
                        }
                    }
                }
                if let Some(w) = pillw.upgrade() {
                    match pill.shown() {
                        Some(s) => {
                            w.set_summary(s.summary.into());
                            w.set_seconds(s.remaining_s.ceil() as i32);
                            if !w.window().is_visible() {
                                let _ = w.show();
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

        // The disclosure once, then the brain.
        if disclosure::needed(settings.borrow().disclosure) {
            let d = Disclosure::new().map_err(|e| e.to_string())?;
            d.set_heading(disclosure::TITLE.into());
            let points: Vec<SharedString> = disclosure::POINTS.iter().map(|p| (*p).into()).collect();
            d.set_points(ModelRc::new(VecModel::from(points)));
            let (dw, pw, settings, start, path) = (d.as_weak(), popover.as_weak(), settings.clone(), start.clone(), settings_path.clone());
            d.on_accept(move || {
                let mut s = settings.borrow_mut();
                s.disclosure = disclosure::VERSION;
                let _ = s.save(&path);
                start(s.clone());
                if let Some(d) = dw.upgrade() {
                    let _ = d.hide();
                }
                if let Some(p) = pw.upgrade() {
                    let _ = p.show();
                }
            });
            d.on_quit(|| {
                let _ = slint::quit_event_loop();
            });
            d.show().map_err(|e| e.to_string())?;
        } else {
            start(settings.borrow().clone());
            if !tray_only {
                popover.show().map_err(|e| e.to_string())?;
            }
        }
        slint::run_event_loop_until_quit().map_err(|e| e.to_string())?;
        let _ = cmds.send(Cmd::Quit);
        sup.lock().unwrap_or_else(|e| e.into_inner()).stop();
        Ok(())
    }
}
