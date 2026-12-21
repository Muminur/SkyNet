//! Launch at login: the `SkyNet` value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, this user only.

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE: &str = "SkyNet";

/// Where Windows keeps what Task Manager > Startup apps turned off.
pub const APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// The command Windows runs at login: this program, quoted, starting hidden
/// in the tray.
pub fn command(exe: &std::path::Path) -> String {
    format!("\"{}\" --tray", exe.display())
}

pub trait RunKey {
    fn get(&self) -> Result<Option<String>, String>;
    fn set(&self, command: &str) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
    /// Windows runs the value: it was not turned off in Task Manager.
    fn approved(&self) -> Result<bool, String> {
        Ok(true)
    }
    /// Take that turning off back.
    fn approve(&self) -> Result<(), String> {
        Ok(())
    }
}

/// A StartupApproved value: an odd first byte (3 in Task Manager's case)
/// means turned off.
pub fn approves(value: &[u8]) -> bool {
    value.first().is_none_or(|b| b & 1 == 0)
}

/// Whether Windows starts SkyNet at sign-in now, whatever the settings say:
/// the value may have been removed, or turned off in Task Manager.
pub fn enabled(key: &dyn RunKey) -> Result<bool, String> {
    Ok(key.get()?.is_some() && key.approved()?)
}

/// Make the Run value match the setting. Turned on here, it also counts over
/// an earlier turning off in Task Manager.
pub fn apply(key: &dyn RunKey, enabled: bool, exe: &std::path::Path) -> Result<(), String> {
    let want = command(exe);
    match (enabled, key.get()?) {
        (true, have) => {
            if have.as_deref() != Some(want.as_str()) {
                key.set(&want)?;
            }
            if key.approved()? { Ok(()) } else { key.approve() }
        }
        (false, Some(_)) => key.delete(),
        (false, None) => Ok(()),
    }
}

/// `skynet --remove-login-item`: what the uninstaller runs (once, before it
/// removes the files) so Windows does not start a program that is gone.
pub const REMOVE_FLAG: &str = "--remove-login-item";

/// Remove the Run value if it starts this program (`exe`, the installed
/// one). A value that starts another copy, such as a build run from
/// elsewhere, stays: uninstalling this one must not turn that off.
pub fn remove(key: &dyn RunKey, exe: &std::path::Path) -> Result<(), String> {
    match key.get()? {
        Some(have) if have.eq_ignore_ascii_case(&command(exe)) => key.delete(),
        _ => Ok(()),
    }
}

