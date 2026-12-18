//! `open "name"`: what a name means on this computer, and whether this
//! session may open it. Pure: the OS answers come from a
//! [`Launcher`](crate::backend::Launcher), so every decision is tested with
//! the fake one.
//!
//! As on macOS (`OpenTarget.swift`, `Executor.open`): a link (http, https,
//! a mailto draft) opens in its handler; an existing folder, by path or by
//! its well-known name ("Downloads"), opens in the file manager, never a
//! file or a program by path; anything else is an app, matched by its exact
//! name, case-insensitively, never by a substring. A running app comes
//! first (its executable's name, its own name, or its window title), then a
//! Start menu shortcut (the user's own, then everyone's), then a Store or
//! packaged app (shell:AppsFolder), then an executable on PATH.
//!
//! A session limited to one app (Background on Windows) opens only that
//! app, and a link only when that app is a web browser; the refusal says
//! why in plain words.

use crate::protocol::Mode;

/// The code for a name nothing on this computer answers to.
pub const NOT_FOUND: &str = "open_not_found";
/// `open_links.REFUSED`.
pub const SCHEME_REFUSED: &str = "open_scheme_refused: use an HTTP or HTTPS link or a mailto draft";
/// `open_links.INVALID`.
pub const INVALID_URL: &str = "open_invalid_url: check the address and encode spaces as %20";
/// Longest link accepted (`OpenTarget.linkURL`).
pub const MAX_LINK_CHARS: usize = 200;

/// One top-level window the user can see (minimized counts), topmost first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppWindow {
    /// HWND as an integer.
    pub hwnd: isize,
    /// The app process (a Store app's own process, not its frame host).
    pub pid: u32,
    /// The executable's name without .exe ("claude").
    pub exe: String,
    /// The executable's own name (FileDescription), when it has one.
    pub description: Option<String>,
    pub title: String,
    pub minimized: bool,
}

/// A Start menu shortcut: its name without .lnk, and its path.
#[derive(Debug, Clone, PartialEq)]
pub struct Shortcut {
    pub name: String,
    pub path: String,
}

/// An entry of shell:AppsFolder: its display name and its parsing name
/// (a Store app's AUMID, "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App").
#[derive(Debug, Clone, PartialEq)]
pub struct PackagedApp {
    pub name: String,
    pub aumid: String,
}

/// Well-known folders by their spoken names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownFolder {
    Home,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Public,
}

/// Spoken folder names (`OpenTarget.folders`; Movies is Videos here).
pub const FOLDERS: &[(&str, KnownFolder)] = &[
    ("home", KnownFolder::Home),
    ("home folder", KnownFolder::Home),
    ("desktop", KnownFolder::Desktop),
    ("documents", KnownFolder::Documents),
    ("downloads", KnownFolder::Downloads),
    ("pictures", KnownFolder::Pictures),
    ("music", KnownFolder::Music),
    ("videos", KnownFolder::Videos),
    ("movies", KnownFolder::Videos),
    ("public", KnownFolder::Public),
];

/// What `open` resolved to.
#[derive(Debug, Clone, PartialEq)]
pub enum OpenTarget {
    /// A running app: brought forward (restored when minimized).
    Window(AppWindow),
    /// A Start menu shortcut, launched as the Start menu does.
    Shortcut(Shortcut),
    /// A Store or packaged app, launched as shell:AppsFolder\<AUMID>.
    Packaged(PackagedApp),
    /// An executable on PATH (never a script: no cmd.exe).
    Exe { name: String, path: String },
    /// An existing folder, opened in Explorer.
    Folder { path: String },
    /// An http(s) link or a mailto draft. `browser`: the target app's
    /// executable, when a session limited to one browser opens it there.
    Link { url: String, browser: Option<String> },
}

