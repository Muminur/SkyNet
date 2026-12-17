//! The Windows trust rule for the Codex CLI (`codex_trust.rs`; Python has no
//! counterpart: it trusts no Codex on Windows).
//!
//! The decision runs on a descriptor model (owner SID and access entries per
//! path component), so these tests run on every platform. Only
//! `real_machine_codex_trust` reads real descriptors; it is ignored by
//! default and changes nothing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use skynet_brain::codex_trust::{
    ADMINISTRATORS, AUTHENTICATED_USERS, Ace, CREATOR_OWNER, Component, DELETE, Descriptor, EVERYONE, FILE_APPEND_DATA,
    FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, FULL, GENERIC_ALL, GENERIC_WRITE,
    INHERIT_ONLY, INHERITED, MODIFY, OWNER_RIGHTS, READ_EXECUTE, SYSTEM, TRUSTED_INSTALLER, USERS, WRITE_DAC,
    WRITE_OWNER, check_component, folder_with, plain_path, resolve_with, shim_targets,
};

const ME: &str = "S-1-5-21-1-2-3-1001";
const OTHER: &str = "S-1-5-21-1-2-3-1002";
const OI_CI_IO: u8 = 0x1 | 0x2 | INHERIT_ONLY;

/// What a profile folder looks like: the user, SYSTEM and Administrators.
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

/// `C:\` as Windows sets it up: Users may read, Authenticated Users may
/// create folders at the root, and modify what is created below.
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

/// `C:\Program Files` as Windows sets it up.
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

/// Read-only for everyone but the trusted ones (a file inside Program Files).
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

/// A reader over a model: path -> descriptor (missing: unreadable).
fn model(entries: Vec<(&str, Result<Descriptor, String>)>) -> impl Fn(&Path) -> Result<Descriptor, String> {
    let map: HashMap<PathBuf, Result<Descriptor, String>> =
        entries.into_iter().map(|(p, d)| (PathBuf::from(p), d)).collect();
    move |p: &Path| map.get(p).cloned().unwrap_or_else(|| Err("access denied".into()))
}

fn component(path: &str, dir: bool, root: bool) -> Component {
    Component { path: PathBuf::from(path), dir, root }
}

fn check(d: &Descriptor, dir: bool, root: bool) -> Result<(), String> {
    check_component(&component("X", dir, root), Ok(d), ME)
}

// --------------------------------------------------------------- one component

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
    // 0x40 means nothing on a file.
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
    // An unknown user (empty SID) trusts no one by its SID.
    let d = Descriptor { owner: OTHER.into(), dacl: Some(vec![]) };
    assert!(check_component(&component("X", false, false), Ok(&d), "").is_err());
}

#[test]
fn unreadable_and_null_dacl_refuse() {
    let err = check_component(&component(r"C:\x", true, false), Err(&"access denied".to_string()), ME).unwrap_err();
    assert!(err.contains("could not read") && err.contains("access denied"), "{err}");
    let null = Descriptor { owner: ME.into(), dacl: None };
    let err = check(&null, false, false).unwrap_err();
    assert!(err.contains("NULL DACL"), "{err}");
    // An empty DACL grants no one anything: trusted.
    let empty = Descriptor { owner: ME.into(), dacl: Some(vec![]) };
    assert_eq!(check(&empty, false, false), Ok(()));
}

#[test]
fn deny_entries_never_rescue_and_never_refuse() {
    // A deny for Everyone is fine (it only takes rights away).
    let mut d = profile();
    d.dacl.as_mut().unwrap().insert(0, Ace::deny(EVERYONE, FULL));
    assert_eq!(check(&d, true, false), Ok(()));
    // A deny ahead of a Users allow still refuses: deny entries are not credited.
    let mut d = profile();
    d.dacl.as_mut().unwrap().insert(0, Ace::deny(USERS, FULL));
    d.dacl.as_mut().unwrap().push(Ace::allow(USERS, MODIFY));
    assert!(check(&d, true, false).unwrap_err().contains("Users can change"));
    // Object and callback deny types are skipped too.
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
        let err = check(&d, true, false).unwrap_err();
        assert!(err.contains("does not check"), "{err}");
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
    // CREATOR OWNER applying to the object itself matches no token.
    let mut d = profile();
    d.dacl.as_mut().unwrap().push(Ace::allow(CREATOR_OWNER, FULL));
    assert_eq!(check(&d, true, false), Ok(()));
    // OWNER RIGHTS is the (trusted) owner.
    let mut d = profile();
    d.dacl.as_mut().unwrap().push(Ace::allow(OWNER_RIGHTS, FULL));
    assert_eq!(check(&d, true, false), Ok(()));
    // CREATOR GROUP is not special: refused.
    let mut d = profile();
    d.dacl.as_mut().unwrap().push(Ace::allow("S-1-3-1", FULL));
    assert!(check(&d, true, false).is_err());
}

