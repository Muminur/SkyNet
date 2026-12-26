//! Provider keys in Windows Credential Manager (generic credentials named
//! `SkyNet/<ENV NAME>`, this user only). They leave the store only as the
//! brain process's environment, never into files or logs.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// The keys the app keeps: `providers::KEYS` (label, env name and more).
pub use crate::providers::KEYS;

pub fn target(env: &str) -> String {
    format!("SkyNet/{env}")
}

pub trait KeyStore: Send + Sync {
    fn get(&self, env: &str) -> Result<Option<String>, String>;
    fn set(&self, env: &str, value: &str) -> Result<(), String>;
    fn delete(&self, env: &str) -> Result<(), String>;

    /// Every saved key as (env name, value), for the brain's environment.
    fn env(&self) -> Result<Vec<(String, String)>, String> {
        let mut out = vec![];
        for k in KEYS {
            if let Some(v) = self.get(k.env)?.filter(|v| !v.is_empty()) {
                out.push((k.env.to_string(), v));
            }
        }
        Ok(out)
    }
}

/// A key that is only whitespace, or has a line break, is a paste mistake.
pub fn check_key(value: &str) -> Result<String, String> {
    let v = value.trim();
    if v.is_empty() {
        return Err("The key is empty.".into());
    }
    if v.chars().any(|c| c.is_control() || c.is_whitespace()) || v.len() > 4096 {
        return Err("That does not look like an API key (spaces or line breaks).".into());
    }
    Ok(v.to_string())
}

/// In memory (tests, and machines without Credential Manager).
#[derive(Default)]
pub struct MemoryStore(Mutex<BTreeMap<String, String>>);

impl KeyStore for MemoryStore {
    fn get(&self, env: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap_or_else(|e| e.into_inner()).get(env).cloned())
    }

    fn set(&self, env: &str, value: &str) -> Result<(), String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(env.into(), check_key(value)?);
        Ok(())
    }

    fn delete(&self, env: &str) -> Result<(), String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(env);
        Ok(())
    }
}

#[cfg(windows)]
pub use win::CredentialStore;

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW, CredFree,
        CredReadW, CredWriteW,
    };
    use windows::core::{HSTRING, PWSTR};

    use super::{KeyStore, check_key, target};

    /// Windows Credential Manager, this user's vault.
    pub struct CredentialStore;

    impl CredentialStore {
        /// Remove every `SkyNet/...` generic credential, the keys Settings
        /// offers and any other (`forget`, the uninstaller's "Remove my
        /// data"). Returns how many were removed; an error when one stays.
        pub fn delete_all(&self) -> Result<usize, String> {
            let mut count = 0u32;
            let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `list` receives an array of `count` pointers that CredFree releases below.
            match unsafe { CredEnumerateW(&HSTRING::from(target("*")), None, &mut count, &mut list) } {
                Ok(()) => {}
                Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(0),
                Err(e) => return Err(format!("Credential Manager could not list the keys ({})", e.code())),
            }
            let mut names = vec![];
            for i in 0..count as usize {
                // SAFETY: CredEnumerateW returned `count` valid credential pointers.
                let cred = unsafe { &**list.add(i) };
                if cred.Type == CRED_TYPE_GENERIC && !cred.TargetName.is_null() {
                    // SAFETY: TargetName is a NUL-terminated string inside the block.
                    names.push(unsafe { cred.TargetName.to_string() }.unwrap_or_default());
                }
            }
            // SAFETY: allocated by CredEnumerateW.
            unsafe { CredFree(list as *const _) };
            let (mut removed, mut left) = (0, vec![]);
            for name in names.iter().filter(|n| n.starts_with(&target(""))) {
                // SAFETY: plain call with an owned string.
                match unsafe { CredDeleteW(&HSTRING::from(name.as_str()), CRED_TYPE_GENERIC, None) } {
                    Ok(()) => removed += 1,
                    Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => {}
                    // The name (`SkyNet/OPENAI_API_KEY`), never the key.
                    Err(e) => left.push(format!("{name} ({})", e.code())),
                }
            }
            if left.is_empty() {
                Ok(removed)
            } else {
                Err(format!("Windows Credential Manager could not remove {}", left.join(", ")))
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl KeyStore for CredentialStore {
        fn get(&self, env: &str) -> Result<Option<String>, String> {
            let name = HSTRING::from(target(env));
            let mut out: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `out` receives a block CredFree releases below.
            match unsafe { CredReadW(&name, CRED_TYPE_GENERIC, None, &mut out) } {
                Ok(()) => {
                    // SAFETY: CredReadW succeeded, so `out` points at a credential.
                    let cred = unsafe { &*out };
                    let bytes = if cred.CredentialBlob.is_null() {
                        vec![]
                    } else {
                        // SAFETY: the blob has CredentialBlobSize bytes.
                        unsafe { std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize) }
                            .to_vec()
                    };
                    // SAFETY: allocated by CredReadW.
                    unsafe { CredFree(out as *const _) };
                    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    Ok(Some(String::from_utf16_lossy(&units)))
                }
                Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
                Err(e) => Err(format!("Credential Manager could not read the key ({})", e.code())),
            }
        }

        fn set(&self, env: &str, value: &str) -> Result<(), String> {
            let value = check_key(value)?;
            let mut name = wide(&target(env));
            let mut user = wide(env);
            let mut blob: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let cred = CREDENTIALW {
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(name.as_mut_ptr()),
                Comment: PWSTR::null(),
                LastWritten: FILETIME::default(),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                AttributeCount: 0,
                Attributes: std::ptr::null_mut(),
                TargetAlias: PWSTR::null(),
                UserName: PWSTR(user.as_mut_ptr()),
            };
            // SAFETY: every pointer in `cred` outlives the call.
            let r = unsafe { CredWriteW(&cred, 0) };
            blob.iter_mut().for_each(|b| *b = 0);
            r.map_err(|e| format!("Credential Manager could not save the key ({})", e.code()))
        }

        fn delete(&self, env: &str) -> Result<(), String> {
            let name = HSTRING::from(target(env));
            // SAFETY: plain call with an owned string.
            match unsafe { CredDeleteW(&name, CRED_TYPE_GENERIC, None) } {
                Ok(()) => Ok(()),
                Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
                Err(e) => Err(format!("Credential Manager could not remove the key ({})", e.code())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_reach_only_the_environment_list() {
        let s = MemoryStore::default();
        s.set("OPENAI_API_KEY", "  sk-test-123  ").unwrap();
        assert!(s.set("GEMINI_API_KEY", "two words").is_err());
        assert!(s.set("GEMINI_API_KEY", " ").is_err());
        assert_eq!(s.env().unwrap(), vec![("OPENAI_API_KEY".to_string(), "sk-test-123".to_string())]);
        s.delete("OPENAI_API_KEY").unwrap();
        assert!(s.env().unwrap().is_empty());
        assert_eq!(target("OPENAI_API_KEY"), "SkyNet/OPENAI_API_KEY");
    }
}