#[cfg(windows)]
pub use win::Registry;

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCloseKey,
        RegDeleteKeyValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::HSTRING;

    use super::{APPROVED_KEY, RUN_KEY, RunKey, VALUE, approves};

    pub struct Registry;

    fn check(e: WIN32_ERROR, what: &str) -> Result<(), String> {
        if e.is_ok() { Ok(()) } else { Err(format!("cannot {what} the login item ({})", e.0)) }
    }

    impl RunKey for Registry {
        fn get(&self) -> Result<Option<String>, String> {
            let (key, value) = (HSTRING::from(RUN_KEY), HSTRING::from(VALUE));
            let mut size = 0u32;
            // SAFETY: a size query with no buffer.
            let e = unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &value, RRF_RT_REG_SZ, None, None, Some(&mut size)) };
            if e == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            check(e, "read")?;
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            // SAFETY: `buf` holds `size` bytes.
            let e = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &key,
                    &value,
                    RRF_RT_REG_SZ,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut size),
                )
            };
            check(e, "read")?;
            let s = String::from_utf16_lossy(&buf);
            Ok(Some(s.trim_end_matches('\0').to_string()))
        }

        fn set(&self, command: &str) -> Result<(), String> {
            let mut key = HKEY::default();
            // SAFETY: opens an existing per-user key; closed below.
            check(unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), None, KEY_SET_VALUE | KEY_QUERY_VALUE, &mut key) }, "open")?;
            let data: Vec<u8> = command.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
            // SAFETY: `data` is a NUL-terminated UTF-16 string.
            let e = unsafe { RegSetValueExW(key, &HSTRING::from(VALUE), None, REG_SZ, Some(&data)) };
            // SAFETY: opened above.
            let _ = unsafe { RegCloseKey(key) };
            check(e, "save")
        }

        fn delete(&self) -> Result<(), String> {
            // SAFETY: plain call with owned strings.
            let e = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), &HSTRING::from(VALUE)) };
            if e == ERROR_FILE_NOT_FOUND { Ok(()) } else { check(e, "remove") }
        }

        fn approved(&self) -> Result<bool, String> {
            let mut buf = [0u8; 64]; // 12 bytes today
            let mut size = buf.len() as u32;
            // SAFETY: `buf` holds `size` bytes.
            let e = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(APPROVED_KEY),
                    &HSTRING::from(VALUE),
                    RRF_RT_REG_BINARY,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut size),
                )
            };
            if e == ERROR_FILE_NOT_FOUND {
                return Ok(true); // never turned off
            }
            check(e, "read")?;
            Ok(approves(&buf[..(size as usize).min(buf.len())]))
        }

        fn approve(&self) -> Result<(), String> {
            // SAFETY: plain call with owned strings.
            let e = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(APPROVED_KEY), &HSTRING::from(VALUE)) };
            if e == ERROR_FILE_NOT_FOUND { Ok(()) } else { check(e, "turn on") }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct Fake(RefCell<Option<String>>, RefCell<u32>, RefCell<Vec<u8>>);

    impl RunKey for Fake {
        fn get(&self) -> Result<Option<String>, String> {
            Ok(self.0.borrow().clone())
        }
        fn set(&self, c: &str) -> Result<(), String> {
            *self.1.borrow_mut() += 1;
            *self.0.borrow_mut() = Some(c.into());
            Ok(())
        }
        fn delete(&self) -> Result<(), String> {
            *self.0.borrow_mut() = None;
            Ok(())
        }
        fn approved(&self) -> Result<bool, String> {
            Ok(approves(&self.2.borrow()))
        }
        fn approve(&self) -> Result<(), String> {
            self.2.borrow_mut().clear();
            Ok(())
        }
    }

    #[test]
    fn what_windows_does_counts_not_the_setting() {
        let k = Fake::default();
        let exe = std::path::Path::new(r"C:\Program Files\SkyNet\skynet.exe");
        assert_eq!(enabled(&k), Ok(false));
        apply(&k, true, exe).unwrap();
        assert_eq!(enabled(&k), Ok(true));
        // Task Manager > Startup apps > Disable, as Windows writes it.
        *k.2.borrow_mut() = vec![3, 0, 0, 0, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0xDA, 1];
        assert_eq!(enabled(&k), Ok(false));
        // Turned on in SkyNet again: on, not only written.
        apply(&k, true, exe).unwrap();
        assert_eq!(enabled(&k), Ok(true));
        // Enabled again in Task Manager.
        *k.2.borrow_mut() = vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(enabled(&k), Ok(true));
        *k.0.borrow_mut() = None;
        assert_eq!(enabled(&k), Ok(false), "removed by another program");
    }

    #[test]
    fn follows_the_setting() {
        let k = Fake::default();
        let exe = std::path::Path::new(r"C:\Program Files\SkyNet\skynet.exe");
        apply(&k, true, exe).unwrap();
        assert_eq!(k.0.borrow().as_deref(), Some("\"C:\\Program Files\\SkyNet\\skynet.exe\" --tray"));
        apply(&k, true, exe).unwrap();
        assert_eq!(*k.1.borrow(), 1, "already right: not written again");
        apply(&k, false, exe).unwrap();
        assert!(k.0.borrow().is_none());
    }

    #[test]
    fn the_uninstaller_removes_it() {
        let installed = std::path::Path::new(r"C:\Users\u\AppData\Local\Programs\SkyNet\skynet.exe");
        let k = Fake::default();
        remove(&k, installed).unwrap();
        assert!(k.0.borrow().is_none(), "none there: nothing to do");
        apply(&k, true, installed).unwrap();
        remove(&k, installed).unwrap();
        assert!(k.0.borrow().is_none());
    }

    #[test]
    fn the_uninstaller_leaves_another_copy() {
        let k = Fake::default();
        apply(&k, true, std::path::Path::new(r"D:\builds\debug\skynet.exe")).unwrap();
        remove(&k, std::path::Path::new(r"C:\Users\u\AppData\Local\Programs\SkyNet\skynet.exe")).unwrap();
        assert!(k.0.borrow().is_some(), "another copy's login item stays");
    }
}
