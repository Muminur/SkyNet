//! The real launcher for `open`: the window list, Start menu shortcuts,
//! shell:AppsFolder, PATH, known folders and registered browsers, and
//! ShellExecuteExW to start things (never through cmd.exe). What a name
//! means and what a session may open is decided in
//! `skynet_client_core::open`; this only reads and starts.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use skynet_client_core::backend::Launcher;
use skynet_client_core::open::{AppWindow, KnownFolder, OpenTarget, PackagedApp, Shortcut};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId, GetProcessId};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
    FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Public, FOLDERID_Videos, IEnumShellItems, IShellItem,
    KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHGetKnownFolderItem, SHGetKnownFolderPath, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, HWND_TOP, IsIconic,
    IsWindow, SMTO_ABORTIFHUNG, SW_RESTORE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_ASYNCWINDOWPOS, SWP_NOMOVE,
    SWP_NOSIZE, SendMessageTimeoutW, SetForegroundWindow, SetWindowPos, ShowWindowAsync, WM_NULL,
};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};

use super::{desktop, probe};
use crate::{apps, launch, winlist};

/// How long a launch may take before `open_timeout` (as on macOS).
const LAUNCH_WAIT: Duration = Duration::from_secs(5);

/// How long the app in front has to answer before its input is joined
/// ([`answers`]).
const ANSWER_WAIT_MS: u32 = 300;

#[derive(Default)]
pub struct WinLauncher;

fn title(h: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: buf is a valid out buffer; a stale handle yields 0 characters.
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Whether the window's app handles messages now. While this thread's input
/// is joined to an app's that hangs, activating a window waits for that app.
pub(super) fn answers(h: HWND) -> bool {
    // SAFETY: WM_NULL does nothing and carries no pointer; bounded by the timeout.
    unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, ANSWER_WAIT_MS, None) }.0 != 0
}

fn pwstr_take(p: PWSTR) -> String {
    // SAFETY: a CoTaskMemAlloc'd string from the shell, freed once here.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Runs `f` on a short-lived single-threaded COM apartment, as the shell
/// wants for ShellExecuteEx and folder enumeration; None after `wait`.
fn on_sta<T: Send + 'static>(wait: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: this thread's own apartment, uninitialized below.
        let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        let _ = tx.send(f());
        if ok {
            // SAFETY: paired with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    });
    rx.recv_timeout(wait).ok()
}

fn apps_folder() -> Vec<PackagedApp> {
    let mut out = Vec::new();
    // SAFETY: shell COM calls on this STA thread; every string is freed once.
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) else {
            return out;
        };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        loop {
            let mut one = [None];
            let mut got = 0u32;
            if items.Next(&mut one, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(item) = one[0].take() else { break };
            let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).map(pwstr_take).unwrap_or_default();
            let aumid = item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING).map(pwstr_take).unwrap_or_default();
            if !name.trim().is_empty() && !aumid.trim().is_empty() {
                out.push(PackagedApp { name, aumid });
            }
        }
    }
    out
}

/// ShellExecuteExW "verb" on `file` with `params`; the new process id when
/// Windows hands one back.
fn shell_execute(verb: &str, file: &str, params: Option<&str>, show: i32) -> Result<Option<u32>, String> {
    let (verb, file, params) = (HSTRING::from(verb), HSTRING::from(file), params.map(HSTRING::from));
    let run = move || -> Result<Option<u32>, String> {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            nShow: show,
            ..Default::default()
        };
        // SAFETY: every string outlives the call; the process handle is closed once.
        unsafe {
            ShellExecuteExW(&mut info).map_err(|e| format!("open_failed: {}", e.message()))?;
            if info.hProcess.is_invalid() {
                return Ok(None);
            }
            let pid = GetProcessId(info.hProcess);
            let _ = CloseHandle(info.hProcess);
            Ok((pid != 0).then_some(pid))
        }
    };
    on_sta(LAUNCH_WAIT, run).unwrap_or_else(|| Err("open_timeout".into()))
}

