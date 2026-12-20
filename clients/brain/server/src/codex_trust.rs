//! When the `chatgpt:` provider may run a Codex CLI on Windows (no Python
//! counterpart: `providers/chatgpt.py` trusts POSIX owners and mode bits, so
//! on Windows it trusts none).
//!
//! The rule: `codex.exe` is trusted only if the file and every folder from it
//! up to the drive root are owned by, and can be changed only by, this user,
//! SYSTEM, Administrators or TrustedInstaller. "Can be changed" means an
//! access-allowed entry that applies to the object itself and grants a write
//! right: FILE_WRITE_DATA, FILE_APPEND_DATA, FILE_WRITE_EA,
//! FILE_WRITE_ATTRIBUTES, DELETE, WRITE_DAC, WRITE_OWNER, GENERIC_WRITE or
//! GENERIC_ALL, and for folders also FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY
//! and FILE_DELETE_CHILD (the same bits, plus 0x40).
//!
//! - Fail closed: an owner or access list that cannot be read, a NULL DACL
//!   (everyone may do anything), or an entry type this check does not
//!   understand refuses.
//! - Deny entries never make a path trusted: an allow entry for someone else
//!   refuses even when a deny entry would take the right away again.
//! - Inherit-only entries (CREATOR OWNER's usual one among them) do not apply
//!   to the object itself and are skipped: they shape new children, and no
//!   one untrusted may add a child anywhere on the path. An entry for
//!   CREATOR OWNER that does apply matches no one; OWNER RIGHTS is the owner,
//!   who is already trusted.
//! - One exception, at the drive root only: an entry whose only write right
//!   is FILE_ADD_SUBDIRECTORY is allowed. Windows gives Authenticated Users
//!   exactly that on `C:\` by default; a new folder at the root cannot change
//!   anything already on the path.
//! - npm installs put a `codex.cmd` / `codex.ps1` shim on PATH. The shim is
//!   read (never run) to confirm it starts `@openai/codex`, and the native
//!   `codex.exe` that package ships under its `vendor` folder is what gets
//!   checked and run.
//!
//! The decision (`check_component`, `check_path`, `resolve_with`) is pure and
//! works on a descriptor model, so it is tested everywhere; only `win` reads
//! the real owner, access list and user SID.

use std::path::{Path, PathBuf};

pub const SYSTEM: &str = "S-1-5-18";
pub const ADMINISTRATORS: &str = "S-1-5-32-544";
pub const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
pub const USERS: &str = "S-1-5-32-545";
pub const AUTHENTICATED_USERS: &str = "S-1-5-11";
pub const EVERYONE: &str = "S-1-1-0";
pub const CREATOR_OWNER: &str = "S-1-3-0";
pub const OWNER_RIGHTS: &str = "S-1-3-4";

/// FILE_ADD_FILE on a folder.
pub const FILE_WRITE_DATA: u32 = 0x2;
/// FILE_ADD_SUBDIRECTORY on a folder.
pub const FILE_APPEND_DATA: u32 = 0x4;
pub const FILE_WRITE_EA: u32 = 0x10;
pub const FILE_DELETE_CHILD: u32 = 0x40;
pub const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
pub const DELETE: u32 = 0x1_0000;
pub const WRITE_DAC: u32 = 0x4_0000;
pub const WRITE_OWNER: u32 = 0x8_0000;
pub const GENERIC_ALL: u32 = 0x1000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
/// Read and execute (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE), for tests
/// and examples.
pub const READ_EXECUTE: u32 = 0x1200a9;
/// Every right (FILE_ALL_ACCESS).
pub const FULL: u32 = 0x1f01ff;
/// What icacls calls (M): modify.
pub const MODIFY: u32 = 0x1301bf;

pub const FILE_WRITE_MASK: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | GENERIC_WRITE
    | GENERIC_ALL;
pub const FOLDER_WRITE_MASK: u32 = FILE_WRITE_MASK | FILE_DELETE_CHILD;

