//! The real parts of built-in updates (`update.rs` decides everything):
//! HTTPS with WinHTTP (Windows' own TLS and proxy settings, redirects not
//! followed so `update::open` checks each one), SHA-256 with CNG, starting
//! the setup, and the Settings > Updates card. The key rows' Test key uses the
//! same HTTPS ([`KeyProbe`]).

use std::cell::RefCell;
use std::ffi::c_void;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use slint::ComponentHandle;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_COOKIES,
    WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR};

use crate::Settings;
use crate::ui::SettingsWindow;
use crate::update::{
    self, Answer, Digest, Feed, Http, Launch, NetError, Outcome, Ready, Trigger, Trust, Updates, split_url,
};

// ---------------------------------------------------------------------- HTTP

/// A WinHTTP handle, closed when dropped.
struct Handle(*mut c_void);

// SAFETY: WinHTTP handles may be used from any thread; each is used by one
// thread at a time here.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a handle WinHTTP returned, closed once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn net_error(code: u32) -> NetError {
    match code {
        12002 => NetError::Timeout,
        // Secure failure, bad CA, name, date, revocation, client cert.
        12037 | 12038 | 12044 | 12045 | 12057 | 12169 | 12175 | 12179 => NetError::Tls,
        _ => NetError::Unreachable,
    }
}

fn last_error() -> NetError {
    // SAFETY: reads this thread's last error.
    net_error(unsafe { GetLastError() }.0)
}

fn win_error(e: &windows::core::Error) -> NetError {
    net_error((e.code().0 as u32) & 0xffff)
}

/// HTTPS GETs with WinHTTP: the system's certificate store and proxy, 10 s
/// timeouts, no cookies, no auth, redirects returned, not followed.
pub struct WinHttp;

struct Body {
    // Dropped in this order: the request, then its connection and session.
    request: Handle,
    _connect: Handle,
    _session: Handle,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut got = 0u32;
        let want = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: WinHTTP writes at most `want` bytes into `buf`.
        unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr().cast(), want, &mut got) }.map_err(|e| {
            let kind = if win_error(&e) == NetError::Timeout {
                std::io::ErrorKind::TimedOut
            } else {
                std::io::ErrorKind::Other
            };
            std::io::Error::new(kind, e.message())
        })?;
        Ok(got as usize)
    }
}

impl Http for WinHttp {
    fn get(&self, url: &str, accept: &str) -> Result<Answer, NetError> {
        let mut headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
        send(url, &mut headers, 10_000)
    }
}

/// Test key's GET: the provider's models list with the key in its header, an
/// 8 s timeout, only the status read. The wide header buffer WinHTTP gets is
/// wiped after the call, and nothing here is logged.
pub struct KeyProbe;

impl crate::providers::Probe for KeyProbe {
    fn status(&self, url: &str, headers: &[(&'static str, String)]) -> Result<u16, crate::providers::NetFail> {
        use crate::providers::NetFail;
        let mut text = String::from("Accept: application/json\r\n");
        for (k, v) in headers {
            text.push_str(&format!("{k}: {v}\r\n"));
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let r = send(url, &mut wide, 8_000).map(|a| a.status);
        r.map_err(|e| match e {
            NetError::Timeout => NetFail::Timeout,
            NetError::Tls => NetFail::Tls,
            NetError::Unreachable => NetFail::Unreachable,
        })
    }
}

/// One HTTPS GET with these request headers (`Name: value\r\n` each), wiped
/// once sent; timeouts in milliseconds.
fn send(url: &str, headers: &mut [u16], timeout_ms: i32) -> Result<Answer, NetError> {
    let r = send_inner(url, headers, timeout_ms);
    headers.iter_mut().for_each(|u| *u = 0);
    r
}

fn send_inner(url: &str, headers: &[u16], timeout_ms: i32) -> Result<Answer, NetError> {
    let t = split_url(url).ok_or(NetError::Unreachable)?;
    // SAFETY: plain WinHTTP calls; every handle is closed by `Handle`, and
    // the buffers passed live across each call.
    unsafe {
        let session = Handle(WinHttpOpen(
            &HSTRING::from(update::USER_AGENT),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(last_error());
        }
        WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms).map_err(|e| win_error(&e))?;
        let port = t.port.unwrap_or(INTERNET_DEFAULT_HTTPS_PORT);
        let connect = Handle(WinHttpConnect(session.0, &HSTRING::from(t.host.as_str()), port, 0));
        if connect.0.is_null() {
            return Err(last_error());
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            &HSTRING::from("GET"),
            &HSTRING::from(t.path.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(last_error());
        }
        let off = (WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS).to_ne_bytes();
        WinHttpSetOption(Some(request.0.cast_const()), WINHTTP_OPTION_DISABLE_FEATURE, Some(&off[..]))
            .map_err(|e| win_error(&e))?;
        WinHttpSendRequest(request.0, Some(headers), None, 0, 0, 0).map_err(|e| win_error(&e))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| win_error(&e))?;
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| win_error(&e))?;
        let mut buf = vec![0u16; 4096];
        let mut bytes = (buf.len() * 2) as u32;
        let location = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast()),
            &mut bytes,
            std::ptr::null_mut(),
        )
        .ok()
        .map(|_| String::from_utf16_lossy(&buf[..(bytes as usize / 2).min(buf.len())]));
        Ok(Answer {
            status: status as u16,
            location,
            body: Box::new(Body { request, _connect: connect, _session: session }),
        })
    }
}

