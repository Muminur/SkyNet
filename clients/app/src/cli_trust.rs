//! Which agent CLI the "signed in on this PC" probes ([`crate::accounts`])
//! may start on Windows. A port of the brain's rule for the Codex CLI
//! (`clients/brain/server/src/codex_trust.rs`, `chatgpt::locate`), applied
//! to every CLI the app probes (agy, codex, claude); the app cannot depend
//! on the brain crate.
//!
//! The rule: only a native `.exe` is ever started, and only when the file
//! and every folder from it up to the drive root are owned by, and can be
//! changed only by, this user, SYSTEM, Administrators or TrustedInstaller.
//! "Can be changed" means an access-allowed entry that applies to the object
//! itself and grants a write right: FILE_WRITE_DATA, FILE_APPEND_DATA,
//! FILE_WRITE_EA, FILE_WRITE_ATTRIBUTES, DELETE, WRITE_DAC, WRITE_OWNER,
//! GENERIC_WRITE or GENERIC_ALL, and for folders also FILE_ADD_FILE,
//! FILE_ADD_SUBDIRECTORY and FILE_DELETE_CHILD (the same bits, plus 0x40).
//!
//! - Fail closed: an owner or access list that cannot be read, a NULL DACL
//!   (everyone may do anything), or an entry type this check does not
//!   understand refuses. Network and device paths refuse.
//! - Deny entries never make a path trusted: an allow entry for someone else
//!   refuses even when a deny entry would take the right away again.
//! - Inherit-only entries do not apply to the object itself and are skipped.
//!   An entry for CREATOR OWNER that does apply matches no one; OWNER RIGHTS
//!   is the owner, who is already trusted.
//! - One exception, at the drive root only: an entry whose only write right
//!   is FILE_ADD_SUBDIRECTORY is allowed (Authenticated Users on `C:\`).
//! - A `.cmd`, `.bat` or `.ps1` is never started. An npm `.cmd` / `.ps1`
//!   shim is read (at most 64 KiB) and mapped to the native `.exe` it starts:
//!   for `@openai/codex`, the `codex.exe` its package ships under `vendor`
//!   (as the brain does); for any CLI, a `<name>.exe` the shim starts
//!   directly from its own `node_modules` folder. That `.exe` is then checked
//!   the same way. A shim that needs node to run a script maps to nothing.
//!
//! The decision (`check_component`, `check_path`, `resolve_with`,
//! `locate_with`) is pure and works on a descriptor model, so it is tested
//! everywhere; only `win` reads the real owner, access list and user SID.

use std::path::{Component as Part, Path, PathBuf};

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
/// Read and execute (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).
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

/// The Rust target the `@openai/codex` npm package names its native binary
/// folder after.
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

/// An npm shim by name (`.cmd`, `.ps1`).
pub fn is_shim(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("ps1"))
}