pub const ACCESS_ALLOWED: u8 = 0x0;
pub const ACCESS_DENIED: u8 = 0x1;
const DENY_TYPES: &[u8] = &[ACCESS_DENIED, 0x6, 0xA, 0xC];
pub const INHERIT_ONLY: u8 = 0x08;
pub const INHERITED: u8 = 0x10;

/// One access entry of a DACL.
#[derive(Debug, Clone, PartialEq)]
pub struct Ace {
    pub ace_type: u8,
    pub flags: u8,
    pub mask: u32,
    /// Its SID as a string ("S-1-5-18"); empty when the entry has none we
    /// could read.
    pub sid: String,
}

impl Ace {
    pub fn allow(sid: &str, mask: u32) -> Ace {
        Ace { ace_type: ACCESS_ALLOWED, flags: 0, mask, sid: sid.into() }
    }

    pub fn deny(sid: &str, mask: u32) -> Ace {
        Ace { ace_type: ACCESS_DENIED, flags: 0, mask, sid: sid.into() }
    }

    pub fn with_flags(mut self, flags: u8) -> Ace {
        self.flags |= flags;
        self
    }
}

/// What matters of a security descriptor: its owner and DACL (None: a NULL
/// DACL, which grants everyone everything).
#[derive(Debug, Clone, PartialEq)]
pub struct Descriptor {
    pub owner: String,
    pub dacl: Option<Vec<Ace>>,
}

/// One step of the path: the file, a folder, or the drive root.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    pub path: PathBuf,
    pub dir: bool,
    pub root: bool,
}

/// Reads a path's descriptor (the real one on Windows; tests pass a model).
pub type Reader<'a> = &'a dyn Fn(&Path) -> Result<Descriptor, String>;

/// The rule in one sentence, for messages.
pub const RULE: &str = "On Windows SkyNet runs codex.exe only when it and every folder up to the drive root are owned \
     by, and can be changed only by, you, SYSTEM, Administrators or TrustedInstaller.";

fn trusted_sid(sid: &str, user: &str) -> bool {
    (!user.is_empty() && sid == user) || [SYSTEM, ADMINISTRATORS, TRUSTED_INSTALLER].contains(&sid)
}

/// A SID in words for messages.
pub fn sid_name(sid: &str) -> String {
    match sid {
        SYSTEM => "SYSTEM".into(),
        ADMINISTRATORS => "Administrators".into(),
        TRUSTED_INSTALLER => "TrustedInstaller".into(),
        USERS => "Users".into(),
        AUTHENTICATED_USERS => "Authenticated Users".into(),
        EVERYONE => "Everyone".into(),
        "S-1-5-4" => "INTERACTIVE".into(),
        "S-1-15-2-1" => "ALL APPLICATION PACKAGES".into(),
        "" => "an unreadable account".into(),
        s => s.into(),
    }
}

/// Ok when nobody but the trusted principals owns or can change this one
/// path component; else why not.
pub fn check_component(c: &Component, d: Result<&Descriptor, &String>, user: &str) -> Result<(), String> {
    let what = if c.root {
        "drive root"
    } else if c.dir {
        "folder"
    } else {
        "file"
    };
    let shown = c.path.display();
    let d = d.map_err(|e| format!("SkyNet could not read who may change the {what} {shown} ({e})"))?;
    if !trusted_sid(&d.owner, user) {
        return Err(format!(
            "the {what} {shown} is owned by {}, not by you, SYSTEM, Administrators or TrustedInstaller",
            sid_name(&d.owner)
        ));
    }
    let Some(aces) = &d.dacl else {
        return Err(format!("the {what} {shown} has no access list (a NULL DACL lets everyone change it)"));
    };
    let mask = if c.dir { FOLDER_WRITE_MASK } else { FILE_WRITE_MASK };
    for ace in aces {
        if ace.flags & INHERIT_ONLY != 0 || DENY_TYPES.contains(&ace.ace_type) {
            continue;
        }
        if ace.ace_type != ACCESS_ALLOWED {
            return Err(format!(
                "the {what} {shown} has an access entry SkyNet does not check (type {:#x})",
                ace.ace_type
            ));
        }
        let write = ace.mask & mask;
        if write == 0 || trusted_sid(&ace.sid, user) || ace.sid == CREATOR_OWNER || ace.sid == OWNER_RIGHTS {
            continue;
        }
        if c.root && write == FILE_APPEND_DATA {
            continue;
        }
        return Err(format!("{} can change the {what} {shown}", sid_name(&ace.sid)));
    }
    Ok(())
}

