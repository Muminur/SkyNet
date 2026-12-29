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
        skynet_app::applog::line(&format!("ended with an error: {e}"));
        // No console and perhaps no window yet: without a box the app would
        // just not be there. (Never from the installer's one-shot starts.)
        if !skynet_app::instance::one_shot(&std::env::args().collect::<Vec<_>>()) {
            app::tell(&format!("SkyNet had to stop: {e}\n\nThe log is {}.", skynet_app::paths::logs_dir().join("app.log").display()), true);
        }
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use std::rc::Rc;
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use skynet_app::pill::Pill;
    use skynet_app::providers::{self, Statuses};
    use skynet_app::secrets::{CredentialStore, KEYS, KeyStore};
    use skynet_app::session::{self, Cmd, ConnectError, Event, Parts, Target, TargetCheck};
    use skynet_client_core::privacy::TargetBinding;
    use skynet_app::supervisor::{Again, BrainConfig, ProcessSpawner, Supervisor, brain_exe};
    use skynet_app::onboarding::{self, Flow, Leave, Step};
    use skynet_app::settings::{MODES, THEMES};
    use skynet_app::changes::{self, Changes, Why};
    use skynet_app::{Settings, disclosure, drive, instance, live, login, paths, popover, speech_model, targets, voice};
    use skynet_app::ui::{
        AgentRow, ConfirmPill, Disclosure, DriveConsent, KeyRowData, LiveTurn, Onboarding, Popover, Row, SettingsWindow,
        Theme,
    };
    use skynet_app::tray::Toggle;
    use skynet_app::{history, journal::Journal, memory::MemoryStore, notes, panels};
    use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

    /// A plain Windows message box, for what must be said when no window of
    /// SkyNet can. Waits for OK.
    pub fn tell(text: &str, error: bool) {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW};
        let icon = if error { MB_ICONERROR } else { MB_ICONWARNING };
        // SAFETY: a modal box with owned strings and no owner window.
        unsafe {
            MessageBoxW(None, &windows::core::HSTRING::from(text), windows::core::w!("SkyNet"), MB_OK | MB_SETFOREGROUND | icon);
        }
    }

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
            use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
            // SAFETY: plain GDI calls on a window of this process (never
            // another program's of the same title); every handle made here is
            // released before returning.
            unsafe {
                let hwnd = ours(title).ok_or_else(|| format!("no window of this app titled {title}"))?;
                let mut r = RECT::default();
                GetWindowRect(hwnd, &mut r).map_err(|e| e.to_string())?;
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                let screen = GetDC(None);
                let mem = CreateCompatibleDC(Some(screen));
                let bmp = CreateCompatibleBitmap(screen, w, h);
                let old = SelectObject(mem, bmp.into());
                let printed = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(2)).as_bool();
                let mut info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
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

        /// Bring this app's window titled `title` to the front, out of the
        /// taskbar when it is minimized. Windows allows it right after a
        /// click on our tray icon.
        pub fn to_front(title: &str) {
            use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
            if let Some(h) = ours(title) {
                unminimize(title);
                // SAFETY: activates our own window.
                unsafe {
                    let _ = SetForegroundWindow(h);
                }
            }
        }

        /// This app's window `title` out of the taskbar, if it is minimized.
        pub fn unminimize(title: &str) {
            use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, ShowWindow};
            if let Some(h) = ours(title) {
                // SAFETY: changes the show state of our own window.
                unsafe {
                    if IsIconic(h).as_bool() {
                        let _ = ShowWindow(h, SW_RESTORE);
                    }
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

        /// Whether Windows shows this app's window `title`, minimized not
        /// counting (None: not found).
        pub fn on_screen(title: &str) -> Option<bool> {
            use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
            // SAFETY: reads two flags of our own window.
            ours(title).map(|h| unsafe { skynet_app::tray::on_screen(IsWindowVisible(h).as_bool(), IsIconic(h).as_bool()) })
        }

        /// Whether the pointer is over this app's window `title`, asked of
        /// Windows: the toolkit does not say it left a window that was hidden.
        pub fn pointer_over(title: &str) -> bool {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
            let Some(h) = ours(title) else { return false };
            let (mut r, mut p) = (RECT::default(), POINT::default());
            // SAFETY: reads the pointer's place and our own window's.
            let known = unsafe { GetWindowRect(h, &mut r).is_ok() && GetCursorPos(&mut p).is_ok() };
            known && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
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

        /// Maximize (as Win+Up does) or restore this app's window `title`
        /// (`--shots`, to see that a window Windows makes large paints whole).
        pub fn maximize(title: &str, on: bool) {
            use windows::Win32::UI::WindowsAndMessaging::{SW_MAXIMIZE, SW_RESTORE, ShowWindow};
            if let Some(h) = ours(title) {
                // SAFETY: changes the show state of our own window.
                unsafe {
                    let _ = ShowWindow(h, if on { SW_MAXIMIZE } else { SW_RESTORE });
                }
            }
        }

        /// Whether this app's window `title` is maximized.
        pub fn zoomed(title: &str) -> bool {
            use windows::Win32::UI::WindowsAndMessaging::IsZoomed;
            // SAFETY: reads the show state of our own window.
            ours(title).is_some_and(|h| unsafe { IsZoomed(h).as_bool() })
        }

        /// A panel, not a document: this app's window `title` loses its
        /// maximize box, so Win+Up, a double click or Snap cannot maximize
        /// it. Minimize and close stay as they are.
        pub fn no_maximize(title: &str) {
            use windows::Win32::UI::WindowsAndMessaging::{
                GWL_STYLE, GetWindowLongPtrW, IsZoomed, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_MAXIMIZEBOX,
            };
            let Some(h) = ours(title) else { return };
            // SAFETY: reads and narrows the style of our own window, then
            // asks Windows to apply it; a maximized one is restored first.
            unsafe {
                if IsZoomed(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let style = GetWindowLongPtrW(h, GWL_STYLE);
                let without = style & !(WS_MAXIMIZEBOX.0 as isize);
                if without != style {
                    SetWindowLongPtrW(h, GWL_STYLE, without);
                    let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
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

        /// The primary monitor's scale now (1.25 at 120 dpi). (The screen
        /// DC's dpi is the one Windows had at sign-in.)
        pub fn screen_scale() -> f32 {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
            // SAFETY: looks a monitor up; the primary one has the origin.
            scale_of(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) })
        }

        /// `m`'s scale now.
        fn scale_of(m: windows::Win32::Graphics::Gdi::HMONITOR) -> f32 {
            use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
            let (mut x, mut y) = (0u32, 0u32);
            // SAFETY: fills both numbers.
            let r = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
            if r.is_ok() && x > 0 { x as f32 / 96.0 } else { 1.0 }
        }

        /// The monitor under the pointer, where the person is: its work area
        /// in physical pixels and its scale. The primary one if it is unknown.
        pub fn pointer_monitor() -> ((i32, i32, i32, i32), f32) {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
            use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
            let mut at = POINT::default();
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            // SAFETY: fills `at`, then `info`, whose size is set.
            unsafe {
                if GetCursorPos(&mut at).is_ok() {
                    let m = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
                    if GetMonitorInfoW(m, &mut info).as_bool() {
                        let r = info.rcWork;
                        return ((r.left, r.top, r.right, r.bottom), scale_of(m));
                    }
                }
            }
            (work_area(), screen_scale())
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

    /// What a logical pixel of `w` is on a monitor of scale `monitor`: that,
    /// or the scale the toolkit was told to draw at. (The window's own can be
    /// that of the monitor it was on before, or 1.0 just after it is shown.)
    fn scale(w: &slint::Window, monitor: f32) -> f32 {
        if std::env::var_os("SLINT_SCALE_FACTOR").is_some() { w.scale_factor() } else { monitor }
    }

    /// The space a window may take on the primary screen, in logical pixels:
    /// the work area less a margin and a title bar.
    fn room(w: &slint::Window, framed: bool) -> (f32, f32) {
        let sf = scale(w, system::screen_scale());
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
        let sf = scale(w, system::screen_scale());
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
        // Through `applog`, so this and the session's lines share one lock.
        skynet_app::applog::line(&format!(
            "popover {what}: toolkit {}, windows {:?}",
            p.window().is_visible(),
            system::on_screen(POPOVER_TITLE)
        ));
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

    /// The popover is a panel, never full screen: when Windows maximizes it
    /// anyway (Win+Up, Snap) it is put back at once, and after any change of
    /// size the whole window is drawn again, never left part unpainted.
    fn keep_panel(p: &Popover) {
        let pw = p.as_weak();
        p.on_resized(move || {
            let pw = pw.clone();
            // After the toolkit has taken the new size in, not inside it.
            slint::Timer::single_shot(Duration::from_millis(0), move || {
                if system::zoomed(POPOVER_TITLE) {
                    system::maximize(POPOVER_TITLE, false);
                }
                if let Some(p) = pw.upgrade() {
                    p.window().request_redraw();
                }
            });
        });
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
        system::unminimize(POPOVER_TITLE); // before it is sized
        system::no_maximize(POPOVER_TITLE);
        let (_, rh) = room(p.window(), false);
        let (w, h) = (400.0f32, 560.0f32.min(rh).max(420.0));
        p.window().set_size(slint::LogicalSize::new(w, h));
        // From the size asked for: the window's own may not have caught up.
        let sf = scale(p.window(), system::screen_scale());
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

    /// `text` in the popover, shown if it is hidden: the person did something
    /// (a push to talk) that got no answer elsewhere.
    fn say(p: &Popover, text: &str, dark: bool) {
        p.set_message(text.into());
        if system::on_screen(POPOVER_TITLE) != Some(true) {
            show_popover(p, dark);
        }
    }

    /// The confirm pill's title (ui.rs): how Windows finds its window.
    const PILL_TITLE: &str = "SkyNet asks";

    /// The confirm pill at the bottom centre of the monitor the pointer is
    /// on, above the taskbar, as tall as its question.
    fn show_pill(w: &ConfirmPill, dark: bool) {
        w.global::<Theme>().set_dark(dark);
        w.window().set_size(slint::LogicalSize::new(460.0, w.get_wanted_height()));
        let _ = w.show();
        let height = w.get_wanted_height();
        w.window().set_size(slint::LogicalSize::new(460.0, height));
        let ((left, _, right, bottom), monitor) = system::pointer_monitor();
        let sf = scale(w.window(), monitor);
        let (pw, ph) = ((460.0 * sf) as i32, (height * sf) as i32);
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
        // The Live picker with each model's key, and the chosen company's
        // permission and words (Settings > Voice).
        let has = |k: &str| keys.get(k).ok().flatten().is_some_and(|v| !v.trim().is_empty());
        let rows: Vec<SharedString> = live::picker_rows(has).into_iter().map(SharedString::from).collect();
        w.set_live_names(ModelRc::new(VecModel::from(rows)));
        w.set_live_index(providers::index_of(providers::LIVE, &live_spec) as i32);
        let t = live::voice_texts(&live_spec);
        w.set_live_company(t.company.into());
        w.set_live_allow(t.allow.into());
        w.set_live_allow_note(t.allow_note.into());
        w.set_live_help(t.help.into());
        let any = KEYS.get(w.get_key_index().max(0) as usize).or(KEYS.first());
        w.set_any_key(key_row(providers::row(any, keys, st)));
    }

    /// The pickers' rows (each ends with "Custom").
    fn fill_pickers(w: &SettingsWindow) {
        let model =
            |v: Vec<String>| ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()));
        w.set_planner_names(model(providers::rows(providers::PLANNERS)));
        w.set_decider_names(model(providers::rows(providers::DECIDERS)));
        w.set_key_names(model(KEYS.iter().map(|k| k.label.to_string()).collect()));
    }

    /// Setup's key rows: the chosen model's and the chosen voice's.
    fn sync_setup_keys(w: &Onboarding, f: &Flow, keys: &dyn KeyStore, st: &Statuses) {
        w.set_model_key(key_row(providers::row(f.chosen().key(), keys, st)));
        // (-1, the speech to text of Settings' own: no key is asked for it.)
        let voice = usize::try_from(w.get_voice_index()).unwrap_or(usize::MAX);
        let spec = onboarding::VOICES.get(voice).map_or("", |v| v.1);
        w.set_voice_key(key_row(providers::row_for(spec, keys, st)));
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

    thread_local! {
        /// Takes what the talk keys report (UI thread only).
        static TAKE_TALK: std::cell::RefCell<Option<Rc<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    }

    thread_local! {
        /// Ends a push to talk that is open, unsent (UI thread only).
        static END_TALK: std::cell::RefCell<Option<Rc<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    }

    /// The talk keys went down or came up: the UI thread takes it now, not at
    /// the next look of its timer. From any thread.
    fn talk_came() {
        let _ = slint::invoke_from_event_loop(|| {
            let take = TAKE_TALK.with_borrow(|t| t.clone());
            if let Some(take) = take {
                take();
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
        let run = providers::test_started(&env, &mut lock(st));
        redraw_keys();
        let _ = std::thread::Builder::new().name("skynet-key-test".into()).spawn(move || {
            let v = providers::test(&env, &value, keys.as_ref(), &skynet_app::update_win::KeyProbe);
            providers::test_ended(&env, run, &value, &v, &mut lock(st));
            drop(value);
            skynet_app::applog::line(&providers::log_line(&env, &v));
            let _ = slint::invoke_from_event_loop(redraw_keys);
        });
    }

    /// Replace or Cancel on a key row (`providers::forget_status`).
    fn forget_key_status(env: SharedString) {
        providers::forget_status(&env, &mut lock(statuses()));
        redraw_keys();
    }

    /// Onboarding as `f` stands.
    fn sync_onboarding(w: &Onboarding, f: &Flow, keys: &dyn KeyStore, s: &Settings, st: &Statuses) {
        let model = |v: Vec<SharedString>| ModelRc::new(VecModel::from(v));
        w.set_points(model(disclosure::POINTS.iter().map(|p| (*p).into()).collect()));
        w.set_providers(model(onboarding::PROVIDERS.iter().map(|p| p.label.into()).collect()));
        // A tab as wide as its label needs ("OpenRouter" was cut off).
        let labels: Vec<&str> = onboarding::PROVIDERS.iter().map(|p| p.label).collect();
        w.set_provider_edges(ModelRc::new(VecModel::from(onboarding::tab_edges(&labels))));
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
        w.set_voice_index(f.voice_index());
        sync_setup_keys(w, f, keys, st);
        w.set_at_login(f.at_login);
        w.set_leave_note(f.leave_note(s, onboarding::left_download(s, speech_model::models_root_now)).into());
    }

    /// Onboarding's Try it as it stands: the line and the planned steps.
    fn sync_trial(w: &Onboarding, f: &Flow) {
        w.set_trying(f.trial.running());
        w.set_try_line(f.trial.line().into());
        let planned: Vec<SharedString> = f.trial.planned.iter().take(8).map(|l| l.as_str().into()).collect();
        w.set_planned(ModelRc::new(VecModel::from(planned)));
    }

    thread_local! {
        /// What the popover's message offers to do (UI thread only), for its buttons.
        static OFFER: std::cell::RefCell<Option<popover::Offer>> = const { std::cell::RefCell::new(None) };
    }

    /// The popover's message with buttons for what it asks (`offer`), shown
    /// only while this message is: a later message hides them.
    fn show_offer(p: &Popover, text: &str, offer: Option<popover::Offer>) {
        p.set_message(text.into());
        let (main, other) = offer.map(popover::Offer::buttons).unwrap_or(("", ""));
        p.set_offer_for(text.into());
        p.set_offer(main.into());
        p.set_offer_alt(other.into());
        OFFER.with(|h| *h.borrow_mut() = offer);
    }

    /// The offer the popover's buttons stand for, if it is still shown.
    fn taken_offer(p: &Popover) -> Option<popover::Offer> {
        let shown = p.get_offer_for() == p.get_message() && !p.get_offer().is_empty();
        OFFER.with(|h| h.borrow_mut().take()).filter(|_| shown)
    }

    thread_local! {
        /// Onboarding's Try it follows the session's events too (UI thread only).
        #[allow(clippy::type_complexity)]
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

    /// The popover's task list as the window draws it.
    fn task_rows(shown: Vec<popover::Shown>) -> ModelRc<Row> {
        let rows: Vec<Row> = shown
            .into_iter()
            .map(|t| {
                let plan: Vec<SharedString> = t.plan.into_iter().map(SharedString::from).collect();
                Row {
                    title: t.title.into(),
                    state: t.state.into(),
                    word: t.word.into(),
                    detail: t.detail.into(),
                    plan: ModelRc::new(VecModel::from(plan)),
                }
            })
            .collect();
        ModelRc::new(VecModel::from(rows))
    }

    /// What the popover shows in a `--shots` picture.
    #[derive(Clone, Copy)]
    enum Sample {
        /// Background on Notepad, with a few tasks.
        Tasks,
        /// Background's app (Task Manager) is not open: the banner under the
        /// picker, no tasks yet.
        Closed,
        /// The same with tasks, and a long message from the brain.
        ClosedLong,
        /// Live on in Background, with its transcript, tasks and a message.
        Live,
        /// Dry-run, with the running task's second line from the brain, a
        /// finished Dry-run task ("Planned") and one that acted ("Done").
        Planned,
        /// Drive with tasks and a long message: in the shortest window the
        /// warning under the mode stays while the other hints go.
        Drive,
        /// Live asks first (the longest question: local speech to text), with
        /// Use and Cancel under it: the whole question stays readable.
        Offer,
    }

    fn popover_sample(w: &Popover, sample: Sample) {
        use skynet_app::ui::LiveTurn;
        let app = |exe: &str, description: &str| notes::RunningApp { exe: exe.into(), description: Some(description.into()) };
        // Task Manager ran once, so it is named as people know it after it closed.
        targets::remember(&targets::picker(&[app("Taskmgr", "Task Manager")], &[], "", None));
        let running = [app("notepad", "Notepad"), app("WindowsTerminal", "Windows Terminal")];
        let chosen = if matches!(sample, Sample::Tasks | Sample::Live) { "notepad" } else { "Taskmgr" };
        let pick = targets::picker(&running, &["skynet"], chosen, Some(&targets::label(chosen)));
        let model = |v: Vec<String>| {
            ModelRc::new(VecModel::from(v.into_iter().map(slint::SharedString::from).collect::<Vec<_>>()))
        };
        w.set_mode_index(1);
        w.set_app_name(chosen.into());
        w.set_target_apps(model(pick.names));
        w.set_target_keys(model(pick.keys));
        w.set_target_index(pick.index as i32);
        // The tasks as the session lists them, worded as the app words them:
        // (title, state, the mode it ran in, what the brain says it is doing).
        let task = |title: &str, state: &str, mode: &str, detail: &str| popover::Shown {
            id: String::new(),
            title: title.into(),
            state: state.into(),
            word: history::state_word_for(state, mode).into(),
            detail: detail.into(),
            plan: vec![],
        };
        let planned = ["Would press win", "Would type \"•••••••\"", "Would wait 800 ms", "Would press enter"];
        let rows = match sample {
            Sample::Closed => vec![],
            Sample::Planned => vec![
                task("Search for Jev in the directory", "active", "dry-run", "Typing in Search"),
                popover::Shown {
                    plan: planned.map(String::from).to_vec(),
                    ..task("Open the Downloads folder", "done", "dry-run", "")
                },
                task("Rename the report to Q4 final", "done", "background", ""),
                task("Open the Settings app", "stopped", "dry-run", ""),
            ],
            _ => vec![
                task("Search for Jev in the directory", "active", "background", ""),
                task("Open the Downloads folder", "done", "background", ""),
                task("Rename the report to Q4 final", "stopped", "background", ""),
            ],
        };
        w.set_tasks(task_rows(rows));
        match sample {
            Sample::Planned => w.set_mode_index(0),
            Sample::Drive => w.set_mode_index(3),
            _ => {}
        }
        let long = "Model call failed (openai:gpt-6-luna): the request timed out after 60 seconds. Check your connection, \
                    then try again. If it keeps happening, open Settings, press Test key next to the model's key, and pick \
                    another model if the key does not work. SkyNet kept your request, and nothing was sent to the app.";
        let (status, message) = match sample {
            Sample::Tasks => ("Waiting for you".to_string(), String::new()),
            Sample::Closed => (
                skynet_app::explain::target_status(chosen),
                skynet_app::explain::target_missing(chosen, &[]).unwrap_or_default(),
            ),
            Sample::ClosedLong => (skynet_app::explain::target_status(chosen), long.to_string()),
            Sample::Live | Sample::Drive => ("Ready".to_string(), long.to_string()),
            Sample::Planned => ("Working".to_string(), String::new()),
            Sample::Offer => {
                let s = Settings { stt: "parakeet:v3".into(), live_provider: live::Company::Gemini.spec().into(), ..Settings::default() };
                let live::Start::Ask { text, .. } = live::start(&s, |_| true) else { unreachable!("Live asks first") };
                ("Ready".to_string(), text)
            }
        };
        w.set_status(status.into());
        w.set_message(message.clone().into());
        // The question's buttons, with that question only.
        let (main, other) =
            if matches!(sample, Sample::Offer) { popover::Offer::UseLive(live::Company::Gemini).buttons() } else { ("", "") };
        w.set_offer_for(message.into());
        w.set_offer(main.into());
        w.set_offer_alt(other.into());
        // Live (the header says Listening: the microphone is open) with a
        // conversation; the other samples are quiet.
        let live = matches!(sample, Sample::Live);
        w.set_live(live);
        w.set_live_detail(if live { "Listening and watching" } else { "" }.into());
        let turn = |who: &str, text: &str, done: bool| LiveTurn { who: who.into(), text: text.into(), done };
        let turns = if live {
            vec![
                turn("You", "Open the Downloads folder and rename the report to Q4 final.", true),
                turn("SkyNet", "Opening Downloads now. I see the report; renaming it.", true),
                turn("You", "Then search for Jev in the directory.", false),
            ]
        } else {
            vec![]
        };
        w.set_transcript(ModelRc::new(VecModel::from(turns)));
    }

    /// `--shots DIR`: every window with sample content, light then dark,
    /// saved as PNGs; then quit. Nothing is started or sent: no brain, no
    /// session, no network, and settings.json is neither read nor written.
    fn shots(dir: std::path::PathBuf) -> Result<(), String> {
        use skynet_app::ui::{HistoryRow, HistoryWindow, MemoryWindow, NoteApp, StepRow};
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let model = |v: &[&str]| ModelRc::new(VecModel::from(v.iter().map(|t| SharedString::from(*t)).collect::<Vec<_>>()));
        let popover = Popover::new().map_err(|e| e.to_string())?;
        keep_panel(&popover);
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
        let works = providers::Status { text: "The key works: Anthropic accepted it.".into(), tested: true, ..Default::default() };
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
        settings.set_show_hotkey(skynet_app::shortcut::DEFAULT.into());
        settings.set_update_checked("2 hours ago".into());
        settings.set_update_status("SkyNet is up to date.".into());
        settings.set_save_status("Saved. SkyNet reconnects with the new settings.".into());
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
                word: history::state_word(state).into(),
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
            history_w.set_page_label("3 tasks".into());
            history_w.set_selected("t2".into());
            history_w.set_detail_title("Open the Downloads folder".into());
            history_w.set_detail_meta("Today 13:47 · Background · 4 actions · 4.0 s · Done".into());
            history_w.set_detail_notes("Opened Downloads from the navigation pane.".into());
            let step = |n: &str, words: &str, line: &str, ok: bool| StepRow { n: n.into(), words: words.into(), line: line.into(), ok };
            history_w.set_steps(ModelRc::new(VecModel::from(vec![
                step("1", "Click Downloads in the navigation pane", "click_element 14", true),
                step("2", "Wait for the folder to open", "wait 0.5", true),
                step("3", "Pressed enter", "press enter · the window was busy", false),
                step("4", "Said \"Downloads is open.\"", "say \"Downloads is open.\"", true),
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
                ($w:expr, $name:expr, $size:expr, $setup:expr) => {
                    shot!($w, $name, $size, $setup, None)
                };
                // `$click`: a place clicked first (an open picker's list).
                ($w:expr, $name:expr, $size:expr, $setup:expr, $click:expr) => {{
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
                    let click: Option<(f32, f32)> = $click;
                    if let Some((x, y)) = click {
                        let w = w.clone();
                        steps.push(Box::new(move || {
                            use slint::platform::{PointerEventButton, WindowEvent};
                            let w = w.upgrade().ok_or("gone")?;
                            let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Left);
                            w.window().dispatch_event(WindowEvent::PointerPressed { position, button });
                            w.window().dispatch_event(WindowEvent::PointerReleased { position, button });
                            Ok(())
                        }));
                    }
                    steps.push(Box::new(move || {
                        let w = w.upgrade().ok_or("gone")?;
                        snapshot(w.window(), &path)?;
                        if click.is_some() {
                            let text = SharedString::from(slint::platform::Key::Escape);
                            w.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text });
                            w.window().dispatch_event(slint::platform::WindowEvent::PointerExited);
                        }
                        w.hide().map_err(|e| e.to_string())
                    }));
                }};
            }
            shot!(popover, "popover", Some((400.0, 560.0)), |w: &Popover| popover_sample(w, Sample::Tasks));
            // Background's app is not open: its banner must not push the footer off.
            shot!(popover, "popover-app-closed", Some((400.0, 560.0)), |w: &Popover| popover_sample(w, Sample::Closed));
            shot!(popover, "popover-long-message", Some((400.0, 560.0)), |w: &Popover| popover_sample(w, Sample::ClosedLong));
            // Live's conversation and the shortest window the popover opens at.
            shot!(popover, "popover-live", Some((400.0, 560.0)), |w: &Popover| popover_sample(w, Sample::Live));
            shot!(popover, "popover-short", Some((400.0, 420.0)), |w: &Popover| popover_sample(w, Sample::ClosedLong));
            // Live's conversation and a message in the shortest window: the
            // task list keeps a row, and the buttons stay.
            shot!(popover, "popover-live-short", Some((400.0, 420.0)), |w: &Popover| popover_sample(w, Sample::Live));
            // Drive in the same window: its warning stays under the mode.
            shot!(popover, "popover-drive-short", Some((400.0, 420.0)), |w: &Popover| popover_sample(w, Sample::Drive));
            // Live asks first: the whole question and Use and Cancel, at the
            // height the popover opens at and in the shortest window.
            shot!(popover, "popover-live-offer", Some((400.0, 560.0)), |w: &Popover| popover_sample(w, Sample::Offer));
            shot!(popover, "popover-live-offer-short", Some((400.0, 420.0)), |w: &Popover| popover_sample(w, Sample::Offer));
            // Dry-run: a finished plan says Planned (what acted says Done), and
            // the running task has the brain's second line under its title.
            shot!(popover, "popover-planned", Some((400.0, 560.0)), |w: &Popover| popover_sample(w, Sample::Planned));
            // Voice off: no word of Ctrl+Space.
            shot!(popover, "popover-voice-off", Some((400.0, 560.0)), |w: &Popover| {
                popover_sample(w, Sample::Planned);
                w.set_voice_on(false);
            });
            // Background's picker open, with more apps than it shows at once.
            shot!(popover, "popover-picker", Some((400.0, 560.0)), |w: &Popover| {
                popover_sample(w, Sample::Tasks);
                w.set_voice_on(true);
                let names = (1..=14).map(|i| if i == 1 { "Notepad".into() } else { SharedString::from(format!("App {i}")) });
                w.set_target_apps(ModelRc::new(VecModel::from(names.collect::<Vec<_>>())));
                w.set_target_index(9);
            }, Some((120.0, 184.0)));
            // A short question, and the longest kind: shown whole.
            for (name, question) in [
                ("confirm-pill", "Press Send in Mail"),
                (
                    "confirm-pill-long",
                    "Type “Hello Sam, the report is attached. Please check…” on edit \"Message body, press Alt+F10 to \
                     exit\" in Microsoft Outlook — this sends a message to other people",
                ),
            ] {
                let (w, path) = (pill.as_weak(), dir.join(format!("{name}-{theme}.png")));
                let w2 = w.clone();
                steps.push(Box::new(move || {
                    let w = w2.upgrade().ok_or("gone")?;
                    w.set_summary(question.into());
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
            // The narrowest Settings, with a key still to paste, and an open picker.
            shot!(settings, "settings-narrow", Some((640.0, 560.0)), |w: &SettingsWindow| w.set_pane(2));
            shot!(settings, "settings-picker", Some((760.0, 560.0)), |w: &SettingsWindow| w.set_pane(1), Some((400.0, 126.0)));
            shot!(disclosure_w, "disclosure", None);
            shot!(consent_w, "drive-consent", None);
            shot!(history_w, "history", Some((780.0, 520.0)));
            shot!(memory_w, "memory", Some((560.0, 640.0)), |w: &MemoryWindow| w.set_confirm_note_app(-1));
            // One note asked about.
            shot!(memory_w, "memory-remove-note", Some((560.0, 640.0)), |w: &MemoryWindow| {
                w.set_confirm_note_app(0);
                w.set_confirm_note_line(1);
            });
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
            // A window Windows made large (maximized, Win+Up, a big
            // monitor): it paints whole, its content from the top left.
            if dark {
                const BIG: Option<(f32, f32)> = Some((1600.0, 1000.0));
                shot!(popover, "large-popover", BIG, |w: &Popover| popover_sample(w, Sample::Closed));
                // A long app name in the state: it is cut short, never pushed
                // over the buttons or the row below.
                shot!(popover, "popover-long-status", Some((400.0, 560.0)), |w: &Popover| {
                    popover_sample(w, Sample::Closed);
                    w.set_status(skynet_app::explain::target_status("Microsoft Visual Studio Code Insiders").into());
                });
                shot!(settings, "large-settings", BIG, |w: &SettingsWindow| {
                    w.set_pane(2);
                    w.set_theme_index(2);
                });
                shot!(history_w, "large-history", BIG);
                shot!(memory_w, "large-memory", BIG);
                shot!(disclosure_w, "large-disclosure", BIG);
                shot!(consent_w, "large-drive-consent", BIG);
                shot!(onboard, "large-onboarding", BIG, |w: &Onboarding| {
                    let s = Settings::default();
                    let f = Flow { step: onboarding::Step::Model, ..Flow::new(&s) };
                    sync_onboarding(w, &f, &skynet_app::secrets::MemoryStore::default(), &s, &Statuses::default());
                });
                // Maximized by Windows itself (our own window only): the panel
                // puts itself back (`keep_panel`); as it is on screen then, and
                // once more after a plain restore.
                let (w, path) = (popover.as_weak(), dir.join("maximized-popover-dark.png"));
                let w2 = w.clone();
                steps.push(Box::new(move || {
                    let w = w2.upgrade().ok_or("gone")?;
                    popover_sample(&w, Sample::Live);
                    w.global::<Theme>().set_dark(true);
                    w.show().map_err(|e| e.to_string())?;
                    let sf = w.window().scale_factor();
                    w.window().set_size(slint::PhysicalSize::new((400.0 * sf) as u32, (560.0 * sf) as u32));
                    // As `show_popover` does; ShowWindow maximizes even so.
                    system::no_maximize(POPOVER_TITLE);
                    system::maximize(POPOVER_TITLE, true);
                    Ok(())
                }));
                let restored = dir.join("restored-popover-dark.png");
                steps.push(Box::new(move || {
                    let (pw, ph, px) = system::capture(POPOVER_TITLE)?;
                    std::fs::write(&path, skynet_app::png::encode_rgba(pw, ph, &px)).map_err(|e| e.to_string())?;
                    system::maximize(POPOVER_TITLE, false);
                    Ok(())
                }));
                steps.push(Box::new(move || {
                    let (pw, ph, px) = system::capture(POPOVER_TITLE)?;
                    std::fs::write(&restored, skynet_app::png::encode_rgba(pw, ph, &px)).map_err(|e| e.to_string())?;
                    w.upgrade().ok_or("gone")?.hide().map_err(|e| e.to_string())
                }));
                // Settings may be maximized: it fills the screen, drawn whole.
                const SETTINGS_TITLE: &str = "SkyNet Settings";
                let (w, path) = (settings.as_weak(), dir.join("maximized-settings-dark.png"));
                let w2 = w.clone();
                steps.push(Box::new(move || {
                    let w = w2.upgrade().ok_or("gone")?;
                    w.set_pane(2);
                    w.global::<Theme>().set_dark(true);
                    w.show().map_err(|e| e.to_string())?;
                    let sf = w.window().scale_factor();
                    w.window().set_size(slint::PhysicalSize::new((760.0 * sf) as u32, (560.0 * sf) as u32));
                    system::maximize(SETTINGS_TITLE, true);
                    Ok(())
                }));
                steps.push(Box::new(move || {
                    let (pw, ph, px) = system::capture(SETTINGS_TITLE)?;
                    std::fs::write(&path, skynet_app::png::encode_rgba(pw, ph, &px)).map_err(|e| e.to_string())?;
                    system::maximize(SETTINGS_TITLE, false);
                    w.upgrade().ok_or("gone")?.hide().map_err(|e| e.to_string())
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

    /// Drive's consent dialog: its words, then on screen.
    fn fill_consent(w: &DriveConsent) {
        w.set_heading(drive::TITLE.into());
        w.on_closes(|key| drive::closes(&key));
        let points: Vec<SharedString> = drive::POINTS.iter().map(|p| (*p).into()).collect();
        w.set_points(ModelRc::new(VecModel::from(points)));
    }

    fn show_consent(w: &DriveConsent, dark: bool) {
        w.global::<Theme>().set_dark(dark);
        let _ = w.show();
        w.invoke_shown();
        system::title_bar("SkyNet Drive mode", dark);
        system::no_maximize("SkyNet Drive mode");
        system::to_front("SkyNet Drive mode");
    }

    /// The real microphone as a source of chunks for `voice::Listening`.
    struct MicChunks(skynet_windows::win::audio::Mic);

    impl voice::Chunks for MicChunks {
        fn recv(&mut self, wait: Duration) -> Result<Vec<u8>, std::sync::mpsc::RecvTimeoutError> {
            self.0.chunks.recv_timeout(wait)
        }

        fn closer(&self) -> Option<Box<dyn Fn() + Send>> {
            Some(Box::new(self.0.closer()))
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

    /// Live's microphone: one that goes away is replaced by the default one,
    /// and `lost` hears when there is none (`voice::Steady`).
    fn listen_live(
        cmds: &Sender<Cmd>,
        mic: &str,
        lost: impl FnOnce(String) + Send + 'static,
    ) -> Result<voice::Listening, String> {
        if std::env::var_os("SKYNET_MIC_WAV").is_some() {
            return listen(cmds, mic, false);
        }
        let mic = mic.to_string();
        let open = move || {
            let m = skynet_windows::win::audio::Mic::start_on(&mic).map_err(|e| format!("Microphone unavailable: {e}"))?;
            Ok::<_, String>(MicChunks(m))
        };
        let first = open()?;
        voice::Listening::start(voice::Steady::new(first, open, lost), cmds.clone(), false)
    }

    /// Turn Live off for `why`, from any thread: the PC was locked, or no
    /// microphone is left. Does nothing while Live is off.
    #[derive(Clone)]
    struct EndLive {
        switch: Arc<Mutex<live::Switch>>,
        streaming: Arc<Mutex<Option<voice::Listening>>>,
        cmds: Sender<Cmd>,
        popover: slint::Weak<Popover>,
    }

    impl EndLive {
        fn now(&self, why: String) {
            {
                let mut s = lock(&self.switch);
                if !s.active() {
                    return;
                }
                s.flip(false);
            }
            self.close_mic();
            let _ = self.cmds.send(Cmd::Live { on: false, speak: false });
            let me = self.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if lock(&me.switch).on() {
                    return; // the person turned it on again
                }
                me.close_mic(); // one that was just being opened
                if let Some(p) = me.popover.upgrade() {
                    p.set_live(false);
                    p.set_live_detail("".into());
                    p.set_message(why.into());
                }
            });
        }

        fn close_mic(&self) {
            if let Some(l) = lock(&self.streaming).take() {
                l.cancel();
            }
        }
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
            // Not under the lock: the installer's thread takes it when it ends.
            let job = lock(&self.job).take();
            if let Some(j) = job {
                j.cancel();
            }
            lock(&self.downloads).cancel();
            self.redraw();
        }

        /// Quit: the download ends, and its partial file goes.
        fn quit(&self) {
            if let Some(j) = lock(&self.job).take() {
                j.cancel_and_wait(Duration::from_secs(2));
            }
        }
    }

    /// The brain for the current settings and keys, then a session on it.
    fn prepare_target(sup: &Arc<Mutex<Supervisor>>, keys: &Arc<dyn KeyStore>, s: &Settings) -> Result<Target, String> {
        // Keys that cannot be read may have been removed or changed: the
        // brain that still holds the old ones ends.
        let env = skynet_app::brain_env(s, keys.as_ref()).inspect_err(|_| lock(sup).stop())?;
        // The app owns the brain it starts (Drive needs it): the same token
        // goes back to it in every session.create (`session::open`).
        let owner = Some(skynet_app::supervisor::owner_token().to_string()).filter(|t| !t.is_empty());
        let cfg = BrainConfig { exe: brain_exe(), env, log: paths::logs_dir().join("brain.log"), owner };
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
        let transport = {
            use skynet_client_core::transport::{PINGS, WsTransport};
            WsTransport::connect_watched(&t.url, Duration::from_secs(5), Some(PINGS)).map_err(ConnectError::Silent)?
        };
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
        session::check_target(&s.app, running_names, &rec, target_alive, skynet_windows::win::find_target)
    }

    /// What the popover says while Background's app is not there (its header
    /// says `Open <app>` by itself: `popover::status_after`).
    fn show_target_missing(p: &Popover, app: &str, why: &str) {
        let note = skynet_app::explain::target_missing(app, &running_names())
            .unwrap_or_else(|| skynet_app::explain::target_unavailable(app, why));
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

    /// The Background picker: the running apps by the names people know them
    /// by; the executable stem behind each row is what is stored and bound.
    fn show_targets(p: &Popover, selected: &str) {
        let running: Vec<notes::RunningApp> = skynet_windows::win::desktop::running_apps()
            .into_iter()
            .map(|a| notes::RunningApp { exe: a.exe, description: a.description })
            .collect();
        let pick = targets::picker(&running, &["skynet"], selected, Some(&targets::label(selected)));
        // So the status and the notes still name an app once it has closed.
        targets::remember(&pick);
        let model = |v: Vec<String>| {
            ModelRc::new(VecModel::from(v.into_iter().map(slint::SharedString::from).collect::<Vec<_>>()))
        };
        p.set_target_apps(model(pick.names));
        p.set_target_keys(model(pick.keys));
        p.set_target_index(pick.index as i32);
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == skynet_app::forget::FLAG) {
            skynet_app::applog::off(); // the log is among what goes
        }
        // A panic anywhere leaves its message and place in app.log: the app
        // has no console, so it would otherwise vanish without a word.
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            skynet_app::applog::line(&format!("panic: {info}"));
            skynet_app::journal::save_on_panic();
            default(info);
        }));
        if args.iter().any(|a| a == login::REMOVE_FLAG) {
            // The uninstaller: no window, no brain, no settings read.
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            return login::remove(&login::Registry, &exe);
        }
        if args.iter().any(|a| a == skynet_app::forget::FLAG) {
            // The uninstaller, "Remove my data" ticked: no window, no brain.
            let when = skynet_app::history::date_time(skynet_app::history::now_ms(), skynet_windows::win::desktop::utc_offset_s());
            let keys = || skynet_app::secrets::CredentialStore.delete_all();
            use skynet_app::{forget, paths};
            let used = [paths::data_dir(), paths::local_dir(), paths::brain_home()];
            return forget::run(forget::known_folder, &used, keys, &when);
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
        // One SkyNet at a time: a second start shows the first one's popover.
        let instance = match instance::only(instance::NAME, !tray_only, instance::PATIENCE)? {
            instance::Start::First(i) => i,
            instance::Start::Shown => return Ok(()),
            instance::Start::NoAnswer => {
                // (Started at sign-in: another one runs, which is all it wanted.)
                if !tray_only {
                    tell(instance::NO_ANSWER, false);
                }
                return Ok(());
            }
        };
        let instance = Rc::new(instance);
        let settings_path = paths::settings_file();
        paths::remove_left_over(&settings_path);
        // A Live model in the file SkyNet cannot run is replaced, and said once.
        let (mut saved, load_note, broken) = Settings::load_or_set_aside(&settings_path)?;
        if let Some(why) = broken {
            tell(&why, false);
        }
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
        keep_panel(&popover);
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
        let end_live = EndLive {
            switch: live_switch.clone(),
            streaming: streaming.clone(),
            cmds: cmds.clone(),
            popover: popover.as_weak(),
        };
        // Nobody is at a locked or sleeping PC: Live, which hears the room, ends.
        let _lock_watch = {
            let end_live = end_live.clone();
            let failed = |e: String| skynet_app::applog::line(&format!("Live will not end when the PC is locked: {e}"));
            let told = move |away| {
                if away {
                    end_live.now("Live mode turned itself off because this PC was locked or went to sleep.".into());
                }
            };
            skynet_windows::win::lockwatch::LockWatch::start(told, failed).inspect_err(|e| failed(e.clone()))
        };
        // History and Memory, kept on this PC; fed on the session's thread.
        let memory_on = settings.borrow().memory;
        let memory = MemoryStore::open(&paths::memory_file());
        let journal = Arc::new(Mutex::new(Journal::new(Some(paths::history_file()), memory, memory_on)));
        skynet_app::journal::autosave(&journal, skynet_app::journal::SAVE_EVERY);
        skynet_app::journal::keep_on_panic(&journal);
        let journal_end = journal.clone();
        let (journal_feed, memory_cmds) = (journal.clone(), cmds.clone());
        let weak = popover.as_weak();
        let rp = replies.clone();
        let (ls, st, tr) = (live_switch.clone(), streaming.clone(), transcript.clone());
        let downloading = speech.downloads.clone();
        // What went wrong at start (and why a task was stopped): said until
        // the connection that follows, and with it.
        let kept: Arc<Mutex<popover::Kept>> = Arc::default();
        if let Some(note) = load_note {
            popover.set_message(lock(&kept).add(note).into());
        }
        for note in panels::lock(&journal).take_notices() {
            popover.set_message(lock(&kept).add(note).into());
        }
        // When changed settings reach the session.
        let changes: Arc<Mutex<Changes>> = Arc::default();
        // The popover's tasks: this session's, and the finished ones before it.
        let task_list: Arc<Mutex<popover::TaskList>> = Arc::default();
        let sup = Arc::new(Mutex::new(Supervisor::new(Box::new(ProcessSpawner))));
        let hung = sup.clone();
        let (kept_ui, changes_ui) = (kept.clone(), changes.clone());
        let notify: session::Notify = Arc::new(move |e: Event| {
            if let Some(text) = panels::lock(&journal_feed).on_event(&e, history::now_ms()) {
                let _ = memory_cmds.send(Cmd::Memory(text));
            }
            if rp.on_event(&e) {
                return; // sound only
            }
            // Here, before the session tries again: it gets the new one.
            if let Some(stopped) = skynet_app::supervisor::heard(&hung, &e) {
                skynet_app::applog::line(&format!("the brain does not answer; stopped to start it again: {stopped}"));
                return;
            }
            let weak = weak.clone();
            let (ls, st, tr) = (ls.clone(), st.clone(), tr.clone());
            let task_list = task_list.clone();
            let downloading = downloading.clone();
            let (kept, changes) = (kept_ui.clone(), changes_ui.clone());
            let live_cmds = memory_cmds.clone();
            let _ = slint::invoke_from_event_loop(move || {
                lock(&changes).on_event(&e, Instant::now());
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
                // On at the brain with the switch off here: off there too.
                let stray = lock(&ls).stray(&e);
                if stray {
                    let _ = live_cmds.send(Cmd::Live { on: false, speak: false });
                }
                // New settings restarted the brain while Live was on: on
                // again only with the same company, agreed to; else off, and
                // said once the header's message is set below.
                let off_note = live::after_restart(&ls, &e, || {
                    p.set_live(true);
                    p.invoke_live_toggled(true);
                });
                // The header's word (Ready, Offline, Open <app>, the brain's
                // label): `popover::status_after` decides it.
                if let Some(status) = popover::status_after(&e) {
                    p.set_status(status.into());
                }
                // The task list: what finished stays listed when a new session
                // starts, each task is worded by the mode it ran in, and the
                // brain's second line goes to the one that runs.
                if let Some(shown) = lock(&task_list).on_event(&e) {
                    p.set_tasks(task_rows(shown));
                }
                match e {
                    Event::Connected { .. } => {
                        // A speech model still downloading stays said.
                        let working = lock(&downloading).working.and_then(speech_model::model);
                        if let Some(why) = off_note {
                            lock(&kept).add(why);
                        }
                        let mut note = lock(&kept).connected();
                        if note.is_empty() {
                            note = working.map(speech_model::started_note).unwrap_or_default();
                        }
                        p.set_message(note.into());
                    }
                    Event::Disconnected(m) => p.set_message(m.into()),
                    // The brain is fine: Background's app is not open.
                    Event::TargetMissing { app, why } => show_target_missing(&p, &app, &why),
                    Event::Label(_) | Event::Detail(_) | Event::Tasks(_) => {}
                    Event::Said(s) => p.set_message(s.into()),
                    // A finished Dry-run task did nothing: say so, and how to act.
                    Event::Task(t) => {
                        if let Some(note) = skynet_app::explain::after_task(&t.state, &t.mode)
                            && !p.get_message().contains(note)
                        {
                            let said = p.get_message();
                            let shown = if said.is_empty() { note.to_string() } else { format!("{said}\n{note}") };
                            p.set_message(shown.into());
                        }
                    }
                    // `session::run` has said why a stop stopped (`explain::brain_error`).
                    Event::Error(s) => p.set_message(s.into()),
                    Event::Note(s) => p.set_message(lock(&kept).add(s).into()),
                    e @ Event::NotSent(_) => {
                        if let Some(text) = e.gives_back() {
                            p.invoke_give_back(text.into());
                        }
                    }
                    Event::EndTalk => {
                        let end = END_TALK.with_borrow(|t| t.clone());
                        if let Some(end) = end {
                            end();
                        }
                    }
                    Event::Confirm
                    | Event::Voice(_)
                    | Event::BrainSilent(_)
                    | Event::Stopped
                    // (Under its task, in a Dry-run: `popover::TaskList`.)
                    | Event::Planned(_)
                    | Event::Step { .. }
                    | Event::Secret(_)
                    | Event::Clock { .. } => {}
                    Event::Live { on, error } => {
                        p.set_live_detail(if on && !stray { "Listening and watching" } else { "" }.into());
                        if let Some(e) = error {
                            p.set_message(format!("Live mode: {e}").into());
                        }
                    }
                    // The message just shown is fixed in Settings: its button.
                    Event::Fix(fix) => show_offer(&p, &p.get_message(), Some(popover::Offer::Settings(fix))),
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
            .spawn(move || session::run_with(rx, notify, session_pill, skynet_app::hotkey::escapes, move |t: &Target| connect(t, &session_bound)))
            .map_err(|e| e.to_string())?;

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
            tell: {
                let (pw, kept) = (popover.as_weak(), kept.clone());
                Box::new(move |note| {
                    // Kept too: the next connection must not wipe it unread.
                    lock(&kept).add(note.clone());
                    if let Some(p) = pw.upgrade() {
                        let said = p.get_message();
                        p.set_message(if said.is_empty() { note } else { format!("{said}\n{note}") }.into());
                    }
                })
            },
            untell: {
                let (pw, kept) = (popover.as_weak(), kept.clone());
                Box::new(move |note| {
                    lock(&kept).forget(&note);
                    if let Some(p) = pw.upgrade() {
                        p.set_message(popover::without(&p.get_message(), &note).into());
                    }
                })
            },
            replay: {
                let cmds = cmds.clone();
                Box::new(move |text| {
                    let _ = cmds.send(session::asked_now(Cmd::Replay(text)));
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

        // Setup (with the disclosure), once its window is there. It opens
        // from the event loop: who asks for it may be using the settings.
        type Opener = Rc<dyn Fn()>;
        let setup_window: Rc<std::cell::RefCell<Option<Opener>>> = Rc::default();
        let open_setup: Rc<dyn Fn()> = {
            let setup_window = setup_window.clone();
            Rc::new(move || {
                let setup_window = setup_window.clone();
                slint::Timer::single_shot(Duration::from_millis(0), move || {
                    let open = setup_window.borrow().clone();
                    if let Some(open) = open {
                        open();
                    }
                });
            })
        };

        // A new session in place of the one that runs, whatever that does:
        // `start` below decides whether and when. The session worker prepares
        // the connection before processing subsequent input. A slower,
        // earlier mode can never win a race.
        let restart = {
            let (sup, keys, cmds, weak) = (sup.clone(), keys.clone(), cmds.clone(), popover.as_weak());
            let (live_switch, streaming, bound) = (live_switch.clone(), streaming.clone(), bound.clone());
            let (changes, pill, open_setup) = (changes.clone(), pill.clone(), open_setup.clone());
            Rc::new(move |s: Settings| {
                if disclosure::needed(s.disclosure) {
                    open_setup(); // nothing connects before it is accepted
                    return;
                }
                // What the old session asks to have confirmed is a no, now:
                // its thread takes no command while it waits for the answer.
                pill.dismiss();
                let picked = lock(&changes).started(&s);
                if picked {
                    lock(&bound).forget(); // a deliberate choice: not the instance bound before
                }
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
                    // The brain ends too: it holds the keys and the Live
                    // agreements of the settings before.
                    let sup = sup.clone();
                    let _ = cmds.send(Cmd::Prepare(Box::new(move || {
                        lock(&sup).stop();
                        Ok(None)
                    })));
                    return;
                }
                lock(&live_switch).restarting(&s);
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

        // The settings are `s` now: `changes` says whether the session starts
        // again with them, now or when the running task has ended, and the
        // popover says so. `trouble`: what went wrong with the change itself
        // (it could not be saved), said too.
        let start = {
            let (restart, changes, live_switch, kept, pw) =
                (restart.clone(), changes.clone(), live_switch.clone(), kept.clone(), popover.as_weak());
            let pill = pill.clone();
            Rc::new(move |s: Settings, why: Why, trouble: Option<String>| -> changes::Step {
                let live = lock(&live_switch).on();
                let step = lock(&changes).change(&s, why, live, Instant::now());
                step.end_task(&pill);
                let mut notes: Vec<String> = trouble.into_iter().collect();
                match &step {
                    changes::Step::Now { stopped } => {
                        notes.extend(stopped.clone());
                        if s.mode_problem().is_none() {
                            for n in &notes {
                                lock(&kept).add(n.clone()); // the new session would wipe it
                            }
                        }
                        restart(s);
                    }
                    changes::Step::Setup => restart(s), // opens setup
                    changes::Step::Wait(note) => notes.push(note.clone()),
                    changes::Step::Keep => {
                        // Changed back: what the popover said of waiting is over.
                        if let Some(p) = pw.upgrade() {
                            let said = p.get_message();
                            let left = lock(&changes).after_wait(&said);
                            if left != said.as_str() {
                                p.set_message(left.into());
                            }
                        }
                    }
                }
                if !notes.is_empty()
                    && let Some(p) = pw.upgrade()
                {
                    p.set_message(notes.join("\n").into());
                }
                step
            })
        };

        // The change that waited for the running task, once that is over.
        // `at_once`: a request comes, which must run under it.
        let apply_waiting = {
            let (restart, changes, kept, pw) = (restart.clone(), changes.clone(), kept.clone(), popover.as_weak());
            Rc::new(move |at_once: bool| {
                let due = lock(&changes).due(Instant::now(), at_once);
                let Some(s) = due else { return };
                // How the task ended stays said: the new session would wipe it.
                if let Some(p) = pw.upgrade() {
                    let said = lock(&changes).after_wait(&p.get_message());
                    lock(&kept).add(said);
                }
                restart(s);
            })
        };

        // Before a request, a Live start or a push to talk: the disclosure
        // must be accepted, and a change that waited for the running task
        // comes first. In Background the app must be there, and the session
        // bound to the instance that runs now. Closed and opened again: the
        // session is prepared again first, and what is sent next queues
        // behind that Prepare. Some(why): nothing may be sent.
        let bind_first = {
            let (restart, bound, pw) = (restart.clone(), bound.clone(), popover.as_weak());
            let (changes, apply_waiting, open_setup) = (changes.clone(), apply_waiting.clone(), open_setup.clone());
            Rc::new(move |s: &Settings| -> Option<String> {
                let blocked = lock(&changes).blocked(s, Instant::now());
                if let Some(why) = blocked {
                    if disclosure::needed(s.disclosure) {
                        open_setup();
                    }
                    return Some(why.into());
                }
                apply_waiting(true);
                if let Some(why) = s.mode_problem() {
                    return Some(why);
                }
                if s.mode != "background" {
                    return None;
                }
                match check_background(s, &bound) {
                    TargetCheck::Bound => None,
                    TargetCheck::Rebind => {
                        restart(s.clone());
                        None
                    }
                    TargetCheck::Missing(why) => {
                        // The header says it as well as the note (as Refresh does).
                        if let Some(p) = pw.upgrade() {
                            p.set_status(skynet_app::explain::target_status(&s.app).into());
                        }
                        Some(why)
                    }
                }
            })
        };

        {
            let weak = popover.as_weak();
            let (settings, restart, bound, changes) = (settings.clone(), restart.clone(), bound.clone(), changes.clone());
            popover.on_refresh_targets(move || {
                let Some(p) = weak.upgrade() else { return };
                let s = settings.borrow().clone();
                // The list first: it is what names each app in what follows.
                show_targets(&p, &s.app);
                // The choice is never dropped here: a closed app stays chosen
                // with the "open it" note; one opened again is bound again.
                // (Not while the session finishes a task under the settings
                // before these: the app is bound when these apply.)
                let waits = lock(&changes).blocked(&s, Instant::now()).is_some();
                if s.mode == "background" && !s.app.trim().is_empty() && !waits {
                    match check_background(&s, &bound) {
                        TargetCheck::Bound => {}
                        TargetCheck::Rebind => {
                            p.set_message("".into());
                            restart(s.clone());
                        }
                        TargetCheck::Missing(why) => {
                            p.set_status(skynet_app::explain::target_status(&s.app).into());
                            p.set_message(why.into());
                        }
                    }
                }
            });
        }

        {
            let (cmds, settings, pw, bind_first) = (cmds.clone(), settings.clone(), popover.as_weak(), bind_first.clone());
            let changes = changes.clone();
            // True: sent, and the field is emptied. A refused request stays
            // in the field, to send again.
            popover.on_ask(move |text| {
                if text.trim().is_empty() {
                    return true;
                }
                // Where the pointer is now: looking for the app may take a while.
                let pointer = skynet_windows::win::focus::pointer();
                let asked = session::asked_now(session::pointing(pointer, Cmd::Ask(text.to_string())));
                // Background aims at one app: if it is not open, say so first.
                let s = settings.borrow().clone();
                let refused = bind_first(&s).or_else(|| lock(&changes).not_sent().map(str::to_owned));
                let sent = refused.is_none();
                if sent {
                    if s.mode == "drive" {
                        // Keys go to the window in front: the person's, not this one.
                        skynet_windows::win::front::give_back();
                    }
                    lock(&changes).asked(Instant::now());
                    let _ = cmds.send(asked);
                }
                // (Sent: what an earlier request was told is not about this one.)
                if let Some(p) = pw.upgrade() {
                    p.set_message(refused.unwrap_or_default().into());
                }
                sent
            });
        }
        // Push to talk while Ctrl+Space is held (None: not talking).
        let talking: Rc<std::cell::RefCell<Option<voice::Listening>>> = Rc::default();
        END_TALK.set(Some({
            let (talking, pw) = (talking.clone(), popover.as_weak());
            Rc::new(move || {
                if voice::end_talk(&talking)
                    && let Some(p) = pw.upgrade()
                {
                    p.set_talking(false);
                }
            })
        }));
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
                pill.stop(); // a waiting confirmation is a no, and the line in progress ends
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
                let trouble = s.save(&path).err().map(|e| popover::not_saved(&e));
                if let Some(w) = sw.upgrade() {
                    w.set_drive_allowed(true);
                }
                if switch.get() {
                    if let Some(p) = pw.upgrade() {
                        p.set_mode_index(s.mode_index() as i32);
                    }
                    start(s.clone(), Why::Saved, trouble);
                } else if let (Some(e), Some(w)) = (trouble, sw.upgrade()) {
                    w.set_save_status(e.into());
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
                        let trouble = s.save(&path).err().map(|e| popover::not_saved(&e));
                        start(s.clone(), Why::Saved, trouble);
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
            let (settings, start, path) = (settings.clone(), start.clone(), settings_path.clone());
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
                        let trouble = s.save(&path).err().map(|e| popover::not_saved(&e));
                        start(s.clone(), Why::AppPicked, trouble);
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
                if on {
                    // A company not agreed to for Live, or no key for it: ask
                    // first (never a silent switch), or say which keys work.
                    let (why, offer) = match live::start(&settings.borrow(), |k| keys.get(k).ok().flatten().is_some()) {
                        live::Start::Go => (String::new(), None),
                        live::Start::Ask { company, text } => (text, Some(popover::Offer::UseLive(company))),
                        live::Start::NoKey(why) => (why, Some(popover::Offer::Settings(live::Fix::Models))),
                        live::Start::DryRunOnly(why) => (why, Some(popover::Offer::Settings(live::Fix::Voice))),
                    };
                    if offer.is_some() {
                        lock(&live_switch).flip(false);
                        p.set_live(false);
                        show_offer(&p, &why, offer);
                        return;
                    }
                }
                if on {
                    if let Some(l) = talking.borrow_mut().take() {
                        l.cancel(); // one microphone stream at a time
                        p.set_talking(false);
                    }
                    let end_live = end_live.clone();
                    let lost = move |e: String| {
                        let e = if e.is_empty() { "the microphone stopped working".into() } else { e };
                        end_live.now(format!("Live mode turned itself off: {e}. Check the microphone, then turn Live on again."));
                    };
                    match listen_live(&cmds, &settings.borrow().mic_device, lost) {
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
                    // A restart resumes Live only with this company (`live::resume`).
                    lock(&live_switch).started_with(&settings.borrow().live_provider);
                    if settings.borrow().mode == "drive" {
                        skynet_windows::win::front::give_back(); // as for a typed request
                    }
                }
                let _ = cmds.send(Cmd::Live { on, speak: settings.borrow().speak_replies });
            });
        }

        // Push to talk: hold Ctrl+Space.
        let (talk_tx, talk_rx) = channel();
        if let Err(e) = skynet_app::hotkey::start(skynet_app::hotkey::Reports::new(talk_tx, talk_came)) {
            popover.set_message(lock(&kept).add(format!("The talk shortcut is unavailable: {e}")).into());
        }
        // Show or hide SkyNet from anywhere (Settings > General).
        let (show_tx, show_rx) = channel::<()>();
        // The combo registered now. Settings may change it: the new one is
        // registered first, and only then is the old one let go, so a combo
        // another app owns leaves the working one in place.
        let show_key: Rc<std::cell::RefCell<Option<skynet_app::shortcut::Registered>>> = Rc::default();
        let register_show = {
            let (show_key, pw) = (show_key.clone(), popover.as_weak());
            Rc::new(move |text: &str| -> Result<String, String> {
                let c = skynet_app::shortcut::check(text)
                    .map_err(|e| format!("The show/hide shortcut {text} is not valid: {e}."))?;
                let r = skynet_app::shortcut::start(c, show_tx.clone())
                    .map_err(|e| format!("The show/hide shortcut {text} is unavailable: {e}."))?;
                *show_key.borrow_mut() = Some(r);
                let label = skynet_app::shortcut::label(c);
                if let Some(p) = pw.upgrade() {
                    p.set_hide_shortcut(label.clone().into());
                }
                Ok(label)
            })
        };
        {
            let text = settings.borrow().show_hotkey.clone();
            if let Err(e) = register_show(&text) {
                popover.set_message(lock(&kept).add(e).into());
            }
        }

        // Settings.
        fill_pickers(&settings_win);
        // The microphone picker's rows, `(id, label)`, as last shown.
        let mic_rows: Rc<std::cell::RefCell<Vec<(String, String)>>> = Rc::default();
        // The monitors the picker listed, so Save reads the same rows.
        let listed: Rc<std::cell::RefCell<Vec<skynet_client_core::displays::Monitor>>> = Rc::default();
        // The Live model was picked in Settings > Voice since it was filled:
        // a choice of the person's own, which the planner no longer moves.
        let live_touched: Rc<std::cell::Cell<bool>> = Rc::default();
        let fill_settings = {
            let (w, settings, keys) = (settings_win.as_weak(), settings.clone(), keys.clone());
            let live_touched = live_touched.clone();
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
                // What Windows does, not what was saved: it can be turned off
                // in Task Manager too.
                w.set_at_login(login::enabled(&login::Registry).unwrap_or(s.launch_at_login));
                w.set_show_hotkey(s.show_hotkey.clone().into());
                w.set_mic_test_note("".into());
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
                w.set_allow_openai_live(s.allow_openai_live);
                live_touched.set(false);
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
                w.invoke_clear_pasted();
                sync_setting_keys(&w, keys.as_ref(), &lock(statuses()));
            }
        };
        {
            let (sw, fill, settings) = (settings_win.as_weak(), fill_settings.clone(), settings.clone());
            popover.on_open_settings(move || {
                if let Some(w) = sw.upgrade() {
                    let shown = w.window().is_visible();
                    if !shown {
                        fill(); // open already: what was typed there stays
                    }
                    let dark = dark_now(&settings.borrow());
                    w.global::<Theme>().set_dark(dark);
                    let _ = w.show();
                    if !shown {
                        fit(w.window(), 760.0, 560.0);
                    }
                    system::title_bar("SkyNet Settings", dark);
                    system::to_front("SkyNet Settings");
                }
            });
        }
        {
            // The popover message's buttons: open the Settings section that
            // fixes it, or use the other Live company (agreeing in this
            // question is consent to that company only, `live::agree`).
            let (pw, sw, settings, path, start) =
                (popover.as_weak(), settings_win.as_weak(), settings.clone(), settings_path.clone(), start.clone());
            let live_touched = live_touched.clone();
            popover.on_offer_taken(move |main| {
                let Some(p) = pw.upgrade() else { return };
                let Some(offer) = taken_offer(&p) else { return };
                p.set_message("".into());
                match offer {
                    popover::Offer::Settings(_) if main => {
                        p.invoke_open_settings();
                        if let (Some(w), Some(pane)) = (sw.upgrade(), offer.pane()) {
                            w.set_pane(pane);
                        }
                    }
                    popover::Offer::Settings(_) => {}
                    popover::Offer::UseLive(company) => {
                        // Cancel: nothing changes, Live stays off. Use with settings that cannot be
                        // saved: they go back to what they were, and Live stays off.
                        let used = live::use_answer(&mut settings.borrow_mut(), company, main, |s| s.save(&path));
                        let s = match used {
                            Ok(Some(s)) => s,
                            Ok(None) => return,
                            Err(e) => {
                                p.set_message(e.into());
                                return;
                            }
                        };
                        // An open Settings window shows what was just agreed:
                        // its next Save keeps it instead of reverting it.
                        if let Some(w) = sw.upgrade() {
                            w.set_live_provider(s.live_provider.clone().into());
                            w.set_allow_gemini_live(s.allow_gemini_live);
                            w.set_allow_openai_live(s.allow_openai_live);
                            live_touched.set(false);
                        }
                        // The brain restarts with the new Live model and the
                        // agreement (SKYNET_LIVE_AGREED); Live then starts on it.
                        start(s, Why::Saved, None);
                        p.set_live(true);
                        p.invoke_live_toggled(true);
                    }
                }
            });
            let sw = settings_win.as_weak();
            settings_win.on_close(move || {
                if let Some(w) = sw.upgrade() {
                    w.invoke_clear_pasted();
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
        let mic_test: Rc<std::cell::RefCell<voice::MicTest>> = Rc::default();
        {
            // Settings > Voice's "Test microphone": the microphone picked
            // (not yet saved) for 5 s, its level shown as it comes; nothing
            // is kept or sent. Push to talk or Live owns it while they listen,
            // and closing Settings ends it (the UI timer below watches both).
            let (sw, mic_rows) = (settings_win.as_weak(), mic_rows.clone());
            let (talking, live_switch, mic_test) = (talking.clone(), live_switch.clone(), mic_test.clone());
            settings_win.on_test_mic(move || {
                let Some(w) = sw.upgrade() else { return };
                let in_use = talking.borrow().is_some() || lock(&live_switch).on();
                let stop = match mic_test.borrow_mut().begin(in_use) {
                    Ok(stop) => stop,
                    Err(why) => {
                        w.set_mic_test_note(why.into());
                        return;
                    }
                };
                let picked = mic_rows.borrow().get(w.get_mic_index().max(0) as usize).map(|(id, _)| id.clone());
                let id = picked.unwrap_or_default();
                w.set_mic_testing(true);
                w.set_mic_level(0.0);
                w.set_mic_test_note("Say something…".into());
                let weak = w.as_weak();
                let spawned = std::thread::Builder::new().name("skynet-mic-test".into()).spawn(move || {
                    let ended = |note: String| {
                        let _ = weak.upgrade_in_event_loop(move |w| {
                            w.set_mic_testing(false);
                            w.set_mic_level(0.0);
                            w.set_mic_test_note(note.into());
                        });
                    };
                    let mic = match skynet_windows::win::audio::Mic::start_on(&id) {
                        Ok(m) => m,
                        Err(e) => return ended(format!("Microphone unavailable: {e}")),
                    };
                    let show = |l| {
                        let _ = weak.upgrade_in_event_loop(move |w| w.set_mic_level(l));
                    };
                    let note = voice::mic_test(&mic.chunks, &stop, Duration::from_secs(5), show);
                    drop(mic); // closed before the button works again
                    ended(note.into());
                });
                if spawned.is_err() {
                    w.set_mic_testing(false);
                }
            });
        }
        {
            let (sw, settings, start, path) = (settings_win.as_weak(), settings.clone(), start.clone(), settings_path.clone());
            let (replies, mic_rows) = (replies.clone(), mic_rows.clone());
            let (pw, cw, switch) = (popover.as_weak(), consent_win.as_weak(), switch_after.clone());
            let (panels, listed, live_touched) = (panels.clone(), listed.clone(), live_touched.clone());
            let (live_switch, keys) = (live_switch.clone(), keys.clone());
            let (register_show, show_key) = (register_show.clone(), show_key.clone());
            settings_win.on_save(move || {
                let Some(w) = sw.upgrade() else { return };
                // A Live model the app cannot start: nothing is saved, and it
                // is never replaced by another company's model.
                if let Err(e) = live::check_provider(&w.get_live_provider()) {
                    w.set_save_status(e.into());
                    return;
                }
                // Keys pasted and not saved yet go with the rest; one that is
                // not a key stops here, and its row says why.
                let pasted = [
                    (w.get_planner_key().env.to_string(), w.get_planner_pasted().to_string()),
                    (w.get_decider_key().env.to_string(), w.get_decider_pasted().to_string()),
                    (w.get_any_key().env.to_string(), w.get_any_pasted().to_string()),
                    (w.get_stt_key().env.to_string(), w.get_stt_pasted().to_string()),
                    (w.get_live_key().env.to_string(), w.get_live_pasted().to_string()),
                ];
                // (A line of its own: `redraw_keys` takes the same lock.)
                let saved_keys = providers::save_pasted(&pasted, keys.as_ref(), &mut lock(statuses()));
                let mut why = Why::Saved;
                match saved_keys {
                    Ok(0) => {}
                    Ok(_) => {
                        why = Why::KeySaved; // the brain reads its keys when it starts
                        w.invoke_clear_pasted();
                        redraw_keys();
                    }
                    Err(e) => {
                        redraw_keys();
                        w.set_save_status(e.into());
                        return;
                    }
                }
                // The show/hide shortcut: a new combo is registered now; one
                // that is not valid or is taken saves nothing else (keys
                // pasted above are kept, and used). The same combo, already
                // registered, stays (one that failed at start is tried again).
                let typed = w.get_show_hotkey().trim().to_string();
                let had = settings.borrow().show_hotkey.clone();
                let same =
                    skynet_app::shortcut::check(&typed).is_ok_and(|c| skynet_app::shortcut::check(&had) == Ok(c));
                let hotkey = if same && show_key.borrow().is_some() {
                    had
                } else {
                    match register_show(&typed) {
                        Ok(label) => label,
                        Err(e) => {
                            if why == Why::KeySaved {
                                let s = settings.borrow().clone();
                                start(s, why, None);
                            }
                            w.set_save_status(e.into());
                            return;
                        }
                    }
                };
                w.set_show_hotkey(hotkey.clone().into());
                let mut s = settings.borrow_mut();
                // What Save replaces: the note says whether the brain restarts.
                let before = s.clone();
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
                // The Live model, if the person picked it, then the planner:
                // Live follows the planner's company until chosen, never
                // while it is on (a restart then resumes it only as it was).
                let live = w.get_live_provider().trim().to_string();
                if live_touched.get() || live != before.live_provider {
                    s.choose_live(&live);
                }
                let planner = w.get_provider().trim().to_string();
                if planner != before.provider {
                    s.pick_planner(&planner, lock(&live_switch).active());
                }
                s.decider = w.get_decider().trim().to_string();
                s.countdown_s = w.get_countdown().clamp(1, 10) as u32;
                s.confirmations = w.get_confirmations();
                s.launch_at_login = w.get_at_login();
                s.show_hotkey = hotkey;
                s.stt = speech_model::stt_at(w.get_stt_index().max(0) as usize, &w.get_stt());
                w.set_stt(s.stt.clone().into());
                s.speak_replies = w.get_speak();
                // A permission turned off also takes that company's Live
                // agreement back: the next start asks again.
                s.set_live_allowed(w.get_allow_gemini_live(), w.get_allow_openai_live());
                replies.set_speak(s.speak_replies);
                if let Some((id, _)) = mic_rows.borrow().get(w.get_mic_index().max(0) as usize) {
                    s.mic_device = id.clone();
                }
                s.memory = w.get_memory();
                panels.memory_setting(s.memory);
                *s = s.clone().clamped();
                // Live may have followed the planner: the picker shows it.
                w.set_live_provider(s.live_provider.clone().into());
                let exe = std::env::current_exe().unwrap_or_default();
                let (saved, login) = (s.save(&path), login::apply(&login::Registry, s.launch_at_login, &exe));
                if login.is_err()
                    && let Ok(on) = login::enabled(&login::Registry)
                {
                    w.set_at_login(on); // as Windows has it
                }
                let step = start(s.clone(), why, None);
                let note = match (saved, login, step.note()) {
                    (Err(e), ..) | (_, Err(e), _) => e,
                    (_, _, Some(n)) => format!("Saved. {n}"),
                    _ => s.saved_note(&before).into(),
                };
                w.set_save_status(note.into());
            });
        }
        {
            // Settings > Voice's "Ask again before using Live": every Live
            // agreement goes (Live stops if it was on), and the brain restarts
            // without them, so the next start asks first.
            let (sw, pw, settings, start, path) =
                (settings_win.as_weak(), popover.as_weak(), settings.clone(), start.clone(), settings_path.clone());
            let live_switch = live_switch.clone();
            settings_win.on_ask_live_again(move || {
                let Some(w) = sw.upgrade() else { return };
                let live_on = lock(&live_switch).on(); // unlocked before the toggle locks it
                if live_on && let Some(p) = pw.upgrade() {
                    p.set_live(false);
                    p.invoke_live_toggled(false);
                }
                let s = {
                    let mut s = settings.borrow_mut();
                    s.ask_live_again();
                    s.clone()
                };
                let note = match s.save(&path) {
                    Ok(()) => "Live asks again before it uses Gemini Live or OpenAI Realtime.".to_string(),
                    Err(e) => e,
                };
                let step = start(s, Why::Saved, None);
                w.set_save_status(step.note().map_or(note.clone(), |n| format!("{note} {n}")).into());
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
            let (sw, live_touched) = (settings_win.as_weak(), live_touched.clone());
            settings_win.on_live_picked(move |i| {
                live_touched.set(true);
                if let Some(w) = sw.upgrade() {
                    let spec = providers::picked(providers::LIVE, i.max(0) as usize, &w.get_live_provider());
                    w.set_live_provider(spec.into());
                }
            });
            let keys2 = keys.clone();
            settings_win.on_test_key(move |env, value| test_key(env.to_string(), value.to_string(), keys2.clone()));
            let (keys2, settings2, start2) = (keys.clone(), settings.clone(), start.clone());
            let (sw, path2, live2) = (settings_win.as_weak(), settings_path.clone(), live_switch.clone());
            settings_win.on_save_key(move |env, value| {
                let ok = providers::save(&env, &value, keys2.as_ref(), &mut lock(statuses())).is_ok();
                if ok {
                    // Still on the Demo: the person adding a key on the Models
                    // pane wants to use it, so its model is picked (and saved)
                    // now; the Live model stays while Live is on. A key saved
                    // for speech or Live (the Voice pane) changes no planner.
                    let mut said = "The key is saved.".to_string();
                    if let Some(w) = sw.upgrade()
                        && Some(w.get_pane()) == popover::Offer::Settings(live::Fix::Models).pane()
                    {
                        let mut s = settings2.borrow_mut();
                        if s.key_saved(&env, &w.get_provider(), lock(&live2).active()) {
                            w.set_provider(s.provider.clone().into());
                            w.set_live_provider(s.live_provider.clone().into());
                            let note = match s.save(&path2) {
                                Ok(()) => format!("Saved. {} is now the planner.", s.provider),
                                Err(e) => e,
                            };
                            w.set_save_status(note.clone().into());
                            said = note;
                        }
                    }
                    // A new key restarts the brain (after a running task).
                    let s = settings2.borrow().clone();
                    let step = start2(s, Why::KeySaved, None);
                    if let (Some(n), Some(w)) = (step.note(), sw.upgrade()) {
                        w.set_save_status(format!("{said} {n}").into());
                    }
                }
                redraw_keys();
                ok
            });
            settings_win.on_forget_key_status(forget_key_status);
            let (keys2, settings2, start2) = (keys.clone(), settings.clone(), start.clone());
            let sw = settings_win.as_weak();
            settings_win.on_remove_key(move |env| {
                if providers::remove(&env, keys2.as_ref(), &mut lock(statuses())).is_ok() {
                    let s = settings2.borrow().clone();
                    let step = start2(s, Why::KeyRemoved(&env), None);
                    if let (Some(n), Some(w)) = (step.note(), sw.upgrade()) {
                        w.set_save_status(format!("The key is removed. {n}").into());
                    }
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
            // The pill had the keyboard (Esc is Cancel): the window the
            // person worked in gets it back before the answer goes out, or
            // the confirmed keys would be refused as typed into SkyNet.
            let answer = |yes: bool| {
                let (p, w) = (pill.clone(), pill_win.as_weak());
                move || {
                    if !p.takes(yes) {
                        return; // Allow on a question that only just appeared
                    }
                    skynet_windows::win::front::give_back();
                    if let Some(w) = w.upgrade() {
                        let _ = w.hide();
                    }
                    p.answer_drawn(yes);
                }
            };
            pill_win.on_cancel(answer(false));
            pill_win.on_allow(answer(true));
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
        // The show/hide shortcut is named only while it works; one changed in
        // Settings shows in the menu too.
        let open_label = |hotkey: &str| {
            if hotkey.is_empty() { "Open SkyNet".to_string() } else { format!("Open SkyNet\t{hotkey}") }
        };
        let open_item = MenuItem::with_id("open", open_label(&popover.get_hide_shortcut()), true, None);
        let open_timer = slint::Timer::default();
        {
            let (item, pw) = (open_item.clone(), popover.as_weak());
            let shown = std::cell::RefCell::new(popover.get_hide_shortcut());
            open_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                let Some(now) = pw.upgrade().map(|p| p.get_hide_shortcut()) else { return };
                if *shown.borrow() != now {
                    item.set_text(open_label(&now));
                    *shown.borrow_mut() = now;
                }
            });
        }
        let menu = Menu::with_items(&[
            &open_item,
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
        let take_talk: Rc<dyn Fn()> = {
            let (pw, cmds, talking, live_switch) = (popover.as_weak(), cmds.clone(), talking.clone(), live_switch.clone());
            let (replies, settings, changes) = (replies.clone(), settings.clone(), changes.clone());
            let (bind_first, apply_waiting) = (bind_first.clone(), apply_waiting.clone());
            Rc::new(move || {
                while let Ok(t) = talk_rx.try_recv() {
                    // As the timer does before anything else.
                    skynet_windows::win::front::note();
                    apply_waiting(false);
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
                                .or_else(|| bind_first(&s))
                                .or_else(|| lock(&changes).not_sent().map(str::to_owned));
                            if let Some(why) = blocked {
                                if let Some(p) = pw.upgrade() {
                                    say(&p, &why, dark_now(&s));
                                }
                                continue;
                            }
                            let stops = skynet_app::hotkey::escapes(session::JUST_SENT);
                            match listen(&cmds, &settings.borrow().mic_device, true) {
                                // Esc twice while the microphone opened.
                                Ok(l) if skynet_app::hotkey::escapes(Duration::ZERO) != stops => l.cancel(),
                                Ok(l) => {
                                    *talking.borrow_mut() = Some(l);
                                    if let Some(p) = pw.upgrade() {
                                        p.set_message("".into()); // about an earlier request
                                        p.set_talking(true);
                                    }
                                }
                                Err(e) => {
                                    if let Some(p) = pw.upgrade() {
                                        say(&p, &e, dark_now(&s));
                                    }
                                }
                            }
                        }
                        skynet_app::hotkey::Talk::Up => {
                            if let Some(p) = pw.upgrade() {
                                p.set_talking(false);
                            }
                            let Some(l) = talking.borrow_mut().take() else { continue };
                            let pointer = skynet_windows::win::focus::pointer(); // "click" means there
                            if settings.borrow().mode == "drive" {
                                // As for a typed request: keys go to the person's window.
                                skynet_windows::win::front::give_back();
                            }
                            // Off the UI thread: the microphone takes a moment to close.
                            let (pw, changes, dark) = (pw.clone(), changes.clone(), dark_now(&settings.borrow()));
                            // (As running from here: it is on its way.)
                            lock(&changes).asked(Instant::now());
                            std::thread::spawn(move || {
                                if l.finish_at(pointer) {
                                    return;
                                }
                                lock(&changes).not_asked();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(p) = pw.upgrade() {
                                        say(&p, "Hold Ctrl+Space while you talk, then let go.", dark);
                                    }
                                });
                            });
                        }
                        skynet_app::hotkey::Talk::Cancel => {
                            if let Some(p) = pw.upgrade() {
                                p.set_talking(false);
                            }
                            let Some(l) = talking.borrow_mut().take() else { continue };
                            if let Some(p) = pw.upgrade() {
                                p.set_message(skynet_app::hotkey::CUT_OFF.into());
                            }
                            l.cancel();
                        }
                    }
                }
            })
        };
        TAKE_TALK.set(Some(take_talk.clone()));
        let timer = slint::Timer::default();
        {
            let (pw, pillw, pill, panels) = (popover.as_weak(), pill_win.as_weak(), pill.clone(), panels.clone());
            let (talking, live_switch, settings) = (talking.clone(), live_switch.clone(), settings.clone());
            let apply_waiting = apply_waiting.clone();
            let instance = instance.clone();
            let sw = settings_win.as_weak();
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
                skynet_windows::win::front::note();
                if instance.asked()
                    && let Some(p) = pw.upgrade()
                {
                    show_popover(&p, dark_now(&settings.borrow())); // SkyNet was started again
                }
                apply_waiting(false);
                // By what Windows shows, not only what the toolkit believes;
                // the popover only: Settings may hold unsaved edits.
                let toggle_popover = |p: &Popover, by: &str| {
                    if skynet_app::tray::toggle(p.window().is_visible(), system::on_screen(POPOVER_TITLE)) == Toggle::Hide {
                        hide_popover(p, by);
                    } else {
                        show_popover(p, dark_now(&settings.borrow()));
                    }
                };
                while show_rx.try_recv().is_ok() {
                    if let Some(p) = pw.upgrade() {
                        let was_shown = system::on_screen(POPOVER_TITLE) == Some(true);
                        toggle_popover(&p, "shortcut");
                        if was_shown {
                            panels.hide(); // History and Memory go with it
                        }
                    }
                }
                take_talk(); // one that came before the event loop ran
                mic_test.borrow_mut().watch(
                    sw.upgrade().is_some_and(|w| w.window().is_visible()),
                    talking.borrow().is_some() || lock(&live_switch).on(),
                );
                while let Ok(id) = tray_rx.try_recv() {
                    let Some(p) = pw.upgrade() else { continue };
                    match id.as_str() {
                        "toggle" => toggle_popover(&p, "tray"),
                        "open" => show_popover(&p, dark_now(&settings.borrow())),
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
                    p.set_voice_on(voice::talk_blocked(&settings.borrow().stt).is_none());
                    for (i, item) in mode_items.iter().enumerate() {
                        item.set_checked(p.get_mode_index() == i as i32);
                    }
                }
                if let Some(w) = pillw.upgrade() {
                    match pill.shown() {
                        Some(s) => {
                            // Another question right after: its own height.
                            let another = w.get_summary() != s.summary.as_str();
                            w.set_summary(s.summary.into());
                            w.set_seconds(s.remaining_s.ceil() as i32);
                            w.set_fraction((s.remaining_s / s.total_s.max(0.001)) as f32);
                            if another || !w.window().is_visible() {
                                show_pill(&w, dark_now(&settings.borrow()));
                            }
                            pill.drawn(s.id); // what Allow and Cancel answer from here on
                            pill.hover(system::pointer_over(PILL_TITLE));
                        }
                        None if w.window().is_visible() => {
                            let _ = w.hide();
                            pill.hover(false);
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
                let mut f = Flow::new(&s);
                // What Windows does now, as in Settings.
                f.at_login = login::enabled(&login::Registry).unwrap_or(f.at_login);
                *flow.borrow_mut() = f;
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
                system::no_maximize("Set up SkyNet");
                system::to_front("Set up SkyNet");
            })
        };
        {
            // Asked for by a start before the disclosure is accepted: setup
            // as it stands when it is open already.
            let (w, open) = (onboard.as_weak(), open_onboarding.clone());
            *setup_window.borrow_mut() = Some(Rc::new(move || {
                if w.upgrade().is_some_and(|w| w.window().is_visible()) {
                    system::to_front("Set up SkyNet");
                } else {
                    open();
                }
            }));
        }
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
            // A key saved in setup changes no choice: the Demo, once chosen,
            // stays the model (the popover names the saved key it could be).
            // The session gets it when setup closes.
            let (keys2, changes2) = (keys.clone(), changes.clone());
            onboard.on_save_key(move |env, value| {
                let ok = providers::save(&env, &value, keys2.as_ref(), &mut lock(statuses())).is_ok();
                if ok {
                    lock(&changes2).key_changed();
                }
                redraw_keys();
                ok
            });
            onboard.on_forget_key_status(forget_key_status);
            // Setup run again: a removed key leaves the running session too.
            let (keys2, changes2) = (keys.clone(), changes.clone());
            let (settings2, start2) = (settings.clone(), start.clone());
            onboard.on_remove_key(move |env| {
                let removed = providers::remove(&env, keys2.as_ref(), &mut lock(statuses())).is_ok();
                let runs = lock(&changes2).has_session();
                if removed && runs {
                    let s = settings2.borrow().clone();
                    start2(s, Why::KeyRemoved(&env), None);
                }
                redraw_keys();
            });
        }
        // The UI's choices into the flow, before any move.
        fn read_back(w: &Onboarding, f: &mut Flow) {
            f.pick_voice(w.get_voice_index());
            f.at_login = w.get_at_login();
        }
        {
            let (w, flow, settings, keys, start, path) =
                (onboard.as_weak(), flow.clone(), settings.clone(), keys.clone(), start.clone(), settings_path.clone());
            let (pw, sp, live, changes) = (popover.as_weak(), speech.clone(), live_switch.clone(), changes.clone());
            onboard.on_next(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                let mut s = settings.borrow_mut();
                read_back(&w, &mut f);
                w.set_error("".into());
                if f.step == Step::Finish {
                    let exe = std::env::current_exe().unwrap_or_default();
                    f.live_active = lock(&live).active();
                    let done = f.finish(&mut s, &path, keys.as_ref(), &login::Registry, &exe);
                    let _ = w.hide();
                    start(s.clone(), Why::Saved, done.err());
                    if let Some(p) = pw.upgrade() {
                        show_popover(&p, dark_now(&s));
                    }
                    // On this PC was picked: its model downloads now.
                    if let Some(m) = speech_model::after_setup(&s.stt, &speech_model::models_root_now()) {
                        sp.download(m.spec, true);
                    }
                    return;
                }
                f.key = w.get_key_value().to_string();
                f.live_active = lock(&live).active();
                let pasted = !f.key.trim().is_empty();
                match f.next(&mut s, keys.as_ref()) {
                    Ok(()) => {
                        if pasted {
                            lock(&changes).key_changed();
                        }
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
                w.set_key_value("".into()); // pasted for the step just left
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
            let (pw, sp) = (popover.as_weak(), speech.clone());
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
                        // "Leave setup?" said so (`leave_note`).
                        if let Some(m) = onboarding::left_download(&s, speech_model::models_root_now) {
                            sp.download(m.spec, true);
                        }
                        start(s, Why::Saved, None); // a no-op when the session already runs these settings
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
                // The voice step's choice may not be in the flow yet.
                read_back(&w, &mut f);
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
            let (sup, cmds, live, changes) = (sup.clone(), cmds.clone(), live_switch.clone(), changes.clone());
            onboard.on_try_it(move || {
                let Some(w) = w.upgrade() else { return };
                let mut f = flow.borrow_mut();
                if f.trial.running() {
                    return;
                }
                // It takes the session: never from under a running task.
                if lock(&changes).working(Instant::now()) {
                    w.set_error(changes::TRY_LATER.into());
                    return;
                }
                read_back(&w, &mut f);
                w.set_error("".into());
                let mut s = settings.borrow_mut();
                let exe = std::env::current_exe().unwrap_or_default();
                f.live_active = lock(&live).active();
                if let Err(e) = f.finish(&mut s, &path, keys.as_ref(), &login::Registry, &exe) {
                    w.set_error(e.into());
                }
                if f.trial.start(&s, keys.as_ref()) {
                    let mut dry = s.clone();
                    dry.mode = "dry-run".into();
                    lock(&changes).started(&dry);
                    // Through the session's queue like every mode change, so
                    // a Background Prepare already queued cannot be overtaken
                    // (its failure comes back as the session's Disconnected).
                    let (sup, keys) = (sup.clone(), keys.clone());
                    let prepare = Cmd::Prepare(Box::new(move || prepare_target(&sup, &keys, &dry).map(Some)));
                    let sent = cmds
                        .send(prepare)
                        .and_then(|_| cmds.send(session::asked_now(Cmd::Ask(onboarding::TRY_TEXT.into()))))
                        .map_err(|_| "the session has ended".to_string());
                    if let Err(e) = sent {
                        let _ = slint::invoke_from_event_loop(move || to_try(&Event::Error(e)));
                    }
                }
                // All of it: setup is finished now, and closing it says so.
                sync_onboarding(&w, &f, keys.as_ref(), &s, &lock(statuses()));
            });
        }
        {
            let (w, flow, settings, restart) = (onboard.as_weak(), flow.clone(), settings.clone(), restart.clone());
            TRY_EVENTS.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |e: &Event| {
                    let Some(w) = w.upgrade() else { return };
                    let Ok(mut f) = flow.try_borrow_mut() else { return };
                    if f.trial.on_event(e)
                        && let Ok(s) = settings.try_borrow()
                    {
                        restart(s.clone()); // back to the mode the user picked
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
        // Background's app closing while SkyNet sits idle: no request, capture
        // or Live runs then, so nothing else notices before the person asks or
        // presses Refresh. Whether the instance the session bound still runs is
        // a process query (pid and start time): no screen is read.
        let closed_timer = slint::Timer::default();
        {
            let (pw, settings, bound) = (popover.as_weak(), settings.clone(), bound.clone());
            // The gone instance already looked at: asked once, not every 2 s.
            let looked_at: std::cell::Cell<Option<TargetBinding>> = std::cell::Cell::new(None);
            closed_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
                let Some(p) = pw.upgrade() else { return };
                let Ok(s) = settings.try_borrow().map(|s| s.clone()) else { return };
                // Only an idle popover (Ready) in Background with an app chosen.
                if s.mode != "background" || s.app.trim().is_empty() || p.get_status().as_str() != "Ready" {
                    return;
                }
                let Some(gone) = lock(&bound).closed(&s.app, target_alive) else {
                    looked_at.set(None);
                    return;
                };
                if looked_at.replace(Some(gone)) == Some(gone) {
                    return;
                }
                if let TargetCheck::Missing(why) = check_background(&s, &bound) {
                    p.set_status(skynet_app::explain::target_status(&s.app).into());
                    p.set_message(why.into());
                }
            });
        }
        // The brain exiting by itself while SkyNet sits idle: say so and start
        // it again (at once the first time, later while it keeps dying). What
        // is asked meanwhile stays in the ask field (`Changes::not_sent`), or
        // queues behind that Prepare. The session tries again too and may be
        // first; nothing is started before the disclosure is accepted.
        let brain_timer = slint::Timer::default();
        {
            let (pw, settings, sup, restart) = (popover.as_weak(), settings.clone(), sup.clone(), restart.clone());
            let watchdog = std::cell::RefCell::new(skynet_app::supervisor::Watchdog::default());
            let restart_at: std::cell::Cell<Option<std::time::Instant>> = std::cell::Cell::new(None);
            brain_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
                let now = std::time::Instant::now();
                if let Some(at) = restart_at.get() {
                    if now < at {
                        return;
                    }
                    let Ok(s) = settings.try_borrow().map(|s| s.clone()) else { return };
                    let running = skynet_app::supervisor::free(&sup).map(|mut sup| sup.running());
                    let step = skynet_app::supervisor::again(!disclosure::needed(s.disclosure), running);
                    if step != Again::Wait {
                        restart_at.set(None);
                    }
                    if step == Again::Start {
                        skynet_app::applog::line("brain: restarting");
                        restart(s);
                    }
                    return;
                }
                // A spawn in progress holds the lock: look again next tick.
                let Some(mut sup) = skynet_app::supervisor::free(&sup) else { return };
                if !sup.crashed() {
                    // Up again: the note has done its job.
                    if sup.running()
                        && let Some(p) = pw.upgrade()
                        && p.get_message().as_str() == skynet_app::explain::BRAIN_RESTARTING
                    {
                        p.set_message("".into());
                    }
                    return;
                }
                drop(sup);
                let wait = watchdog.borrow_mut().died(now);
                skynet_app::applog::line(&format!("brain: exited by itself, restarting in {} s", wait.as_secs()));
                if let Some(p) = pw.upgrade() {
                    p.set_message(skynet_app::explain::BRAIN_RESTARTING.into());
                }
                restart_at.set(Some(now + wait));
            });
        }
        apply_theme(dark_now(&settings.borrow()));
        if onboarding::needed(&settings.borrow()) {
            open_onboarding();
        } else {
            start(settings.borrow().clone(), Why::Saved, None);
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
        // An installer that replaces the files, or a sign-out: quit cleanly
        // (without this window the app still runs, so a failure is no reason to stop).
        let journal_closing = journal_end.clone();
        let _closing = skynet_app::endsession::watch(move || {
            // Windows may end the process before the rest of a quit is over.
            panels::lock(&journal_closing).flush();
            let _ = slint::quit_event_loop();
        });
        let ended = slint::run_event_loop_until_quit().map_err(|e| e.to_string());
        if ended.is_err() {
            // Not a quit that was asked for: what is unsaved first. The rest
            // of the quit follows all the same.
            panels::lock(&journal_end).flush();
        }
        // First: a SkyNet started from here on waits for this one to end,
        // however long the rest takes.
        instance.leave();
        TAKE_TALK.set(None); // no key report is taken from here on
        END_TALK.set(None);
        if let Some(l) = lock(&streaming).take() {
            l.cancel(); // the microphone closes; Quit ends Live at the brain
        }
        speech.quit();
        // Let the session end before the process does: dropping its client
        // lets go of any key or button Drive still holds.
        pill.stop();
        let _ = cmds.send(Cmd::Quit);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !session_thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The session's last events are in, and written here: a file that could not be read or
        // saved gets its last try.
        panels::lock(&journal_end).retry_now();
        // Not while the brain is still being started (up to 20 s, with the
        // supervisor locked): the job object ends it with this process.
        match skynet_app::supervisor::free(&sup) {
            Some(mut s) => s.stop(),
            None => skynet_app::applog::line("quit while the brain was starting"),
        }
        ended
    }
}
