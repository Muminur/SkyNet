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
use windows::Win32::Globalization::{CT_CTYPE1, GetStringTypeW};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_MULTILINE, ES_NUMBER, ES_READONLY, GWL_STYLE, GetWindowLongPtrW, IsWindowUnicode, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT,
    SendMessageTimeoutW, WM_GETTEXTLENGTH,
};
use windows::core::HSTRING;

use super::ax::{MAYBE_ACTED, NOT_ACTED};
use super::input::{HeldFront, ancestry, hold_front, owned_by, settle_front};
use super::probe;
use crate::{secure, uia};

/// Winuser.h.
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EM_GETLIMITTEXT: u32 = 0x00D5;

/// A caret position no text reaches: the end, wherever that is by now.
const PAST_THE_END: usize = i32::MAX as usize;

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

fn is_rich(h: HWND) -> bool {
    probe::class_name(h).to_ascii_lowercase().contains("rich")
}

/// Whether every character is one that an ES_NUMBER field lets a person type:
/// Windows' own digits, so more than 0 to 9. The style stops typed keys only,
/// not a text that comes in a message.
fn digits_only(text: &str) -> bool {
    const C1_DIGIT: u16 = 0x0004;
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut types = vec![0u16; units.len()];
    // SAFETY: room for one type for each unit.
    !units.is_empty()
        && unsafe { GetStringTypeW(CT_CTYPE1, &units, types.as_mut_ptr()) }.is_ok()
        && types.iter().all(|t| t & C1_DIGIT != 0)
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
/// sent once at most, with the foreground locked (`front`): a message that was not answered may still be handled.
pub(super) fn insert(
    h: HWND,
    target: TargetBinding,
    text: &str,
    stopped: &dyn Fn() -> bool,
    password: &mut dyn FnMut() -> Option<bool>,
    begin: &mut dyn FnMut() -> bool,
    front: &HeldFront,
) -> Result<(), String> {
    takes_text(h, target, stopped)?;
    let style = style(h);
    // (In a rich edit the same bit is ES_DISABLENOSCROLL.)
    if style & ES_NUMBER as u32 != 0 && !is_rich(h) && !digits_only(text) {
        return Err("bad_command: the field takes digits only".into());
    }
    let text = uia::edit_text(text, style & ES_MULTILINE as u32 != 0)?;
    if probe::shuts_us_out(h) {
        return Err(REFUSED.into());
    }
    let limit = ask(h, EM_GETLIMITTEXT, 0, 0)?;
    if uia::password_now(false, password()) {
        return Err(SECURE_FIELD_ELEMENT.into());
    }
    // After the check, which may take long: the field may grow meanwhile.
    let before = ask(h, WM_GETTEXTLENGTH, 0, 0)?;
    ask(h, EM_SETSEL, PAST_THE_END, PAST_THE_END as isize)?;
    // All of that took the app's time: once more, with no message in between.
    takes_text(h, target, stopped)?;
    if !begin() {
        return Err(NOT_ACTED.into());
    }
    let wide = HSTRING::from(text.as_str());
    // An app may move its focus when its text changes, which activates its window.
    hold_front(front);
    send(h, EM_REPLACESEL, 1, wide.as_ptr() as isize).map_err(|why| match why {
        Unsent::Refused => REFUSED,
        Unsent::Unanswered => MAYBE_ACTED,
    })?;
    let after = send(h, WM_GETTEXTLENGTH, 0, 0).map_err(|_| NOT_COUNTED)?;
    settle_front(front);
    // SAFETY: a plain query on a window handle.
    let plain = !is_rich(h) && unsafe { IsWindowUnicode(h) }.as_bool();
    uia::all_taken(&text, uia::EditCounts { before, after, limit, plain })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, ES_AUTOHSCROLL, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR, WM_GETTEXT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    /// A control of this thread that is never shown.
    struct Hidden(HWND);

    impl Hidden {
        fn new(class: PCWSTR, style: i32, text: &str) -> Hidden {
            // SAFETY: a window of this thread, of a class Windows registers.
            Hidden(unsafe {
                let style = WS_POPUP | WINDOW_STYLE((style | ES_AUTOHSCROLL) as u32);
                CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), style, 0, 0, 300, 60, None, None, None, None)
                    .unwrap()
            })
        }

        fn text(&self) -> String {
            let mut buf = [0u16; 200];
            // SAFETY: a message to this thread's own window; the buffer outlives it.
            let n = unsafe {
                SendMessageW(self.0, WM_GETTEXT, Some(WPARAM(buf.len())), Some(LPARAM(buf.as_mut_ptr() as isize)))
            };
            String::from_utf16_lossy(&buf[..n.0 as usize])
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            // SAFETY: this thread's own window.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    /// Not in Microsoft's documentation of EM_SETSEL: a position past the end
    /// is the end, in each kind of control.
    #[test]
    fn a_position_past_the_end_is_the_end() {
        // SAFETY: Windows' own rich edit, which registers its class.
        unsafe { LoadLibraryW(w!("msftedit.dll")) }.unwrap();
        for (class, style, text) in [
            (w!("EDIT"), 0, "one"),
            (w!("EDIT"), 0, ""),
            (w!("EDIT"), ES_MULTILINE, "one\r\ntwo"),
            (w!("EDIT"), ES_MULTILINE, "one\r\n"),
            (w!("RICHEDIT50W"), 0, "one"),
            (w!("RICHEDIT50W"), ES_MULTILINE, "one\r\ntwo"),
            (w!("RICHEDIT50W"), ES_MULTILINE, "one\r\n"),
        ] {
            let edit = Hidden::new(class, style, text);
            assert!(send(edit.0, EM_SETSEL, 0, 0).is_ok(), "the caret is at the start");
            assert!(send(edit.0, EM_SETSEL, PAST_THE_END, PAST_THE_END as isize).is_ok());
            assert!(send(edit.0, EM_REPLACESEL, 1, w!("!").as_ptr() as isize).is_ok());
            assert_eq!(edit.text(), format!("{text}!"));
        }
    }

    #[test]
    fn digits_are_what_windows_lets_a_person_type() {
        for c in "0123456789a.-+, \u{663}\u{9e9}\u{ff15}\u{b2}\u{bd}\u{2163}\u{4e09}".chars() {
            let edit = Hidden::new(w!("EDIT"), ES_NUMBER, "");
            // SAFETY: a message without pointers to this thread's own window.
            unsafe { SendMessageW(edit.0, WM_CHAR, Some(WPARAM(c as usize)), Some(LPARAM(1))) };
            let typed = !edit.text().is_empty();
            assert_eq!(digits_only(&c.to_string()), typed, "{c}");
        }
        for (text, digits) in [("12", true), ("12 pcs", false), ("-1", false), ("1.5", false), ("1\u{1F600}", false)] {
            assert_eq!(digits_only(text), digits, "{text}");
        }
    }
}