#[test]
fn drive_root_may_let_others_add_folders_only() {
    assert_eq!(check(&drive_root(), true, true), Ok(()));
    // The same entry on any other folder refuses.
    let err = check(&drive_root(), true, false).unwrap_err();
    assert!(err.contains("Authenticated Users can change the folder"), "{err}");
    // More than adding folders at the root refuses.
    for extra in [FILE_WRITE_DATA, FILE_DELETE_CHILD, DELETE, WRITE_DAC] {
        let mut d = drive_root();
        d.dacl.as_mut().unwrap().push(Ace::allow(AUTHENTICATED_USERS, FILE_APPEND_DATA | extra));
        let err = check(&d, true, true).unwrap_err();
        assert!(err.contains("can change the drive root"), "{err}");
    }
    // A data drive where Authenticated Users may modify the root itself.
    let mut d = drive_root();
    d.dacl.as_mut().unwrap().push(Ace::allow(AUTHENTICATED_USERS, MODIFY));
    assert!(check(&d, true, true).is_err());
}

// ------------------------------------------------------------------ the chain

#[cfg(windows)]
mod chain {
    use super::*;
    use skynet_brain::codex_trust::{check_path, components};

    const EXE: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\vendor\x\codex\codex.exe";

    type Entry = (&'static str, Result<Descriptor, String>);

    fn user_chain(overrides: Vec<Entry>) -> impl Fn(&Path) -> Result<Descriptor, String> {
        let mut entries: Vec<Entry> = vec![(r"C:\", Ok(drive_root())), (r"C:\Users", Ok(installed()))];
        let mut p = PathBuf::from(r"C:\Users");
        for part in EXE.trim_start_matches(r"C:\Users\").split('\\') {
            p.push(part);
            let leaked: &'static str = Box::leak(p.to_string_lossy().into_owned().into_boxed_str());
            entries.push((leaked, Ok(profile())));
        }
        for (k, v) in overrides {
            entries.retain(|(p, _)| *p != k);
            entries.push((k, v));
        }
        model(entries)
    }

    #[test]
    fn components_run_from_the_file_to_the_root() {
        let c = components(Path::new(r"C:\Program Files\codex\codex.exe"), false);
        let got: Vec<(String, bool, bool)> =
            c.iter().map(|c| (c.path.to_string_lossy().into_owned(), c.dir, c.root)).collect();
        assert_eq!(
            got,
            vec![
                (r"C:\Program Files\codex\codex.exe".to_string(), false, false),
                (r"C:\Program Files\codex".to_string(), true, false),
                (r"C:\Program Files".to_string(), true, false),
                (r"C:\".to_string(), true, true),
            ]
        );
        assert_eq!(plain_path(Path::new(r"\\?\C:\x\codex.exe")), Ok(PathBuf::from(r"C:\x\codex.exe")));
        assert!(plain_path(Path::new(r"\\?\UNC\server\share\codex.exe")).is_err());
        assert!(plain_path(Path::new(r"\\server\share\codex.exe")).is_err());
    }

    #[test]
    fn a_user_folder_install_is_trusted() {
        assert_eq!(check_path(Path::new(EXE), false, ME, &user_chain(vec![])), Ok(()));
    }

    #[test]
    fn a_program_files_install_is_trusted() {
        let read = model(vec![
            (r"C:\", Ok(drive_root())),
            (r"C:\Program Files", Ok(program_files())),
            (r"C:\Program Files\Codex", Ok(installed())),
            (r"C:\Program Files\Codex\codex.exe", Ok(installed())),
        ]);
        assert_eq!(check_path(Path::new(r"C:\Program Files\Codex\codex.exe"), false, ME, &read), Ok(()));
        // Another user's install is trusted only through its folders' rights.
        assert_eq!(check_path(Path::new(r"C:\Program Files\Codex\codex.exe"), false, OTHER, &read), Ok(()));
    }

    #[test]
    fn a_writable_folder_anywhere_on_the_path_refuses() {
        let parts: Vec<String> = Path::new(EXE).ancestors().map(|p| p.to_string_lossy().into_owned()).collect();
        for (sid, name) in [(USERS, "Users"), (AUTHENTICATED_USERS, "Authenticated Users"), (EVERYONE, "Everyone")] {
            for part in &parts {
                let mut d = if part == r"C:\" { drive_root() } else { profile() };
                d.dacl.as_mut().unwrap().push(Ace::allow(sid, MODIFY).with_flags(INHERITED));
                let key: &'static str = Box::leak(part.clone().into_boxed_str());
                let err = check_path(Path::new(EXE), false, ME, &user_chain(vec![(key, Ok(d))])).unwrap_err();
                assert!(err.starts_with(&format!("{name} can change the")) && err.contains(part.as_str()), "{err}");
            }
        }
    }

    #[test]
    fn an_unreadable_or_null_dacl_anywhere_refuses() {
        let folder = r"C:\Users\me\AppData";
        let read = user_chain(vec![(folder, Err("access denied".into()))]);
        let err = check_path(Path::new(EXE), false, ME, &read).unwrap_err();
        assert!(err.contains("could not read") && err.contains(folder), "{err}");
        let null = Descriptor { owner: SYSTEM.into(), dacl: None };
        let err = check_path(Path::new(EXE), false, ME, &user_chain(vec![(r"C:\", Ok(null))])).unwrap_err();
        assert!(err.contains("NULL DACL") && err.contains("drive root"), "{err}");
    }

    #[test]
    fn a_wrong_owner_anywhere_refuses() {
        let mut d = profile();
        d.owner = OTHER.into();
        let err = check_path(Path::new(EXE), false, ME, &user_chain(vec![(r"C:\Users\me", Ok(d))])).unwrap_err();
        assert!(err.contains("is owned by S-1-5-21-1-2-3-1002"), "{err}");
    }
}

// ------------------------------------------------------------------ npm shims

const CMD_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\n\
    CALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  \
    SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title \
    %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";

const PS1_SHIM: &str = "#!/usr/bin/env pwsh\n$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent\n\
    & \"node$exe\"  \"$basedir/node_modules/@openai/codex/bin/codex.js\" $args\n";

#[test]
fn shims_point_at_the_packages_native_binary() {
    let shim = Path::new("npm").join("codex.cmd");
    let triple = "x86_64-pc-windows-msvc";
    let pkg = Path::new("npm").join("node_modules").join("@openai").join("codex");
    let exe = |root: PathBuf| root.join("vendor").join(triple).join("codex").join("codex.exe");
    let want = vec![exe(pkg.clone()), exe(pkg.join("node_modules").join("@openai").join("codex-win32-x64"))];
    assert_eq!(shim_targets(&shim, CMD_SHIM, triple), Ok(want.clone()));
    assert_eq!(shim_targets(&Path::new("npm").join("codex.ps1"), PS1_SHIM, triple), Ok(want));
    let arm = shim_targets(&shim, CMD_SHIM, "aarch64-pc-windows-msvc").unwrap();
    assert!(arm[1].to_string_lossy().contains("codex-win32-arm64"));
    // A shim for anything else is not followed.
    let other = CMD_SHIM.replace("@openai\\codex", "@evil\\codex");
    assert!(shim_targets(&shim, &other, triple).unwrap_err().contains("not the npm shim"));
    assert!(shim_targets(&shim, "codex.exe %*", triple).is_err());
}

fn tmp() -> PathBuf {
    let d = std::env::temp_dir().join(format!("skynet-codex-trust-{}", skynet_brain::ids::hex128()));
    std::fs::create_dir_all(&d).unwrap();
    plain_path(&std::fs::canonicalize(d).unwrap()).unwrap()
}

/// Every path trusted (the descriptors are what the tests above check).
fn all_trusted(_: &Path) -> Result<Descriptor, String> {
    Ok(profile())
}

#[test]
fn a_shim_resolves_to_the_vendor_binary_and_is_never_run() {
    let t = tmp();
    let npm = t.join("npm");
    let exe = npm
        .join("node_modules")
        .join("@openai")
        .join("codex")
        .join("vendor")
        .join(skynet_brain::codex_trust::TRIPLE)
        .join("codex")
        .join("codex.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    // Not a real program: it is only checked, never started.
    std::fs::write(&exe, b"MZ not run").unwrap();
    std::fs::write(npm.join("codex.cmd"), CMD_SHIM).unwrap();
    std::fs::write(npm.join("codex.ps1"), PS1_SHIM).unwrap();
    let want = exe.to_string_lossy().into_owned();
    assert_eq!(resolve_with(&npm.join("codex.cmd"), ME, &all_trusted), Ok(want.clone()));
    assert_eq!(resolve_with(&npm.join("codex.ps1"), ME, &all_trusted), Ok(want.clone()));
    assert_eq!(resolve_with(&exe, ME, &all_trusted), Ok(want));
    // The rule still applies to the binary's folders.
    let vendor = exe.parent().unwrap().to_path_buf();
    let read = move |p: &Path| {
        let mut d = profile();
        if p == vendor {
            d.dacl.as_mut().unwrap().push(Ace::allow(USERS, MODIFY));
        }
        Ok(d)
    };
    let err = resolve_with(&npm.join("codex.cmd"), ME, &read).unwrap_err();
    assert!(err.starts_with("Users can change the folder"), "{err}");
    // No native binary: refused, nothing else is tried.
    std::fs::remove_file(&exe).unwrap();
    let err = resolve_with(&npm.join("codex.cmd"), ME, &all_trusted).unwrap_err();
    assert!(err.contains("npm shim") && err.contains("no native codex.exe"), "{err}");
    // A shim for another package, a script, a relative path: refused.
    std::fs::write(npm.join("codex.cmd"), "@node other.js %*\r\n").unwrap();
    assert!(resolve_with(&npm.join("codex.cmd"), ME, &all_trusted).unwrap_err().contains("not the npm shim"));
    std::fs::write(npm.join("codex.js"), "x").unwrap();
    assert!(resolve_with(&npm.join("codex.js"), ME, &all_trusted).unwrap_err().contains("not a program"));
    assert!(resolve_with(Path::new("codex.exe"), ME, &all_trusted).unwrap_err().contains("not an absolute path"));
    // Folders: the same rule.
    assert_eq!(folder_with(&npm, ME, &all_trusted), Ok(()));
    assert!(folder_with(&npm, ME, &|_: &Path| Err("access denied".to_string())).is_err());
    let _ = std::fs::remove_dir_all(&t);
}

// ------------------------------------------------------------ the real machine

/// Reads this machine's real descriptors (never changes them, never runs
/// Codex): a system program, the test binary, and whatever `codex` PATH
/// finds. Run with `cargo test -p skynet-brain --test codex_trust -- --ignored --nocapture`.
#[cfg(windows)]
#[test]
#[ignore]
fn real_machine_codex_trust() {
    use skynet_brain::codex_trust::{folder, resolve, win};
    let user = win::current_user_sid().unwrap();
    assert!(user.starts_with("S-1-5-"), "{user}");
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let notepad = Path::new(&root).join("System32").join("notepad.exe");
    let d = win::read_descriptor(&notepad).unwrap();
    println!("notepad owner {} with {} entries", d.owner, d.dacl.as_ref().map_or(0, Vec::len));
    println!("{}: {:?}", notepad.display(), resolve(&notepad));
    let me = std::env::current_exe().unwrap();
    println!("{}: {:?}", me.display(), resolve(&me));
    for dir in std::env::var("PATH").unwrap_or_default().split(';').filter(|d| !d.is_empty()) {
        for name in ["codex.exe", "codex.cmd", "codex.ps1"] {
            let p = Path::new(dir).join(name);
            if p.is_file() {
                println!("{}: {:?}", p.display(), resolve(&p));
            }
        }
    }
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    println!("home {home}: {:?}", folder(Path::new(&home)));
    let cfg = skynet_brain::Config::default();
    println!("locate: {:?}", skynet_brain::chatgpt::locate_for(&cfg));
}
