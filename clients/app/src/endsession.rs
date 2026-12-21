//! Closing when Windows asks: an installer that replaces SkyNet's files (the
//! Restart Manager, `ENDSESSION_CLOSEAPP`), a sign-out or a shutdown. Without
//! this the app stays in the tray, holds `skynet.exe` and `skynet-brain.exe`
//! open, and an upgrade needs a restart of Windows to finish.
//!
//! The answer is what the tray's Quit does: leave the event loop, so the
//! session ends, held keys are let go and the brain stops with its app.

/// `WM_QUERYENDSESSION` and `WM_ENDSESSION`.
pub const QUERY: u32 = 0x0011;
pub const END: u32 = 0x0016;

/// What to do with a window message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// "May the session end?": yes. Nothing closes yet, another program can
    /// still say no.
    Agree,
    /// The session ends, or the installer needs the files: quit.
    Quit,
    /// It was called off: go on.
    Stay,
    /// Not about closing.
    Other,
}

pub fn answer(message: u32, wparam: usize) -> Answer {
    match (message, wparam) {
        (QUERY, _) => Answer::Agree,
        (END, 0) => Answer::Stay,
        (END, _) => Answer::Quit,
        _ => Answer::Other,
    }
}

#[cfg(windows)]
pub use win::{Watch, watch};

#[cfg(windows)]
mod win {
    use std::cell::RefCell;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
    };
    use windows::core::w;

    use super::{Answer, answer};

    thread_local! {
        /// What to run on [`Answer::Quit`]; the window lives on this thread.
        static QUIT: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    /// The hidden window that hears about it; closed when dropped.
    pub struct Watch(HWND);

    impl Watch {
        #[cfg(test)]
        pub fn window(&self) -> HWND {
            self.0
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            // SAFETY: the window this made, on the thread that made it (an
            // HWND keeps `Watch` from being sent to another).
            unsafe {
                let _ = DestroyWindow(self.0);
            }
            QUIT.with(|q| q.borrow_mut().take());
        }
    }

    unsafe extern "system" fn proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match answer(message, w.0) {
            Answer::Agree => LRESULT(1),
            Answer::Stay => LRESULT(0),
            Answer::Quit => {
                QUIT.with(|q| {
                    if let Some(quit) = q.borrow().as_ref() {
                        quit();
                    }
                });
                LRESULT(0)
            }
            // SAFETY: the message as it came.
            Answer::Other => unsafe { DefWindowProcW(hwnd, message, w, l) },
        }
    }

    /// Run `quit` when Windows closes the app. Call it on the thread that
    /// runs the event loop and keep the result while the loop runs. A real
    /// top-level window, never shown: message-only windows are not asked.
    pub fn watch(quit: impl Fn() + 'static) -> Result<Watch, String> {
        QUIT.with(|q| *q.borrow_mut() = Some(Box::new(quit)));
        // SAFETY: a window class with a static name and `proc`, and one
        // hidden window of it; a second registration fails and is harmless.
        unsafe {
            let module = GetModuleHandleW(None).map_err(|e| e.message())?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: w!("SkyNetEndSession"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("SkyNetEndSession"),
                w!("SkyNet"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            )
            .map(Watch)
            .map_err(|e| e.message())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_agrees_then_quits_only_when_the_session_really_ends() {
        assert_eq!(answer(QUERY, 0), Answer::Agree);
        assert_eq!(answer(END, 1), Answer::Quit);
        assert_eq!(answer(END, 0), Answer::Stay, "another program said no");
        assert_eq!(answer(0x0010, 1), Answer::Other, "WM_CLOSE is not ours");
    }

    #[cfg(windows)]
    #[test]
    fn the_hidden_window_hears_the_restart_manager() {
        use std::cell::Cell;
        use std::rc::Rc;

        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            ENDSESSION_CLOSEAPP, GA_ROOT, GetAncestor, IsWindowVisible, SendMessageW, WM_ENDSESSION, WM_QUERYENDSESSION,
        };

        assert_eq!((QUERY, END), (WM_QUERYENDSESSION, WM_ENDSESSION));
        let quits = Rc::new(Cell::new(0));
        let watch = {
            let quits = quits.clone();
            watch(move || quits.set(quits.get() + 1)).unwrap()
        };
        let hwnd = watch.window();
        let close = LPARAM(ENDSESSION_CLOSEAPP as isize);
        // SAFETY: messages to this test's own hidden window.
        unsafe {
            assert!(!IsWindowVisible(hwnd).as_bool());
            assert_eq!(GetAncestor(hwnd, GA_ROOT), hwnd, "a top-level window");
            assert_eq!(SendMessageW(hwnd, WM_QUERYENDSESSION, Some(WPARAM(0)), Some(close)).0, 1);
            assert_eq!(quits.get(), 0, "asking closes nothing");
            SendMessageW(hwnd, WM_ENDSESSION, Some(WPARAM(0)), Some(close));
            assert_eq!(quits.get(), 0, "called off");
            SendMessageW(hwnd, WM_ENDSESSION, Some(WPARAM(1)), Some(close));
            assert_eq!(quits.get(), 1);
        }
    }
}
