//! `type #N` into a classic edit control in Background, by window messages:
//! UI Automation's SetValue would bring its app to the front.
//!
//! EM_REPLACESEL hands over a text. Windows copies it into the other process
//! for messages below WM_USER, as this one is, also with a timeout
//! (SendMessageTimeoutW, Remarks). The field's own text is never asked for,
//! only its length.

use skynet_client_core::privacy::TargetBinding;
use skynet_client_core::protocol::SECURE_FIELD_ELEMENT;
use skynet_client_core::safety::STOPPED_BY_USER;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, HWND, LPARAM, SetLastError, WIN32_ERROR, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_MULTILINE, ES_READONLY, GWL_STYLE, GetWindowLongPtrW, IsWindowUnicode, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT,
    SendMessageTimeoutW, WM_GETTEXTLENGTH,
};
use windows::core::HSTRING;

use super::ax::{MAYBE_ACTED, NOT_ACTED};
use super::input::{ancestry, owned_by};
use super::probe;
use crate::{secure, uia};

/// Winuser.h.
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EM_GETLIMITTEXT: u32 = 0x00D5;

/// How long the app may take to answer one message.
const ANSWER_MS: u32 = 2000;

const REFUSED: &str = "input: the app refused the text (it may run as administrator)";
const NOT_COUNTED: &str =
    "uia: act: the text was sent, but the app did not answer in time, so how much of it the field took is not known";

/// Why a message has no answer.
enum Unsent {
    /// Windows did not let it through, so the app never got it.
    Refused,
    /// The app may still handle it.
    Unanswered,
}

fn send(h: HWND, message: u32, wparam: usize, lparam: isize) -> Result<usize, Unsent> {
    let mut answer = 0;
    // SAFETY: messages of an edit control; the one pointer, to a text that
    // ends in a zero, is copied by Windows before this returns.
    let (sent, why) = unsafe {
        SetLastError(WIN32_ERROR(0));
        let flags = SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT;
        let sent = SendMessageTimeoutW(h, message, WPARAM(wparam), LPARAM(lparam), flags, ANSWER_MS, Some(&mut answer));
        (sent, GetLastError())
    };
    match sent.0 {
        0 if why == ERROR_ACCESS_DENIED => Err(Unsent::Refused),
        0 => Err(Unsent::Unanswered),
        _ => Ok(answer),
    }
}

/// [`send`] before anything was typed.
fn ask(h: HWND, message: u32, wparam: usize, lparam: isize) -> Result<usize, String> {
    send(h, message, wparam, lparam).map_err(|why| match why {
        Unsent::Refused => REFUSED.into(),
        Unsent::Unanswered => NOT_ACTED.into(),
    })
}

fn style(h: HWND) -> u32 {
    // SAFETY: a plain query on a window handle; a stale one answers 0.
    unsafe { GetWindowLongPtrW(h, GWL_STYLE) as u32 }
}

/// Whether the window is a classic edit control of the bound target.
pub(super) fn is_classic(h: HWND, target: TargetBinding) -> bool {
    owned_by(h, target) && secure::edit_class(&probe::class_name(h))
}

/// Whether the person could type into it now. Asks the app nothing.
fn takes_text(h: HWND, target: TargetBinding, stopped: &dyn Fn() -> bool) -> Result<(), String> {
    if stopped() {
        return Err(STOPPED_BY_USER.into());
    }
    if !owned_by(h, target) {
        return Err("stale_target".into());
    }
    // A window its own dialog disabled takes no input, nor does what is in it.
    // SAFETY: plain queries on window handles.
    if !ancestry(h).iter().all(|w| unsafe { IsWindowEnabled(probe::hwnd(*w)) }.as_bool()) {
        return Err("element_disabled".into());
    }
    let style = style(h);
    if style & ES_READONLY as u32 != 0 {
        return Err("bad_command: the field is read-only".into());
    }
    if secure::classic(&probe::class_name(h), style) != Some(false) {
        return Err(SECURE_FIELD_ELEMENT.into());
    }
    Ok(())
}

/// Adds `text` at the end of the edit control `h`. `password`: the whole
/// check for a password field, through UI Automation. `begin`: right before
/// the text goes out; false when it was given up on meanwhile. The text is
/// sent once at most: a message that was not answered may still be handled.
pub(super) fn insert(
    h: HWND,
    target: TargetBinding,
    text: &str,
    stopped: &dyn Fn() -> bool,
    password: &mut dyn FnMut() -> Option<bool>,
    begin: &mut dyn FnMut() -> bool,
) -> Result<(), String> {
    let text = uia::edit_text(text, style(h) & ES_MULTILINE as u32 != 0)?;
    takes_text(h, target, stopped)?;
    if probe::shuts_us_out(h) {
        return Err(REFUSED.into());
    }
    let limit = ask(h, EM_GETLIMITTEXT, 0, 0)?;
    if uia::password_now(false, password()) {
        return Err(SECURE_FIELD_ELEMENT.into());
    }
    // After the check, which may take long: the field may grow meanwhile.
    let before = ask(h, WM_GETTEXTLENGTH, 0, 0)?;
    ask(h, EM_SETSEL, before, before as isize)?;
    // All of that took the app's time: once more, with no message in between.
    takes_text(h, target, stopped)?;
    if !begin() {
        return Err(NOT_ACTED.into());
    }
    let wide = HSTRING::from(text.as_str());
    send(h, EM_REPLACESEL, 1, wide.as_ptr() as isize).map_err(|why| match why {
        Unsent::Refused => REFUSED,
        Unsent::Unanswered => MAYBE_ACTED,
    })?;
    let after = send(h, WM_GETTEXTLENGTH, 0, 0).map_err(|_| NOT_COUNTED)?;
    let class = probe::class_name(h).to_ascii_lowercase();
    // SAFETY: a plain query on a window handle.
    let plain = !class.contains("rich") && unsafe { IsWindowUnicode(h) }.as_bool();
    uia::all_taken(&text, uia::EditCounts { before, after, limit, plain })
}
