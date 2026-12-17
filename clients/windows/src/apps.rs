//! The running apps, as the user knows them, pure: the real backend
//! (`win::apps`) reads every top-level window (EnumWindows), its owning
//! process (a Store app frame counts as the app inside it), the process
//! image path (QueryFullProcessImageNameW) and the image's own name (its
//! version resource's FileDescription), and hands them here. An app counts
//! when it has a visible, titled window that is not a tool window and not
//! cloaked (on another desktop, or a suspended Store frame); minimized
//! windows count. A Store frame whose app is not inside it stays with
//! ApplicationFrameHost.exe, which is never an app of its own.

/// One top-level window, reduced to what this needs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppWindow {
    /// The owning app's image path ("C:\Windows\System32\notepad.exe").
    pub image: String,
    /// The image's FileDescription ("Notepad"), when it has one.
    pub description: Option<String>,
    pub visible: bool,
    pub cloaked: bool,
    pub tool: bool,
    /// The window has a title (GetWindowTextLengthW > 0).
    pub titled: bool,
}

/// One running app: its executable's name without .exe ("notepad", the name
/// the client reports for its target) and its own name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    pub exe: String,
    pub description: Option<String>,
}

/// "C:\x\Notepad.EXE" -> "Notepad".
pub fn exe_stem(image: &str) -> &str {
    let file = image.rsplit(['\\', '/']).next().unwrap_or(image);
    match file.len().checked_sub(4) {
        Some(i) if file.is_char_boundary(i) && file[i..].eq_ignore_ascii_case(".exe") => &file[..i],
        _ => file,
    }
}

/// The apps with a window the user can see, each once (by executable, any
/// case), in window order (topmost first).
pub fn running(windows: &[AppWindow]) -> Vec<RunningApp> {
    let mut seen = std::collections::HashSet::new();
    windows
        .iter()
        .filter(|w| w.visible && !w.cloaked && !w.tool && w.titled)
        .filter(|w| !crate::winlist::is_frame_host_image(&w.image))
        .filter_map(|w| {
            let exe = exe_stem(&w.image).trim();
            if exe.is_empty() || !seen.insert(exe.to_lowercase()) {
                return None;
            }
            let description = w.description.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(String::from);
            Some(RunningApp { exe: exe.to_string(), description })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(image: &str, description: Option<&str>) -> AppWindow {
        AppWindow {
            image: image.into(),
            description: description.map(String::from),
            visible: true,
            titled: true,
            ..AppWindow::default()
        }
    }

    #[test]
    fn names_the_executable_without_its_folder_or_extension() {
        assert_eq!(exe_stem(r"C:\Windows\System32\notepad.exe"), "notepad");
        assert_eq!(exe_stem(r"C:\Program Files\App\Tool.EXE"), "Tool");
        assert_eq!(exe_stem("C:/x/olk.exe"), "olk");
        assert_eq!(exe_stem("noext"), "noext");
        assert_eq!(exe_stem(""), "");
        assert_eq!(exe_stem("é.exe"), "é");
    }

    #[test]
    fn lists_each_visible_app_once_topmost_first() {
        let windows = [
            w(r"C:\Windows\System32\notepad.exe", Some("Notepad")),
            AppWindow { tool: true, ..w(r"C:\x\palette.exe", Some("Palette")) },
            AppWindow { cloaked: true, ..w(r"C:\x\calc.exe", Some("Calculator")) },
            AppWindow { visible: false, ..w(r"C:\x\hidden.exe", None) },
            AppWindow { titled: false, ..w(r"C:\x\overlay.exe", None) },
            w(r"C:\Program Files\Microsoft\olk.exe", Some(" Microsoft Outlook ")),
            w(r"D:\other\NOTEPAD.EXE", Some("Notepad")),
            w(r"C:\x\nodesc.exe", Some("")),
            w(r"C:\Windows\System32\ApplicationFrameHost.exe", Some("Application Frame Host")),
            w("", None),
        ];
        let apps = running(&windows);
        assert_eq!(
            apps,
            vec![
                RunningApp { exe: "notepad".into(), description: Some("Notepad".into()) },
                RunningApp { exe: "olk".into(), description: Some("Microsoft Outlook".into()) },
                RunningApp { exe: "nodesc".into(), description: None },
            ]
        );
    }
}