/// `\\?\C:\x` (what canonicalize returns) as `C:\x`. Network and device
/// paths are refused.
pub fn plain_path(real: &Path) -> Result<PathBuf, String> {
    let s = real.to_string_lossy();
    let s = match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        Some(_) => return Err(format!("{} is a network or device path, which SkyNet does not trust", real.display())),
        None => s.into_owned(),
    };
    if s.starts_with(r"\\") {
        return Err(format!("{s} is a network path, which SkyNet does not trust"));
    }
    Ok(PathBuf::from(s))
}

/// The components to check for `real` (already resolved): itself, then each
/// folder up to the root.
pub fn components(real: &Path, dir: bool) -> Vec<Component> {
    let mut out: Vec<Component> = real
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| Component { path: p.to_path_buf(), dir: true, root: p.parent().is_none() })
        .collect();
    if let Some(first) = out.first_mut() {
        first.dir = dir || first.root;
    }
    out
}

/// Ok when every component of `real` passes `check_component`; the first
/// refusal otherwise.
pub fn check_path(real: &Path, dir: bool, user: &str, read: Reader) -> Result<(), String> {
    let chain = components(real, dir);
    if chain.is_empty() || !chain.last().is_some_and(|c| c.root) {
        return Err(format!("{} is not a full path", real.display()));
    }
    for c in &chain {
        let d = read(&c.path);
        check_component(c, d.as_ref(), user)?;
    }
    Ok(())
}

/// The Rust target the npm package names its native binary folder after.
pub const TRIPLE: &str =
    if cfg!(target_arch = "aarch64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" };

/// The platform package `@openai/codex` may pull in for `triple`.
pub fn platform_package(triple: &str) -> Option<&'static str> {
    match triple {
        "x86_64-pc-windows-msvc" => Some("codex-win32-x64"),
        "aarch64-pc-windows-msvc" => Some("codex-win32-arm64"),
        _ => None,
    }
}

/// An npm shim by name (`codex.cmd`, `codex.ps1`).
pub fn is_shim(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("ps1"))
}

/// Where the native `codex.exe` of the `@openai/codex` package a shim starts
/// may be: the package's own `vendor` folder, then the `vendor` folder of
/// its nested platform package. Errs when `text` is not a shim for
/// `@openai/codex`.
pub fn shim_targets(shim: &Path, text: &str, triple: &str) -> Result<Vec<PathBuf>, String> {
    let t = text.to_ascii_lowercase().replace('\\', "/");
    if !t.contains("node_modules/@openai/codex/bin/codex.js") {
        return Err(format!("{} is not the npm shim of @openai/codex", shim.display()));
    }
    let folder = shim.parent().unwrap_or(Path::new(""));
    let package = folder.join("node_modules").join("@openai").join("codex");
    let exe = |root: PathBuf| root.join("vendor").join(triple).join("codex").join("codex.exe");
    let mut out = vec![exe(package.clone())];
    if let Some(p) = platform_package(triple) {
        out.push(exe(package.join("node_modules").join("@openai").join(p)));
    }
    Ok(out)
}

/// The largest shim that is read.
const SHIM_MAX: u64 = 64 * 1024;

