//! The tray icon's left click: show the popover, or hide it when it is on
//! screen. "On screen" is what Windows says about the popover's own window
//! (IsWindowVisible), not only what the UI toolkit believes: the two can
//! disagree, and a toggle that trusts the toolkit then never shows it
//! (the toolkit thinks it is shown, so showing it again does nothing).

/// What a tray click does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    /// On screen: hide it.
    Hide,
    /// Off screen and the toolkit agrees: show it.
    Show,
    /// Off screen while the toolkit thinks it is shown: hide it in the
    /// toolkit first, so the show that follows really shows it.
    Reshow,
}

/// `toolkit`: the toolkit's own idea; `os`: Windows' (None when the window
/// could not be found, then the toolkit decides).
pub fn toggle(toolkit: bool, os: Option<bool>) -> Toggle {
    match (toolkit, os.unwrap_or(toolkit)) {
        (_, true) => Toggle::Hide,
        (true, false) => Toggle::Reshow,
        (false, false) => Toggle::Show,
    }
}

/// Whether the person can see a window Windows calls `visible`: a minimized
/// one counts as visible to Windows, but a toggle must bring it back.
pub fn on_screen(visible: bool, minimized: bool) -> bool {
    visible && !minimized
}

/// After a show: Windows still has it hidden, so show it ourselves.
pub fn needs_force(os_after_show: Option<bool>) -> bool {
    os_after_show == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimized_window_is_shown_not_hidden() {
        assert!(on_screen(true, false));
        assert!(!on_screen(true, true) && !on_screen(false, false));
        assert_eq!(toggle(true, Some(on_screen(true, true))), Toggle::Reshow);
    }

    #[test]
    fn the_toggle_follows_what_is_on_screen() {
        assert_eq!(toggle(true, Some(true)), Toggle::Hide);
        assert_eq!(toggle(false, Some(false)), Toggle::Show);
        // The stuck case: the toolkit thinks it is shown, Windows has it hidden.
        assert_eq!(toggle(true, Some(false)), Toggle::Reshow);
        // On screen though the toolkit thinks not: hide it.
        assert_eq!(toggle(false, Some(true)), Toggle::Hide);
        // The window not found: the toolkit decides.
        assert_eq!((toggle(true, None), toggle(false, None)), (Toggle::Hide, Toggle::Show));
        assert!(needs_force(Some(false)) && !needs_force(Some(true)) && !needs_force(None));
    }
}