// -------------------------------------------------------------------- SHA-256

/// SHA-256 with Windows' CNG (bcrypt.dll).
pub struct Cng;

impl Digest for Cng {
    fn sha256(&self, path: &Path) -> Result<[u8; 32], String> {
        use windows::Win32::Security::Cryptography::{
            BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
            BCryptHashData,
        };
        let mut f = std::fs::File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let mut h = BCRYPT_HASH_HANDLE::default();
        // SAFETY: a hash object from the SHA-256 pseudo-handle, fed, finished
        // and destroyed here; the buffers live across each call.
        unsafe {
            BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, None, None, 0).ok().map_err(|e| e.message())?;
            let result = (|| -> Result<[u8; 32], String> {
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    let n = f.read(&mut buf).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
                    if n == 0 {
                        break;
                    }
                    BCryptHashData(h, &buf[..n], 0).ok().map_err(|e| e.message())?;
                }
                let mut out = [0u8; 32];
                BCryptFinishHash(h, &mut out, 0).ok().map_err(|e| e.message())?;
                Ok(out)
            })();
            let _ = BCryptDestroyHash(h);
            result
        }
    }
}

// --------------------------------------------------------------------- launch

/// Starts a program on its own; SkyNet does not wait for it.
pub struct Spawn;

impl Launch for Spawn {
    fn spawn(&self, program: &Path, args: &[std::ffi::OsString]) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Whether the setup installed the speech model ([`update::SPEECH_MODEL_KEY`]).
fn speech_model_installed() -> bool {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW};
    let mut key = HKEY::default();
    let name = HSTRING::from(update::SPEECH_MODEL_KEY);
    // SAFETY: opens a key of this user to see that it is there, and closes it.
    unsafe {
        let there = RegOpenKeyExW(HKEY_CURRENT_USER, &name, None, KEY_QUERY_VALUE, &mut key).is_ok();
        if there {
            let _ = RegCloseKey(key);
        }
        there
    }
}

/// Ed25519 by ed25519-dalek (strict verification, as the Mac's CryptoKit
/// and Python's cryptography do).
struct Dalek;

impl update::Ed25519 for Dalek {
    fn verify(&self, public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
        let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(public_key) else { return false };
        key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(signature)).is_ok()
    }
}

