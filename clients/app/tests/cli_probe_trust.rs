//! The "signed in on this PC" probes run only a vetted native `.exe`, with
//! the brain's Windows trust rule (`clients/brain/server/tests/codex_trust.rs`
//! checks the brain's copy): a planted `.cmd` / `.bat` is never started, an
//! npm shim is read and mapped to the native program it starts, a folder
//! others may change refuses, and empty, relative or current-folder PATH
//! entries are never searched.
//!
//! Everything lives in fresh temporary folders, with a PATH and home that
//! point only there: the real agy, codex and claude are never found or run.
//! The "native CLI" is a copy of Windows' own `whoami.exe`, which answers
//! the status arguments with an error.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use skynet_app::accounts::{Account, Cli, Runner, System, check};

const TIMEOUT: Duration = Duration::from_secs(10);

/// A fresh folder, as a plain resolved path (no `\\?\`).
fn tmp() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!(
        "skynet-app-cli-trust-{}-{nanos}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&d).unwrap();
    let real = std::fs::canonicalize(&d).unwrap().to_string_lossy().into_owned();
    PathBuf::from(real.strip_prefix(r"\\?\").unwrap_or(&real))
}

/// A runner whose PATH is `path` and whose home is `t\home` (no APPDATA or
/// LOCALAPPDATA: the real install folders are never searched).
fn system(t: &Path, path: &str) -> System {
    let home = t.join("home");
    std::fs::create_dir_all(&home).unwrap();
    System { env: vec![("PATH".into(), path.into())], home, cwd: Some(t.to_path_buf()) }
}

/// A real native program to stand in for a CLI: it starts, prints an error
/// for `login status` and exits non-zero.
fn native(at: &Path) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::copy(Path::new(&root).join("System32").join("whoami.exe"), at).unwrap();
}

/// A batch file that leaves `marker` behind when it runs and claims to be
/// signed in.
fn planted(marker: &Path) -> String {
    format!(
        "@echo off\r\necho ran> \"{}\"\r\necho Logged in using ChatGPT\r\necho {{\"loggedIn\": true}}\r\nexit /b 0\r\n",
        marker.display()
    )
}

fn grant(dir: &Path, who: &str) {
    let out = Command::new("icacls").arg(dir).args(["/grant", &format!("*{who}:(M)"), "/q"]).output().unwrap();
    assert!(out.status.success(), "icacls: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_planted_cmd_or_bat_is_never_run() {
    for ext in ["cmd", "bat"] {
        for cli in Cli::ALL {
            let t = tmp();
            let marker = t.join("marker.txt");
            let bin = t.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join(format!("{}.{ext}", cli.binary())), planted(&marker)).unwrap();
            // The same file in a usual install folder too.
            let local = t.join("home").join(".local").join("bin");
            std::fs::create_dir_all(&local).unwrap();
            std::fs::write(local.join(format!("{}.{ext}", cli.binary())), planted(&marker)).unwrap();
            let s = system(&t, &bin.to_string_lossy());
            assert_eq!(s.find(cli.binary()), None, "{ext} {cli:?}");
            assert_eq!(check(&s, cli, TIMEOUT), Account::Missing, "{ext} {cli:?}");
            assert!(!marker.exists(), "the planted .{ext} for {cli:?} ran");
            let _ = std::fs::remove_dir_all(&t);
        }
    }
}

#[test]
fn run_never_starts_a_script() {
    let t = tmp();
    let marker = t.join("marker.txt");
    let s = system(&t, "");
    for ext in ["cmd", "bat", "ps1"] {
        let script = t.join(format!("codex.{ext}"));
        std::fs::write(&script, planted(&marker)).unwrap();
        assert_eq!(s.run(&script, &["login", "status"], TIMEOUT), None, "{ext}");
    }
    assert!(!marker.exists(), "a script ran");
    let _ = std::fs::remove_dir_all(&t);
}

#[test]
fn empty_relative_and_current_folder_path_entries_are_ignored() {
    let t = tmp();
    native(&t.join("codex.exe"));
    native(&t.join("rel").join("codex.exe"));
    // The current folder (t) given every way: empty, ".", relative, absolute.
    let path = std::env::join_paths([
        PathBuf::new(),
        PathBuf::from("."),
        PathBuf::from("rel"),
        PathBuf::from(r".\rel"),
        t.clone(),
    ])
    .unwrap();
    let s = system(&t, &path.to_string_lossy());
    assert!(s.path_dirs().is_empty(), "{:?}", s.path_dirs());
    assert_eq!(s.find("codex"), None);
    assert_eq!(check(&s, Cli::Codex, TIMEOUT), Account::Missing);
    let _ = std::fs::remove_dir_all(&t);
}

#[test]
fn a_folder_others_may_change_is_refused() {
    // S-1-1-0 Everyone on the program's folder; S-1-5-32-545 Users on the
    // folder above it; S-1-5-11 Authenticated Users on the program itself.
    for (who, step) in [("S-1-1-0", 1usize), ("S-1-5-32-545", 2), ("S-1-5-11", 0)] {
        let t = tmp();
        let exe = t.join("tools").join("bin").join("codex.exe");
        native(&exe);
        let s = system(&t, &exe.parent().unwrap().to_string_lossy());
        assert_eq!(s.find("codex"), Some(exe.clone()), "a folder only this user may change is trusted");
        assert_eq!(check(&s, Cli::Codex, TIMEOUT), Account::SignedOut, "the native program ran");
        let target: PathBuf = exe.ancestors().nth(step).unwrap().to_path_buf();
        grant(&target, who);
        assert_eq!(s.find("codex"), None, "{who} may change {}", target.display());
        assert_eq!(check(&s, Cli::Codex, TIMEOUT), Account::Missing);
        let why = s.locate("codex").unwrap_err().unwrap_or_default();
        assert!(why.contains("can change the") && why.contains(&*target.to_string_lossy()), "{why}");
        let _ = std::fs::remove_dir_all(&t);
    }
}

#[test]
fn a_network_path_is_refused() {
    let t = tmp();
    native(&t.join("codex.exe"));
    // The same temporary folder, through the administrative share.
    let s = t.to_string_lossy().into_owned();
    let unc = format!(r"\\localhost\{}${}", &s[..1], &s[2..]);
    let sys = system(&t, &unc);
    assert_eq!(sys.find("codex"), None);
    let _ = std::fs::remove_dir_all(&t);
}

const TRIPLE: &str = if cfg!(target_arch = "aarch64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" };

/// What npm writes for `@openai/codex` (as in the brain's tests), with a
/// line in front that would leave `marker` behind if it ever ran.
fn codex_cmd_shim(marker: &Path) -> String {
    format!(
        "@ECHO off\r\necho ran> \"{}\"\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\n\
         CALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  \
         SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title \
         %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        marker.display()
    )
}

const CODEX_PS1_SHIM: &str = "#!/usr/bin/env pwsh\n$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent\n\
    & \"node$exe\"  \"$basedir/node_modules/@openai/codex/bin/codex.js\" $args\n";

fn codex_vendor_exe(npm: &Path) -> PathBuf {
    npm.join("node_modules").join("@openai").join("codex").join("vendor").join(TRIPLE).join("codex").join("codex.exe")
}

#[test]
fn an_npm_shim_is_read_and_mapped_to_its_native_exe() {
    let t = tmp();
    let marker = t.join("marker.txt");
    let npm = t.join("npm");
    let exe = codex_vendor_exe(&npm);
    native(&exe);
    std::fs::write(npm.join("codex.cmd"), codex_cmd_shim(&marker)).unwrap();
    let s = system(&t, &npm.to_string_lossy());
    assert_eq!(s.find("codex"), Some(exe.clone()));
    // The native program answers; the shim never ran.
    assert_eq!(check(&s, Cli::Codex, TIMEOUT), Account::SignedOut);
    assert!(!marker.exists(), "the shim ran");

    // A shim that starts a native program directly (no node).
    let claude = npm.join("node_modules").join("@anthropic-ai").join("claude-code").join("bin").join("claude.exe");
    native(&claude);
    let shim = format!(
        "@ECHO off\r\necho ran> \"{}\"\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\n\
         CALL :find_dp0\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n",
        marker.display()
    );
    std::fs::write(npm.join("claude.cmd"), shim).unwrap();
    assert_eq!(s.find("claude"), Some(claude));
    assert_eq!(check(&s, Cli::Claude, TIMEOUT), Account::SignedOut);
    assert!(!marker.exists(), "the shim ran");

    // A shim that needs node (a script, no native program): nothing.
    let agy = "@ECHO off\r\n\"%_prog%\"  \"%dp0%\\node_modules\\agy\\bin\\agy.js\" %*\r\n";
    std::fs::write(npm.join("agy.cmd"), agy).unwrap();
    assert_eq!(s.find("agy"), None);
    assert_eq!(check(&s, Cli::Antigravity, TIMEOUT), Account::Missing);
    // A shim that climbs out of its folder: nothing.
    let out = "@ECHO off\r\n\"%dp0%\\node_modules\\..\\..\\agy.exe\" %*\r\n";
    native(&t.join("agy.exe"));
    std::fs::write(npm.join("agy.cmd"), out).unwrap();
    assert_eq!(s.find("agy"), None);

    // The PowerShell shim, alone in its folder.
    let ps = t.join("ps");
    let exe2 = codex_vendor_exe(&ps);
    native(&exe2);
    std::fs::write(ps.join("codex.ps1"), CODEX_PS1_SHIM).unwrap();
    let s2 = system(&t, &ps.to_string_lossy());
    assert_eq!(s2.find("codex"), Some(exe2));

    // The rule still applies to the native program's folders.
    grant(exe.parent().unwrap(), "S-1-5-32-545");
    assert_eq!(s.find("codex"), None);
    assert_eq!(check(&s, Cli::Codex, TIMEOUT), Account::Missing);
    assert!(!marker.exists(), "the shim ran");
    let _ = std::fs::remove_dir_all(&t);
}