impl OpenTarget {
    /// `observed.open`, as on macOS: app, folder, url or draft.
    pub fn kind(&self) -> &'static str {
        match self {
            OpenTarget::Window(_) | OpenTarget::Shortcut(_) | OpenTarget::Packaged(_) | OpenTarget::Exe { .. } => "app",
            OpenTarget::Folder { .. } => "folder",
            OpenTarget::Link { url, .. } if is_mailto(url) => "draft",
            OpenTarget::Link { .. } => "url",
        }
    }

    /// Where it was found (`observed.found`).
    pub fn source(&self) -> &'static str {
        match self {
            OpenTarget::Window(_) => "running",
            OpenTarget::Shortcut(_) => "start-menu",
            OpenTarget::Packaged(_) => "apps-folder",
            OpenTarget::Exe { .. } => "path",
            OpenTarget::Folder { .. } => "folder",
            OpenTarget::Link { .. } => "link",
        }
    }

    /// The app's name as the user knows it, for `observed.opened_app`.
    pub fn app_name(&self) -> Option<String> {
        match self {
            OpenTarget::Window(w) => Some(
                w.description
                    .clone()
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or_else(|| w.exe.clone()),
            ),
            OpenTarget::Shortcut(s) => Some(s.name.clone()),
            OpenTarget::Packaged(p) => Some(p.name.clone()),
            OpenTarget::Exe { name, .. } => Some(name.clone()),
            OpenTarget::Folder { .. } | OpenTarget::Link { .. } => None,
        }
    }

    /// One line for a dry run's `planned`.
    pub fn plan(&self) -> String {
        match self {
            OpenTarget::Window(w) if w.minimized => format!("restore and bring forward {}", self.name_or(&w.exe)),
            OpenTarget::Window(w) => format!("bring forward {}", self.name_or(&w.exe)),
            OpenTarget::Shortcut(s) => format!("launch {} (Start menu)", s.name),
            OpenTarget::Packaged(p) => format!("launch {} (apps folder)", p.name),
            OpenTarget::Exe { name, .. } => format!("launch {name} (PATH)"),
            OpenTarget::Folder { path } => format!("open folder {path}"),
            OpenTarget::Link { url, .. } if is_mailto(url) => "open a mail draft".into(),
            OpenTarget::Link { .. } => "open link".into(),
        }
    }

    fn name_or(&self, fallback: &str) -> String {
        self.app_name().unwrap_or_else(|| fallback.to_string())
    }
}

/// "Claude", "claude.exe", " CLAUDE " -> "claude".
pub fn app_key(name: &str) -> String {
    let n = name.trim().to_lowercase();
    let n = n.strip_suffix(".exe").or_else(|| n.strip_suffix(".lnk")).unwrap_or(&n);
    n.trim().to_string()
}

fn is_mailto(url: &str) -> bool {
    url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("mailto:"))
}

/// A Windows drive path ("C:\Users", "d:/x", "C:"): never a URL scheme.
fn drive_path(n: &str) -> bool {
    let b = n.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
}

/// `^[a-zA-Z][a-zA-Z0-9+.-]*:`, but not a drive letter.
pub fn has_scheme(n: &str) -> bool {
    if drive_path(n) {
        return false;
    }
    let Some((scheme, _)) = n.split_once(':') else { return false };
    let mut c = scheme.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic())
        && c.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            out.push(hex(b[i + 1]) * 16 + hex(b[i + 2]));
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// `open_links.link_error`: None for a link the client may open, else the
/// error. Only http, https and mailto drafts with subject and body.
pub fn link_error(name: &str) -> Option<&'static str> {
    let n = name.trim();
    if !has_scheme(n) {
        return None;
    }
    let (scheme, rest) = n.split_once(':').unwrap_or_default();
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
        return Some(SCHEME_REFUSED);
    }
    let bytes = n.as_bytes();
    let bad_percent = bytes.iter().enumerate().any(|(i, &c)| {
        c == b'%' && !(i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit())
    });
    if n.chars().count() > MAX_LINK_CHARS
        || n.chars().any(|c| c.is_whitespace() || matches!(c, '\\' | '"' | '<' | '>'))
        || bad_percent
    {
        return Some(INVALID_URL);
    }
    match String::from_utf8(percent_decode(n)) {
        Ok(d) if !d.chars().any(char::is_control) => {}
        _ => return Some(INVALID_URL),
    }
    if scheme == "mailto" {
        if rest.starts_with("//") || n.contains('#') {
            return Some(INVALID_URL);
        }
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let addr_ok = path.split_once('@').is_some_and(|(user, host)| {
            !user.is_empty()
                && !user.chars().any(|c| matches!(c, '@' | '/' | ':' | ',' | ';' | '?' | '&' | '%'))
                && !host.is_empty()
                && host.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'))
        });
        if !addr_ok {
            return Some(INVALID_URL);
        }
        if !query.is_empty()
            && query.split('&').any(|f| {
                let (k, _) = f.split_once('=').unwrap_or((f, ""));
                !f.contains('=') || !matches!(k.to_ascii_lowercase().as_str(), "subject" | "body")
            })
        {
            return Some(INVALID_URL);
        }
        return None;
    }
    // http(s)://[user@]host[:port][/...]
    let Some(after) = rest.strip_prefix("//") else { return Some(INVALID_URL) };
    let netloc = after.split(['/', '?', '#']).next().unwrap_or_default();
    if netloc.contains('@') || netloc.contains('%') || netloc.ends_with(':') {
        return Some(INVALID_URL);
    }
    let (host, port) = if let Some(v6) = netloc.strip_prefix('[') {
        match v6.split_once(']') {
            Some((h, "")) => (h, None),
            Some((h, p)) => match p.strip_prefix(':') {
                Some(p) => (h, Some(p)),
                None => return Some(INVALID_URL),
            },
            None => return Some(INVALID_URL),
        }
    } else {
        match netloc.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (netloc, None),
        }
    };
    if host.is_empty() || host == "[]" {
        return Some(INVALID_URL);
    }
    if let Some(p) = port
        && !matches!(p.parse::<u32>(), Ok(1..=65535))
    {
        return Some(INVALID_URL);
    }
    None
}

