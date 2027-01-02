//! Password fields as the input backend sees them, before it posts keys:
//! the floor under the brain's safety gate. Keys and typed text never go to
//! a password field unless the user confirmed that line for it (the brain's
//! `secure_ok`, [`skynet_client_core::safety::secure_entry`]). Clicking one
//! (giving it the focus) is allowed; what is typed next is what is checked.
//!
//! The answer is a [`FocusKind`]: a password field, not one (plain), or
//! unknown (it could not be checked). The floor
//! ([`skynet_client_core::safety::secure_entry`]) refuses keys to the first
//! and the last unless the user confirmed the line, and refuses a confirmed
//! line at a plain field. The same answer goes to the brain when it asks
//! before gating a line (`focus.kind`).
//!
//! A classic edit control (by its exact class, [`edit_class`]) says itself
//! whether it is a password field (the ES_PASSWORD style, which user32 also
//! sets for EM_SETPASSWORDCHAR). Any other control (a browser, WPF, a Store
//! app) is asked through UI Automation, and a failure there is never
//! "plain". Background first asks whether the window the keys go to (and
//! the top-level window it sits in) holds any password field at all
//! ([`Scan`]):
//!
//! - none: whatever has the focus is not one, so the receiver is plain;
//! - one or more: the element that has the keyboard focus decides
//!   ([`Focus`]): its IsPassword. A window that is not in front usually has
//!   none, and then what the keys will reach is unknown (the line is asked
//!   for);
//! - UI Automation fails or times out, in either question: unknown.
//!   "Nothing found" is an answer; an error is not, and is never taken for one.
//!
//! Drive sends keys to the system's focus, so only that element's IsPassword
//! counts ([`focus_kind`]). The field's value is never read. Pure; the
//! Windows calls are in `win::input`.
//!
//! A browser engine ([`web_class`], [`web_framework`]) builds the tree of its
//! page late, only once it is asked: until then no password field is found in
//! it, and the focus is the window, its pane or an empty document. Such an
//! answer is [`Scan::Bare`] or [`Focus::Bare`]: asked again for up to
//! [`WEB_WAIT`] ([`settled`]), then unknown. With the page there, a focus on
//! the page itself (its document) is plain, as any element that is no
//! password field. Not in Firefox, which can say that its page has the focus
//! while a field in the page has it: there a focus on the page, or on a part
//! of it that takes no keys itself ([`takes_keys`]), is unknown while the
//! window holds a password field ([`page_focus`]). An engine is known by the
//! window class or by the framework its elements name ([`Engine`]).
//!
//! Limits: UI Automation knows only what an app reports. A window with no
//! UI Automation provider for its content (a remote desktop or VM console,
//! a terminal asking for a password, a custom-drawn or Java UI) can answer
//! "no password field" for one that is there.
//!
//! Which messages type: [`enters`]. Background posts WM_KEYDOWN, WM_KEYUP
//! and WM_CHAR only (a modifier, so Alt, is refused there, and with it every
//! WM_SYSKEYDOWN and WM_SYSCHAR); Drive's SendInput lines are checked as a
//! whole by [`skynet_client_core::safety::enters_keys`] (any key going down,
//! so `press ctrl+v`, the only way to paste, too).

use std::time::Duration;

use crate::background::{Msg, WM_CHAR, WM_KEYDOWN, WM_SYSCHAR, WM_SYSKEYDOWN};
use crate::uia::control;
use skynet_client_core::protocol::FocusKind;

/// ES_PASSWORD: the edit control shows its text as dots.
pub const ES_PASSWORD: u32 = 0x0020;

/// A classic edit control by its window class, and only those: user32's
/// Edit, the RichEdit classes (RichEdit20W, RICHEDIT50W, RichEditD2DPT) and
/// WinForms' `WindowsForms10.EDIT.*` and `WindowsForms10.RichEdit*`, any
/// case. Their ES_PASSWORD bit is the password style; in any other class
/// the same bit means something else, so a class that merely holds "edit"
/// (a WPF window of an app named *Editor*, a Delphi TEdit) is not one.
pub fn edit_class(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c == "edit" || ["richedit", "windowsforms10.edit.", "windowsforms10.richedit"].iter().any(|p| c.starts_with(p))
}

/// A classic edit control's own answer, by its style: None for any other
/// control, which UI Automation is asked about.
pub fn classic(class: &str, style: u32) -> Option<bool> {
    edit_class(class).then_some(style & ES_PASSWORD != 0)
}

/// A window a browser engine draws in: Chromium (Chrome, Edge, Electron apps,
/// WebView2) or Gecko (Firefox).
pub fn web_class(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("chrome_") || c.starts_with("mozilla")
}