/// The trusted `codex.exe` for `path` (a `codex.exe` or an npm shim), as a
/// plain resolved path; else why not. `read` and `user` are the descriptor
/// reader and this user's SID.
pub fn resolve_with(path: &Path, user: &str, read: Reader) -> Result<String, String> {
    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    let exe = if is_shim(path) {
        let meta = std::fs::metadata(path).map_err(|_| format!("{} cannot be read", path.display()))?;
        if !meta.is_file() || meta.len() > SHIM_MAX {
            return Err(format!("{} is not an npm shim", path.display()));
        }
        let bytes = std::fs::read(path).map_err(|_| format!("{} cannot be read", path.display()))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let targets = shim_targets(path, &text, TRIPLE)?;
        targets.into_iter().find(|p| p.is_file()).ok_or_else(|| {
            format!(
                "{} is an npm shim, but its package has no native codex.exe under vendor\\{TRIPLE}",
                path.display()
            )
        })?
    } else {
        path.to_path_buf()
    };
    let real = std::fs::canonicalize(&exe).map_err(|_| format!("{} cannot be found", exe.display()))?;
    let real = plain_path(&real)?;
    if !real.is_file() || !real.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
        return Err(format!("{} is not a program (.exe)", real.display()));
    }
    check_path(&real, false, user, read)?;
    Ok(real.to_string_lossy().into_owned())
}

/// Ok when the folder `dir` and every folder above it pass the rule.
pub fn folder_with(dir: &Path, user: &str, read: Reader) -> Result<(), String> {
    let real = std::fs::canonicalize(dir).map_err(|_| format!("{} cannot be found", dir.display()))?;
    let real = plain_path(&real)?;
    if !real.is_dir() {
        return Err(format!("{} is not a folder", real.display()));
    }
    check_path(&real, true, user, read)
}

/// `resolve_with` with this machine's descriptors and user.
#[cfg(windows)]
pub fn resolve(path: &Path) -> Result<String, String> {
    let user = win::current_user_sid()?;
    resolve_with(path, &user, &win::read_descriptor)
}

/// `folder_with` with this machine's descriptors and user.
#[cfg(windows)]
pub fn folder(dir: &Path) -> Result<(), String> {
    let user = win::current_user_sid()?;
    folder_with(dir, &user, &win::read_descriptor)
}

