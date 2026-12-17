//! The MSI source (`installer/skynet.wxs`) against what the app expects:
//! the brain next to `skynet.exe`, a per-user install, the login item's
//! removal and every value the build script must pass. Text checks only;
//! no WiX needed.

use skynet_app::{forget, login, supervisor};

const WXS: &str = include_str!("../installer/skynet.wxs");
const SCRIPT: &str = include_str!("../../scripts/build-msi.ps1");
const BUNDLE: &str = include_str!("../../../packaging/windows/bundle.wxs");
const THEME: &str = include_str!("../../../packaging/windows/theme.xml");
const MODEL: &str = include_str!("../../../packaging/windows/speech-model.wxs");
const SETUP_SCRIPT: &str = include_str!("../../../packaging/windows/build-setup.ps1");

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

#[test]
fn remove_my_data_only_when_asked_and_never_on_an_upgrade() {
    assert!(WXS.contains(&format!(r#"ExeCommand="{}""#, forget::FLAG)));
    assert!(WXS.contains(r#"Condition='REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE AND REMOVEUSERDATA="1"'"#));
    // The setup passes the uninstall page's checkbox, off by default.
    assert!(BUNDLE.contains(r#"<MsiProperty Name="REMOVEUSERDATA" Value="[RemoveUserData]" />"#));
    assert!(BUNDLE.contains(r#"<Variable Name="RemoveUserData" Type="numeric" Value="0""#));
    let modify = between(THEME, r#"<Page Name="Modify">"#, "</Page>");
    assert!(modify.contains(r#"<Checkbox Name="RemoveUserData""#));
}

#[test]
fn the_setup_chains_the_app_and_an_optional_model() {
    // One stable identity for the bundle; the MSIs stay hidden (Burn's default).
    assert!(BUNDLE.contains(r#"UpgradeCode="09EAF144-3765-43EE-80A1-104BAC49C802""#));
    assert!(!BUNDLE.contains(r#"Visible="yes""#), "one entry in Apps & features");
    let model = between(BUNDLE, r#"Id="SpeechModel""#, "</MsiPackage>");
    assert!(model.contains(r#"Vital="no""#), "a failed download never fails the setup");
    assert!(model.contains(r#"InstallCondition="InstallSpeechModel = 1""#));
    assert!(model.contains(r#"Cache="remove""#), "no second 650 MB copy in the package cache");
    let options = between(THEME, r#"<Page Name="Options">"#, "</Page>");
    assert!(options.contains(r#"<Checkbox Name="InstallSpeechModel""#));
    let launch = r#"<Variable Name="LaunchTarget" Value="[LocalAppDataFolder]Programs\SkyNet\skynet.exe" />"#;
    assert!(BUNDLE.contains(launch));
    // The model lands where the brain looks (local_speech.rs: ~\.skynet\models\<folder>).
    assert!(MODEL.contains(r#"Value="[%USERPROFILE]\.skynet""#));
    assert!(MODEL.contains(r#"<Directory Id="MODELSROOT" Name="models">"#));
    assert!(MODEL.contains(r#"Name="parakeet-tdt-0.6b-v3-int8""#));
    assert!(MODEL.contains(r#"Scope="perUser""#) && BUNDLE.contains(r#"Compressed="yes""#));
}

#[test]
fn the_setup_script_passes_every_value() {
    for src in [BUNDLE, MODEL] {
        let mut rest = src;
        while let Some(i) = rest.find("$(var.") {
            let name = &rest[i + 6..i + 6 + rest[i + 6..].find(')').unwrap()];
            let here = src.contains(&format!("<?define {name} ")) || src.contains(&format!("<?foreach {name} "));
            assert!(here || SETUP_SCRIPT.contains(&format!("{name}=")), "build-setup.ps1 must pass -d {name}=...");
            rest = &rest[i + 6..];
        }
    }
    assert!(SETUP_SCRIPT.contains("'Offline=1'"));
}