/// An element a browser engine reports, by its FrameworkId.
pub fn web_framework(framework: &str) -> bool {
    ["chrome", "gecko"].iter().any(|f| framework.eq_ignore_ascii_case(f))
}

/// In a browser engine: the focused element, by its control type, does not
/// tell where in the page the keys go. The window or its pane never does; the
/// page's document does once it has something in it (`content`): then the
/// page is there and nothing in it has the focus.
pub fn bare_focus(control_type: i32, content: bool) -> bool {
    match control_type {
        control::WINDOW | control::PANE => true,
        control::DOCUMENT => !content,
        _ => false,
    }
}

/// An element Gecko (Firefox) reports, by its FrameworkId.
pub fn gecko_framework(framework: &str) -> bool {
    framework.eq_ignore_ascii_case("gecko")
}

/// A window Gecko draws in, by its class.
pub fn gecko_class(class: &str) -> bool {
    class.to_ascii_lowercase().starts_with("mozilla")
}

/// Which browser engine draws a window, or an element in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Engine {
    /// Any of them.
    pub web: bool,
    /// Gecko (Firefox).
    pub gecko: bool,
}

impl Engine {
    /// By a window class or by the FrameworkId of an element: either is
    /// enough, since a class can be another (a program with Gecko in it, or
    /// one that names its windows itself) and a framework can be missing.
    pub fn of(class: &str, framework: &str) -> Engine {
        Engine {
            web: web_class(class) || web_framework(framework),
            gecko: gecko_class(class) || gecko_framework(framework),
        }
    }

    /// [`Engine::of`] an element whose `class` or `framework` could not be
    /// read (None): the other, or the window `around` it, may say that it is
    /// Gecko, or the other one another engine; else it is not known. Never
    /// "no Gecko".
    pub fn told(class: Option<&str>, framework: Option<&str>, around: Engine) -> Option<Engine> {
        let engine = Engine::of(class.unwrap_or_default(), framework.unwrap_or_default());
        ((class.is_some() && framework.is_some()) || engine.web || around.gecko).then(|| engine.or(around))
    }

    pub fn or(self, other: Engine) -> Engine {
        Engine { web: self.web || other.web, gecko: self.gecko || other.gecko }
    }
}

/// What UI Automation tells of an element that has the focus. None: it could
/// not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Told {
    pub password: Option<bool>,
    pub control_type: Option<i32>,
    /// With that of its window ([`Engine::told`]).
    pub engine: Option<Engine>,
}

/// An element of this control type takes the keys itself: text, or the keys
/// that press or move it. Any other (a page, a group, a list, a table, a row,
/// a cell or another item, which can have a field inside, a text, a picture,
/// and every type not named here) is a place around them.
pub fn takes_keys(control_type: i32) -> bool {
    use control::*;
    matches!(
        control_type,
        EDIT | COMBO_BOX
            | SPINNER
            | BUTTON
            | SPLIT_BUTTON
            | HYPERLINK
            | CHECK_BOX
            | RADIO_BUTTON
            | SLIDER
            | TAB_ITEM
            | MENU_ITEM
    )
}

/// Background: what the elements are that have the focus in the window
/// `engine` draws (a container and its leaf, so more than one can). Asked
/// only where the window holds a password field. In Gecko a focus on nothing
/// that takes keys itself ([`takes_keys`]) does not tell where they go
/// ([`page_focus`]).
pub fn posted_focus(engine: Engine, told: &[Told]) -> Focus {
    if told.is_empty() {
        return Focus::Nothing;
    }
    let unread = told.iter().any(|t| t.password.is_none() || t.engine.is_none());
    let engine = told.iter().filter_map(|t| t.engine).fold(engine, Engine::or);
    // A password field among them is one; else what cannot be read is not "no".
    if told.iter().any(|t| t.password == Some(true)) {
        Focus::Element { password: true }
    } else if unread {
        Focus::Failed
    } else if engine.web && told.iter().all(|t| t.control_type.is_some_and(|t| bare_focus(t, true))) {
        Focus::Bare
    } else if !told.iter().any(|t| t.control_type.is_some_and(takes_keys)) {
        page_focus(engine.gecko, || Scan::Found)
    } else {
        Focus::Element { password: false }
    }
}

