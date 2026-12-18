//! Puts the SkyNet icon (`assets/brand/skynet.ico`, built by
//! `packaging/brand/build-brand.ps1`) into skynet.exe as icon resource 1:
//! Explorer, the Start menu and the taskbar show it, and the tray loads it at
//! the size Windows draws tray icons at (`icon::RESOURCE_ID`).
//!
//! Windows targets only. The resource compiler is the toolchain's own:
//! windres for the GNU toolchain (`WINDRES`, else
//! `x86_64-w64-mingw32-windres` or `windres` on PATH), rc.exe for MSVC
//! (`RC`, else on PATH, else the newest Windows SDK's). Without one the
//! build warns and goes on without the icon, unless `SKYNET_REQUIRE_ICON`
//! is set (`clients/scripts/build-msi.ps1` sets it): then it fails.
//! The brain's `build.rs` is the same file.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // clients/app or clients/brain/server: the repository is above `clients`.
    let repo = manifest.ancestors().find(|p| p.join("assets").join("brand").is_dir()).map(Path::to_path_buf);
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=SKYNET_REQUIRE_ICON");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = repo.map(|r| r.join("assets").join("brand").join("skynet.ico"));
    if let Some(ico) = &ico {
        println!("cargo:rerun-if-changed={}", ico.display());
    }
    if let Err(e) = embed(ico.as_deref()) {
        if env::var_os("SKYNET_REQUIRE_ICON").is_some() {
            panic!("the SkyNet icon could not be embedded: {e}");
        }
        println!("cargo:warning=building without the SkyNet icon: {e}");
    }
}

fn embed(ico: Option<&Path>) -> Result<(), String> {
    let ico = ico.filter(|p| p.is_file()).ok_or("assets/brand/skynet.ico is missing")?;
    let out = PathBuf::from(env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let rc = out.join("skynet-icon.rc");
    // Forward slashes: both compilers take them, and nothing needs escaping.
    let ico = ico.to_string_lossy().replace('\\', "/");
    fs::write(&rc, format!("1 ICON \"{ico}\"\n")).map_err(|e| e.to_string())?;
    match env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("gnu") => {
            let obj = out.join("skynet-icon.o");
            let target = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
                Ok("x86") => Some("pe-i386"),
                Ok("x86_64") => Some("pe-x86-64"),
                _ => None,
            };
            let mut tried = vec![];
            for exe in candidates("WINDRES", &["x86_64-w64-mingw32-windres", "windres"]) {
                let mut cmd = Command::new(&exe);
                if let Some(t) = target {
                    cmd.args(["-F", t]);
                }
                cmd.args(["-O", "coff", "-i"]).arg(&rc).arg("-o").arg(&obj);
                match cmd.output() {
                    Ok(o) if o.status.success() => {
                        println!("cargo:rustc-link-arg-bins={}", obj.display());
                        return Ok(());
                    }
                    Ok(o) => tried.push(format!("{}: {}", exe.display(), String::from_utf8_lossy(&o.stderr).trim())),
                    Err(e) => tried.push(format!("{}: {e}", exe.display())),
                }
            }
            Err(format!("no working windres ({})", tried.join("; ")))
        }
        Ok("msvc") => {
            let res = out.join("skynet-icon.res");
            let mut exes = candidates("RC", &["rc.exe"]);
            exes.extend(sdk_rc());
            let mut tried = vec![];
            for exe in exes {
                match Command::new(&exe).arg("/nologo").arg("/fo").arg(&res).arg(&rc).output() {
                    Ok(o) if o.status.success() => {
                        println!("cargo:rustc-link-arg-bins={}", res.display());
                        return Ok(());
                    }
                    Ok(o) => tried.push(format!("{}: {}", exe.display(), String::from_utf8_lossy(&o.stdout).trim())),
                    Err(e) => tried.push(format!("{}: {e}", exe.display())),
                }
            }
            Err(format!("no working rc.exe ({})", tried.join("; ")))
        }
        other => Err(format!("no resource compiler for target env {other:?}")),
    }
}

/// `$var` if set, then each of `names` (looked up on PATH by the OS).
fn candidates(var: &str, names: &[&str]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = env::var_os(var).map(PathBuf::from).into_iter().collect();
    v.extend(names.iter().map(PathBuf::from));
    v
}

/// rc.exe from the newest Windows 10/11 SDK, for the host's architecture.
fn sdk_rc() -> Option<PathBuf> {
    let root = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits").join("10").join("bin");
    let host = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let mut versions: Vec<PathBuf> = fs::read_dir(&root)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join(host).join("rc.exe").is_file())
        .collect();
    versions.sort_by_key(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.split('.').map(|x| x.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>())
            .unwrap_or_default()
    });
    versions.pop().map(|p| p.join(host).join("rc.exe"))
}
