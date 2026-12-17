//! SkyNet for Windows, the app (`skynet.exe`): a tray icon with a popover
//! (ask field, mode switch, task list, Stop), the one-time disclosure,
//! Settings (model, keys, confirmations, launch at login, Memory), the
//! confirm pill, History and per-app notes. It runs the brain (`supervisor`) and one session with it
//! (`session`). Everything that decides something lives here and is tested
//! with fakes on any OS; `main.rs` only draws it and calls Windows.

pub mod disclosure;
pub mod history;
pub mod icon;
pub mod journal;
pub mod login;
pub mod memory;
pub mod notes;
pub mod panels;
pub mod paths;
pub mod pill;
pub mod png;
pub mod secrets;
pub mod session;
pub mod settings;
pub mod supervisor;
pub mod ui;

pub use settings::Settings;

/// The brain's environment: the settings, then the saved keys.
pub fn brain_env(settings: &Settings, keys: &dyn secrets::KeyStore) -> Result<Vec<(String, String)>, String> {
    let mut env = settings.brain_env();
    env.extend(keys.env()?);
    Ok(env)
}

/// The mode a settings value names.
pub fn mode_of(name: &str) -> skynet_client_core::protocol::Mode {
    use skynet_client_core::protocol::Mode;
    match name {
        "background" => Mode::Background,
        "guide" => Mode::Guide,
        _ => Mode::DryRun,
    }
}