/// Drive: what the system's focused element is. `focused` reads it (None: it
/// could not be), `content` says whether anything is under it, and `scan`
/// whether its window holds a password field, which is asked where Gecko
/// names something that takes no keys itself ([`takes_keys`], [`page_focus`]).
pub fn system_focus<E>(
    mut focused: impl FnMut() -> Option<(Told, E)>,
    content: impl FnOnce(&E) -> bool,
    scan: impl FnOnce() -> Scan,
) -> Focus {
    let mut read = || match focused() {
        // (A password field is one, whoever draws it.)
        Some((Told { password: Some(true), control_type, .. }, e)) => {
            Some((true, control_type.unwrap_or(0), Engine::default(), e))
        }
        Some((Told { password: Some(false), control_type: Some(t), engine: Some(engine) }, e)) => Some((false, t, engine, e)),
        _ => None,
    };
    let Some((password, control_type, engine, e)) = read() else {
        return Focus::Failed;
    };
    if password || !engine.web {
        return Focus::Element { password };
    }
    if !bare_focus(control_type, false) {
        return page_focus(engine.gecko && !takes_keys(control_type), scan);
    }
    if bare_focus(control_type, content(&e)) {
        return Focus::Bare;
    }
    // The page is there: its focus, read again now that it is.
    match read() {
        None => Focus::Failed,
        Some((true, ..)) => Focus::Element { password: true },
        Some((_, t, ..)) if bare_focus(t, true) => Focus::Bare,
        // Still the page, perhaps: in Gecko that does not tell where the keys go.
        Some((_, t, engine, _)) => page_focus(engine.gecko && !takes_keys(t), scan),
    }
}

/// What a focus on a page itself is (its document, with the page in the
/// tree, and nothing in the page said to have the focus), or on a part of it
/// that takes no keys ([`takes_keys`]: a dialog's group). Chromium tells the
/// field that has the focus, so there the page is the page: no password
/// field. Gecko does not always: Firefox 127.0 said that its page had the
/// focus while the page's password input had it, and a key sent then went
/// into that input (tests/real_apps). Why was not found out, so nothing shows
/// that it can only name the page and not a group in it. So in a Gecko
/// window (`gecko`) that holds a password field, or where `scan` cannot
/// tell, such a focus is [`Focus::Bare`]: where the keys go is not known.
/// `scan` is asked for Gecko only. Not known here: a control that Gecko
/// names while the password field has the focus.
pub fn page_focus(gecko: bool, scan: impl FnOnce() -> Scan) -> Focus {
    match gecko.then(scan) {
        None | Some(Scan::NoneFound) => Focus::Element { password: false },
        Some(Scan::Found | Scan::Bare | Scan::Failed) => Focus::Bare,
    }
}

/// How long a browser that has not built its page's tree yet is asked again,
/// and how often. The first question makes it build one.
pub const WEB_WAIT: Duration = Duration::from_millis(1500);
pub const WEB_POLL: Duration = Duration::from_millis(100);

/// `ask` again while its answer is `bare` and `wait` (which waits a moment)
/// says there is time left: the last answer.
pub fn settled<T: Copy + PartialEq>(bare: T, mut ask: impl FnMut() -> T, mut wait: impl FnMut() -> bool) -> T {
    loop {
        let answer = ask();
        if answer != bare || !wait() {
            return answer;
        }
    }
}

fn kind_of(password: bool) -> FocusKind {
    if password { FocusKind::Password } else { FocusKind::Plain }
}

/// UI Automation's answer to "does the window (and the top-level window it
/// sits in) hold any element whose IsPassword is set".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    Found,
    NoneFound,
    /// None was found, but the browser's page is not in the tree (yet): not "none".
    Bare,
    /// It could not be asked (an error or a timeout): not "none".
    Failed,
}

/// UI Automation's answer to "which element inside the window keys go to has
/// the keyboard focus".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// One has it (or the window is itself the field), and its IsPassword
    /// could be read: whether it is a password field.
    Element { password: bool },
    /// UI Automation answered and none has it.
    Nothing,
    /// A browser's window, pane or empty page has it ([`bare_focus`]), or
    /// Firefox says that its page, or a part of it that takes no keys, has
    /// it ([`page_focus`]): where in the page the keys go is not known.
    Bare,
    /// It could not be asked: UI Automation failed, an IsPassword could not
    /// be read, or the app did not answer in time. Not the same as
    /// [`Focus::Nothing`].
    Failed,
}

/// Background: what the control keys would reach is. A classic edit
/// control by its style ([`classic`]); any other by `scan` (any password
/// field in the window: none means Plain), and when there is one, by `focus`
/// (the focused element). A [`Scan::Failed`], a page that is not there
/// ([`Scan::Bare`], [`Focus::Bare`]), an unknown focus
/// ([`Focus::Nothing`]) and a [`Focus::Failed`] are Unknown, never Plain
/// (fail closed: the line is then asked for, never typed blind). Neither
/// closure is asked for a classic edit control, and `focus` only when a
/// password field is there.
pub fn receiver_kind(
    class: &str,
    style: u32,
    scan: impl FnOnce() -> Scan,
    focus: impl FnOnce() -> Focus,
) -> FocusKind {
    if let Some(password) = classic(class, style) {
        return kind_of(password);
    }
    match scan() {
        Scan::NoneFound => FocusKind::Plain,
        Scan::Failed | Scan::Bare => FocusKind::Unknown,
        Scan::Found => match focus() {
            Focus::Element { password } => kind_of(password),
            Focus::Nothing | Focus::Bare | Focus::Failed => FocusKind::Unknown,
        },
    }
}