/// A path ("C:\x", "~", "~\Downloads", "~/x"): only an existing folder, never
/// a network share (no credentials go out for an `open`).
fn folder_path(n: &str, l: &dyn crate::backend::Launcher) -> Option<Result<String, ()>> {
    let path = if n == "~" || n.starts_with("~\\") || n.starts_with("~/") {
        let home = l.known_folder(KnownFolder::Home)?;
        format!("{}{}", home.trim_end_matches(['\\', '/']), &n[1..])
    } else if drive_path(n) {
        n.to_string()
    } else if n.starts_with("\\\\") || n.starts_with("//") {
        return Some(Err(()));
    } else {
        return None;
    };
    let path = path.replace('/', "\\");
    Some(if l.is_dir(&path) { Ok(path) } else { Err(()) })
}

/// The window that answers to `want` (an [`app_key`]): by executable, then
/// by the app's own name, then by its exact title. Within a kind, the
/// window of `prefer` (the session's target) first, then topmost.
fn running(windows: Vec<AppWindow>, want: &str, prefer: Option<u32>) -> Option<AppWindow> {
    let by: [&dyn Fn(&AppWindow) -> bool; 3] = [
        &|w| app_key(&w.exe) == want,
        &|w| w.description.as_deref().is_some_and(|d| app_key(d) == want),
        &|w| app_key(&w.title) == want,
    ];
    for matches in by {
        let hits: Vec<&AppWindow> = windows.iter().filter(|w| matches(w)).collect();
        if let Some(w) = hits.iter().find(|w| Some(w.pid) == prefer).or(hits.first()) {
            return Some((*w).clone());
        }
    }
    None
}

/// What `name` opens on this computer. Asks the launcher only as far as it
/// must: no shortcut is listed when a running app answers, no packaged app
/// when a shortcut does.
pub fn resolve(name: &str, l: &dyn crate::backend::Launcher, prefer: Option<u32>) -> Result<OpenTarget, String> {
    let n = name.trim();
    if n.is_empty() || n.chars().any(char::is_control) {
        return Err(NOT_FOUND.into());
    }
    if has_scheme(n) {
        if let Some(e) = link_error(n) {
            return Err(e.into());
        }
        return Ok(OpenTarget::Link { url: n.to_string(), browser: None });
    }
    match folder_path(n, l) {
        Some(Ok(path)) => return Ok(OpenTarget::Folder { path }),
        Some(Err(())) => return Err(NOT_FOUND.into()),
        None => {}
    }
    let low = n.to_lowercase();
    if let Some((_, f)) = FOLDERS.iter().find(|(k, _)| *k == low)
        && let Some(path) = l.known_folder(*f)
        && l.is_dir(&path)
    {
        return Ok(OpenTarget::Folder { path });
    }
    // A name, never a relative path.
    if n.contains(['\\', '/']) {
        return Err(NOT_FOUND.into());
    }
    let want = app_key(n);
    if want.is_empty() {
        return Err(NOT_FOUND.into());
    }
    if let Some(w) = running(l.windows(), &want, prefer) {
        return Ok(OpenTarget::Window(w));
    }
    if let Some(s) = l.shortcuts().into_iter().find(|s| app_key(&s.name) == want) {
        return Ok(OpenTarget::Shortcut(s));
    }
    if let Some(p) = l.packaged().into_iter().find(|p| app_key(&p.name) == want) {
        return Ok(OpenTarget::Packaged(p));
    }
    if let Some(path) = l.on_path(&want) {
        return Ok(OpenTarget::Exe { name: n.trim_end_matches(".exe").to_string(), path });
    }
    Err(NOT_FOUND.into())
}