/// The native `<binary>.exe` paths `text` (an npm shim at `shim`) starts
/// directly from its own `node_modules` folder: `"%dp0%\node_modules\...\x.exe"`
/// (`.cmd`) or `"$basedir/node_modules/.../x.exe"` (`.ps1`). Only plain
/// folder names below `node_modules`: no `..`, drive, variable or root.
fn direct_targets(folder: &Path, text: &str, binary: &str) -> Vec<PathBuf> {
    let t = text.replace('\\', "/");
    let lower = t.to_ascii_lowercase();
    let want = format!("/{}.exe", binary.to_ascii_lowercase());
    let mut out: Vec<PathBuf> = vec![];
    for prefix in ["%dp0%/node_modules/", "$basedir/node_modules/"] {
        let mut from = 0;
        while let Some(i) = lower[from..].find(prefix) {
            let start = from + i + prefix.len() - "node_modules/".len();
            from = start;
            let end = lower[start..].find(['"', '\'', ' ', '\t', '\r', '\n']).map_or(lower.len(), |e| start + e);
            let rel = &t[start..end];
            if !lower[start..end].ends_with(&want) {
                continue;
            }
            let rel = Path::new(rel);
            let plain = rel.components().all(|c| match c {
                Part::Normal(s) => s.to_str().is_some_and(|s| !s.contains(['%', '$', ':'])),
                _ => false,
            });
            if plain {
                let p = folder.join(rel);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Where the native program an npm shim for `binary` starts may be. For
/// `@openai/codex` (`bin/codex.js`): the package's own `vendor` folder, then
/// the `vendor` folder of its nested platform package (the brain's rule).
/// Otherwise a `<binary>.exe` the shim starts directly. Errs when the shim
/// starts no native program for `binary`.
pub fn shim_targets(shim: &Path, text: &str, binary: &str, triple: &str) -> Result<Vec<PathBuf>, String> {
    let folder = shim.parent().unwrap_or(Path::new(""));
    let t = text.to_ascii_lowercase().replace('\\', "/");
    if binary == "codex" && t.contains("node_modules/@openai/codex/bin/codex.js") {
        let package = folder.join("node_modules").join("@openai").join("codex");
        let exe = |root: PathBuf| root.join("vendor").join(triple).join("codex").join("codex.exe");
        let mut out = vec![exe(package.clone())];
        if let Some(p) = platform_package(triple) {
            out.push(exe(package.join("node_modules").join("@openai").join(p)));
        }
        return Ok(out);
    }
    let direct = direct_targets(folder, text, binary);
    if direct.is_empty() {
        return Err(format!("{} is not an npm shim that starts a native {binary}.exe", shim.display()));
    }
    Ok(direct)
}

/// The largest shim that is read.
const SHIM_MAX: u64 = 64 * 1024;

/// The trusted native `.exe` for `path` (a `.exe` or an npm shim of
/// `binary`), as a plain resolved path; else why not. `read` and `user` are
/// the descriptor reader and this user's SID. Never runs anything.
pub fn resolve_with(path: &Path, binary: &str, user: &str, read: Reader) -> Result<PathBuf, String> {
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
        let targets = shim_targets(path, &text, binary, TRIPLE)?;
        targets.into_iter().find(|p| p.is_file()).ok_or_else(|| {
            format!("{} is an npm shim, but the native {binary}.exe it starts is not there", path.display())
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
    Ok(real)
}

/// What `binary` is in one folder, in PATHEXT order: the `.exe`, then the
/// npm shims (read, never run). `.bat` and `.com` are not taken.
pub fn names(binary: &str) -> [String; 3] {
    [format!("{binary}.exe"), format!("{binary}.cmd"), format!("{binary}.ps1")]
}

/// The first trusted native `.exe` for `binary` in `folders` (searched in
/// order, each once): in each folder the file PATH would run, vetted with
/// `resolve_with`. Err(why the first one found was refused), or Err(None)
/// when there was none.
pub fn locate_with(folders: &[PathBuf], binary: &str, user: &str, read: Reader) -> Result<PathBuf, Option<String>> {
    let mut seen: Vec<&PathBuf> = vec![];
    let mut why = None;
    for folder in folders {
        if seen.contains(&folder) {
            continue;
        }
        seen.push(folder);
        if !folder.is_absolute() {
            continue;
        }
        let Some(file) = names(binary).iter().map(|n| folder.join(n)).find(|p| p.is_file()) else { continue };
        match resolve_with(&file, binary, user, read) {
            Ok(found) => return Ok(found),
            Err(e) => why = why.or(Some(e)),
        }
    }
    Err(why)
}

/// `locate_with` with this machine's descriptors and user.
#[cfg(windows)]
pub fn locate(folders: &[PathBuf], binary: &str) -> Result<PathBuf, Option<String>> {
    let user = win::current_user_sid().map_err(Some)?;
    locate_with(folders, binary, &user, &win::read_descriptor)
}

/// Without a way to read who may change a file, nothing is trusted.
#[cfg(not(windows))]
pub fn locate(_folders: &[PathBuf], _binary: &str) -> Result<PathBuf, Option<String>> {
    Err(Some("SkyNet checks who may change an agent CLI only on Windows".into()))
}

/// `resolve_with` with this machine's descriptors and user.
#[cfg(windows)]
pub fn resolve(path: &Path, binary: &str) -> Result<PathBuf, String> {
    let user = win::current_user_sid()?;
    resolve_with(path, binary, &user, &win::read_descriptor)
}

/// The real reads: GetFileSecurityW for the owner and DACL, GetAce for each
/// entry, the process token for this user's SID. Nothing is changed. (The
/// brain uses GetNamedSecurityInfoW and ConvertSidToStringSidW, which need
/// a `windows` feature the app does not enable; these calls read the same.)
#[cfg(windows)]
pub mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetFileSecurityW, GetSecurityDescriptorDacl,
        GetSecurityDescriptorOwner, GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount,
        GetTokenInformation, IsValidAcl, IsValidSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::{BOOL, PCWSTR};

    use super::{ACCESS_ALLOWED, ACCESS_DENIED, Ace, Descriptor};

    /// A SID as "S-1-...", as ConvertSidToStringSidW writes it.
    fn sid_string(sid: PSID) -> Result<String, String> {
        // SAFETY: IsValidSid only reads the SID it is given.
        if sid.is_invalid() || !unsafe { IsValidSid(sid) }.as_bool() {
            return Err("invalid SID".into());
        }
        // SAFETY: a valid SID; these return pointers into it.
        let auth = unsafe { (*GetSidIdentifierAuthority(sid)).Value };
        // SAFETY: as above.
        let count = unsafe { *GetSidSubAuthorityCount(sid) };
        let a = auth.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
        let mut s = if a >> 32 != 0 { format!("S-1-0x{a:012X}") } else { format!("S-1-{a}") };
        for i in 0..u32::from(count) {
            // SAFETY: i < the SID's sub-authority count.
            s.push_str(&format!("-{}", unsafe { *GetSidSubAuthority(sid, i) }));
        }
        Ok(s)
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

    /// The owner and DACL of `path` (a file or folder). A missing or NULL
    /// DACL comes back as `dacl: None`; anything unreadable is an error.
    pub fn read_descriptor(path: &Path) -> Result<Descriptor, String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let info = (OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION).0;
        let mut len = 0u32;
        // SAFETY: a NUL-terminated path; a size query (no buffer).
        let _ = unsafe { GetFileSecurityW(PCWSTR(wide.as_ptr()), info, None, 0, &mut len) };
        if len == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // u64s keep the descriptor aligned.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let sd = PSECURITY_DESCRIPTOR(buf.as_mut_ptr().cast());
        let size = (buf.len() * 8) as u32;
        // SAFETY: buf holds size bytes and outlives every pointer into it.
        if !unsafe { GetFileSecurityW(PCWSTR(wide.as_ptr()), info, Some(sd), size, &mut len) }.as_bool() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut owner = PSID::default();
        let mut defaulted = BOOL::default();
        // SAFETY: sd is the self-relative descriptor GetFileSecurityW wrote.
        unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) }
            .map_err(|e| format!("unreadable owner ({})", e.message()))?;
        let mut present = BOOL::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: as above.
        unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) }
            .map_err(|e| format!("unreadable access list ({})", e.message()))?;
        if !present.as_bool() {
            dacl = std::ptr::null_mut();
        }
        // SAFETY: owner and dacl point into buf, alive until the end of this call.
        unsafe { parse(owner, dacl) }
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

/// The brain's model tests (`clients/brain/server/tests/codex_trust.rs`),
/// run against this copy, plus the shims of the other CLIs.
#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use std::collections::HashMap;

    use super::*;

    const ME: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";
    const OI_CI_IO: u8 = 0x1 | 0x2 | INHERIT_ONLY;

    fn profile() -> Descriptor {
        Descriptor {
            owner: ME.into(),
            dacl: Some(vec![
                Ace::allow(SYSTEM, FULL).with_flags(INHERITED),
                Ace::allow(ADMINISTRATORS, FULL).with_flags(INHERITED),
                Ace::allow(ME, FULL).with_flags(INHERITED),
            ]),
        }
    }

    fn drive_root() -> Descriptor {
        Descriptor {
            owner: TRUSTED_INSTALLER.into(),
            dacl: Some(vec![
                Ace::allow(ADMINISTRATORS, FULL),
                Ace::allow(SYSTEM, FULL),
                Ace::allow(USERS, READ_EXECUTE),
                Ace::allow(AUTHENTICATED_USERS, MODIFY).with_flags(OI_CI_IO),
                Ace::allow(AUTHENTICATED_USERS, FILE_APPEND_DATA),
            ]),
        }
    }

    fn program_files() -> Descriptor {
        Descriptor {
            owner: TRUSTED_INSTALLER.into(),
            dacl: Some(vec![
                Ace::allow(TRUSTED_INSTALLER, FULL),
                Ace::allow(TRUSTED_INSTALLER, GENERIC_ALL).with_flags(0x2 | INHERIT_ONLY),
                Ace::allow(SYSTEM, MODIFY),
                Ace::allow(SYSTEM, GENERIC_ALL).with_flags(OI_CI_IO),
                Ace::allow(ADMINISTRATORS, MODIFY),
                Ace::allow(USERS, READ_EXECUTE),
                Ace::allow(USERS, 0xa000_0000).with_flags(OI_CI_IO),
                Ace::allow(CREATOR_OWNER, GENERIC_ALL).with_flags(OI_CI_IO),
                Ace::allow("S-1-15-2-1", READ_EXECUTE),
            ]),
        }
    }

    fn installed() -> Descriptor {
        Descriptor {
            owner: TRUSTED_INSTALLER.into(),
            dacl: Some(vec![
                Ace::allow(SYSTEM, FULL).with_flags(INHERITED),
                Ace::allow(ADMINISTRATORS, FULL).with_flags(INHERITED),
                Ace::allow(USERS, READ_EXECUTE).with_flags(INHERITED),
                Ace::allow(EVERYONE, READ_EXECUTE).with_flags(INHERITED),
            ]),
        }
    }

    #[cfg(windows)]
    fn model(entries: Vec<(&str, Result<Descriptor, String>)>) -> impl Fn(&Path) -> Result<Descriptor, String> {
        let map: HashMap<PathBuf, Result<Descriptor, String>> =
            entries.into_iter().map(|(p, d)| (PathBuf::from(p), d)).collect();
        move |p: &Path| map.get(p).cloned().unwrap_or_else(|| Err("access denied".into()))
    }

    fn check(d: &Descriptor, dir: bool, root: bool) -> Result<(), String> {
        check_component(&Component { path: PathBuf::from("X"), dir, root }, Ok(d), ME)
    }

    #[test]
    fn trusted_principals_may_write() {
        assert_eq!(check(&profile(), true, false), Ok(()));
        assert_eq!(check(&profile(), false, false), Ok(()));
        assert_eq!(check(&installed(), false, false), Ok(()));
        assert_eq!(check(&program_files(), true, false), Ok(()));
        for owner in [ME, SYSTEM, ADMINISTRATORS, TRUSTED_INSTALLER] {
            let d = Descriptor { owner: owner.into(), dacl: Some(vec![Ace::allow(owner, FULL)]) };
            assert_eq!(check(&d, false, false), Ok(()), "{owner}");
        }
    }

    #[test]
    fn any_other_writer_refuses() {
        let rights = [
            FILE_WRITE_DATA,
            FILE_APPEND_DATA,
            FILE_WRITE_EA,
            FILE_WRITE_ATTRIBUTES,
            DELETE,
            WRITE_DAC,
            WRITE_OWNER,
            GENERIC_WRITE,
            GENERIC_ALL,
            MODIFY,
            FULL,
        ];
        for sid in [USERS, AUTHENTICATED_USERS, EVERYONE, OTHER, "S-1-5-4", "S-1-15-2-99", ""] {
            for right in rights {
                for dir in [false, true] {
                    let mut d = profile();
                    d.dacl.as_mut().unwrap().push(Ace::allow(sid, right | READ_EXECUTE));
                    let err = check(&d, dir, false).unwrap_err();
                    assert!(err.contains("can change the"), "{err}");
                }
            }
        }
        let mut d = installed();
        d.dacl.as_mut().unwrap().push(Ace::allow(USERS, MODIFY));
        assert_eq!(check(&d, false, false), Err("Users can change the file X".into()));
        let mut d = installed();
        d.dacl.as_mut().unwrap().push(Ace::allow(EVERYONE, GENERIC_WRITE));
        assert_eq!(check(&d, true, false), Err("Everyone can change the folder X".into()));
    }

    #[test]
    fn delete_child_counts_for_folders_only() {
        let mut d = profile();
        d.dacl.as_mut().unwrap().push(Ace::allow(USERS, READ_EXECUTE | FILE_DELETE_CHILD));
        assert!(check(&d, true, false).unwrap_err().contains("Users can change the folder"));
        assert_eq!(check(&d, false, false), Ok(()));
    }

    #[test]
    fn reading_and_running_is_not_writing() {
        let mut d = profile();
        d.dacl.as_mut().unwrap().extend([
            Ace::allow(USERS, READ_EXECUTE),
            Ace::allow(EVERYONE, 0xa000_0000),
            Ace::allow(AUTHENTICATED_USERS, 0x0012_0089),
        ]);
        assert_eq!(check(&d, true, false), Ok(()));
        assert_eq!(check(&d, false, false), Ok(()));
    }

    #[test]
    fn owner_must_be_trusted() {
        for owner in [OTHER, USERS, AUTHENTICATED_USERS, EVERYONE, ""] {
            let mut d = profile();
            d.owner = owner.into();
            let err = check(&d, false, false).unwrap_err();
            assert!(err.contains("is owned by") && err.contains("not by you"), "{err}");
        }
        let d = Descriptor { owner: OTHER.into(), dacl: Some(vec![]) };
        assert!(check_component(&Component { path: "X".into(), dir: false, root: false }, Ok(&d), "").is_err());
    }

    #[test]
    fn unreadable_and_null_dacl_refuse() {
        let c = Component { path: PathBuf::from(r"C:\x"), dir: true, root: false };
        let err = check_component(&c, Err(&"access denied".to_string()), ME).unwrap_err();
        assert!(err.contains("could not read") && err.contains("access denied"), "{err}");
        let null = Descriptor { owner: ME.into(), dacl: None };
        assert!(check(&null, false, false).unwrap_err().contains("NULL DACL"));
        let empty = Descriptor { owner: ME.into(), dacl: Some(vec![]) };
        assert_eq!(check(&empty, false, false), Ok(()));
    }

    #[test]
    fn deny_entries_never_rescue_and_never_refuse() {
        let mut d = profile();
        d.dacl.as_mut().unwrap().insert(0, Ace::deny(EVERYONE, FULL));
        assert_eq!(check(&d, true, false), Ok(()));
        let mut d = profile();
        d.dacl.as_mut().unwrap().insert(0, Ace::deny(USERS, FULL));
        d.dacl.as_mut().unwrap().push(Ace::allow(USERS, MODIFY));
        assert!(check(&d, true, false).unwrap_err().contains("Users can change"));
        for t in [0x6u8, 0xA, 0xC] {
            let mut d = profile();
            d.dacl.as_mut().unwrap().push(Ace { ace_type: t, flags: 0, mask: 0, sid: String::new() });
            assert_eq!(check(&d, true, false), Ok(()), "{t:#x}");
        }
    }

    #[test]
    fn unknown_allow_types_refuse() {
        for t in [0x4u8, 0x5, 0x9, 0xB, 0x11, 0x42] {
            let mut d = profile();
            d.dacl.as_mut().unwrap().push(Ace { ace_type: t, flags: 0, mask: 0, sid: String::new() });
            assert!(check(&d, true, false).unwrap_err().contains("does not check"));
        }
    }

    #[test]
    fn inherited_entries_count_and_inherit_only_entries_do_not() {
        let mut d = profile();
        d.dacl.as_mut().unwrap().push(Ace::allow(AUTHENTICATED_USERS, MODIFY).with_flags(INHERITED | 0x3));
        assert!(check(&d, true, false).unwrap_err().contains("Authenticated Users can change"));
        let mut d = profile();
        d.dacl.as_mut().unwrap().push(Ace::allow(AUTHENTICATED_USERS, MODIFY).with_flags(INHERITED | OI_CI_IO));
        assert_eq!(check(&d, true, false), Ok(()));
    }

    #[test]
    fn creator_owner_and_owner_rights() {
        let mut d = profile();
        d.dacl.as_mut().unwrap().push(Ace::allow(CREATOR_OWNER, FULL));
        assert_eq!(check(&d, true, false), Ok(()));
        let mut d = profile();
        d.dacl.as_mut().unwrap().push(Ace::allow(OWNER_RIGHTS, FULL));
        assert_eq!(check(&d, true, false), Ok(()));
        let mut d = profile();
        d.dacl.as_mut().unwrap().push(Ace::allow("S-1-3-1", FULL));
        assert!(check(&d, true, false).is_err());
    }

    #[test]
    fn drive_root_may_let_others_add_folders_only() {
        assert_eq!(check(&drive_root(), true, true), Ok(()));
        assert!(check(&drive_root(), true, false).unwrap_err().contains("Authenticated Users can change the folder"));
        for extra in [FILE_WRITE_DATA, FILE_DELETE_CHILD, DELETE, WRITE_DAC] {
            let mut d = drive_root();
            d.dacl.as_mut().unwrap().push(Ace::allow(AUTHENTICATED_USERS, FILE_APPEND_DATA | extra));
            assert!(check(&d, true, true).unwrap_err().contains("can change the drive root"));
        }
        let mut d = drive_root();
        d.dacl.as_mut().unwrap().push(Ace::allow(AUTHENTICATED_USERS, MODIFY));
        assert!(check(&d, true, true).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn the_chain_runs_to_the_root_and_any_link_refuses() {
        let exe = r"C:\Program Files\Codex\codex.exe";
        let got: Vec<(String, bool, bool)> = components(Path::new(exe), false)
            .iter()
            .map(|c| (c.path.to_string_lossy().into_owned(), c.dir, c.root))
            .collect();
        assert_eq!(
            got,
            vec![
                (exe.to_string(), false, false),
                (r"C:\Program Files\Codex".to_string(), true, false),
                (r"C:\Program Files".to_string(), true, false),
                (r"C:\".to_string(), true, true),
            ]
        );
        assert_eq!(plain_path(Path::new(r"\\?\C:\x\codex.exe")), Ok(PathBuf::from(r"C:\x\codex.exe")));
        assert!(plain_path(Path::new(r"\\?\UNC\server\share\codex.exe")).is_err());
        assert!(plain_path(Path::new(r"\\server\share\codex.exe")).is_err());
        let read = model(vec![
            (r"C:\", Ok(drive_root())),
            (r"C:\Program Files", Ok(program_files())),
            (r"C:\Program Files\Codex", Ok(installed())),
            (exe, Ok(installed())),
        ]);
        assert_eq!(check_path(Path::new(exe), false, ME, &read), Ok(()));
        let mut open = installed();
        open.dacl.as_mut().unwrap().push(Ace::allow(USERS, MODIFY));
        let read = model(vec![
            (r"C:\", Ok(drive_root())),
            (r"C:\Program Files", Ok(open)),
            (r"C:\Program Files\Codex", Ok(installed())),
            (exe, Ok(installed())),
        ]);
        assert_eq!(check_path(Path::new(exe), false, ME, &read), Err(r"Users can change the folder C:\Program Files".into()));
        let read = model(vec![(r"C:\", Ok(drive_root())), (exe, Ok(installed()))]);
        assert!(check_path(Path::new(exe), false, ME, &read).unwrap_err().contains("could not read"));
    }

    const CMD_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\n\
        CALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  \
        SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title \
        %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";

    const PS1_SHIM: &str = "#!/usr/bin/env pwsh\n$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent\n\
        & \"node$exe\"  \"$basedir/node_modules/@openai/codex/bin/codex.js\" $args\n";

    #[test]
    fn shims_point_at_the_native_binary() {
        let shim = Path::new("npm").join("codex.cmd");
        let triple = "x86_64-pc-windows-msvc";
        let pkg = Path::new("npm").join("node_modules").join("@openai").join("codex");
        let exe = |root: PathBuf| root.join("vendor").join(triple).join("codex").join("codex.exe");
        let want = vec![exe(pkg.clone()), exe(pkg.join("node_modules").join("@openai").join("codex-win32-x64"))];
        assert_eq!(shim_targets(&shim, CMD_SHIM, "codex", triple), Ok(want.clone()));
        assert_eq!(shim_targets(&Path::new("npm").join("codex.ps1"), PS1_SHIM, "codex", triple), Ok(want));
        let arm = shim_targets(&shim, CMD_SHIM, "codex", "aarch64-pc-windows-msvc").unwrap();
        assert!(arm[1].to_string_lossy().contains("codex-win32-arm64"));
        // A shim for anything else is not followed.
        let other = CMD_SHIM.replace("@openai\\codex", "@evil\\codex");
        assert!(shim_targets(&shim, &other, "codex", triple).unwrap_err().contains("not an npm shim"));
        assert!(shim_targets(&shim, "codex.exe %*", "codex", triple).is_err());
        // The codex package's shim is not some other CLI's.
        assert!(shim_targets(&Path::new("npm").join("agy.cmd"), CMD_SHIM, "agy", triple).is_err());
        // A shim that starts a native program directly.
        let direct = "\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n";
        let want = Path::new("npm").join("node_modules").join("@anthropic-ai").join("claude-code").join("bin").join("claude.exe");
        assert_eq!(shim_targets(&Path::new("npm").join("claude.cmd"), direct, "claude", triple), Ok(vec![want.clone()]));
        let ps = "& \"$basedir/node_modules/@anthropic-ai/claude-code/bin/claude.exe\" $args\n";
        assert_eq!(shim_targets(&Path::new("npm").join("claude.ps1"), ps, "claude", triple), Ok(vec![want]));
        // Not the CLI's own name, a script, a climb out, a variable, a drive: refused.
        for bad in [
            "\"%dp0%\\node_modules\\x\\bin\\other.exe\" %*",
            "\"%dp0%\\node_modules\\x\\cli.js\" %*",
            "\"%dp0%\\node_modules\\..\\..\\claude.exe\" %*",
            "\"%dp0%\\node_modules\\%X%\\claude.exe\" %*",
            "\"%dp0%\\node_modules\\C:\\claude.exe\" %*",
            "\"C:\\tools\\claude.exe\" %*",
            "\"%dp0%\\claude.exe\" %*",
        ] {
            assert!(shim_targets(&Path::new("npm").join("claude.cmd"), bad, "claude", triple).is_err(), "{bad}");
        }
    }

    fn tmp() -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("skynet-app-cli-trust-unit-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        plain_path(&std::fs::canonicalize(d).unwrap()).unwrap()
    }

    fn all_trusted(_: &Path) -> Result<Descriptor, String> {
        Ok(profile())
    }

    #[test]
    fn a_shim_resolves_to_the_native_binary_and_scripts_never_do() {
        let t = tmp();
        let npm = t.join("npm");
        let exe = npm.join("node_modules").join("@openai").join("codex").join("vendor").join(TRIPLE).join("codex").join("codex.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        // Not a real program: it is only checked, never started.
        std::fs::write(&exe, b"MZ not run").unwrap();
        std::fs::write(npm.join("codex.cmd"), CMD_SHIM).unwrap();
        std::fs::write(npm.join("codex.ps1"), PS1_SHIM).unwrap();
        assert_eq!(resolve_with(&npm.join("codex.cmd"), "codex", ME, &all_trusted), Ok(exe.clone()));
        assert_eq!(resolve_with(&npm.join("codex.ps1"), "codex", ME, &all_trusted), Ok(exe.clone()));
        assert_eq!(resolve_with(&exe, "codex", ME, &all_trusted), Ok(exe.clone()));
        assert_eq!(locate_with(std::slice::from_ref(&npm), "codex", ME, &all_trusted), Ok(exe.clone()));
        // The rule still applies to the binary's folders.
        let vendor = exe.parent().unwrap().to_path_buf();
        let read = move |p: &Path| {
            let mut d = profile();
            if p == vendor {
                d.dacl.as_mut().unwrap().push(Ace::allow(USERS, MODIFY));
            }
            Ok(d)
        };
        let err = resolve_with(&npm.join("codex.cmd"), "codex", ME, &read).unwrap_err();
        assert!(err.starts_with("Users can change the folder"), "{err}");
        let err = locate_with(std::slice::from_ref(&npm), "codex", ME, &read).unwrap_err().unwrap();
        assert!(err.starts_with("Users can change the folder"), "{err}");
        // No native binary: refused.
        std::fs::remove_file(&exe).unwrap();
        let err = resolve_with(&npm.join("codex.cmd"), "codex", ME, &all_trusted).unwrap_err();
        assert!(err.contains("npm shim") && err.contains("not there"), "{err}");
        // A batch file, a .bat, a script, a relative path: refused.
        std::fs::write(npm.join("codex.cmd"), "@node other.js %*\r\n").unwrap();
        assert!(resolve_with(&npm.join("codex.cmd"), "codex", ME, &all_trusted).unwrap_err().contains("not an npm shim"));
        std::fs::write(npm.join("codex.bat"), "@echo hi\r\n").unwrap();
        assert!(resolve_with(&npm.join("codex.bat"), "codex", ME, &all_trusted).unwrap_err().contains("not a program"));
        std::fs::write(npm.join("codex.js"), "x").unwrap();
        assert!(resolve_with(&npm.join("codex.js"), "codex", ME, &all_trusted).unwrap_err().contains("not a program"));
        assert!(resolve_with(Path::new("codex.exe"), "codex", ME, &all_trusted).unwrap_err().contains("not an absolute path"));
        // A .bat alone in a folder is never even looked at; relative folders are skipped.
        let bats = t.join("bats");
        std::fs::create_dir_all(&bats).unwrap();
        std::fs::write(bats.join("agy.bat"), "@echo hi\r\n").unwrap();
        assert_eq!(locate_with(&[bats, PathBuf::from("npm")], "agy", ME, &all_trusted), Err(None));
        let _ = std::fs::remove_dir_all(&t);
    }

    /// Reads this machine's real descriptors (never changes them, never runs
    /// anything): a system program is trusted, as is a folder made in TEMP.
    #[cfg(windows)]
    #[test]
    fn real_descriptors_read() {
        let user = win::current_user_sid().unwrap();
        assert!(user.starts_with("S-1-5-21-") || user.starts_with("S-1-5-"), "{user}");
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let notepad = Path::new(&root).join("System32").join("notepad.exe");
        let d = win::read_descriptor(&notepad).unwrap();
        assert_eq!(d.owner, TRUSTED_INSTALLER);
        assert!(resolve(&notepad, "notepad").is_ok(), "{:?}", resolve(&notepad, "notepad"));
        let t = tmp();
        assert_eq!(win::read_descriptor(&t).unwrap().owner, user);
        let _ = std::fs::remove_dir_all(&t);
    }
}