/// The real reads: GetNamedSecurityInfoW for the owner and DACL, GetAce for
/// each entry, the process token for this user's SID. Nothing is changed.
#[cfg(windows)]
pub mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows::Win32::Security::{
        ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation, IsValidAcl, IsValidSid,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::{PCWSTR, PWSTR};

    use super::{ACCESS_ALLOWED, ACCESS_DENIED, Ace, Descriptor};

    /// A SID as "S-1-...".
    fn sid_string(sid: PSID) -> Result<String, String> {
        // SAFETY: IsValidSid only reads the SID it is given.
        if sid.is_invalid() || !unsafe { IsValidSid(sid) }.as_bool() {
            return Err("invalid SID".into());
        }
        let mut out = PWSTR::null();
        // SAFETY: a valid SID; the string is freed with LocalFree below.
        unsafe { ConvertSidToStringSidW(sid, &mut out) }.map_err(|e| e.message())?;
        // SAFETY: ConvertSidToStringSidW returned a NUL-terminated string.
        let s = unsafe { out.to_string() }.map_err(|e| e.to_string());
        // SAFETY: allocated by ConvertSidToStringSidW with LocalAlloc.
        unsafe { LocalFree(Some(HLOCAL(out.0.cast()))) };
        s
    }

    /// This process's user SID.
    pub fn current_user_sid() -> Result<String, String> {
        let mut token = HANDLE::default();
        // SAFETY: the pseudo handle of this process; token is closed below.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(|e| format!("could not read this user's SID ({})", e.message()))?;
        let mut len = 0u32;
        // SAFETY: a size query (no buffer); it fails with the needed length.
        let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut len) };
        // u64s keep TOKEN_USER's pointer aligned.
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        // SAFETY: buf holds at least len bytes.
        let r = unsafe { GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len) };
        // SAFETY: the handle OpenProcessToken returned.
        let _ = unsafe { CloseHandle(token) };
        r.map_err(|e| format!("could not read this user's SID ({})", e.message()))?;
        // SAFETY: GetTokenInformation filled a TOKEN_USER (and its SID) into buf.
        let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        sid_string(user.User.Sid)
    }

    /// Whether this process's token holds BUILTIN\Administrators, enabled
    /// (an elevated process; a filtered token has it for deny only: false).
    /// Any failure is false.
    pub fn in_administrators() -> bool {
        use windows::Win32::Security::{CheckTokenMembership, CreateWellKnownSid, WinBuiltinAdministratorsSid};
        // SECURITY_MAX_SID_SIZE is 68 bytes; u64s keep the SID aligned.
        let mut buf = [0u64; 12];
        let mut len = (buf.len() * 8) as u32;
        let sid = PSID(buf.as_mut_ptr().cast());
        // SAFETY: buf holds len bytes for the SID.
        if unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(sid), &mut len) }.is_err() {
            return false;
        }
        let mut member = windows::core::BOOL::default();
        // SAFETY: None checks the calling thread's (or process's) token; sid is valid above.
        unsafe { CheckTokenMembership(None, sid, &mut member) }.is_ok() && member.as_bool()
    }

    /// The owner and DACL of `path` (a file or folder). A NULL DACL comes
    /// back as `dacl: None`; anything unreadable is an error.
    pub fn read_descriptor(path: &Path) -> Result<Descriptor, String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut owner = PSID::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: a NUL-terminated path; the out pointers live on this stack
        // frame; sd is freed with LocalFree below and owner/dacl point into it.
        let err = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(wide.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                Some(&mut dacl),
                None,
                &mut sd,
            )
        };
        if err != ERROR_SUCCESS {
            return Err(windows::core::Error::from(err.to_hresult()).message());
        }
        // SAFETY: sd stays alive until the LocalFree after this call.
        let out = unsafe { parse(owner, dacl) };
        // SAFETY: allocated by GetNamedSecurityInfoW with LocalAlloc.
        unsafe { LocalFree(Some(HLOCAL(sd.0))) };
        out
    }

    /// # Safety
    /// `owner` and `dacl` point into a live security descriptor.
    unsafe fn parse(owner: PSID, dacl: *mut ACL) -> Result<Descriptor, String> {
        let owner = sid_string(owner).map_err(|e| format!("unreadable owner: {e}"))?;
        if dacl.is_null() {
            return Ok(Descriptor { owner, dacl: None });
        }
        // SAFETY: dacl points into the descriptor.
        if !unsafe { IsValidAcl(dacl) }.as_bool() {
            return Err("invalid access list".into());
        }
        // SAFETY: a valid ACL.
        let count = unsafe { (*dacl).AceCount };
        let mut aces = Vec::with_capacity(count as usize);
        for i in 0..count as u32 {
            let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: i < AceCount of a valid ACL.
            unsafe { GetAce(dacl, i, &mut p) }.map_err(|e| format!("unreadable access entry ({})", e.message()))?;
            // SAFETY: every ACE starts with an ACE_HEADER.
            let h = unsafe { *(p as *const ACE_HEADER) };
            let mut ace = Ace { ace_type: h.AceType, flags: h.AceFlags, mask: 0, sid: String::new() };
            // ACCESS_ALLOWED_ACE / ACCESS_DENIED_ACE: header, mask, SID.
            if h.AceType == ACCESS_ALLOWED || h.AceType == ACCESS_DENIED {
                if (h.AceSize as usize) < 8 + 8 {
                    return Err("malformed access entry".into());
                }
                // SAFETY: the mask follows the 4-byte header.
                ace.mask = unsafe { *(p.cast::<u8>().add(4) as *const u32) };
                // SAFETY: the SID starts at SidStart (offset 8) inside the entry.
                let sid = PSID(unsafe { p.cast::<u8>().add(8) }.cast());
                ace.sid = sid_string(sid).map_err(|e| format!("unreadable access entry SID: {e}"))?;
            }
            // Other types keep mask 0 and no SID: deny types are skipped by
            // the rule, any other type refuses.
            aces.push(ace);
        }
        Ok(Descriptor { owner, dacl: Some(aces) })
    }
}