fn reg_string(root: HKEY, key: &str, value: Option<&str>) -> Option<String> {
    let key = HSTRING::from(key);
    let value = value.map(HSTRING::from);
    let name = value.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: buf holds len bytes; RRF_RT_REG_SZ null-terminates.
    let r = unsafe {
        RegGetValueW(root, &key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').to_string())
}

/// The executables registered as web browsers (StartMenuInternet).
fn browsers() -> Vec<String> {
    const KEY: &str = r"SOFTWARE\Clients\StartMenuInternet";
    let mut out = Vec::new();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut h = HKEY::default();
        // SAFETY: read-only open; the key is closed below.
        if unsafe { RegOpenKeyExW(root, &HSTRING::from(KEY), None, KEY_READ, &mut h) } != ERROR_SUCCESS {
            continue;
        }
        for i in 0..64 {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: name holds len u16s.
            if unsafe { RegEnumKeyExW(h, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) }
                != ERROR_SUCCESS
            {
                break;
            }
            let sub = String::from_utf16_lossy(&name[..len as usize]);
            if let Some(exe) = reg_string(root, &format!(r"{KEY}\{sub}\shell\open\command"), None)
                .as_deref()
                .and_then(launch::command_exe)
            {
                out.push(exe);
            }
        }
        // SAFETY: opened above.
        unsafe {
            let _ = RegCloseKey(h);
        }
    }
    out
}

fn folder_id(f: KnownFolder) -> GUID {
    match f {
        KnownFolder::Home => FOLDERID_Profile,
        KnownFolder::Desktop => FOLDERID_Desktop,
        KnownFolder::Documents => FOLDERID_Documents,
        KnownFolder::Downloads => FOLDERID_Downloads,
        KnownFolder::Pictures => FOLDERID_Pictures,
        KnownFolder::Music => FOLDERID_Music,
        KnownFolder::Videos => FOLDERID_Videos,
        KnownFolder::Public => FOLDERID_Public,
    }
}

impl Launcher for WinLauncher {
    fn windows(&self) -> Vec<AppWindow> {
        let me = std::process::id();
        let mut images: HashMap<u32, Option<String>> = HashMap::new();
        let mut descriptions: HashMap<String, Option<String>> = HashMap::new();
        probe::raw_windows()
            .into_iter()
            .filter(|w| w.visible && !w.cloaked && !w.tool)
            .filter_map(|w| {
                let h = probe::hwnd(w.hwnd);
                let title = title(h);
                if title.trim().is_empty() {
                    return None;
                }
                let (pid, _) = winlist::owner(&w);
                if pid == me {
                    return None; // never SkyNet's own windows
                }
                let image = images.entry(pid).or_insert_with(|| probe::image_path(pid)).clone()?;
                if winlist::is_frame_host_image(&image) {
                    return None; // a suspended Store frame: no app inside to name
                }
                let description = descriptions
                    .entry(image.to_lowercase())
                    .or_insert_with(|| desktop::description(&image))
                    .clone();
                Some(AppWindow {
                    hwnd: w.hwnd,
                    pid,
                    exe: apps::exe_stem(&image).to_string(),
                    description,
                    title,
                    minimized: w.iconic,
                })
            })
            .collect()
    }

    fn shortcuts(&self) -> Vec<Shortcut> {
        launch::shortcuts(&launch::start_menu_roots(&|v| std::env::var(v).ok()))
    }

    fn packaged(&self) -> Vec<PackagedApp> {
        on_sta(Duration::from_secs(10), apps_folder).unwrap_or_default()
    }

    fn on_path(&self, name: &str) -> Option<String> {
        let path = std::env::var("PATH").unwrap_or_default();
        launch::on_path(name, &path, &|p| p.is_file())
    }

    fn known_folder(&self, folder: KnownFolder) -> Option<String> {
        // SAFETY: the returned string is freed once by pwstr_take.
        unsafe { SHGetKnownFolderPath(&folder_id(folder), KF_FLAG_DEFAULT, None) }
            .ok()
            .map(pwstr_take)
            .filter(|p| !p.is_empty())
    }

    fn is_dir(&self, path: &str) -> bool {
        std::path::Path::new(path).is_dir()
    }

    fn browser(&self, pid: u32) -> Option<String> {
        let image = probe::image_path(pid)?;
        browsers().iter().any(|b| launch::same_path(b, &image)).then_some(image)
    }

    fn bring(&mut self, window: &AppWindow, foreground: bool) -> Result<bool, String> {
        let h = probe::hwnd(window.hwnd);
        // SAFETY: window calls on a handle checked to still be the app's.
        unsafe {
            if !IsWindow(Some(h)).as_bool() || winlist::owner(&probe_raw(window.hwnd)).0 != window.pid {
                return Err("open_failed: the app's window closed".into());
            }
            if !foreground {
                // Background: restored behind the user's windows, never activated.
                if IsIconic(h).as_bool() {
                    super::show_behind(h);
                }
                return Ok(false);
            }
            if IsIconic(h).as_bool() {
                // Asked, not waited for without end: the app may hang.
                let _ = ShowWindowAsync(h, SW_RESTORE);
                super::wait_shown(h);
            }
            // Windows gives the foreground only to the process that has it:
            // join the foreground thread's input for the switch, then leave
            // (not that of an app that hangs: this thread would hang with it).
            let front = GetForegroundWindow();
            let me = GetCurrentThreadId();
            let theirs = GetWindowThreadProcessId(front, None);
            let _ = AllowSetForegroundWindow(window.pid);
            let attached = theirs != 0 && theirs != me && answers(front) && AttachThreadInput(me, theirs, true).as_bool();
            // BringWindowToTop, without waiting for the window's app.
            let _ = SetWindowPos(h, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_ASYNCWINDOWPOS);
            let _ = SetForegroundWindow(h);
            if attached {
                let _ = AttachThreadInput(me, theirs, false);
            }
            // A window still minimized can have the foreground: nothing to see.
            Ok(GetForegroundWindow() == h && !IsIconic(h).as_bool())
        }
    }

    fn launch(&mut self, target: &OpenTarget, foreground: bool) -> Result<Option<u32>, String> {
        let show = if foreground { SW_SHOWNORMAL.0 } else { SW_SHOWNOACTIVATE.0 };
        if foreground {
            // SAFETY: lets the app we start take the foreground we may have.
            unsafe {
                let _ = AllowSetForegroundWindow(u32::MAX); // ASFW_ANY
            }
        }
        match target {
            OpenTarget::Window(w) => self.bring(w, foreground).map(|_| Some(w.pid)),
            OpenTarget::Shortcut(s) => shell_execute("open", &s.path, None, show),
            OpenTarget::Packaged(p) => shell_execute("open", &format!(r"shell:AppsFolder\{}", p.aumid), None, show),
            OpenTarget::Exe { path, .. } => shell_execute("open", path, None, show),
            // Always Explorer, never another folder handler (as macOS uses Finder).
            OpenTarget::Folder { path } => shell_execute("explore", path, None, show),
            OpenTarget::Link { url, browser: Some(exe) } => {
                shell_execute("open", exe, Some(&format!("\"{url}\"")), show)
            }
            OpenTarget::Link { url, browser: None } => shell_execute("open", url, None, show),
        }
    }
}

/// The raw facts winlist::owner needs for one window.
fn probe_raw(hwnd: isize) -> winlist::RawWindow {
    let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
    winlist::RawWindow { hwnd, pid, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skynet_client_core::backend::Accessibility;
    use skynet_client_core::privacy::{TargetBinding, element_table};

    /// Real Windows: lists what `open` can find, starts Notepad from PATH
    /// without activating it, finds its window and its title bar buttons
    /// through UI Automation, minimizes it with its Minimize button,
    /// restores it as Background does, and closes it with its Close button.
    /// Only the Notepad instance it started is touched. Run by hand with
    /// `cargo test -p skynet-windows -- --ignored opens_and_closes_notepad`.
    #[test]
    #[ignore = "starts Notepad on the real desktop"]
    fn opens_and_closes_notepad() {
        crate::win::init().unwrap();
        let mut l = WinLauncher;
        let shortcuts = l.shortcuts();
        println!("{} Start menu shortcuts", shortcuts.len());
        assert!(!shortcuts.is_empty());
        let packaged = l.packaged();
        println!("{} apps in shell:AppsFolder, e.g. {:?}", packaged.len(), packaged.first());
        assert!(!packaged.is_empty());
        assert!(l.known_folder(KnownFolder::Downloads).is_some_and(|p| l.is_dir(&p)));
        let path = l.on_path("notepad").expect("notepad.exe on PATH");
        let target = OpenTarget::Exe { name: "notepad".into(), path };
        let pid = l.launch(&target, false).unwrap().expect("a process id");
        let mut window = None;
        for _ in 0..50 {
            window = l.windows().into_iter().find(|w| w.pid == pid);
            if window.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let window = window.expect("the new Notepad's window");
        println!("started {} ({:?}) {:?}", window.exe, window.description, window.title);
        assert!(window.exe.eq_ignore_ascii_case("notepad"));
        let binding = TargetBinding { pid, start_time: probe::start_time(pid).unwrap() };
        let mut ax = crate::win::ax::WinAx::new(true).unwrap();
        let region = [-40000.0, -40000.0, 80000.0, 80000.0];
        let frame = [80000, 80000];
        let press = |ax: &mut crate::win::ax::WinAx, name: &str| {
            let tree = ax.tree(binding, region, frame).unwrap();
            let (table, _) = element_table(&tree, binding, frame);
            let button = table
                .iter()
                .find(|e| e.role == "button" && e.title.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("no {name} button in {table:?}"))
                .clone();
            ax.act(binding, &button, &skynet_client_core::backend::AxAction::Press).unwrap()
        };
        println!("minimize: {}", press(&mut ax, "Minimize"));
        std::thread::sleep(Duration::from_millis(500));
        let minimized = l.windows().into_iter().find(|w| w.pid == pid).unwrap();
        assert!(minimized.minimized, "the title bar's Minimize button worked");
        assert!(!l.bring(&minimized, false).unwrap(), "Background restores without activating");
        std::thread::sleep(Duration::from_millis(500));
        assert!(!l.windows().into_iter().find(|w| w.pid == pid).unwrap().minimized);
        println!("close: {}", press(&mut ax, "Close"));
        let mut gone = false;
        for _ in 0..50 {
            if probe::start_time(pid).is_none() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(gone, "the Notepad it started closed");
    }
}