/// Drive: the control keys would reach is where the system's focus is. A
/// classic edit control by its style; any other by `focus`, whose
/// [`Focus::Failed`] and [`Focus::Bare`] (and [`Focus::Nothing`], which
/// cannot be told of the system's focus) are Unknown.
pub fn focus_kind(class: &str, style: u32, focus: impl FnOnce() -> Focus) -> FocusKind {
    if let Some(password) = classic(class, style) {
        return kind_of(password);
    }
    match focus() {
        Focus::Element { password } => kind_of(password),
        Focus::Nothing | Focus::Bare | Focus::Failed => FocusKind::Unknown,
    }
}

/// A message that types into the focused control: a key going down, or a
/// character (Alt's variants too, though nothing posts them: see the module
/// doc). Key ups (letting go) and the pointer type nothing.
pub fn enters(m: &Msg) -> bool {
    matches!(
        m,
        Msg::Char { .. } | Msg::Key { msg: WM_KEYDOWN | WM_CHAR | WM_SYSKEYDOWN | WM_SYSCHAR, .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::{self, WM_KEYUP, WM_LBUTTONDOWN};
    use skynet_client_core::lines;
    use skynet_client_core::plan::{self, Mapping};
    use skynet_client_core::protocol::FocusKind::{Password, Plain, Unknown};
    use skynet_client_core::safety;
    use std::cell::Cell;

    fn never_scan() -> Scan {
        panic!("UI Automation is not asked for a classic edit")
    }

    fn never_focus() -> Focus {
        panic!("the focus is not asked")
    }

    #[test]
    fn a_classic_edit_says_itself_whether_it_is_a_password_field() {
        for class in [
            "Edit",
            "EDIT",
            "edit",
            "RichEdit20W",
            "RICHEDIT50W",
            "RichEditD2DPT",
            "RICHEDIT20A",
            "WindowsForms10.EDIT.app.0.1",
            "WindowsForms10.RichEdit20W.app.0.1",
        ] {
            assert!(edit_class(class), "{class}");
            assert_eq!(classic(class, 0x5001_0080 | ES_PASSWORD), Some(true), "{class}");
            assert_eq!(classic(class, 0x5001_0080), Some(false), "{class}");
            assert_eq!(receiver_kind(class, 0x5001_0080 | ES_PASSWORD, never_scan, never_focus), Password, "{class}");
            assert_eq!(receiver_kind(class, 0x5001_0080, never_scan, never_focus), Plain, "{class}");
            assert_eq!(focus_kind(class, ES_PASSWORD, never_focus), Password, "{class}");
            assert_eq!(focus_kind(class, 0, never_focus), Plain, "{class}");
        }
    }

    /// Only the real edit classes are told by their style. A class that
    /// merely holds "edit" (a WPF window of an app named *Editor* or
    /// *Credit*, a Delphi TEdit, a combo box's edit host) is asked through UI
    /// Automation: its style bit says nothing, and "no" from it would let
    /// keys reach a password field unasked.
    #[test]
    fn any_other_control_is_not_told_by_its_style() {
        for class in [
            "Chrome_RenderWidgetHostHWND",
            "HwndWrapper[App;;1]",
            "Windows.UI.Core.CoreWindow",
            "Button",
            "TEdit",
            "ComboBoxEx32",
            "MyEditor",
            "HwndWrapper[PolicyEditor.exe;;5f1c]",
            "HwndWrapper[CreditUnion.exe;;5f1c]",
            "RegEdit_RegEdit",
            "TfrmEditUser",
            "EditPlus",
            "XRichEdit",
        ] {
            assert!(!edit_class(class), "{class}");
            // The style bit means something else there (BS_LEFTTEXT on a button).
            assert_eq!(classic(class, ES_PASSWORD), None, "{class}");
            assert_eq!(classic(class, 0), None, "{class}");
            assert_eq!(receiver_kind(class, ES_PASSWORD, || Scan::NoneFound, never_focus), Plain, "{class}");
            assert_eq!(receiver_kind(class, 0, || Scan::Found, || Focus::Element { password: true }), Password, "{class}");
            assert_eq!(focus_kind(class, ES_PASSWORD, || Focus::Element { password: false }), Plain, "{class}");
            assert_eq!(focus_kind(class, 0, || Focus::Element { password: true }), Password, "{class}");
        }
    }

    /// Every answer of UI Automation to the two questions, for a control
    /// that is no classic edit: (scan, focus, kind, whether `focus` is
    /// asked, and what the yes/no check answered before: anything but
    /// "plain" still stops keys that were not confirmed).
    #[test]
    fn what_uia_cannot_tell_is_unknown_and_never_plain() {
        use Focus::{Element, Nothing};
        use Scan::{Found, NoneFound};
        let table = [
            // No password field in the window: nothing the keys reach is one.
            (NoneFound, Nothing, Plain, false, false),
            (NoneFound, Element { password: false }, Plain, false, false),
            // The search failed (an error, a timeout): not "none".
            (Scan::Failed, Nothing, Unknown, false, true),
            (Scan::Failed, Element { password: false }, Unknown, false, true),
            // One is there: the focused element decides...
            (Found, Element { password: true }, Password, true, true),
            (Found, Element { password: false }, Plain, true, false),
            // ...and when it is not known which has the focus, or it cannot be asked: unknown.
            (Found, Nothing, Unknown, true, true),
            (Found, Focus::Failed, Unknown, true, true),
        ];
        for (scan, focus, kind, asked, old_secure) in table {
            let focus_asked = Cell::new(false);
            let got = receiver_kind(
                "Chrome_RenderWidgetHostHWND",
                0,
                || scan,
                || {
                    focus_asked.set(true);
                    focus
                },
            );
            assert_eq!(got, kind, "scan {scan:?}, focus {focus:?}");
            assert_eq!(got != Plain, old_secure, "scan {scan:?}, focus {focus:?}: as strict as before");
            assert_eq!(focus_asked.get(), asked, "scan {scan:?}: the focus is asked only where a password field is");
        }
    }

    #[test]
    fn drive_goes_by_the_system_focus_and_a_failure_is_unknown() {
        let class = "Chrome_RenderWidgetHostHWND";
        assert_eq!(focus_kind(class, 0, || Focus::Element { password: true }), Password);
        assert_eq!(focus_kind(class, 0, || Focus::Element { password: false }), Plain);
        assert_eq!(focus_kind(class, 0, || Focus::Failed), Unknown);
        assert_eq!(focus_kind(class, 0, || Focus::Nothing), Unknown);
    }

    #[test]
    fn only_keys_going_down_and_characters_type() {
        assert!(enters(&Msg::Char { unit: 'p' as u16 }));
        assert!(enters(&Msg::Key { msg: WM_KEYDOWN, vk: 0x0D }));
        assert!(!enters(&Msg::Key { msg: WM_KEYUP, vk: 0x0D }));
        let click = Msg::Mouse { msg: WM_LBUTTONDOWN, x: 1.0, y: 1.0, wparam: 1 };
        assert!(!enters(&click), "clicking a password field stays allowed");
        assert!(!enters(&Msg::Sleep { ms: 1 }));
    }

    /// The lines that put a character in a field, as the backends see them:
    /// Background posts them as the messages below, and none of them is
    /// missed by [`enters`]; Drive sends them as SendInput records, which
    /// `safety::enters_keys` checks as a whole.
    #[test]
    fn every_line_that_types_is_checked_in_both_modes() {
        let map = Mapping { region: [0.0, 0.0, 100.0, 100.0], frame: [100, 100] };
        let events = |line: &str| plan::plan(&lines::parse(line).unwrap(), &map).unwrap();
        for line in ["type \"pw\"", "type \"é😀\"", "press a", "press return", "press tab", "hold a", "press delete"] {
            let events = events(line);
            assert!(safety::enters_keys(&events), "Drive: {line}");
            let msgs = background::messages(&events).unwrap();
            assert!(msgs.iter().any(enters), "Background: {line}: {msgs:?}");
        }
        // Paste is a key chord: Drive checks it like any key; Background
        // refuses every chord (no modifier is ever posted), Alt included.
        for line in ["press ctrl+v", "press shift+insert", "press alt+f4", "press alt+a"] {
            let events = events(line);
            assert!(safety::enters_keys(&events), "Drive: {line}");
            let refused = background::messages(&events).unwrap_err();
            assert!(refused.contains("need drive mode"), "{line}: {refused}");
        }
        // Letting go and the pointer type nothing, in either mode.
        for line in ["release a", "click 5 5"] {
            let events = events(line);
            assert!(!safety::enters_keys(&events), "Drive: {line}");
            assert!(!background::messages(&events).unwrap().iter().any(enters), "Background: {line}");
        }
    }

    /// WM_SYSKEYDOWN (a key with Alt held, or F10) and WM_SYSCHAR are Alt
    /// accelerators and mnemonics, not text: no control inserts them. They
    /// are counted as typing all the same, so that a later Background that
    /// posts them cannot get past the check.
    #[test]
    fn alt_keys_would_be_checked_too() {
        assert!(enters(&Msg::Key { msg: WM_SYSKEYDOWN, vk: 0x41 }));
        assert!(enters(&Msg::Key { msg: WM_SYSCHAR, vk: 0x41 }));
        assert_eq!((WM_SYSKEYDOWN, WM_SYSCHAR), (0x0104, 0x0106));
    }

    #[test]
    fn a_browser_page_that_is_not_there_yet_is_unknown_and_a_known_one_is_not_asked_about() {
        for class in ["Chrome_RenderWidgetHostHWND", "Chrome_WidgetWin_1", "MozillaWindowClass", "chrome_widgetwin_0"] {
            assert!(web_class(class), "{class}");
        }
        for class in ["Notepad", "HwndWrapper[App;;1]", "XChrome_", "ApplicationFrameWindow", ""] {
            assert!(!web_class(class), "{class}");
        }
        assert!(web_framework("Chrome") && web_framework("Gecko"));
        assert!(!web_framework("Win32") && !web_framework("WPF") && !web_framework(""));

        // No tree: the window, its pane or an empty document has the focus.
        for (control_type, content) in
            [(control::WINDOW, false), (control::WINDOW, true), (control::PANE, true), (control::DOCUMENT, false)]
        {
            assert!(bare_focus(control_type, content), "{control_type} {content}");
        }
        // The page is there: its body, a field, a link, a button are known.
        for control_type in [control::DOCUMENT, control::EDIT, control::HYPERLINK, control::BUTTON] {
            assert!(!bare_focus(control_type, true), "{control_type}");
        }
        assert!(!bare_focus(control::EDIT, false), "an empty field is a known one");

        let class = "Chrome_WidgetWin_1";
        assert_eq!(focus_kind(class, 0, || Focus::Bare), Unknown);
        assert_eq!(receiver_kind(class, 0, || Scan::Bare, never_focus), Unknown);
        assert_eq!(receiver_kind(class, 0, || Scan::Found, || Focus::Bare), Unknown);
    }

    /// Firefox 127.0 said that its page had the focus while the page's
    /// password input had it, and a key then went into that input
    /// (tests/real_apps).
    #[test]
    fn in_firefox_a_focus_on_the_page_is_unknown_while_the_window_holds_a_password_field() {
        assert!(gecko_framework("Gecko") && gecko_framework("gecko"));
        assert!(!gecko_framework("Chrome") && !gecko_framework("Win32") && !gecko_framework(""));
        for class in ["MozillaWindowClass", "mozillawindowclass", "MozillaCompositorWindowClass"] {
            assert!(gecko_class(class) && web_class(class), "{class}");
        }
        for class in ["Chrome_WidgetWin_1", "Chrome_RenderWidgetHostHWND", "XMozilla", "Notepad", ""] {
            assert!(!gecko_class(class), "{class}");
        }

        let plain = Focus::Element { password: false };
        fn never() -> Scan {
            panic!("the window is searched for Firefox only")
        }
        // Chromium tells the field that has the focus: its page is the page.
        assert_eq!(page_focus(false, never), plain);
        // Firefox: with a password field in the window, or when that cannot
        // be told, where the keys go is not known.
        for scan in [Scan::Found, Scan::Failed, Scan::Bare] {
            assert_eq!(page_focus(true, || scan), Focus::Bare, "{scan:?}");
        }
        // Without one the page is an ordinary place to press keys, there too.
        assert_eq!(page_focus(true, || Scan::NoneFound), plain);

        // So no line types there without a yes: Drive, and Background, which
        // asks for the focus only when the window holds a password field.
        let class = "MozillaWindowClass";
        assert_eq!(focus_kind(class, 0, || page_focus(true, || Scan::Found)), Unknown);
        assert_eq!(focus_kind(class, 0, || page_focus(true, || Scan::NoneFound)), Plain);
        assert_eq!(receiver_kind(class, 0, || Scan::Found, || page_focus(true, || Scan::Found)), Unknown);
        assert!(safety::secure_entry(Unknown, false).is_err());
    }

    const WIN32: Engine = Engine { web: false, gecko: false };
    const CHROMIUM: Engine = Engine { web: true, gecko: false };
    const GECKO: Engine = Engine { web: true, gecko: true };
    const PLAIN: Focus = Focus::Element { password: false };

    fn told(control_type: i32, engine: Engine) -> Told {
        Told { password: Some(false), control_type: Some(control_type), engine: Some(engine) }
    }

    /// Drive's answer for one focused element with something under it, in a
    /// window that holds a password field.
    fn driven(t: Told) -> Focus {
        system_focus(|| Some((t, ())), |_| true, || Scan::Found)
    }

    #[test]
    fn an_engine_is_known_by_the_window_class_or_by_the_framework() {
        assert_eq!(Engine::of("MozillaWindowClass", ""), GECKO);
        assert_eq!(Engine::of("RenamedByAPerson", "Gecko"), GECKO);
        assert_eq!(Engine::of("Chrome_WidgetWin_1", "Win32"), CHROMIUM);
        assert_eq!(Engine::of("SomeApp", "Chrome"), CHROMIUM);
        assert_eq!(Engine::of("SomeApp", "Win32"), WIN32);
        assert_eq!(WIN32.or(GECKO), GECKO);
    }

    /// Firefox under a window class of its own choice, or Gecko inside
    /// another program: the class says nothing, its elements do.
    #[test]
    fn gecko_is_known_by_its_elements_where_the_window_class_does_not_say_so() {
        let page = told(control::DOCUMENT, GECKO);
        for window in [WIN32, GECKO] {
            assert_eq!(posted_focus(window, &[page]), Focus::Bare, "Background, {window:?}");
            assert_eq!(posted_focus(window, &[told(control::PANE, GECKO), page]), Focus::Bare, "{window:?}");
        }
        assert_eq!(driven(page), Focus::Bare, "Drive");
        // The same for a window or pane of any engine.
        assert_eq!(posted_focus(WIN32, &[told(control::PANE, CHROMIUM)]), Focus::Bare);
        // Where neither says so, a document is a document.
        assert_eq!(posted_focus(WIN32, &[told(control::DOCUMENT, WIN32)]), PLAIN);
        // Chromium tells the field that has the focus, so its page is the page.
        assert_eq!(posted_focus(CHROMIUM, &[told(control::DOCUMENT, CHROMIUM)]), PLAIN);
        assert_eq!(driven(told(control::DOCUMENT, CHROMIUM)), PLAIN);
    }

    /// Firefox named its page while a field in it had the focus; nothing
    /// shows that it could not name a dialog's group in the same way.
    #[test]
    fn in_gecko_a_focus_on_what_takes_no_keys_is_unknown_beside_a_password_field() {
        const GROUP: i32 = 50026;
        const CUSTOM: i32 = 50025;
        const TABLE: i32 = 50036;
        for container in [
            GROUP, CUSTOM, TABLE, control::LIST, control::TREE, control::MENU, control::TEXT, control::IMAGE,
            // A login form can be in one of these, as in a group.
            control::LIST_ITEM, control::TREE_ITEM, control::DATA_ITEM,
        ] {
            let t = told(container, GECKO);
            assert_eq!(posted_focus(GECKO, &[t]), Focus::Bare, "Background: {container}");
            assert_eq!(posted_focus(GECKO, &[told(control::DOCUMENT, GECKO), t]), Focus::Bare, "Background: {container}");
            assert_eq!(driven(t), Focus::Bare, "Drive: {container}");
            // Without a password field in the window it is an ordinary place.
            assert_eq!(system_focus(|| Some((t, ())), |_| true, || Scan::NoneFound), PLAIN, "{container}");
            // And in every other app, as before.
            for engine in [CHROMIUM, WIN32] {
                let t = told(container, engine);
                assert_eq!((posted_focus(engine, &[t]), driven(t)), (PLAIN, PLAIN), "{container} {engine:?}");
            }
        }
        // What takes keys itself is where the keys go.
        for control_type in [
            control::EDIT, control::COMBO_BOX, control::SPINNER, control::BUTTON, control::SPLIT_BUTTON,
            control::HYPERLINK, control::CHECK_BOX, control::RADIO_BUTTON, control::SLIDER, control::TAB_ITEM,
            control::MENU_ITEM,
        ] {
            let t = told(control_type, GECKO);
            assert_eq!((posted_focus(GECKO, &[t]), driven(t)), (PLAIN, PLAIN), "{control_type}");
            assert_eq!(posted_focus(GECKO, &[told(control::DOCUMENT, GECKO), t]), PLAIN, "{control_type} in the page");
        }
        // A type that cannot be read tells nothing.
        let unread = Told { control_type: None, ..told(0, GECKO) };
        assert_eq!((posted_focus(GECKO, &[unread]), driven(unread)), (Focus::Bare, Focus::Failed));
    }

    /// Gecko in a window that names another framework: a read that fails must
    /// not make an ordinary page of it.
    #[test]
    fn a_framework_that_cannot_be_read_is_unknown_and_never_another_engine() {
        for around in [WIN32, CHROMIUM] {
            assert_eq!(Engine::told(Some(""), None, around), None, "{around:?}");
            assert_eq!(Engine::told(Some(""), Some("Gecko"), around), Some(GECKO));
            assert_eq!(Engine::told(Some(""), Some(""), around), Some(around), "read, and there is none");
            assert_eq!(Engine::told(Some("MozillaWindowClass"), None, around), Some(GECKO));
        }
        assert_eq!(Engine::told(Some(""), None, GECKO), Some(GECKO), "the window says so");
        // The same for a class.
        for framework in ["", "Win32"] {
            assert_eq!(Engine::told(None, Some(framework), WIN32), None, "{framework:?}");
        }
        assert_eq!(Engine::told(None, Some("Gecko"), WIN32), Some(GECKO));
        assert_eq!(Engine::told(None, Some("Chrome"), WIN32), Some(CHROMIUM));
        assert_eq!(Engine::told(Some("Chrome_RenderWidgetHostHWND"), None, WIN32), Some(CHROMIUM));
        for control_type in [control::DOCUMENT, control::BUTTON] {
            let unread = Told { engine: None, ..told(control_type, WIN32) };
            for window in [WIN32, CHROMIUM] {
                assert_eq!(posted_focus(window, &[unread]), Focus::Failed, "Background: {control_type}");
            }
            assert_eq!(driven(unread), Focus::Failed, "Drive: {control_type}");
            // A password field is one all the same.
            let field = Told { password: Some(true), ..unread };
            assert_eq!((posted_focus(WIN32, &[field]), driven(field)), (Focus::Element { password: true }, Focus::Element { password: true }));
        }
    }

    #[test]
    fn a_password_field_that_is_told_is_one_and_what_cannot_be_read_is_not_plain() {
        for engine in [WIN32, CHROMIUM, GECKO] {
            let field = Told { password: Some(true), ..told(control::EDIT, engine) };
            let unread = Told { password: None, ..field };
            assert_eq!(posted_focus(engine, &[told(control::DOCUMENT, engine), field]), Focus::Element { password: true });
            assert_eq!(posted_focus(engine, &[unread, field]), Focus::Element { password: true });
            assert_eq!(posted_focus(engine, &[unread]), Focus::Failed);
            assert_eq!(posted_focus(engine, &[]), Focus::Nothing);
            assert_eq!((driven(field), driven(unread)), (Focus::Element { password: true }, Focus::Failed));
            assert_eq!(system_focus(|| None::<(Told, ())>, |_| true, || Scan::Found), Focus::Failed);
            // No page under the document yet.
            let empty = system_focus(|| Some((told(control::DOCUMENT, engine), ())), |_| false, || Scan::NoneFound);
            assert_eq!(empty, if engine.web { Focus::Bare } else { PLAIN });
        }
        // The password field took the focus between the two reads.
        let mut reads = [told(control::DOCUMENT, GECKO), Told { password: Some(true), ..told(control::EDIT, GECKO) }].into_iter();
        assert_eq!(system_focus(|| reads.next().map(|t| (t, ())), |_| true, || Scan::Failed), Focus::Element { password: true });
        // Whether there is a password field cannot be told.
        assert_eq!(system_focus(|| Some((told(control::DOCUMENT, GECKO), ())), |_| true, || Scan::Failed), Focus::Bare);
    }

    #[test]
    fn a_browser_is_asked_again_until_its_page_is_there_or_the_time_is_up() {
        let run = |answers: &[Focus], waits: usize| {
            let (mut answers, mut left, mut asked) = (answers.iter().copied(), waits, 0);
            let got = settled(
                Focus::Bare,
                || {
                    asked += 1;
                    answers.next().unwrap_or(Focus::Bare)
                },
                || {
                    left = left.saturating_sub(1);
                    left > 0
                },
            );
            (got, asked)
        };
        let field = Focus::Element { password: true };
        assert_eq!(run(&[field], 5), (field, 1), "known at once: no wait");
        assert_eq!(run(&[Focus::Bare, Focus::Bare, field], 5), (field, 3), "the page's password field");
        assert_eq!(run(&[Focus::Bare, Focus::Failed], 5), (Focus::Failed, 2));
        assert_eq!(run(&[], 4), (Focus::Bare, 4), "never there: it ends");
        assert!(WEB_WAIT > WEB_POLL && WEB_WAIT < Duration::from_secs(2), "a brief wait");
    }
}
