//! skynet-brain.exe carries a version resource: Explorer's Details tab, Task
//! Manager and Windows' own "who made this" views read it. The text values
//! are stored as UTF-16, so the test reads them straight out of the built
//! program (as clients/app/tests/version_info.rs does for skynet.exe).
#![cfg(windows)]

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The value a version string entry gives `key`: the key (UTF-16), up to two
/// bytes of padding to the next 32-bit boundary, then the value (UTF-16).
fn value_of(exe: &[u8], key: &str) -> Option<String> {
    let at = find(exe, &utf16z(key))? + 2 * (key.encode_utf16().count() + 1);
    let rest = &exe[at..];
    let pad = rest.iter().take(2).take_while(|b| **b == 0).count();
    let units: Vec<u16> = rest[pad..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|u| *u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn brain_exe() -> Vec<u8> {
    std::fs::read(env!("CARGO_BIN_EXE_skynet-brain")).expect("the built skynet-brain.exe")
}

/// The build went on without resources: no resource compiler (`build.rs`
/// warns; the installer build makes that an error instead).
fn built_without_resources() -> bool {
    option_env!("SKYNET_RESOURCES") == Some("missing")
}

#[test]
fn skynet_brain_exe_says_what_it_is() {
    if built_without_resources() {
        eprintln!("skipped: this build had no resource compiler");
        return;
    }
    let exe = brain_exe();
    assert!(find(&exe, &utf16z("VS_VERSION_INFO")).is_some(), "skynet-brain.exe has no version resource");
    for (key, want) in [
        ("CompanyName", "SkyNet contributors"),
        ("FileDescription", "SkyNet brain"),
        ("ProductName", "SkyNet"),
        ("FileVersion", VERSION),
        ("ProductVersion", VERSION),
        ("InternalName", "skynet-brain"),
        ("OriginalFilename", "skynet-brain.exe"),
    ] {
        assert_eq!(value_of(&exe, key).as_deref(), Some(want), "{key}");
    }
}

#[test]
fn the_numeric_version_is_the_packages() {
    if built_without_resources() {
        eprintln!("skipped: this build had no resource compiler");
        return;
    }
    let exe = brain_exe();
    // VS_FIXEDFILEINFO: signature, structure version, then the file version
    // and the product version, each as two 32-bit halves (major.minor, patch.build).
    // In the version resource: the program's code may hold the same four bytes.
    let resource = find(&exe, &utf16z("VS_VERSION_INFO")).expect("the version resource");
    let at = resource + find(&exe[resource..], &0xFEEF_04BDu32.to_le_bytes()).expect("the fixed version block");
    let word = |i: usize| u32::from_le_bytes(exe[at + 4 * i..at + 4 * i + 4].try_into().unwrap());
    let mut parts = VERSION.split(['.', '-', '+']).map(|n| n.parse::<u32>().unwrap_or(0));
    let (major, minor, patch) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    let numeric = (major << 16 | minor, patch << 16);
    assert_eq!((word(2), word(3)), numeric, "file version");
    assert_eq!((word(4), word(5)), numeric, "product version");
}
