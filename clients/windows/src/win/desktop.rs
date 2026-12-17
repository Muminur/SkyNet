//! What the app's own windows ask Windows about the desktop: the running
//! apps with their names (per-app notes), and the local time zone (History's
//! times). The decisions are in [`crate::apps`]; this only reads raw values.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW;
use windows::core::HSTRING;

use super::probe;
use crate::apps::{self, AppWindow, RunningApp};
use crate::winlist;

/// The apps with a visible window, topmost first, each once.
pub fn running_apps() -> Vec<RunningApp> {
    let mut images: HashMap<u32, Option<String>> = HashMap::new();
    let mut descriptions: HashMap<String, Option<String>> = HashMap::new();
    let windows: Vec<AppWindow> = probe::raw_windows()
        .into_iter()
        .filter(|w| w.visible && !w.cloaked && !w.tool)
        .filter_map(|w| {
            let (pid, _) = winlist::owner(&w);
            let image = images.entry(pid).or_insert_with(|| probe::image_path(pid)).clone()?;
            let description = descriptions.entry(image.to_lowercase()).or_insert_with(|| description(&image)).clone();
            // SAFETY: a read-only query; a stale handle answers 0.
            let titled = unsafe { GetWindowTextLengthW(probe::hwnd(w.hwnd)) } > 0;
            Some(AppWindow { image, description, visible: true, cloaked: false, tool: false, titled })
        })
        .collect();
    apps::running(&windows)
}

/// The FileDescription in an executable's version resource ("Notepad"), in
/// the first language the resource lists.
pub fn description(image: &str) -> Option<String> {
    let path = HSTRING::from(image);
    // SAFETY: the buffer is as large as Windows asked for and outlives every
    // pointer VerQueryValueW hands back into it; lengths are checked.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()).ok()?;
        let block = data.as_ptr().cast::<c_void>();
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let (lang, codepage) = if VerQueryValueW(block, &HSTRING::from(r"\VarFileInfo\Translation"), &mut ptr, &mut len)
            .as_bool()
            && len >= 4
            && !ptr.is_null()
        {
            let pair = ptr.cast::<u16>();
            (*pair, *pair.add(1))
        } else {
            (0x0409, 0x04B0) // US English, Unicode
        };
        let key = format!(r"\StringFileInfo\{lang:04x}{codepage:04x}\FileDescription");
        if !VerQueryValueW(block, &HSTRING::from(key), &mut ptr, &mut len).as_bool() || ptr.is_null() || len == 0 {
            return None;
        }
        let text = std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize);
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        let s = String::from_utf16_lossy(&text[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Local time minus UTC, in seconds, now (daylight saving included).
pub fn utc_offset_s() -> i64 {
    let mut tz = TIME_ZONE_INFORMATION::default();
    // SAFETY: fills `tz`.
    let which = unsafe { GetTimeZoneInformation(&mut tz) };
    // 1: standard time, 2: daylight time, else no daylight saving here.
    let bias = tz.Bias
        + match which {
            1 => tz.StandardBias,
            2 => tz.DaylightBias,
            _ => 0,
        };
    -(bias as i64) * 60
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real Windows: lists this desktop's apps. Run by hand with
    /// `cargo test -p skynet-windows -- --ignored running_apps`.
    #[test]
    #[ignore = "reads the real desktop"]
    fn running_apps_on_this_desktop() {
        let apps = running_apps();
        for a in &apps {
            println!("{} {:?}", a.exe, a.description);
        }
        assert!(apps.iter().all(|a| !a.exe.is_empty()));
    }

    #[test]
    fn notepad_describes_itself_and_the_offset_is_sane() {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let d = description(&format!(r"{windir}\System32\notepad.exe"));
        assert!(d.is_some_and(|d| !d.is_empty()), "notepad.exe has a FileDescription");
        assert_eq!(description(r"C:\nowhere\none.exe"), None);
        assert!(utc_offset_s().abs() <= 14 * 3600);
    }
}
