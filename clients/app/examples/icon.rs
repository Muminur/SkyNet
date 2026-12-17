//! Writes `skynet.ico` for the installer (`scripts/build-msi.ps1`):
//! `cargo run -p skynet-app --example icon -- OUT.ico`. The icon itself is
//! `assets/brand/skynet.ico`, built by `packaging/brand/build-brand.ps1`.

fn main() {
    let Some(out) = std::env::args_os().nth(1) else {
        eprintln!("usage: icon OUT.ico");
        std::process::exit(2);
    };
    if let Err(e) = std::fs::write(&out, skynet_app::icon::ico()) {
        eprintln!("icon: cannot write {}: {e}", std::path::Path::new(&out).display());
        std::process::exit(1);
    }
}