/// The session's target app, by name and process.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub name: &'a str,
    pub pid: u32,
}

/// `off_target_app` with the reason in plain words, for the brain to show
/// as it is: "Background acts only in Notepad. Pick Claude as the app, or
/// use Drive."
pub fn off_target(mode: Mode, target: &str, asked: &str, kind: &str) -> String {
    let who = match mode {
        Mode::Background => "Background",
        Mode::Drive => "Drive",
        Mode::DryRun => "Dry-run",
        Mode::Guide => "Guide",
    };
    let target = target.trim();
    let asked = asked.trim();
    let drive = mode != Mode::Drive;
    let why = match kind {
        "app" if drive => format!("Pick {asked} as the app, or use Drive."),
        "app" => format!("Pick {asked} as the app."),
        "folder" if drive => "Use Drive to open folders.".into(),
        "folder" => "Folders open only without a target app.".into(),
        "draft" if drive => "Use Drive to start a mail draft.".into(),
        "draft" => "Mail drafts open only without a target app.".into(),
        _ if drive => format!("{target} is not a web browser; use Drive to open links."),
        _ => format!("{target} is not a web browser."),
    };
    format!("off_target_app: {who} acts only in {target}. {why}")
}

/// A session with a target app opens only that app: the target's own
/// window, or the app by the target's name; a link only in the target
/// browser (`browser`: its executable, when it is one), never a mail draft
/// or a folder. Sets the link's browser.
pub fn check_target(
    t: &mut OpenTarget,
    asked: &str,
    target: Target,
    mode: Mode,
    browser: impl FnOnce() -> Option<String>,
) -> Result<(), String> {
    let same = |name: &str| !app_key(name).is_empty() && app_key(name) == app_key(target.name);
    let refuse = |kind: &str| Err(off_target(mode, target.name, asked, kind));
    match t {
        OpenTarget::Window(w) if w.pid == target.pid || same(&w.exe) => Ok(()),
        OpenTarget::Shortcut(_) | OpenTarget::Packaged(_) if same(asked) => Ok(()),
        OpenTarget::Exe { path, .. } if same(asked) || same(path.rsplit(['\\', '/']).next().unwrap_or(path)) => Ok(()),
        OpenTarget::Window(_) | OpenTarget::Shortcut(_) | OpenTarget::Packaged(_) | OpenTarget::Exe { .. } => {
            refuse("app")
        }
        OpenTarget::Folder { .. } => refuse("folder"),
        OpenTarget::Link { url, .. } if is_mailto(url) => refuse("draft"),
        OpenTarget::Link { browser: b, .. } => match browser() {
            Some(exe) => {
                *b = Some(exe);
                Ok(())
            }
            None => refuse("url"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Launcher;
    use crate::fakes::FakeLauncher;

    fn win(pid: u32, exe: &str, description: Option<&str>, title: &str) -> AppWindow {
        AppWindow {
            hwnd: pid as isize * 10,
            pid,
            exe: exe.into(),
            description: description.map(String::from),
            title: title.into(),
            minimized: false,
        }
    }

    fn computer() -> FakeLauncher {
        let l = FakeLauncher::default();
        {
            let mut s = l.state.borrow_mut();
            s.windows = vec![
                win(10, "Code", Some("Visual Studio Code"), "main.rs - SkyNet"),
                win(11, "notepad", Some("Notepad"), "Untitled - Notepad"),
                win(12, "electron", None, "Claude"),
                win(13, "notepad", Some("Notepad"), "todo.txt - Notepad"),
            ];
            s.shortcuts = vec![
                Shortcut { name: "Paint".into(), path: r"C:\Users\a\Start\Paint.lnk".into() },
                Shortcut { name: "Slack".into(), path: r"C:\Users\a\Start\Slack.lnk".into() },
                Shortcut { name: "Slack".into(), path: r"C:\ProgramData\Start\Slack.lnk".into() },
            ];
            s.packaged = vec![PackagedApp {
                name: "Calculator".into(),
                aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
            }];
            s.path.insert("mspaint".into(), r"C:\Windows\System32\mspaint.exe".into());
            s.folders.insert("home".into(), r"C:\Users\a".into());
            s.folders.insert("downloads".into(), r"C:\Users\a\Downloads".into());
            s.dirs = vec![r"C:\Users\a\Downloads".into(), r"C:\Users\a\Documents".into(), r"D:\Work".into()];
        }
        l
    }

    fn asked(l: &FakeLauncher) -> Vec<&'static str> {
        std::mem::take(&mut l.state.borrow_mut().asked)
    }

    #[test]
    fn a_running_app_matches_by_executable_name_or_title() {
        let l = computer();
        let OpenTarget::Window(w) = resolve("Claude", &l, None).unwrap() else { panic!() };
        assert_eq!(w.pid, 12, "the title Claude");
        let OpenTarget::Window(w) = resolve("notepad.EXE", &l, None).unwrap() else { panic!() };
        assert_eq!(w.pid, 11, "topmost first");
        let OpenTarget::Window(w) = resolve("NOTEPAD", &l, Some(13)).unwrap() else { panic!() };
        assert_eq!(w.pid, 13, "the session's own instance first");
        let OpenTarget::Window(w) = resolve("visual studio code", &l, None).unwrap() else { panic!() };
        assert_eq!(w.pid, 10, "the app's own name");
        assert_eq!(asked(&l), ["windows"; 4], "a running app needs no shortcut lookup");
        // Exact names only: never a substring of a title or a name.
        l.state.borrow_mut().path.clear();
        assert_eq!(resolve("Untitled", &l, None).unwrap_err(), NOT_FOUND);
        assert_eq!(resolve("Visual", &l, None).unwrap_err(), NOT_FOUND);
    }

    #[test]
    fn executable_beats_title() {
        let l = computer();
        l.state.borrow_mut().windows.insert(0, win(20, "browser", None, "claude"));
        l.state.borrow_mut().windows.push(win(21, "claude", Some("Claude"), "Claude"));
        let OpenTarget::Window(w) = resolve("Claude", &l, None).unwrap() else { panic!() };
        assert_eq!(w.pid, 21);
    }

    #[test]
    fn not_running_is_looked_up_shortcuts_then_apps_folder_then_path() {
        let l = computer();
        assert_eq!(
            resolve("slack", &l, None).unwrap(),
            OpenTarget::Shortcut(Shortcut { name: "Slack".into(), path: r"C:\Users\a\Start\Slack.lnk".into() }),
            "the user's own shortcut before everyone's"
        );
        assert_eq!(asked(&l), ["windows", "shortcuts"]);
        let OpenTarget::Packaged(p) = resolve("calculator", &l, None).unwrap() else { panic!() };
        assert_eq!(p.aumid, "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(asked(&l), ["windows", "shortcuts", "packaged"]);
        assert_eq!(
            resolve("mspaint", &l, None).unwrap(),
            OpenTarget::Exe { name: "mspaint".into(), path: r"C:\Windows\System32\mspaint.exe".into() }
        );
        assert_eq!(asked(&l), ["windows", "shortcuts", "packaged", "path"]);
        assert_eq!(resolve("Nothing Like It", &l, None).unwrap_err(), NOT_FOUND);
        // A shortcut answers before a program on PATH with the same name.
        l.state.borrow_mut().path.insert("paint".into(), r"C:\x\paint.exe".into());
        assert!(matches!(resolve("Paint", &l, None).unwrap(), OpenTarget::Shortcut(_)));
    }

    #[test]
    fn folders_by_name_or_path_and_never_a_file_or_share() {
        let l = computer();
        let folder = |p: &str| OpenTarget::Folder { path: p.into() };
        assert_eq!(resolve("Downloads", &l, None).unwrap(), folder(r"C:\Users\a\Downloads"));
        assert_eq!(resolve("~/Documents", &l, None).unwrap(), folder(r"C:\Users\a\Documents"));
        assert_eq!(resolve("D:/Work", &l, None).unwrap(), folder(r"D:\Work"));
        assert_eq!(resolve(r"C:\Windows\notepad.exe", &l, None).unwrap_err(), NOT_FOUND);
        assert_eq!(resolve(r"\\server\share", &l, None).unwrap_err(), NOT_FOUND);
        assert_eq!(resolve(r"tools\app", &l, None).unwrap_err(), NOT_FOUND);
        assert!(asked(&l).is_empty(), "a path never looks for apps");
    }

    #[test]
    fn links_follow_the_link_rules() {
        let l = computer();
        let link = |u: &str| OpenTarget::Link { url: u.into(), browser: None };
        assert_eq!(resolve("https://example.com/a?b=1", &l, None).unwrap(), link("https://example.com/a?b=1"));
        assert_eq!(resolve("mailto:a@b.com?subject=Hi", &l, None).unwrap().kind(), "draft");
        assert_eq!(resolve("javascript:alert(1)", &l, None).unwrap_err(), SCHEME_REFUSED);
        assert_eq!(resolve("file:///C:/x", &l, None).unwrap_err(), SCHEME_REFUSED);
        for bad in [
            "https://exa mple.com",
            "https://user@example.com",
            "https://example.com:0",
            "https://example.com:99999",
            "https://%41.com",
            "http:example.com",
            "mailto:a@b.com?cc=x@y.com",
            "mailto:a@b.com#x",
            "https://example.com/%0a",
            "https://example.com/%zz",
        ] {
            assert_eq!(link_error(bad), Some(INVALID_URL), "{bad}");
        }
        assert_eq!(link_error("https://[::1]:8080/x"), None);
        assert_eq!(link_error("Notepad"), None);
        assert!(!has_scheme(r"C:\Users"), "a drive is not a scheme");
    }

    #[test]
    fn a_target_opens_only_itself_and_says_why() {
        let l = computer();
        let target = Target { name: "Notepad", pid: 13 };
        let check = |name: &str, mode: Mode| {
            let mut t = resolve(name, &l, Some(13))?;
            check_target(&mut t, name, target, mode, || l.browser(13)).map(|_| t)
        };
        let OpenTarget::Window(w) = check("notepad", Mode::Background).unwrap() else { panic!() };
        assert_eq!(w.pid, 13);
        assert_eq!(
            check("Claude", Mode::Background).unwrap_err(),
            "off_target_app: Background acts only in Notepad. Pick Claude as the app, or use Drive."
        );
        assert_eq!(
            check("Downloads", Mode::Background).unwrap_err(),
            "off_target_app: Background acts only in Notepad. Use Drive to open folders."
        );
        assert_eq!(
            check("https://example.com", Mode::Background).unwrap_err(),
            "off_target_app: Background acts only in Notepad. Notepad is not a web browser; use Drive to open links."
        );
        assert_eq!(
            check("mailto:a@b.com", Mode::Background).unwrap_err(),
            "off_target_app: Background acts only in Notepad. Use Drive to start a mail draft."
        );
        assert_eq!(
            check("Slack", Mode::Drive).unwrap_err(),
            "off_target_app: Drive acts only in Notepad. Pick Slack as the app."
        );
        // A browser target opens links in itself, never a draft.
        l.state.borrow_mut().browsers.insert(13, r"C:\x\chrome.exe".into());
        assert_eq!(
            check("https://example.com", Mode::Background).unwrap(),
            OpenTarget::Link { url: "https://example.com".into(), browser: Some(r"C:\x\chrome.exe".into()) }
        );
        assert!(check("mailto:a@b.com", Mode::Background).is_err());
    }

    #[test]
    fn kinds_names_and_plans() {
        let w = win(1, "claude", Some("Claude"), "Claude");
        let t = OpenTarget::Window(AppWindow { minimized: true, ..w.clone() });
        assert_eq!((t.kind(), t.source(), t.app_name().as_deref()), ("app", "running", Some("Claude")));
        assert_eq!(t.plan(), "restore and bring forward Claude");
        let t = OpenTarget::Window(AppWindow { description: None, ..w });
        assert_eq!(t.app_name().as_deref(), Some("claude"));
        let f = OpenTarget::Folder { path: r"C:\x".into() };
        assert_eq!((f.kind(), f.app_name()), ("folder", None));
        assert_eq!(app_key(" Claude.EXE "), "claude");
    }
}
