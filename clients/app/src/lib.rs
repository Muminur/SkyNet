//! SkyNet for Windows, the app (`skynet.exe`): a tray icon with a popover
//! (ask field, mode switch, task list, Stop), first-run onboarding (with the
//! disclosure), Drive mode's consent, Settings (model, keys, voice,
//! confirmations, Private mode's monitor, launch at login, Memory), the
//! confirm pill, voice (push to talk, spoken replies, `voice`), Live mode (a
//! spoken conversation with its transcript, `live`), History and per-app
//! notes. It runs the brain (`supervisor`) and one session with it
//! (`session`). Everything that decides something lives here and is tested
//! with fakes on any OS; `main.rs` only draws it and calls Windows.

pub mod accounts;
pub mod applog;
#[cfg(test)]
mod brain_pair;
pub mod changes;
pub mod cli_trust;
pub mod confirm_text;
pub mod disclosure;
pub mod drive;
pub mod endsession;
pub mod explain;
pub mod forget;
pub mod history;
pub mod hotkey;
pub mod icon;
#[cfg(windows)]
pub mod instance;
pub mod journal;
pub mod live;
pub mod login;
pub mod memory;
pub mod monitors;
pub mod notes;
pub mod onboarding;
#[cfg(windows)]
pub mod panels;
pub mod paths;
pub mod pill;
pub mod png;
pub mod popover;
pub mod providers;
pub mod secrets;
pub mod session;
pub mod settings;
pub mod shortcut;
pub mod speech_model;
pub mod supervisor;
pub mod targets;
pub mod tray;
#[cfg(windows)]
pub mod ui;
pub mod update;
#[cfg(windows)]
pub mod update_win;
pub mod userfile;
pub mod voice;

pub use settings::Settings;

/// The brain's environment: the settings, then the saved keys.
pub fn brain_env(settings: &Settings, keys: &dyn secrets::KeyStore) -> Result<Vec<(String, String)>, String> {
    let mut env = settings.brain_env();
    env.extend(keys.env()?);
    Ok(env)
}

/// The mode a settings value names. Drive needs its consent too: the
/// session gets it from [`session::Target::for_settings`].
pub fn mode_of(name: &str) -> skynet_client_core::protocol::Mode {
    use skynet_client_core::protocol::Mode;
    match name {
        "background" => Mode::Background,
        "guide" => Mode::Guide,
        "drive" => Mode::Drive,
        _ => Mode::DryRun,
    }
}