/// What this build trusts: the keys in `update_keys.json` (one since 0.4.0),
/// checked with Ed25519. With none, or a damaged file, it verifies nothing
/// and offers nothing.
pub fn shipped_trust() -> Trust {
    Trust { keys: update::parse_keys(update::KEYS_JSON).unwrap_or_default(), ed25519: Some(Box::new(Dalek)) }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------- the card

enum Done {
    Checked(Trigger, Result<Outcome, String>),
    Downloaded(Result<Ready, String>),
}

/// Remove a former download's files and folders from the updates folder.
fn clean(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // (A link is not a folder here. A setup still running keeps its own
        // folder until the next start.)
        if e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name().to_str().is_some_and(update::is_download_folder) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for n in update::leftovers(&names) {
        let _ = std::fs::remove_file(dir.join(n));
    }
}

/// Wire Settings > Updates: "Check now", "Install update", the daily
/// toggle, and the daily check itself. `busy` says whether a task runs.
/// Keep the returned timer alive for as long as the app runs.
pub fn attach(
    win: &SettingsWindow,
    settings: Rc<RefCell<Settings>>,
    settings_path: PathBuf,
    busy: Rc<dyn Fn() -> bool>,
) -> slint::Timer {
    let dir = crate::paths::updates_dir();
    clean(&dir);
    let state = Rc::new(RefCell::new(Updates::new(update::CURRENT)));
    let (tx, rx): (Sender<Done>, Receiver<Done>) = channel();
    win.set_update_auto(settings.borrow().update_auto_check);

    let refresh = {
        let (w, state, settings) = (win.as_weak(), state.clone(), settings.clone());
        Rc::new(move || {
            let Some(w) = w.upgrade() else { return };
            let v = state.borrow().view(settings.borrow().update_last_check, now());
            w.set_update_version(v.version.into());
            w.set_update_checked(v.last_checked.into());
            w.set_update_status(v.status.into());
            w.set_update_can_check(v.can_check);
            w.set_update_can_install(v.can_install);
        })
    };
    let run_check = {
        let (state, settings, tx, refresh) = (state.clone(), settings.clone(), tx.clone(), refresh.clone());
        Rc::new(move |trigger: Trigger| {
            let s = settings.borrow().clone();
            if !state.borrow_mut().begin_check(trigger, s.update_auto_check, s.update_last_check, now()) {
                return;
            }
            refresh();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let (feed, trust) = (Feed::default(), shipped_trust());
                let r = update::check(&WinHttp, &feed, &trust, update::CURRENT, s.update_prereleases);
                let _ = tx.send(Done::Checked(trigger, r));
                let _ = slint::invoke_from_event_loop(|| {});
            });
        })
    };
    {
        let run_check = run_check.clone();
        win.on_check_updates(move || run_check(Trigger::User));
    }
    {
        let (state, settings, tx, refresh, busy, dir) =
            (state.clone(), settings.clone(), tx.clone(), refresh.clone(), busy.clone(), dir.clone());
        win.on_install_update(move || {
            let offer = state.borrow_mut().begin_install(busy());
            refresh();
            if offer.is_none() {
                return;
            }
            let (tx, dir, pre) = (tx.clone(), dir.clone(), settings.borrow().update_prereleases);
            std::thread::spawn(move || {
                let r =
                    update::download(&WinHttp, &Cng, &Feed::default(), &shipped_trust(), update::CURRENT, pre, &dir);
                let _ = tx.send(Done::Downloaded(r));
                let _ = slint::invoke_from_event_loop(|| {});
            });
        });
    }
    {
        let (state, settings, path, refresh) =
            (state.clone(), settings.clone(), settings_path.clone(), refresh.clone());
        win.on_update_auto_changed(move |on| {
            settings.borrow_mut().update_auto_check = on;
            let saved = settings.borrow().save(&path);
            state.borrow_mut().saved(saved, crate::popover::not_saved);
            refresh();
        });
    }
    refresh();

    // Results, the daily check (first 30 s after start), and "Last checked".
    let started = Instant::now();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        while let Ok(done) = rx.try_recv() {
            match done {
                Done::Checked(trigger, r) => {
                    if state.borrow_mut().checked(r, trigger) {
                        settings.borrow_mut().update_last_check = now();
                        let saved = settings.borrow().save(&settings_path);
                        state.borrow_mut().saved(saved, |e| format!("The time of this check is not saved: {e}"));
                    }
                }
                Done::Downloaded(r) => {
                    state.borrow_mut().downloaded(&r);
                    if let Ok(ready) = r {
                        let launched = if busy() {
                            Err(update::STOP_TASK_FIRST.to_string())
                        } else {
                            update::install(&Spawn, &Cng, &ready, speech_model_installed())
                        };
                        match launched {
                            // The setup replaces the files once SkyNet (and its brain) are gone.
                            Ok(()) => {
                                refresh();
                                let _ = slint::quit_event_loop();
                            }
                            Err(e) => state.borrow_mut().install_failed(e),
                        }
                    }
                }
            }
        }
        if started.elapsed() >= Duration::from_secs(30) {
            run_check(Trigger::Daily);
        }
        refresh();
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cng_sha256_matches_the_standard_vectors() {
        let dir = std::env::temp_dir().join(format!("skynet-update-cng-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (data, want) in [
            (&b""[..], "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            (b"abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            // The fixture update.rs's tests use.
            (b"fake msi bytes for SkyNet 0.3.0", "0dee9219efea0b1e2182ec30faa2a1bb5b38788f78f76ced4d4faea5ae4162b9"),
        ] {
            let p = dir.join("f");
            std::fs::write(&p, data).unwrap();
            assert_eq!(update::hex(&Cng.sha256(&p).unwrap()), want);
        }
        let big = vec![b'a'; 1_000_000];
        std::fs::write(dir.join("big"), &big).unwrap();
        assert_eq!(
            update::hex(&Cng.sha256(&dir.join("big")).unwrap()),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        assert!(Cng.sha256(&dir.join("missing")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The hold on the proved setup does not keep Windows from starting it,
    /// and what a download left is gone at a later start.
    #[test]
    fn a_held_setup_starts_and_is_cleaned_up_later() {
        let dir = std::env::temp_dir().join(format!("skynet-update-run-{}", std::process::id()));
        let own = dir.join("download-1-2");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(dir.join("mine")).unwrap();
        // A small program of Windows stands in for the setup: it ends at once.
        let path = own.join(update::SETUP_NAME);
        std::fs::copy(r"C:\Windows\System32\where.exe", &path).unwrap();
        let asset = update::Asset {
            platform: update::PLATFORM.into(),
            name: update::SETUP_NAME.into(),
            sha256: update::hex(&Cng.sha256(&path).unwrap()),
            size: 1,
            team_id: None,
            publisher: None,
        };
        let no = String::new;
        let offer =
            update::Offer { current: no(), version: no(), tag: no(), published: no(), release_url: no(), asset };
        update::install(&Spawn, &Cng, &Ready { offer, path }, false).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while own.exists() && Instant::now() < end {
            clean(&dir); // works once it has ended
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!own.exists() && dir.join("mine").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn with_no_key_shipped_a_build_asks_nothing() {
        struct NoNetwork;
        impl Http for NoNetwork {
            fn get(&self, url: &str, _: &str) -> Result<Answer, NetError> {
                panic!("asked for {url}");
            }
        }
        // An empty list, not the shipped one: that one has a key since 0.4.0.
        let t = Trust { keys: vec![], ..shipped_trust() };
        assert!(t.ed25519.is_some());
        let r = update::check(&NoNetwork, &Feed::default(), &t, "0.2.0", false);
        assert_eq!(r, Ok(Outcome::Unverifiable(update::NO_KEY.into())));
    }

    /// With the real Ed25519, on a file as `scripts/update_key.py sign` writes it.
    #[test]
    fn a_manifest_signed_by_a_trusted_key_is_accepted_and_others_are_refused() {
        use ed25519_dalek::{Signer, SigningKey};
        let base64 = |b: &[u8]| -> String {
            const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            b.chunks(3)
                .map(|c| {
                    let n = (0..3).fold(0u32, |n, i| n << 8 | u32::from(*c.get(i).unwrap_or(&0)));
                    let digit = |i: usize| if i <= c.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] } else { b'=' };
                    String::from_utf8((0..4).map(digit).collect()).unwrap()
                })
                .collect()
        };
        let (trusted, other) = (SigningKey::from_bytes(&[7; 32]), SigningKey::from_bytes(&[8; 32]));
        let shipped = format!(
            r#"{{"schema": 1, "keys": [{{"id": "2026-12", "ed25519": "{}"}}]}}"#,
            base64(trusted.verifying_key().as_bytes())
        );
        let trust = Trust { keys: update::parse_keys(&shipped).unwrap(), ed25519: Some(Box::new(Dalek)) };
        let manifest = b"{\"schema\": 1}\n";
        let sig = |key: &SigningKey| base64(&key.sign(manifest).to_bytes()) + "\n";
        let verify = |m: &[u8], s: &str| update::verify_signature(m, s.as_bytes(), &trust);

        assert_eq!(verify(manifest, &sig(&trusted)), Ok(()));
        assert!(verify(manifest, &sig(&other)).is_err(), "another key");
        assert!(verify(b"{\"schema\": 2}\n", &sig(&trusted)).is_err(), "one changed byte");
        assert!(verify(manifest, "").is_err(), "unsigned");
    }

    fn bytes<const N: usize>(hex: &str) -> [u8; N] {
        let mut b = [0u8; N];
        for (i, out) in b.iter_mut().enumerate() {
            *out = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        b
    }

    #[test]
    fn ed25519_against_rfc_8032() {
        // RFC 8032, 7.1, TEST 1 (the empty message).
        let key = bytes::<32>("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        let sig = bytes::<64>(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        );
        assert!(update::Ed25519::verify(&Dalek, &key, b"", &sig));
        assert!(!update::Ed25519::verify(&Dalek, &key, b"x", &sig), "another message");
        let mut bad = sig;
        bad[0] ^= 1;
        assert!(!update::Ed25519::verify(&Dalek, &key, b"", &bad), "a changed signature");
        assert!(!update::Ed25519::verify(&Dalek, &[0xff; 32], b"", &sig), "not a key");
    }
}
