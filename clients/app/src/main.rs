//! `skynet.exe`: the tray app. Draws what `skynet_app` decides: the tray
//! icon, the popover (ask field, mode switch, task list, Stop), Settings,
//! first-run onboarding, Drive's consent and the confirm pill; starts the
//! brain and the session. `--tray` (launch at login) starts with the popover
//! hidden; `--remove-login-item` (the uninstaller) removes the login item
//! and exits.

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
    use skynet_app::providers::{self, Statuses};
    use skynet_app::secrets::{CredentialStore, KEYS, KeyStore};
    use skynet_app::session::{self, Cmd, ConnectError, Event, Parts, Target, TargetCheck};
    use skynet_client_core::privacy::TargetBinding;
    use skynet_app::supervisor::{BrainConfig, ProcessSpawner, Supervisor, brain_exe};
    use skynet_app::onboarding::{self, Flow, Leave, Step};
    use skynet_app::settings::{MODES, THEMES};
    use skynet_app::{Settings, disclosure, drive, live, login, paths, speech_model, voice};
    use skynet_app::ui::{
        AgentRow, ConfirmPill, Disclosure, DriveConsent, KeyRowData, LiveTurn, Onboarding, Popover, Row, SettingsWindow,
        Theme,
    };
    use skynet_app::tray::Toggle;
    use skynet_app::{history, journal::Journal, memory::MemoryStore, notes, panels};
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
            use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
            if let Some(h) = ours(title) {
                // SAFETY: activates our own window.
                unsafe {
                    let _ = SetForegroundWindow(h);
                }
            }
        }

        /// Put `text` on the clipboard as Unicode text.
        pub fn copy(text: &str) -> Result<(), String> {
            use windows::Win32::Foundation::{GlobalFree, HANDLE};
            use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
            use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
            const CF_UNICODETEXT: u32 = 13;
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: the buffer is sized for `wide` and written while locked;
            // once SetClipboardData succeeds the clipboard owns it, otherwise
            // it is freed here. The clipboard is always closed again.
            unsafe {
                OpenClipboard(None).map_err(|e| e.to_string())?;
                let put = (|| -> Result<(), String> {
                    EmptyClipboard().map_err(|e| e.to_string())?;
                    let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(|e| e.to_string())?;
                    let dst = GlobalLock(mem) as *mut u16;
                    if dst.is_null() {
                        let _ = GlobalFree(Some(mem));
                        return Err("the clipboard memory could not be locked".into());
                    }
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                    let _ = GlobalUnlock(mem);
                    if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))) {
                        let _ = GlobalFree(Some(mem));
                        return Err(e.to_string());
                    }
                    Ok(())
                })();
                let _ = CloseClipboard();
                put
            }
        }

        /// This app's window titled `title`, if there is one. FindWindowW
        /// alone gives the first window of any program with that title (an
        /// Explorer window on a folder named SkyNet would hide the popover),
        /// so every window with the title is looked at until one is ours.
        fn ours(title: &str) -> Option<windows::Win32::Foundation::HWND> {
            use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
            let name = HSTRING::from(title);
            let mut after = None;
            // SAFETY: looks top-level windows up by title and reads their process ids.
            unsafe {
                for _ in 0..64 {
                    let h = FindWindowExW(None, after, windows::core::PCWSTR::null(), &name).ok()?;
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    if pid == std::process::id() {
                        return Some(h);
                    }
                    after = Some(h);
                }
            }
            None
        }

        /// Whether Windows shows this app's window `title` (None: not found).
        pub fn on_screen(title: &str) -> Option<bool> {
            use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
            // SAFETY: reads a flag of our own window.
            ours(title).map(|h| unsafe { IsWindowVisible(h).as_bool() })
        }

        /// Show (and bring forward) or hide this app's window `title` with
        /// Windows itself, when the toolkit's own call did not.
        pub fn set_shown(title: &str, shown: bool) {
            use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow};
            if let Some(h) = ours(title) {
                // SAFETY: shows or hides our own window.
                unsafe {
                    let _ = ShowWindow(h, if shown { SW_SHOW } else { SW_HIDE });
                    if shown {
                        let _ = SetForegroundWindow(h);
                    }
                }
            }
        }

        /// The title bar of this app's window `title` dark or light, to
        /// match the theme, both ways (Windows 10 1809 and later; a no-op
        /// before). Windows 10 keeps drawing an open window's title bar in
        /// its old colours until the frame is activated again, so it is
        /// told the window's activation anew right after.
        /// The large icon (Alt+Tab, the taskbar at large sizes) from the
        /// program's own icon resource: the toolkit sets only the small one.
        fn big_icon(h: windows::Win32::Foundation::HWND) {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, ICON_BIG, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON, SendMessageW, WM_SETICON,
            };
            // SAFETY: loads icon resource 1 of this exe (None = this module)
            // and hands it to our own window; shared icons are never freed.
            unsafe {
                let size = GetSystemMetrics(SM_CXICON);
                let id = windows::core::PCWSTR(skynet_app::icon::RESOURCE_ID as usize as *const u16);
                let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok();
                if let Ok(icon) = LoadImageW(module.map(Into::into), id, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                    let _ = SendMessageW(h, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(icon.0 as isize)));
                }
            }
        }

        pub fn title_bar(title: &str, dark: bool) {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::Graphics::Dwm::{
                DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
            };
            use windows::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, IsWindowVisible, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_NOZORDER, SendMessageW, SetWindowPos, WM_NCACTIVATE,
            };
            let Some(h) = ours(title) else { return };
            big_icon(h);
            let on = windows::core::BOOL::from(dark);
            // SAFETY: sets one DWORD attribute of our own window, then asks
            // Windows to redraw its frame and caption.
            unsafe {
                let set = |attr: DWMWINDOWATTRIBUTE| {
                    DwmSetWindowAttribute(
                        h,
                        attr,
                        (&on as *const windows::core::BOOL).cast(),
                        std::mem::size_of::<windows::core::BOOL>() as u32,
                    )
                };
                // 20 since Windows 10 20H1; 19 on 1809 to 1909.
                if set(DWMWA_USE_IMMERSIVE_DARK_MODE).is_err() {
                    let _ = set(DWMWINDOWATTRIBUTE(19));
                }
                let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                if IsWindowVisible(h).as_bool() {
                    let active = GetForegroundWindow() == h;
                    let _ = SendMessageW(h, WM_NCACTIVATE, Some(WPARAM(usize::from(!active))), Some(LPARAM(0)));
                    let _ = SendMessageW(h, WM_NCACTIVATE, Some(WPARAM(usize::from(active))), Some(LPARAM(0)));
                }
            }
        }

        /// The screen's scale (1.25 at 120 dpi). A window that was only just
        /// shown can still report 1.0 for its own, so sizes use the larger.
        pub fn screen_scale() -> f32 {
            use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, LOGPIXELSY, ReleaseDC};
            // SAFETY: reads the screen DC's dpi and releases it.
            let dpi = unsafe {
                let dc = GetDC(None);
                let dpi = GetDeviceCaps(Some(dc), LOGPIXELSY);
                ReleaseDC(None, dc);
                dpi
            };
            if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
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

    /// Dark windows now: Settings > Appearance, or Windows' own with System.
    fn dark_now(s: &Settings) -> bool {
        s.dark(system::dark())
    }

    /// The titled windows, for their title bars.
    const TITLES: [&str; 5] = ["SkyNet Settings", "Set up SkyNet", "SkyNet Drive mode", panels::HISTORY_TITLE, panels::MEMORY_TITLE];

    /// The space a window may take on the primary screen, in logical pixels:
    /// the work area less a margin and a title bar.
    fn room(w: &slint::Window, framed: bool) -> (f32, f32) {
        let sf = w.scale_factor().max(system::screen_scale());
        let (left, top, right, bottom) = system::work_area();
        let title = if framed { 32.0 } else { 0.0 };
        ((right - left) as f32 / sf - 24.0, (bottom - top) as f32 / sf - 24.0 - title)
    }

    /// Size a shown window to `width` x `height` (logical) or as much of the
    /// screen as there is, then centre it in the work area: a 768 px high
    /// screen at 150 % still shows every window whole (they scroll inside).
    fn fit(w: &slint::Window, width: f32, height: f32) {
        let (rw, rh) = room(w, true);
        let (lw, lh) = (width.min(rw), height.min(rh));
        w.set_size(slint::LogicalSize::new(lw, lh));
        // From the size asked for: the window's own may not have caught up.
        let sf = w.scale_factor().max(system::screen_scale());
        let (pw, ph) = ((lw * sf) as i32, (lh * sf) as i32);
        let (left, top, right, bottom) = system::work_area();
        let caption = (32.0 * sf) as i32;
        w.set_position(slint::PhysicalPosition::new(
            left + (right - left - pw) / 2,
            (top + (bottom - top - ph - caption) / 2).max(top),
        ));
    }

    /// A line in `%LOCALAPPDATA%\SkyNet\Logs\app.log` about the popover's
    /// window: what was done, and what the toolkit and Windows say about it
    /// (when the two disagree, the tray could not show it).
    fn trace(what: &str, p: &Popover) {
        use std::io::Write;
        let line = format!(
            "{} popover {what}: toolkit {}, windows {:?}\n",
            history::now_ms(),
            p.window().is_visible(),
            system::on_screen(POPOVER_TITLE)
        );
        let dir = paths::logs_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("app.log");
        let full = std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024);
        let file = std::fs::OpenOptions::new().create(true).append(!full).write(true).truncate(full).open(&path);
        if let Ok(mut f) = file {
            let _ = f.write_all(line.as_bytes());
        }
    }

    /// The popover's title (ui.rs): how Windows finds its window.
    const POPOVER_TITLE: &str = "SkyNet";

    /// Hide the popover, in the toolkit and, if it stays on screen, in Windows.
    fn hide_popover(p: &Popover, why: &str) {
        let _ = p.hide();
        if system::on_screen(POPOVER_TITLE) == Some(true) {
            system::set_shown(POPOVER_TITLE, false);
        }
        trace(&format!("hidden ({why})"), p);
    }

    /// The popover above the tray, at the bottom right of the work area.
    fn show_popover(p: &Popover, dark: bool) {
        p.global::<Theme>().set_dark(dark);
        // The toolkit thinks it is shown while Windows has it hidden: a show
        // would do nothing, so it is hidden in the toolkit first.
        if skynet_app::tray::toggle(p.window().is_visible(), system::on_screen(POPOVER_TITLE)) == Toggle::Reshow {
            trace("out of step, shown again", p);
            let _ = p.hide();
        }
        let _ = p.show();
        let (_, rh) = room(p.window(), false);
        let (w, h) = (400.0f32, 560.0f32.min(rh).max(420.0));
        p.window().set_size(slint::LogicalSize::new(w, h));
        // From the size asked for: the window's own may not have caught up.
        let sf = p.window().scale_factor().max(system::screen_scale());
        let margin = (12.0 * sf) as i32;
        let (_, top, right, bottom) = system::work_area();
        p.window().set_position(slint::PhysicalPosition::new(
            right - (w * sf) as i32 - margin,
            (bottom - (h * sf) as i32 - margin).max(top),
        ));
        system::to_front(POPOVER_TITLE);
        if skynet_app::tray::needs_force(system::on_screen(POPOVER_TITLE)) {
            trace("still hidden after show, shown by Windows", p);
            system::set_shown(POPOVER_TITLE, true);
        }
        trace("shown", p);
    }

    /// The confirm pill at the bottom centre, above the taskbar.
    fn show_pill(w: &ConfirmPill, dark: bool) {
        w.global::<Theme>().set_dark(dark);
        w.window().set_size(slint::LogicalSize::new(460.0, 56.0));
        let _ = w.show();
        w.window().set_size(slint::LogicalSize::new(460.0, 56.0));
        let sf = w.window().scale_factor().max(system::screen_scale());
        let (pw, ph) = ((460.0 * sf) as i32, (56.0 * sf) as i32);
        let (left, _, right, bottom) = system::work_area();
        let margin = (24.0 * sf) as i32;
        w.window().set_position(slint::PhysicalPosition::new(left + (right - left - pw) / 2, bottom - ph - margin));
    }

    /// A key row as `ui.rs` draws it.
    fn key_row(r: providers::Row) -> KeyRowData {
        KeyRowData {
            shown: r.shown,
            label: r.label.into(),
            env: r.env.into(),
            saved: r.saved,
            preview: r.preview.into(),
            tested: r.tested,
            status: r.status.into(),
            can_test: r.can_test,
            hint: r.hint.into(),
        }
    }

    /// Settings' pickers and key rows, from what the window shows now.
    fn sync_setting_keys(w: &SettingsWindow, keys: &dyn KeyStore, st: &Statuses) {
        let (planner, decider, live_spec) = (w.get_provider(), w.get_decider(), w.get_live_provider());
        w.set_planner_index(providers::index_of(providers::PLANNERS, &planner) as i32);
        w.set_decider_index(providers::index_of(providers::DECIDERS, &decider) as i32);
        w.set_live_index(providers::index_of(providers::LIVE, &live_spec) as i32);
        w.set_planner_key(key_row(providers::row_for(&planner, keys, st)));
        w.set_decider_key(key_row(providers::row_for(&decider, keys, st)));
        let stt = speech_model::stt_at(w.get_stt_index().max(0) as usize, &w.get_stt());
        w.set_stt_key(key_row(providers::row_for(&stt, keys, st)));
        let mut live_row = providers::row_for(&live_spec, keys, st);
        if live_row.shown {
            live_row.hint = providers::LIVE_NOTE.into();
        }
        w.set_live_key(key_row(live_row));
        w.set_live_note(providers::LIVE_NOTE.into());
        let any = KEYS.get(w.get_key_index().max(0) as usize).or(KEYS.first());
        w.set_any_key(key_row(providers::row(any, keys, st)));
    }

    /// The pickers' rows (each ends with "Custom").
    fn fill_pickers(w: &SettingsWindow) {
        let model =
            |v: Vec<String>| ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()));
        w.set_planner_names(model(providers::rows(providers::PLANNERS)));
        w.set_decider_names(model(providers::rows(providers::DECIDERS)));
        w.set_live_names(model(providers::rows(providers::LIVE)));
        w.set_key_names(model(KEYS.iter().map(|k| k.label.to_string()).collect()));
    }

    /// Setup's key rows: the chosen model's and the chosen voice's.
    fn sync_setup_keys(w: &Onboarding, f: &Flow, keys: &dyn KeyStore, st: &Statuses) {
        w.set_model_key(key_row(providers::row(f.chosen().key(), keys, st)));
        let voice = w.get_voice_index().clamp(0, onboarding::NO_VOICE as i32) as usize;
        w.set_voice_key(key_row(providers::row_for(onboarding::VOICES[voice].1, keys, st)));
        w.set_voice_note(onboarding::voice_note(voice).into());
    }

    thread_local! {
        /// Redraw every key row (UI thread only): a Test key that ended.
        static KEY_REDRAW: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    }

    fn redraw_keys() {
        KEY_REDRAW.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f();
            }
        });
    }

    /// The key rows' status lines (the last Test key, save or removal).
    fn statuses() -> &'static Mutex<Statuses> {
        static S: std::sync::OnceLock<Mutex<Statuses>> = std::sync::OnceLock::new();
        S.get_or_init(Mutex::default)
    }

    /// Test key, off the UI thread: one GET of the provider's models list.
    /// app.log gets the provider and the outcome, never the key.
    fn test_key(env: String, value: String, keys: Arc<dyn KeyStore>) {
        let st = statuses();
        lock(st).insert(env.clone(), providers::Status { text: "Testing…".into(), tested: false });
        redraw_keys();
        let _ = std::thread::Builder::new().name("skynet-key-test".into()).spawn(move || {
            let v = providers::test(&env, &value, keys.as_ref(), &skynet_app::update_win::KeyProbe);
            drop(value);
            skynet_app::applog::line(&providers::log_line(&env, &v));
            lock(st).insert(env, providers::Status { text: v.text, tested: v.ok });
            let _ = slint::invoke_from_event_loop(redraw_keys);
        });
    }

    /// Onboarding as `f` stands.
    fn sync_onboarding(w: &Onboarding, f: &Flow, keys: &dyn KeyStore, s: &Settings, st: &Statuses) {
        let model = |v: Vec<SharedString>| ModelRc::new(VecModel::from(v));
        w.set_points(model(disclosure::POINTS.iter().map(|p| (*p).into()).collect()));
        w.set_providers(model(onboarding::PROVIDERS.iter().map(|p| p.label.into()).collect()));
        w.set_voices(model(onboarding::VOICES.iter().map(|v| v.0.into()).collect()));
        w.set_talk_keys(model(onboarding::TALK_KEYS.iter().map(|k| (*k).into()).collect()));
        w.set_steps(Step::ALL.len() as i32);
        w.set_step(f.step.index() as i32);
        w.set_heading(f.step.title().into());
        w.set_subtitle(f.step.subtitle().into());
        w.set_primary_text(f.step.primary().into());
        w.set_can_back(f.can_go_back());
        w.set_provider_index(f.provider_index());
        w.set_needs_key(f.chosen().env().is_some());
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
        sync_setup_keys(w, f, keys, st);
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

    /// Save a window as a PNG (`--shots`). The software renderer leaves
    /// alpha at 0; the window itself is opaque, so the PNG is too.
    fn snapshot(w: &slint::Window, path: &std::path::Path) -> Result<(), String> {
        let buf = w.take_snapshot().map_err(|e| e.to_string())?;
        let png = skynet_app::png::encode_rgba(buf.width(), buf.height(), &skynet_app::png::opaque(buf.as_bytes()));
        std::fs::write(path, png).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// `--shots DIR`: every window with sample content, light then dark,
    /// saved as PNGs; then quit. Nothing is started or sent: no brain, no
    /// session, no network, and settings.json is neither read nor written.
    fn shots(dir: std::path::PathBuf) -> Result<(), String> {
        use skynet_app::ui::{HistoryRow, HistoryWindow, MemoryWindow, NoteApp, StepRow};
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let model = |v: &[&str]| ModelRc::new(VecModel::from(v.iter().map(|t| SharedString::from(*t)).collect::<Vec<_>>()));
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
        // Fake keys, in memory only: a saved Anthropic key (masked) and the
        // rest still to paste.
        let shot_keys = skynet_app::secrets::MemoryStore::default();
        shot_keys.set("ANTHROPIC_API_KEY", &format!("sk-ant-{}a1B2", "x".repeat(40)))?;
        let mut shot_status = Statuses::default();
        let works = providers::Status { text: "The key works: Anthropic accepted it.".into(), tested: true };
        shot_status.insert("ANTHROPIC_API_KEY".into(), works);
        fill_pickers(&settings);
        settings.set_provider("anthropic:claude-sonnet-5-5".into());
        settings.set_decider("local".into());
        settings.set_key_index(5);
        settings.set_stt("groq:whisper-large-v3-turbo".into());
        let (stt_rows, stt_i) = speech_model::stt_rows("groq:whisper-large-v3-turbo");
        let stt_rows: Vec<SharedString> = stt_rows.into_iter().map(SharedString::from).collect();
        settings.set_stt_names(ModelRc::new(VecModel::from(stt_rows)));
        settings.set_stt_index(stt_i as i32);
        settings.set_live_provider(live::DEFAULT_PROVIDER.into());
        sync_setting_keys(&settings, &shot_keys, &shot_status);
        settings.set_mic_names(model(&["System default", "Microphone (Realtek High Definition Audio)", "Headset (Jabra Evolve2 65)"]));
        settings.set_update_version(format!("SkyNet {}", skynet_app::update::CURRENT).into());
        settings.set_update_checked("2 hours ago".into());
        settings.set_update_status("SkyNet is up to date.".into());
        settings.set_save_status("Saved. The brain restarts with the new settings.".into());
        settings.set_monitor_names(model(&[
            skynet_app::monitors::FOLLOW,
            "Display 1 · 2560 × 1440 · 125 % · main",
            "DELL P2419H · 1920 × 1080 · 100 %",
        ]));
        let disclosure_w = Disclosure::new().map_err(|e| e.to_string())?;
        disclosure_w.set_heading(disclosure::TITLE.into());
        let points: Vec<SharedString> = disclosure::POINTS.iter().map(|p| (*p).into()).collect();
        disclosure_w.set_points(ModelRc::new(VecModel::from(points)));
        let consent_w = DriveConsent::new().map_err(|e| e.to_string())?;
        fill_consent(&consent_w);
        let onboard = Onboarding::new().map_err(|e| e.to_string())?;
        let history_w = HistoryWindow::new().map_err(|e| e.to_string())?;
        {
            let row = |id: &str, title: &str, when: &str, state: &str, took: &str| HistoryRow {
                id: id.into(),
                title: title.into(),
                when: when.into(),
                state: state.into(),
                took: took.into(),
            };
            history_w.set_rows(ModelRc::new(VecModel::from(vec![
                row("t3", "Rename the report to Q4 final", "Today 14:02", "stopped", "12 s"),
                row("t2", "Open the Downloads folder", "Today 13:47", "done", "4 s"),
                row("t1", "Search for Jev in the directory", "Yesterday 17:20", "done", "31 s"),
            ])));
            history_w.set_page_label("1–3 of 3".into());
            history_w.set_selected("t2".into());
            history_w.set_detail_title("Open the Downloads folder".into());
            history_w.set_detail_meta("Done · Today 13:47 · 4 s · Background in File Explorer".into());
            history_w.set_detail_notes("Opened Downloads from the navigation pane.".into());
            let step = |n: &str, words: &str, line: &str, ok: bool| StepRow { n: n.into(), words: words.into(), line: line.into(), ok };
            history_w.set_steps(ModelRc::new(VecModel::from(vec![
                step("1", "Click Downloads in the navigation pane", "click_element 14", true),
                step("2", "Wait for the folder to open", "wait 0.5", true),
                step("3", "Say what was done", "say \"Downloads is open.\"", true),
            ])));
        }
        let memory_w = MemoryWindow::new().map_err(|e| e.to_string())?;
        memory_w.set_preferences(model(&["Sign emails with “Best, Jev”"]));
        memory_w.set_remembered(model(&["Opened the Downloads folder", "Renamed the report to Q4 final"]));
        memory_w.set_note_apps(ModelRc::new(VecModel::from(vec![NoteApp {
            label: "Outlook (olk)".into(),
            lines: model(&["Sign emails with Best, Jev", "Never send before 8:00"]),
        }])));
        memory_w.set_choices(model(&["Notepad (notepad)", "Outlook (olk)", "Microsoft Edge (msedge)"]));
        memory_w.set_choice(1);

        type Step = Box<dyn Fn() -> Result<(), String>>;
        let mut steps: Vec<Step> = vec![];
        for (dark, theme) in [(false, "light"), (true, "dark")] {
            // Show `$w` after `$setup`, then save it as `$name-<theme>.png`.
            macro_rules! shot {
                ($w:expr, $name:expr, $size:expr) => {
                    shot!($w, $name, $size, |_: &_| {})
                };
                ($w:expr, $name:expr, $size:expr, $setup:expr) => {{
                    let (w, path) = ($w.as_weak(), dir.join(format!("{}-{theme}.png", $name)));
                    let w2 = w.clone();
                    let setup = $setup;
                    let size: Option<(f32, f32)> = $size;
                    steps.push(Box::new(move || {
                        let w = w2.upgrade().ok_or("gone")?;
                        setup(&w);
                        w.global::<Theme>().set_dark(dark);
                        w.show().map_err(|e| e.to_string())?;
                        // The size each window opens at in the app (`fit`), in
                        // physical pixels: SLINT_SCALE_FACTOR may differ from
                        // the monitor's, and Slint's is the one it draws at.
                        if let Some((width, height)) = size {
                            let sf = w.window().scale_factor();
                            w.window().set_size(slint::PhysicalSize::new((width * sf) as u32, (height * sf) as u32));
                        }
                        Ok(())
                    }));
                    steps.push(Box::new(move || {
                        let w = w.upgrade().ok_or("gone")?;
                        snapshot(w.window(), &path)?;
                        w.hide().map_err(|e| e.to_string())
                    }));
                }};
            }
            shot!(popover, "popover", Some((400.0, 560.0)));
            {
                let (w, path) = (pill.as_weak(), dir.join(format!("confirm-pill-{theme}.png")));
                let w2 = w.clone();
                steps.push(Box::new(move || {
                    let w = w2.upgrade().ok_or("gone")?;
                    show_pill(&w, dark);
                    Ok(())
                }));
                steps.push(Box::new(move || {
                    let (pw, ph, px) = system::capture("SkyNet asks")?;
                    std::fs::write(&path, skynet_app::png::encode_rgba(pw, ph, &px)).map_err(|e| e.to_string())?;
                    w.upgrade().ok_or("gone")?.hide().map_err(|e| e.to_string())
                }));
            }
            // Settings, section by section ("settings" is General, as before).
            for (pane, name) in ["settings", "settings-models", "settings-voice", "settings-safety", "settings-privacy"].into_iter().enumerate() {
                shot!(settings, name, Some((760.0, 560.0)), move |w: &SettingsWindow| {
                    w.set_pane(pane as i32);
                    w.set_theme_index(if dark { 2 } else { 1 });
                });
            }
            shot!(disclosure_w, "disclosure", None);
            shot!(consent_w, "drive-consent", None);
            shot!(history_w, "history", Some((780.0, 520.0)));
            shot!(memory_w, "memory", Some((560.0, 640.0)));
            for step in onboarding::Step::ALL {
                shot!(onboard, format!("onboarding-{}", step.index() + 1), Some((600.0, 660.0)), move |w: &Onboarding| {
                    let s = Settings::default();
                    let mut f = Flow { step, ..Flow::new(&s) };
                    if step == onboarding::Step::Voice {
                        f.voice = 1; // Groq: its key row shows
                    }
                    {
                        use skynet_app::accounts::{Account, Cli};
                        f.agents = Some(vec![(Cli::Codex, Account::SignedIn), (Cli::Claude, Account::SignedIn)]);
                        f.trial.state = onboarding::TrialState::Done;
                        f.trial.planned = vec!["move 960 1050".into(), "click 960 1050".into()];
                    }
                    sync_onboarding(w, &f, &skynet_app::secrets::MemoryStore::default(), &s, &Statuses::default());
                });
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

    /// Drive's consent dialog: its words, then on screen.
    fn fill_consent(w: &DriveConsent) {
        w.set_heading(drive::TITLE.into());
        let points: Vec<SharedString> = drive::POINTS.iter().map(|p| (*p).into()).collect();
        w.set_points(ModelRc::new(VecModel::from(points)));
    }

    fn show_consent(w: &DriveConsent, dark: bool) {
        w.global::<Theme>().set_dark(dark);
        let _ = w.show();
        system::title_bar("SkyNet Drive mode", dark);
        system::to_front("SkyNet Drive mode");
    }

    /// The real microphone as a source of chunks for `voice::Listening`.
    struct MicChunks(skynet_windows::win::audio::Mic);

    impl voice::Chunks for MicChunks {
        fn recv(&mut self, wait: Duration) -> Result<Vec<u8>, std::sync::mpsc::RecvTimeoutError> {
            self.0.chunks.recv_timeout(wait)
        }
    }

    /// Listen on the microphone chosen in Settings (an unplugged one: the
    /// default). `talk`: a push to talk; otherwise Live.
    fn listen(cmds: &Sender<Cmd>, mic: &str, talk: bool) -> Result<voice::Listening, String> {
        // A recorded clip instead of the microphone (SKYNET_MIC_WAV: PCM16
        // 24 kHz mono), for checking voice end to end on a machine nobody
        // talks to. Played in real time, then silence.
        if let Ok(path) = std::env::var("SKYNET_MIC_WAV") {
            let pcm = std::fs::read(&path).map_err(|e| format!("Microphone clip {path}: {e}"))?;
            let pcm = pcm.get(44..).unwrap_or_default().to_vec();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for c in pcm.chunks(1920).chain(std::iter::repeat_n(&[0u8; 1920][..], 250)) {
                    if tx.send(c.to_vec()).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
            });
            return voice::Listening::start(rx, cmds.clone(), talk);
        }
        let m = skynet_windows::win::audio::Mic::start_on(mic).map_err(|e| format!("Microphone unavailable: {e}"))?;
        voice::Listening::start(MicChunks(m), cmds.clone(), talk)
    }

    /// The speaker and the voice Windows has; either may be missing (no
    /// sound device): SkyNet still works, silently.
    struct Out {
        speaker: Option<skynet_windows::win::audio::Speaker>,
        voice: Option<skynet_windows::win::audio::Voice>,
    }

    impl voice::Sound for Out {
        fn play(&self, pcm: Vec<u8>) {
            if let Some(s) = &self.speaker {
                s.play(pcm);
            }
        }
        fn say(&self, text: &str) {
            if let Some(v) = &self.voice {
                v.say(text);
            }
        }
        fn hush(&self) {
            if let Some(s) = &self.speaker {
                s.flush();
            }
            if let Some(v) = &self.voice {
                v.hush();
            }
        }
    }

    /// A lock that outlives a panic elsewhere.
    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The Live transcript in the popover.
    fn show_transcript(p: &Popover, t: &live::Transcript) {
        let rows: Vec<LiveTurn> = t
            .turns()
            .into_iter()
            .map(|t| LiveTurn {
                who: if t.user { "You" } else { "SkyNet" }.into(),
                text: if t.cut { format!("{} —", t.text) } else { t.text }.into(),
                done: t.done,
            })
            .collect();
        p.set_transcript(ModelRc::new(VecModel::from(rows)));
    }

    /// Settings > Voice's line and button for the speech to text picked now.
    fn show_speech(w: &SettingsWindow, d: &speech_model::Downloads) {
        let stt = speech_model::stt_at(w.get_stt_index().max(0) as usize, &w.get_stt());
        w.set_stt_status(speech_model::status_text(&stt, d).unwrap_or_default().into());
        w.set_stt_action(speech_model::button_text(&stt, d).into());
    }

    /// The download, shared with the installer's thread.
    #[derive(Clone)]
    struct Speech {
        downloads: Arc<Mutex<speech_model::Downloads>>,
        job: Arc<Mutex<Option<speech_model::Job>>>,
        settings: slint::Weak<SettingsWindow>,
        popover: slint::Weak<Popover>,
    }

    impl Speech {
        /// Settings > Voice as the download stands (from any thread).
        fn redraw(&self) {
            let me = self.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = me.settings.upgrade() {
                    show_speech(&w, &lock(&me.downloads));
                }
            });
        }

        /// Download `spec` with the brain's own installer, off the UI thread.
        /// `tell`: the popover says when it starts and ends (after setup).
        fn download(&self, spec: &str, tell: bool) {
            let Some(m) = speech_model::model(spec) else { return };
            if !lock(&self.downloads).begin(m.spec) {
                return;
            }
            let (lines, end) = (self.clone(), self.clone());
            let started = speech_model::Job::start(
                &brain_exe(),
                m.spec,
                move |l| {
                    lock(&lines.downloads).line(&l);
                    lines.redraw();
                },
                move |_ok| {
                    let ready = lock(&end.downloads).ended();
                    drop(lock(&end.job).take());
                    end.redraw();
                    if tell {
                        let note = speech_model::ended_note(m, ready.is_some(), &lock(&end.downloads));
                        let p = end.popover.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(p) = p.upgrade() {
                                p.set_message(note.into());
                            }
                        });
                    }
                },
            );
            match started {
                Ok(job) => *lock(&self.job) = Some(job),
                Err(e) => {
                    let mut d = lock(&self.downloads);
                    d.line(&format!("error {e}"));
                    d.ended();
                }
            }
            self.redraw();
            if tell && let Some(p) = self.popover.upgrade() {
                p.set_message(speech_model::started_note(m).into());
            }
        }

        fn cancel(&self) {
            if let Some(j) = lock(&self.job).take() {
                j.cancel();
            }
            lock(&self.downloads).cancel();
            self.redraw();
        }
    }

    /// The brain for the current settings and keys, then a session on it.
    fn prepare_target(sup: &Arc<Mutex<Supervisor>>, keys: &Arc<dyn KeyStore>, s: &Settings) -> Result<Target, String> {
        let env = skynet_app::brain_env(s, keys.as_ref())?;
        let cfg = BrainConfig { exe: brain_exe(), env, log: paths::logs_dir().join("brain.log") };
        let port = sup.lock().unwrap_or_else(|e| e.into_inner()).ensure(&cfg)?;
        Ok(Target::for_settings(s, format!("ws://127.0.0.1:{port}/v1/session")))
    }

    /// Real connections: WebSocket to the brain, the Windows backends, the
    /// Esc-twice monitor, and the Private-mode app when one is set. `bound`
    /// records the app instance the session binds, for `check_background`
    /// (`session::Binding::choose`: the instance bound before while it still
    /// runs). An app that is not open is `ConnectError::Target`: the session
    /// says so and waits, instead of reconnecting to a brain that is fine.
    fn connect(
        t: &Target,
        bound: &Mutex<session::Binding>,
    ) -> Result<Parts<skynet_client_core::transport::WsTransport>, ConnectError> {
        let parts = connect_bound(t, bound);
        if let Some(app) = t.app.as_deref() {
            lock(bound).settled(app); // what was queued behind this Prepare may go
        }
        parts
    }

    fn connect_bound(
        t: &Target,
        bound: &Mutex<session::Binding>,
    ) -> Result<Parts<skynet_client_core::transport::WsTransport>, ConnectError> {
        use skynet_windows::win;
        win::init()?;
        let binding = match t.app.as_deref() {
            Some(app) => {
                // Not under the lock: finding the app lists the windows.
                let rec = lock(bound).clone();
                let chosen = rec.choose(app, target_alive, win::find_target);
                lock(bound).record(app, &chosen);
                Some(chosen.map_err(ConnectError::Target)?)
            }
            None => None,
        };
        let background = t.mode == skynet_client_core::protocol::Mode::Background;
        if background && binding.is_none() {
            return Err("Choose an open app for Background.".into());
        }
        if background && let Some(b) = binding {
            show_target(b);
        }
        let backends = win::backends(binding, background)?;
        let monitor = win::monitor::Monitor::start()?;
        let transport = skynet_client_core::transport::WsTransport::connect(&t.url, Duration::from_secs(5))?;
        // The overlay is a nicety: without it the session runs, just without drawings.
        let overlay = win::overlay::WinOverlay::start()
            .ok()
            .map(|o| Box::new(o) as Box<dyn skynet_client_core::draw::Overlay>);
        let clipboard = Some(Box::new(win::clipboard::WinClipboard) as Box<dyn skynet_client_core::clip::Clipboard>);
        let monitor = Some(Box::new(move || monitor.drain()) as skynet_client_core::session::UserMonitor);
        Ok(Parts { transport, backends, monitor, binding, overlay, clipboard })
    }

    /// The bound app instance still runs: the same pid with the same start
    /// time (the frame guard's own test, `win::probe`).
    fn target_alive(b: TargetBinding) -> bool {
        skynet_windows::win::probe::start_time(b.pid) == Some(b.start_time)
    }

    /// Background bound a minimized app: its window comes back behind the
    /// person's windows, never activated, so capture can see it
    /// (`win::restore_target`; `win::backends` does the same in Background).
    fn show_target(b: TargetBinding) {
        let shown = skynet_windows::win::restore_target(b);
        skynet_app::applog::line(&format!("background target {} shown again: {shown}", b.pid));
    }

    /// The running apps' exe names and descriptions, as `explain::target_missing` takes them.
    fn running_names() -> Vec<String> {
        skynet_windows::win::desktop::running_apps()
            .into_iter()
            .flat_map(|a| std::iter::once(a.exe).chain(a.description))
            .collect()
    }

    /// Background's app against the instance the session bound
    /// (`session::check_target`): go ahead, bind again first, or why not.
    fn check_background(s: &Settings, bound: &Mutex<session::Binding>) -> TargetCheck {
        let rec = lock(bound).clone();
        session::check_target(&s.app, &running_names(), &rec, target_alive, skynet_windows::win::find_target)
    }

    /// What the popover says while Background's app is not there.
    fn show_target_missing(p: &Popover, app: &str, why: &str) {
        let note = skynet_app::explain::target_missing(app, &running_names())
            .unwrap_or_else(|| skynet_app::explain::target_unavailable(app, why));
        p.set_status(skynet_app::explain::target_status(app).into());
        p.set_message(note.into());
    }

    /// The tray icon: the exe's icon resource at the size Windows draws tray
    /// icons at (16 to 24 px get the small mark's own pixels), or the
    /// built-in 32 px tile when the exe was built without the resource.
    fn icon() -> tray_icon::Icon {
        use skynet_app::icon;
        tray_icon::Icon::from_resource(icon::RESOURCE_ID, None)
            .or_else(|_| tray_icon::Icon::from_rgba(icon::tray_rgba().to_vec(), icon::TRAY_SIDE, icon::TRAY_SIDE))
            .expect("a valid icon")
    }

    fn show_targets(p: &Popover, selected: &str) {
        let mut names: Vec<slint::SharedString> = vec!["Choose an open app…".into()];
        let mut index = 0;
        for app in skynet_windows::win::desktop::running_apps() {
            let exe = app.exe.trim_end_matches(".exe");
            if exe.eq_ignore_ascii_case("skynet") {
                continue;
            }
            if exe.eq_ignore_ascii_case(selected.trim_end_matches(".exe")) {
                index = names.len() as i32;
            }
            names.push(app.exe.into());
        }
        if index == 0 && !selected.is_empty() {
            index = names.len() as i32;
            names.push(selected.into());
        }
        p.set_target_apps(ModelRc::new(VecModel::from(names)));
        p.set_target_index(index);
    }

    pub fn run() -> Result<(), String> {
        // A panic anywhere leaves its message and place in app.log: the app
        // has no console, so it would otherwise vanish without a word.
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            skynet_app::applog::line(&format!("panic: {info}"));
            default(info);
        }));
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == login::REMOVE_FLAG) {
            // The uninstaller: no window, no brain, no settings read.
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            return login::remove(&login::Registry, &exe);
        }
        if args.iter().any(|a| a == skynet_app::forget::FLAG) {
            // The uninstaller, "Remove my data" ticked: no window, no brain.
            use skynet_app::paths;
            // Only with the real folders known (paths' fallbacks point into ~\.skynet).
            let known = |v: &str| std::env::var_os(v).filter(|d| !d.is_empty());
            let (Some(home), Some(_), Some(_)) = (known("USERPROFILE"), known("APPDATA"), known("LOCALAPPDATA")) else {
                return Err("USERPROFILE, APPDATA or LOCALAPPDATA is not set: nothing removed".into());
            };
            let brain_home = std::path::PathBuf::from(home).join(".skynet");
            let mut failed = skynet_app::forget::remove_files(&paths::data_dir(), &paths::local_dir(), &brain_home);
            if let Err(e) = skynet_app::secrets::CredentialStore.delete_all() {
                failed.push(e);
            }
            return if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) };
        }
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
        let mut saved = Settings::load(&settings_path)?;
        let was_background = saved.mode == "background";
        // The chosen app is kept even when it is closed or minimized now:
        // Background says to open it, and binds it once it is there.
        if !saved.app.is_empty() && !saved.keep_target() {
            saved.save(&settings_path)?;
        }
        let settings = Rc::new(std::cell::RefCell::new(saved));
        let keys: Arc<dyn KeyStore> = Arc::new(CredentialStore);
        let pill = Pill::default();

        let popover = Popover::new().map_err(|e| e.to_string())?;
        let pill_win = ConfirmPill::new().map_err(|e| e.to_string())?;
        let settings_win = SettingsWindow::new().map_err(|e| e.to_string())?;
        let tasks_model = Rc::new(VecModel::<Row>::default());
        popover.set_tasks(ModelRc::from(tasks_model.clone()));
        popover.set_mode_index(settings.borrow().mode_index() as i32);
        popover.set_app_name(settings.borrow().app.clone().into());
        popover.set_picking_app(was_background && settings.borrow().app.is_empty());
        if was_background {
            popover.set_mode_index(1);
            show_targets(&popover, &settings.borrow().app);
        }

        // Sound out: the agent's voice and spoken replies.
        let out = Out {
            speaker: skynet_windows::win::audio::Speaker::start().ok(),
            voice: skynet_windows::win::audio::Voice::start().ok(),
        };
        let replies = Arc::new(voice::Replies::new(Box::new(out), settings.borrow().speak_replies));
        // Live: the switch, its microphone stream and the transcript, shared
        // with the session's events.
        let live_switch: Arc<Mutex<live::Switch>> = Arc::default();
        let streaming: Arc<Mutex<Option<voice::Listening>>> = Arc::default();
        let transcript: Arc<Mutex<live::Transcript>> = Arc::default();
        {
            // Esc closes the popover and stops SkyNet speaking.
            let (pw, replies) = (popover.as_weak(), replies.clone());
            popover.on_hide_me(move || {
                replies.hush();
                if let Some(p) = pw.upgrade() {
                    hide_popover(&p, "Esc");
                }
            });
        }

        // On-device speech model downloads (Settings > Voice, and after setup).
        let speech = Speech {
            downloads: Arc::default(),
            job: Arc::default(),
            settings: settings_win.as_weak(),
            popover: popover.as_weak(),
        };
        // The session thread; its events come back on the UI thread.
        let (cmds, rx) = channel::<Cmd>();
        // History and Memory, kept on this PC; fed on the session's thread.
        let memory_on = settings.borrow().memory;
        let memory = MemoryStore::open(&paths::memory_file());
        let journal = Arc::new(Mutex::new(Journal::new(Some(paths::history_file()), memory, memory_on)));
        let (journal_feed, memory_cmds) = (journal.clone(), cmds.clone());
        let weak = popover.as_weak();
        let rp = replies.clone();
        let (ls, st, tr) = (live_switch.clone(), streaming.clone(), transcript.clone());
        let downloading = speech.downloads.clone();
        // The last failed step's error, for the message when a task stops.
        let failure: Arc<Mutex<Option<String>>> = Arc::default();
        let notify: session::Notify = Arc::new(move |e: Event| {
            if let Some(text) = panels::lock(&journal_feed).on_event(&e, history::now_ms()) {
                let _ = memory_cmds.send(Cmd::Memory(text));
            }
            if rp.on_event(&e) {
                return; // sound only
            }
            let weak = weak.clone();
            let (ls, st, tr) = (ls.clone(), st.clone(), tr.clone());
            let last_failure = failure.clone();
            let downloading = downloading.clone();
            let _ = slint::invoke_from_event_loop(move || {
                to_try(&e);
                let Some(p) = weak.upgrade() else { return };
                // Live ended (refused, closed, Stop, Esc twice, the brain
                // gone): the microphone closes and the switch shows it.
                if lock(&ls).on_event(&e) {
                    if let Some(l) = lock(&st).take() {
                        l.cancel();
                    }
                    p.set_live(false);
                }
                // New settings restarted the brain while Live was on: on again.
                let resume = lock(&ls).resumes(&e);
                if resume {
                    p.set_live(true);
                    p.invoke_live_toggled(true);
                }
                match e {
                    Event::Connected { .. } => {
                        p.set_status("Ready".into());
                        // A speech model still downloading stays said.
                        let working = lock(&downloading).working.and_then(speech_model::model);
                        p.set_message(working.map(speech_model::started_note).unwrap_or_default().into());
                    }
                    Event::Disconnected(m) => {
                        p.set_status("Offline".into());
                        p.set_message(m.into());
                    }
                    // The brain is fine: Background's app is not open.
                    Event::TargetMissing { app, why } => show_target_missing(&p, &app, &why),
                    Event::Label(l) => p.set_status(l.into()),
                    Event::Said(s) => p.set_message(s.into()),
                    Event::Error(s) => {
                        // A stop names its failed step's reason, not just "denied".
                        let failed = lock(&last_failure).take();
                        let shown = match failed {
                            Some(e) if s.contains("command failed or denied") => {
                                skynet_app::explain::stopped(&e, &p.get_app_name())
                            }
                            _ => s,
                        };
                        p.set_message(shown.into());
                    }
                    Event::Step { step, .. } if !step.ok => {
                        *lock(&last_failure) = step.error.clone();
                    }
                    Event::Tasks(rows) => {
                        let rows: Vec<Row> =
                            rows.into_iter().map(|r| Row { title: r.title.into(), state: r.state.into() }).collect();
                        p.set_tasks(ModelRc::new(VecModel::from(rows)));
                    }
                    Event::Confirm
                    | Event::Voice(_)
                    | Event::Stopped
                    | Event::Planned(_)
                    | Event::Task(_)
                    | Event::Step { .. }
                    | Event::Clock { .. } => {}
                    Event::Live { on, error } => {
                        p.set_live_detail(if on { "Listening and watching" } else { "" }.into());
                        if let Some(e) = error {
                            p.set_message(format!("Live mode: {e}").into());
                        }
                    }
                    Event::Transcript { role, text, last } => {
                        let mut t = lock(&tr);
                        t.heard(role == "user", &text, last);
                        show_transcript(&p, &t);
                    }
                    Event::Activity { who, active, interrupted } => {
                        let mut t = lock(&tr);
                        t.activity(who == "user", active, interrupted);
                        show_transcript(&p, &t);
                    }
                }
            });
        });
        let session_pill = pill.clone();
        // The Background app instance the session is bound to, and whether a
        // Prepare for it is on its way.
        let bound: Arc<Mutex<session::Binding>> = Arc::default();
        let session_bound = bound.clone();
        let session_thread = std::thread::Builder::new()
            .name("skynet-session".into())
            .spawn(move || session::run(rx, notify, session_pill, move |t: &Target| connect(t, &session_bound)))
            .map_err(|e| e.to_string())?;
        let sup = Arc::new(Mutex::new(Supervisor::new(Box::new(ProcessSpawner))));

        // History, Memory and per-app notes (the notes through the brain's own command).
        let panels = panels::Panels::new(journal, panels::Hooks {
            runner: {
                let s = settings.clone();
                Box::new(move || {
                    Box::new(notes::BrainRunner { exe: brain_exe(), env: s.borrow().brain_env(), timeout: Duration::from_secs(30) })
                })
            },
            apps: Arc::new(|| {
                skynet_windows::win::desktop::running_apps()
                    .into_iter()
                    .map(|a| notes::RunningApp { exe: a.exe, description: a.description })
                    .collect()
            }),
            utc_offset_s: Box::new(skynet_windows::win::desktop::utc_offset_s),
            send_memory: {
                let cmds = cmds.clone();
                Box::new(move |text| {
                    let _ = cmds.send(Cmd::Memory(text));
                })
            },
            replay: {
                let cmds = cmds.clone();
                Box::new(move |text| {
                    let _ = cmds.send(Cmd::Replay(text));
                })
            },
            copy: Box::new(system::copy),
            to_front: Box::new(system::to_front),
            dark: {
                let s = settings.clone();
                Box::new(move || dark_now(&s.borrow()))
            },
            place: Box::new(|w: &slint::Window, title: &str, width: f32, height: f32, dark: bool| {
                fit(w, width, height);
                system::title_bar(title, dark);
            }),
            own: vec!["skynet".into(), "skynet-brain".into()],
        })?;
        {
            let p = panels.clone();
            popover.on_open_history(move || p.show_history());
            let p = panels.clone();
            settings_win.on_open_history(move || p.show_history());
            let p = panels.clone();
            settings_win.on_open_memory(move || p.show_memory());
        }

        // The session worker prepares the connection before processing
        // subsequent input. A slower, earlier mode can never win a race.
        let start = {
            let (sup, keys, cmds, weak) = (sup.clone(), keys.clone(), cmds.clone(), popover.as_weak());
            let (live_switch, streaming, bound) = (live_switch.clone(), streaming.clone(), bound.clone());
            Rc::new(move |s: Settings| {
                if s.mode_problem().is_some() {
                    lock(&bound).prepare(None);
                    lock(&live_switch).flip(false);
                    if let Some(l) = lock(&streaming).take() {
                        l.cancel();
                    }
                    if let Some(p) = weak.upgrade() {
                        p.set_live(false);
                        p.set_message("".into());
                        p.set_status("Choose app".into());
                    }
                    let _ = cmds.send(Cmd::Prepare(Box::new(|| Ok(None))));
                    return;
                }
                lock(&live_switch).restarting();
                // Background: requests until this Prepare's connect queue
                // behind it (`check_target`) instead of preparing again.
                let app = (s.mode == "background").then(|| s.app.trim().to_string()).filter(|a| !a.is_empty());
                lock(&bound).prepare(app.as_deref());
                let (sup, keys, bound) = (sup.clone(), keys.clone(), bound.clone());
                let _ = cmds.send(Cmd::Prepare(Box::new(move || {
                    let t = prepare_target(&sup, &keys, &s);
                    if t.is_err()
                        && let Some(app) = &app
                    {
                        lock(&bound).settled(app); // no connect follows
                    }
                    t.map(Some)
                })));
            })
        };

        // Before a request, a Live start or a push to talk in Background:
        // the app must be there, and the session bound to the instance that
        // runs now. Closed and opened again: the session is prepared again
        // first, and what is sent next queues behind that Prepare. Some(why):
        // nothing may be sent.
        let bind_first = {
            let (start, bound) = (start.clone(), bound.clone());
            Rc::new(move |s: &Settings| -> Option<String> {
                if let Some(why) = s.mode_problem() {
                    return Some(why);
                }
                if s.mode != "background" {
                    return None;
                }
                match check_background(s, &bound) {
                    TargetCheck::Bound => None,
                    TargetCheck::Rebind => {
                        start(s.clone());
                        None
                    }
                    TargetCheck::Missing(why) => Some(why),
                }
            })
        };

        {
            let weak = popover.as_weak();
            let (settings, start, bound) = (settings.clone(), start.clone(), bound.clone());
            popover.on_refresh_targets(move || {
                let Some(p) = weak.upgrade() else { return };
                let s = settings.borrow().clone();
                // The choice is never dropped here: a closed app stays chosen
                // with the "open it" note; one opened again is bound again.
                if s.mode == "background" && !s.app.trim().is_empty() {
                    match check_background(&s, &bound) {
                        TargetCheck::Bound => {}
                        TargetCheck::Rebind => {
                            p.set_message("".into());
                            start(s.clone());
                        }
                        TargetCheck::Missing(why) => {
                            p.set_status(skynet_app::explain::target_status(&s.app).into());
                            p.set_message(why.into());
                        }
                    }
                }
                show_targets(&p, &s.app);
            });
        }

        {
            let (cmds, settings, pw, bind_first) = (cmds.clone(), settings.clone(), popover.as_weak(), bind_first.clone());
            popover.on_ask(move |text| {
                if text.trim().is_empty() {
                    return;
                }
                // Background aims at one app: if it is not open, say so first.
                let s = settings.borrow().clone();
                if let Some(why) = bind_first(&s) {
                    if let Some(p) = pw.upgrade() {
                        p.set_message(why.into());
                    }
                    return;
                }
                let _ = cmds.send(Cmd::Ask(text.to_string()));
            });
        }
        // Push to talk while Ctrl+Space is held (None: not talking).
        let talking: Rc<std::cell::RefCell<Option<voice::Listening>>> = Rc::default();
        {
            let (cmds, pill, replies, talking, pw) = (cmds.clone(), pill.clone(), replies.clone(), talking.clone(), popover.as_weak());
            let (live_switch, streaming) = (live_switch.clone(), streaming.clone());
            popover.on_stop(move || {
                replies.hush();
                if let Some(l) = talking.borrow_mut().take() {
                    l.cancel(); // what was being said is not a request
                }
                // Stop ends Live: the microphone closes now (the session tells the brain).
                lock(&live_switch).flip(false);
                if let Some(l) = lock(&streaming).take() {
                    l.cancel();
                }
                if let Some(p) = pw.upgrade() {
                    p.set_talking(false);
                    p.set_live(false);
                }
                pill.dismiss(); // a waiting confirmation is a no
                let _ = cmds.send(Cmd::Stop);
            });
        }
        // Drive asks first (`drive.rs`): from the mode switch, Allow also
        // turns it on; from Settings it only allows it.
        let consent_win = DriveConsent::new().map_err(|e| e.to_string())?;
        fill_consent(&consent_win);
        let switch_after = Rc::new(std::cell::Cell::new(false));
        {
            let (cw, pw, sw) = (consent_win.as_weak(), popover.as_weak(), settings_win.as_weak());
            let (store, start, path, switch) = (settings.clone(), start.clone(), settings_path.clone(), switch_after.clone());
            consent_win.on_allow(move || {
                let mut s = store.borrow_mut();
                s.allow_drive(switch.get());
                let _ = s.save(&path);
                if let Some(w) = sw.upgrade() {
                    w.set_drive_allowed(true);
                }
                if switch.get() {
                    if let Some(p) = pw.upgrade() {
                        p.set_mode_index(s.mode_index() as i32);
                    }
                    start(s.clone());
                }
                if let Some(c) = cw.upgrade() {
                    let _ = c.hide();
                }
            });
            let (cw, sw, settings) = (consent_win.as_weak(), settings_win.as_weak(), settings.clone());
            consent_win.on_cancel(move || {
                if let Some(w) = sw.upgrade() {
                    w.set_drive_allowed(settings.borrow().drive_allowed());
                }
                if let Some(c) = cw.upgrade() {
                    let _ = c.hide();
                }
            });
        }
        {
            let (settings, start, path) = (settings.clone(), start.clone(), settings_path.clone());
            let (pw, cw, switch) = (popover.as_weak(), consent_win.as_weak(), switch_after.clone());
            popover.on_mode_changed(move |i| {
                let mut s = settings.borrow_mut();
                let name = MODES.get(i as usize).copied().unwrap_or("dry-run");
                match drive::choose(&s, name) {
                    drive::Choice::Switch => {
                        s.mode = name.to_string();
                        // A closed app stays chosen: the session says to open it.
                        let picking = name == "background" && !s.keep_target();
                        if let Some(p) = pw.upgrade() {
                            p.set_picking_app(picking);
                            p.set_mode_index(i);
                            p.set_app_name(s.app.clone().into());
                            if name == "background" {
                                show_targets(&p, &s.app);
                            }
                        }
                        let _ = s.save(&path);
                        start(s.clone());
                    }
                    drive::Choice::AskConsent => {
                        // The switch stays where it was until Drive is allowed.
                        if let Some(p) = pw.upgrade() {
                            p.set_mode_index(s.mode_index() as i32);
                        }
                        switch.set(true);
                        if let Some(c) = cw.upgrade() {
                            show_consent(&c, dark_now(&s));
                        }
                    }
                }
            });
        }
        {
            let (settings, start, path, bound) = (settings.clone(), start.clone(), settings_path.clone(), bound.clone());
            let pw = popover.as_weak();
            popover.on_app_changed(move |name| {
                let Some(p) = pw.upgrade() else { return };
                let mut s = settings.borrow_mut();
                if p.get_mode_index() != 1 {
                    return;
                }
                // A pick (the same app again too) binds the instance running
                // now, minimized or not; a refused one says why and keeps the
                // previous choice.
                match s.pick_target(&name, |app| skynet_windows::win::find_target(app).map(|_| ())) {
                    Ok(()) => {
                        p.set_picking_app(s.app.is_empty());
                        p.set_app_name(s.app.clone().into());
                        p.set_message("".into());
                        let _ = s.save(&path);
                        // A deliberate choice: not the instance bound before.
                        lock(&bound).forget();
                        start(s.clone());
                    }
                    Err(why) => {
                        show_targets(&p, &s.app);
                        p.set_picking_app(s.app.is_empty());
                        p.set_message(why.into());
                    }
                }
            });
        }

        // Live: the microphone streams while it is on.
        {
            let (cmds, live_switch, streaming, settings, pw) =
                (cmds.clone(), live_switch.clone(), streaming.clone(), settings.clone(), popover.as_weak());
            let (talking, transcript, keys, bind_first) = (talking.clone(), transcript.clone(), keys.clone(), bind_first.clone());
            popover.on_live_toggled(move |on| {
                // Background: its app must be there (bound again if it was
                // reopened, before the switch counts as on).
                let blocked = if on { bind_first(&settings.borrow().clone()) } else { None };
                if let Some(why) = blocked {
                    lock(&live_switch).flip(false);
                    if let Some(p) = pw.upgrade() {
                        p.set_live(false);
                        p.set_message(why.into());
                    }
                    return;
                }
                if !lock(&live_switch).flip(on) {
                    return;
                }
                if let Some(l) = lock(&streaming).take() {
                    l.cancel();
                }
                let Some(p) = pw.upgrade() else { return };
                if on
                    && let Some(why) =
                        live::missing_key(&settings.borrow().live_provider, |k| keys.get(k).ok().flatten().is_some())
                {
                    // No key for the Live model: say so instead of a silent switch.
                    lock(&live_switch).flip(false);
                    p.set_live(false);
                    p.set_message(why.into());
                    return;
                }
                if on {
                    if let Some(l) = talking.borrow_mut().take() {
                        l.cancel(); // one microphone stream at a time
                        p.set_talking(false);
                    }
                    match listen(&cmds, &settings.borrow().mic_device, false) {
                        Ok(l) => *lock(&streaming) = Some(l),
                        Err(e) => {
                            lock(&live_switch).flip(false);
                            p.set_live(false);
                            p.set_message(e.into());
                            return;
                        }
                    }
                    let mut t = lock(&transcript);
                    t.clear();
                    show_transcript(&p, &t);
                    p.set_message("".into());
                    p.set_live_detail("Starting".into());
                }
                let _ = cmds.send(Cmd::Live { on, speak: settings.borrow().speak_replies });
            });
        }

        // Push to talk: hold Ctrl+Space.
        let (talk_tx, talk_rx) = channel();
        if let Err(e) = skynet_app::hotkey::start(talk_tx) {
            popover.set_message(format!("The talk shortcut is unavailable: {e}").into());
        }
        // Show or hide SkyNet from anywhere (Settings > General).
        let (show_tx, show_rx) = channel::<()>();
        {
            let text = settings.borrow().show_hotkey.clone();
            match skynet_app::shortcut::parse(&text) {
                Ok(c) => {
                    if let Some(why) = skynet_app::shortcut::clashes(c) {
                        popover.set_message(format!("The show/hide shortcut {text} is not used: {why}.").into());
                    } else if let Err(e) = skynet_app::shortcut::start(c, show_tx) {
                        popover.set_message(format!("The show/hide shortcut {text} is unavailable: {e}.").into());
                    } else {
                        popover.set_hide_shortcut(text.into());
                    }
                }
                Err(e) => popover.set_message(format!("The show/hide shortcut {text} is not valid: {e}.").into()),
            }
        }

        // Settings.
        fill_pickers(&settings_win);
        // The microphone picker's rows, `(id, label)`, as last shown.
        let mic_rows: Rc<std::cell::RefCell<Vec<(String, String)>>> = Rc::default();
        // The monitors the picker listed, so Save reads the same rows.
        let listed: Rc<std::cell::RefCell<Vec<skynet_client_core::displays::Monitor>>> = Rc::default();
        let fill_settings = {
            let (w, settings, keys) = (settings_win.as_weak(), settings.clone(), keys.clone());
            let downloads = speech.downloads.clone();
            let (mic_rows, listed) = (mic_rows.clone(), listed.clone());
            move || {
                let Some(w) = w.upgrade() else { return };
                let s = settings.borrow();
                *listed.borrow_mut() = skynet_windows::win::capture::monitors();
                let picker = skynet_app::monitors::picker(&s, &listed.borrow());
                let rows: Vec<SharedString> = picker.rows.into_iter().map(SharedString::from).collect();
                w.set_monitor_names(ModelRc::new(VecModel::from(rows)));
                w.set_monitor_index(picker.index as i32);
                w.set_provider(s.provider.clone().into());
                w.set_decider(s.decider.clone().into());
                w.set_countdown(s.countdown_s as i32);
                w.set_confirmations(s.confirmations);
                w.set_at_login(s.launch_at_login);
                w.set_stt(s.stt.clone().into());
                let (rows, i) = speech_model::stt_rows(&s.stt);
                let rows: Vec<SharedString> = rows.into_iter().map(SharedString::from).collect();
                w.set_stt_names(ModelRc::new(VecModel::from(rows)));
                w.set_stt_index(i as i32);
                lock(&downloads).refresh(&speech_model::models_root_now());
                show_speech(&w, &lock(&downloads));
                w.set_speak(s.speak_replies);
                w.set_live_provider(s.live_provider.clone().into());
                w.set_allow_gemini_live(s.allow_gemini_live);
                let devices: Vec<(String, String)> = skynet_windows::win::audio::microphones()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| (d.id, d.name))
                    .collect();
                let (rows, i) = voice::mic_rows(&s.mic_device, &devices);
                let names: Vec<SharedString> = rows.iter().map(|(_, l)| l.as_str().into()).collect();
                w.set_mic_names(ModelRc::new(VecModel::from(names)));
                w.set_mic_index(i as i32);
                *mic_rows.borrow_mut() = rows;
                w.set_drive_allowed(s.drive_allowed());
                w.set_memory(s.memory);
                w.set_theme_index(s.theme_index() as i32);
                w.set_save_status("".into());
                sync_setting_keys(&w, keys.as_ref(), &lock(statuses()));
            }
        };
        {
            let (sw, fill, settings) = (settings_win.as_weak(), fill_settings.clone(), settings.clone());
            popover.on_open_settings(move || {
                fill();
                if let Some(w) = sw.upgrade() {
                    let dark = dark_now(&settings.borrow());
                    w.global::<Theme>().set_dark(dark);
                    let shown = w.window().is_visible();
                    let _ = w.show();
                    if !shown {
                        fit(w.window(), 760.0, 560.0);
                    }
                    system::title_bar("SkyNet Settings", dark);
                    system::to_front("SkyNet Settings");
                }
            });
            let sw = settings_win.as_weak();
            settings_win.on_close(move || {
                if let Some(w) = sw.upgrade() {
                    let _ = w.hide();
                }
            });
        }
        {
            // Settings > Voice: the picker shows the chosen model's state; its
            // button downloads it (the brain's installer) or cancels.
            let sp = speech.clone();
            settings_win.on_stt_changed(move |_| sp.redraw());
            let (sp, sw) = (speech.clone(), settings_win.as_weak());
            settings_win.on_stt_act(move || {
                let Some(w) = sw.upgrade() else { return };
                let stt = speech_model::stt_at(w.get_stt_index().max(0) as usize, &w.get_stt());
                let working = lock(&sp.downloads).working;
                match speech_model::model(&stt) {
                    Some(m) if working == Some(m.spec) => sp.cancel(),
                    Some(m) => sp.download(m.spec, false),
                    None => {}
                }
            });
        }
        {
            let (sw, settings, start, path) = (settings_win.as_weak(), settings.clone(), start.clone(), settings_path.clone());
            let (replies, mic_rows) = (replies.clone(), mic_rows.clone());
            let (pw, cw, switch) = (popover.as_weak(), consent_win.as_weak(), switch_after.clone());
            let (panels, listed) = (panels.clone(), listed.clone());
            settings_win.on_save(move || {
                let Some(w) = sw.upgrade() else { return };
                let mut s = settings.borrow_mut();
                *s = skynet_app::monitors::pick(s.clone(), &listed.borrow(), w.get_monitor_index().max(0) as usize);
                match drive::toggled(&s, w.get_drive_allowed()) {
                    drive::Toggle::Unchanged => {}
                    drive::Toggle::Revoke => {
                        s.revoke_drive();
                        if let Some(p) = pw.upgrade() {
                            p.set_mode_index(s.mode_index() as i32);
                        }
                    }
                    drive::Toggle::AskConsent => {
                        w.set_drive_allowed(false); // on only once allowed
                        switch.set(false);
                        if let Some(c) = cw.upgrade() {
                            show_consent(&c, dark_now(&s));
                        }
                    }
                }
                s.provider = w.get_provider().trim().to_string();
                s.decider = w.get_decider().trim().to_string();
                s.countdown_s = w.get_countdown().clamp(1, 10) as u32;
                s.confirmations = w.get_confirmations();
                s.launch_at_login = w.get_at_login();
                s.stt = speech_model::stt_at(w.get_stt_index().max(0) as usize, &w.get_stt());
                w.set_stt(s.stt.clone().into());
                s.speak_replies = w.get_speak();
                s.live_provider = w.get_live_provider().trim().to_string();
                s.allow_gemini_live = w.get_allow_gemini_live();
                replies.set_speak(s.speak_replies);
                if let Some((id, _)) = mic_rows.borrow().get(w.get_mic_index().max(0) as usize) {
                    s.mic_device = id.clone();
                }
                s.memory = w.get_memory();
                panels.memory_setting(s.memory);
                *s = s.clone().clamped();
                let exe = std::env::current_exe().unwrap_or_default();
                let note = match (s.save(&path), login::apply(&login::Registry, s.launch_at_login, &exe)) {
                    (Err(e), _) | (_, Err(e)) => e,
                    _ => "Saved. The brain restarts with the new settings.".into(),
                };
                w.set_save_status(note.into());
                start(s.clone());
            });
        }
        // The key rows: under each picker (Settings > Models and Voice), and
        // all of them under Models. A saved or removed key restarts the brain.
        {
            let sw = settings_win.as_weak();
            let keys2 = keys.clone();
            settings_win.on_keys_changed(move || {
                if let Some(w) = sw.upgrade() {
                    sync_setting_keys(&w, keys2.as_ref(), &lock(statuses()));
                }
            });
            let sw = settings_win.as_weak();
            settings_win.on_planner_picked(move |i| {
                if let Some(w) = sw.upgrade() {
                    w.set_provider(providers::picked(providers::PLANNERS, i.max(0) as usize, &w.get_provider()).into());
                }
            });
            let sw = settings_win.as_weak();
            settings_win.on_decider_picked(move |i| {
                if let Some(w) = sw.upgrade() {
                    w.set_decider(providers::picked(providers::DECIDERS, i.max(0) as usize, &w.get_decider()).into());
                }
            });
            let sw = settings_win.as_weak();
            settings_win.on_live_picked(move |i| {
                if let Some(w) = sw.upgrade() {
                    let spec = providers::picked(providers::LIVE, i.max(0) as usize, &w.get_live_provider());
                    w.set_live_provider(spec.into());
                }
            });
            let keys2 = keys.clone();
            settings_win.on_test_key(move |env, value| test_key(env.to_string(), value.to_string(), keys2.clone()));
            let (keys2, settings2, start2) = (keys.clone(), settings.clone(), start.clone());
            settings_win.on_save_key(move |env, value| {
                let ok = providers::save(&env, &value, keys2.as_ref(), &mut lock(statuses())).is_ok();
                if ok {
                    start2(settings2.borrow().clone()); // a new key restarts the brain
                }
                redraw_keys();
                ok
            });
            let (keys2, settings2, start2) = (keys.clone(), settings.clone(), start.clone());
            settings_win.on_remove_key(move |env| {
                if providers::remove(&env, keys2.as_ref(), &mut lock(statuses())).is_ok() {
                    start2(settings2.borrow().clone());
                }
                redraw_keys();
            });
        }

        // Settings > Updates: "Check now", the daily check, "Install and restart".
        let busy: Rc<dyn Fn() -> bool> = {
            let pw = popover.as_weak();
            Rc::new(move || {
                use slint::Model;
                pw.upgrade().is_some_and(|p| p.get_tasks().iter().any(|r| r.state == "active" || r.state == "queued"))
            })
        };
        let _updates = skynet_app::update_win::attach(&settings_win, settings.clone(), settings_path.clone(), busy);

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
        const MODE_LABELS: [&str; 4] = ["Dry-run", "Background", "Guide", "Drive"];
        let mode_items: Vec<CheckMenuItem> = MODE_LABELS
            .iter()
            .enumerate()
            .map(|(i, l)| CheckMenuItem::with_id(format!("mode:{i}"), l, true, popover.get_mode_index() == i as i32, None))
            .collect();
        let mode_refs: Vec<&dyn tray_icon::menu::IsMenuItem> =
            mode_items.iter().map(|m| m as &dyn tray_icon::menu::IsMenuItem).collect();
        let mode_menu = Submenu::with_id_and_items("mode", "Mode", true, &mode_refs).map_err(|e| e.to_string())?;
        let menu = Menu::with_items(&[
            &MenuItem::with_id("open", format!("Open SkyNet	{}", settings.borrow().show_hotkey), true, None),
            &MenuItem::with_id("settings", "Settings…", true, None),
            &MenuItem::with_id("history", "History…", true, None),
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
            let (pw, pillw, pill, panels) = (popover.as_weak(), pill_win.as_weak(), pill.clone(), panels.clone());
            let (cmds, talking, live_switch, replies, settings) =
                (cmds.clone(), talking.clone(), live_switch.clone(), replies.clone(), settings.clone());
            let settings_hide = settings_win.as_weak();
            let bind_first = bind_first.clone();
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
                while show_rx.try_recv().is_ok() {
                    if let Some(p) = pw.upgrade() {
                        if p.window().is_visible() {
                            trace("hidden (shortcut)", &p);
                            let _ = p.hide();
                            if let Some(w) = settings_hide.upgrade() {
                                let _ = w.hide();
                            }
                        } else {
                            show_popover(&p, dark_now(&settings.borrow()));
                        }
                    }
                }
                while let Ok(t) = talk_rx.try_recv() {
                    match t {
                        skynet_app::hotkey::Talk::Down => {
                            // Talking over SkyNet: it stops speaking, Live or not.
                            replies.hush();
                            if !lock(&live_switch).allows_talk() || talking.borrow().is_some() {
                                continue; // Live already listens
                            }
                            // Voice off: nothing could turn the words into a request.
                            // Background: its app must be there, the session bound to it.
                            let s = settings.borrow().clone();
                            let blocked = s.mode_problem()
                                .or_else(|| voice::talk_blocked(&s.stt).map(str::to_owned))
                                .or_else(|| bind_first(&s));
                            if let Some(why) = blocked {
                                if let Some(p) = pw.upgrade() {
                                    p.set_message(why.into());
                                    if system::on_screen(POPOVER_TITLE) != Some(true) {
                                        show_popover(&p, dark_now(&settings.borrow()));
                                    }
                                }
                                continue;
                            }
                            match listen(&cmds, &settings.borrow().mic_device, true) {
                                Ok(l) => {
                                    *talking.borrow_mut() = Some(l);
                                    if let Some(p) = pw.upgrade() {
                                        p.set_talking(true);
                                    }
                                }
                                Err(e) => {
                                    if let Some(p) = pw.upgrade() {
                                        p.set_message(e.into());
                                    }
                                }
                            }
                        }
                        skynet_app::hotkey::Talk::Up => {
                            if let Some(p) = pw.upgrade() {
                                p.set_talking(false);
                            }
                            let Some(l) = talking.borrow_mut().take() else { continue };
                            // Off the UI thread: the microphone takes a moment to close.
                            let pw = pw.clone();
                            std::thread::spawn(move || {
                                if !l.finish() {
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(p) = pw.upgrade() {
                                            p.set_message("Hold Ctrl+Space while you talk, then let go.".into());
                                        }
                                    });
                                }
                            });
                        }
                    }
                }
                while let Ok(id) = tray_rx.try_recv() {
                    let Some(p) = pw.upgrade() else { continue };
                    match id.as_str() {
                        // By what Windows shows, not only what the toolkit believes.
                        "toggle"
                            if skynet_app::tray::toggle(p.window().is_visible(), system::on_screen(POPOVER_TITLE))
                                == Toggle::Hide =>
                        {
                            hide_popover(&p, "tray");
                        }
                        "toggle" | "open" => show_popover(&p, dark_now(&settings.borrow())),
                        "settings" => p.invoke_open_settings(),
                        "history" => panels.show_history(),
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
                                show_pill(&w, dark_now(&settings.borrow()));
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
                sync_onboarding(&w, &flow.borrow(), keys.as_ref(), &s, &lock(statuses()));
                let dark = dark_now(&s);
                w.global::<Theme>().set_dark(dark);
                let shown = w.window().is_visible();
                let _ = w.show();
                if !shown {
                    fit(w.window(), 600.0, 660.0);
                }
                system::title_bar("Set up SkyNet", dark);
                system::to_front("Set up SkyNet");
            })
        };
        {
            let (sw, ow, flow2, keys2) = (settings_win.as_weak(), onboard.as_weak(), flow.clone(), keys.clone());
            KEY_REDRAW.with(|h| {
                *h.borrow_mut() = Some(Box::new(move || {
                    let st = lock(statuses()).clone();
                    if let Some(w) = sw.upgrade() {
                        sync_setting_keys(&w, keys2.as_ref(), &st);
                    }
                    if let (Some(w), Ok(f)) = (ow.upgrade(), flow2.try_borrow()) {
                        sync_setup_keys(&w, &f, keys2.as_ref(), &st);
                    }
                }))
            });
            let (ow, flow2, keys2) = (onboard.as_weak(), flow.clone(), keys.clone());
            onboard.on_voice_changed(move |_| {
                if let (Some(w), Ok(f)) = (ow.upgrade(), flow2.try_borrow()) {
                    sync_setup_keys(&w, &f, keys2.as_ref(), &lock(statuses()));
                }
            });
            let keys2 = keys.clone();
            onboard.on_test_key(move |env, value| test_key(env.to_string(), value.to_string(), keys2.clone()));
            let keys2 = keys.clone();
            onboard.on_save_key(move |env, value| {
                let ok = providers::save(&env, &value, keys2.as_ref(), &mut lock(statuses())).is_ok();
                redraw_keys();
                ok
            });
            let keys2 = keys.clone();
            onboard.on_remove_key(move |env| {
                let _ = providers::remove(&env, keys2.as_ref(), &mut lock(statuses()));
                redraw_keys();
            });
        }
        // The UI's choices into the flow, before any move.
        fn read_back(w: &Onboarding, f: &mut Flow) {
            f.voice = w.get_voice_index().clamp(0, onboarding::NO_VOICE as i32) as usize;
            f.at_login = w.get_at_login();
        }
        {
            let (w, flow, settings, keys, start, path) =
                (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone(), start.clone(), settings_path.clone());
            let (pw, sp) = (popover.as_weak(), speech.clone());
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
                        show_popover(&p, dark_now(&s));
                    }
                    // On this computer was picked: its model downloads now.
                    if let Some(m) = speech_model::after_setup(&s.stt, &speech_model::models_root_now()) {
                        sp.download(m.spec, true);
                    }
                    if let (Err(e), Some(p)) = (done, pw.upgrade()) {
                        p.set_message(e.into());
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
                sync_onboarding(&w, &f, keys.as_ref(), &s, &lock(statuses()));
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
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow(), &lock(statuses()));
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
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow(), &lock(statuses()));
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
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow(), &lock(statuses()));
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
                        let dark = dark_now(&s);
                        start(s); // a no-op when the brain already runs these settings
                        if let Some(p) = pw.upgrade() {
                            show_popover(&p, dark);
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
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow(), &lock(statuses()));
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
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow(), &lock(statuses()));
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
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow(), &lock(statuses()));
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
                sync_onboarding(&w, &f, keys.as_ref(), &settings.borrow(), &lock(statuses()));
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
                    // Through the session's queue like every mode change, so
                    // a Background Prepare already queued cannot be overtaken
                    // (its failure comes back as the session's Disconnected).
                    let (sup, keys) = (sup.clone(), keys.clone());
                    let prepare = Cmd::Prepare(Box::new(move || prepare_target(&sup, &keys, &dry).map(Some)));
                    let sent = cmds
                        .send(prepare)
                        .and_then(|_| cmds.send(Cmd::Ask(onboarding::TRY_TEXT.into())))
                        .map_err(|_| "the session has ended".to_string());
                    if let Err(e) = sent {
                        let _ = slint::invoke_from_event_loop(move || to_try(&Event::Error(e)));
                    }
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
        // Settings > Appearance, live: every window takes the new look at
        // once. With System, a change in Windows shows within two seconds
        // (and each window checks again when it is shown).
        let apply_theme = {
            let (pw, pillw, sw, ow, cw) =
                (popover.as_weak(), pill_win.as_weak(), settings_win.as_weak(), onboard.as_weak(), consent_win.as_weak());
            let panels = panels.clone();
            Rc::new(move |dark: bool| {
                if let Some(w) = pw.upgrade() {
                    w.global::<Theme>().set_dark(dark);
                }
                if let Some(w) = pillw.upgrade() {
                    w.global::<Theme>().set_dark(dark);
                }
                if let Some(w) = sw.upgrade() {
                    w.global::<Theme>().set_dark(dark);
                }
                if let Some(w) = ow.upgrade() {
                    w.global::<Theme>().set_dark(dark);
                }
                if let Some(w) = cw.upgrade() {
                    w.global::<Theme>().set_dark(dark);
                }
                panels.set_dark(dark);
                for title in TITLES {
                    system::title_bar(title, dark);
                }
            })
        };
        {
            let (settings, path, apply, sw) = (settings.clone(), settings_path.clone(), apply_theme.clone(), settings_win.as_weak());
            settings_win.on_theme_changed(move |i| {
                let (saved, dark) = {
                    let mut s = settings.borrow_mut();
                    s.theme = THEMES.get(i.max(0) as usize).copied().unwrap_or("system").to_string();
                    (s.save(&path), dark_now(&s))
                };
                apply(dark);
                if let (Err(e), Some(w)) = (saved, sw.upgrade()) {
                    w.set_save_status(e.into());
                }
            });
        }
        let theme_timer = slint::Timer::default();
        {
            let (settings, apply) = (settings.clone(), apply_theme.clone());
            let last = std::cell::Cell::new(dark_now(&settings.borrow()));
            theme_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
                let Ok(s) = settings.try_borrow() else { return };
                let dark = dark_now(&s);
                drop(s);
                if dark != last.replace(dark) {
                    apply(dark);
                }
            });
        }
        apply_theme(dark_now(&settings.borrow()));
        if onboarding::needed(&settings.borrow()) {
            open_onboarding();
        } else {
            start(settings.borrow().clone());
            if !tray_only {
                // Once the event loop runs: shown before it, Windows counted
                // the popover as visible but nothing was drawn until a click.
                let (pw, settings) = (popover.as_weak(), settings.clone());
                slint::Timer::single_shot(Duration::from_millis(200), move || {
                    if let Some(p) = pw.upgrade() {
                        show_popover(&p, dark_now(&settings.borrow()));
                    }
                });
            }
        }
        slint::run_event_loop_until_quit().map_err(|e| e.to_string())?;
        if let Some(l) = lock(&streaming).take() {
            l.cancel(); // the microphone closes; Quit ends Live at the brain
        }
        // Let the session end before the process does: dropping its client
        // lets go of any key or button Drive still holds.
        pill.dismiss();
        let _ = cmds.send(Cmd::Quit);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !session_thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        sup.lock().unwrap_or_else(|e| e.into_inner()).stop();
        Ok(())
    }
}
