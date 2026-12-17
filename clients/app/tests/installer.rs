//! The MSI source (`installer/skynet.wxs`) against what the app expects:
//! the brain next to `skynet.exe`, a per-user install, the login item's
//! removal and every value the build script must pass. Text checks only;
//! no WiX needed.

use skynet_app::{login, supervisor};

const WXS: &str = include_str!("../installer/skynet.wxs");
const SCRIPT: &str = include_str!("../../scripts/build-msi.ps1");

/// The text between `start` and the next `end`.
fn between<'a>(s: &'a str, start: &str, end: &str) -> &'a str {
    let i = s.find(start).unwrap_or_else(|| panic!("no {start}")) + start.len();
    &s[i..i + s[i..].find(end).unwrap_or_else(|| panic!("no {end} after {start}"))]
}

#[test]
fn the_brain_is_installed_next_to_the_app() {
    let files = between(WXS, r#"<ComponentGroup Id="AppFiles" Directory="INSTALLFOLDER">"#, "</ComponentGroup>");
    assert!(files.contains(r#"Name="skynet.exe""#));
    assert!(files.contains(r#"Name="skynet-brain.exe""#));
    if cfg!(windows) {
        assert_eq!(supervisor::BRAIN_NAME, "skynet-brain.exe");
    }
    // Both resolve to one folder: brain_exe looks next to the running app.
    let dir = std::path::Path::new(r"C:\Users\u\AppData\Local\Programs\SkyNet");
    assert_eq!(supervisor::brain_exe_from(None, Some(dir.join("skynet.exe"))), dir.join(supervisor::BRAIN_NAME));
}

#[test]
fn per_user_under_local_app_data() {
    assert!(WXS.contains(r#"Scope="perUser""#));
    let tree = between(WXS, r#"<StandardDirectory Id="LocalAppDataFolder">"#, "</StandardDirectory>");
    assert!(tree.contains(r#"<Directory Id="LocalProgramsFolder" Name="Programs">"#));
    assert!(tree.contains(r#"<Directory Id="INSTALLFOLDER" Name="SkyNet" />"#));
    assert!(!WXS.contains("ProgramFiles"), "nothing per machine");
    assert!(!WXS.contains(r#"Root="HKLM""#), "nothing per machine");
}

#[test]
fn upgrades_keep_one_upgrade_code() {
    // Changing it would install a second SkyNet beside the old one.
    assert!(WXS.contains(r#"UpgradeCode="3EF93517-76D8-4326-BBBD-C50B3404B64B""#));
    assert!(WXS.contains("<MajorUpgrade "));
    assert!(WXS.contains(r#"AllowSameVersionUpgrades="yes""#), "a rebuilt MSI replaces, never sits beside");
    assert!(WXS.contains(r#"Version="$(var.Version)""#));
}

#[test]
fn uninstall_removes_the_login_item_only() {
    assert!(WXS.contains(&format!(r#"ExeCommand="{}""#, login::REMOVE_FLAG)));
    assert!(WXS.contains(r#"Condition='REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE'"#), "not on an upgrade");
    assert!(WXS.contains(r#"Before="RemoveFiles""#), "while skynet.exe is still there");
    // The app's data is never named, so never removed.
    for kept in [r#"Id="AppDataFolder""#, "Credential", r#"Key="Software\SkyNet""#] {
        assert!(!WXS.contains(kept), "{kept}");
    }
}

#[test]
fn the_script_passes_every_value() {
    let mut rest = WXS;
    let mut n = 0;
    while let Some(i) = rest.find("$(var.") {
        let name = &rest[i + 6..i + 6 + rest[i + 6..].find(')').unwrap()];
        assert!(SCRIPT.contains(&format!("{name}=")), "build-msi.ps1 must pass -d {name}=...");
        rest = &rest[i + 6..];
        n += 1;
    }
    assert!(n >= 5);
    assert!(SCRIPT.contains("--locked"));
}
