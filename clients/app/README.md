# skynet-app: SkyNet for Windows (`skynet.exe`)

The tray app. A click on the SkyNet icon opens the popover: ask field, mode
switch (Dry-run, Background, Guide), task list and Stop. Settings holds the
model, the safety checker, API keys, the confirmation countdown and launch
at login.

| Part | File | What it does |
|---|---|---|
| Brain supervisor | `supervisor.rs` | Starts `skynet-brain` on a free loopback port in a Job Object (it dies with the app), restarts it when keys or the model change, logs to `%LOCALAPPDATA%\SkyNet\Logs\brain.log` |
| Keys | `secrets.rs` | Windows Credential Manager (`SkyNet/<ENV NAME>`), handed only to the brain's environment |
| Settings | `settings.rs` | `%APPDATA%\SkyNet\settings.json` |
| Session | `session.rs` | The core `Client` against the brain on its own thread; frames are captured only while a request runs |
| Confirm pill | `pill.rs` | Countdown with Cancel and Now; running out of time means no, hovering pauses |
| Disclosure | `disclosure.rs` | Shown once before anything is shared |
| Launch at login | `login.rs` | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` |
| UI | `ui.rs`, `main.rs`, `icon.rs` | The Slint windows, the tray icon, placement and theme |

| Light | Dark |
|---|---|
| ![Popover](../../assets/windows/popover-light.png) | ![Popover, dark](../../assets/windows/popover-dark.png) |
| ![Confirm pill](../../assets/windows/confirm-pill-light.png) | ![Confirm pill, dark](../../assets/windows/confirm-pill-dark.png) |
| ![Settings](../../assets/windows/settings-light.png) | ![Settings, dark](../../assets/windows/settings-dark.png) |
| ![Disclosure](../../assets/windows/disclosure-light.png) | ![Disclosure, dark](../../assets/windows/disclosure-dark.png) |

The look follows the Mac app: the orange canopy accent, rounded cards, a
segmented mode switch, task cards with state chips and a confirm pill with a
countdown ring. Light and dark follow Windows (Settings > Personalization >
Colors). `skynet --shots DIR` renders every window in both themes as PNGs
(how the pictures above were made); nothing is started or sent.

**Drawings and the companion.** The session offers the `draw` capability:
the model's boxes, circles, arrows, step badges, labels, cards, pen and
highlighter ink and answer cards are drawn on a click-through layer over
every monitor (Direct2D), never as input; one Esc clears them (`draw.event`).
The companion (the SkyNet drop with its state) rides beside the pointer and
flies to where a command acts. `skynet --overlay-demo` shows it for five
seconds.

![Drawings on the overlay](../../assets/windows/overlay-drawings.png)

**Updates.** Settings > Updates shows this version, when updates were last
checked and what was found, with "Check now", "Install and restart" and a
daily check toggle (off by default). Same scheme as the Mac app and
`src/skynet/update.py`: the GitHub releases of `Muminur/SkyNet` (drafts
never, pre-releases only with `"update_prereleases": true` in
settings.json), a newer `vX.Y.Z` release whose `skynet-update.json` is
signed with Ed25519 by a key in `src/skynet/update_keys.json`, and its
`windows-x64` MSI. Every request and redirect is HTTPS to a GitHub host
(WinHTTP, Windows' certificates and proxy), with only `Accept` and
`User-Agent: SkyNet-update-check`. Nothing installs on its own: "Install
and restart" downloads the MSI into `%LOCALAPPDATA%\SkyNet\Updates`, keeps
it only if its size and SHA-256 match the signed manifest, checks the hash
again, runs `msiexec /i <msi> /passive` (per user, no elevation) and quits
SkyNet and its brain so the MSI can replace the files. Never while a task
runs. The MSI does not start SkyNet again: open it from the Start menu
once the installer's progress window closes (or at the next sign-in with
launch at login on). Older downloads are removed at the next start.
`update.rs` decides everything (tested with a fake GitHub, offline);
`update_win.rs` is WinHTTP, CNG SHA-256, msiexec and the card. This build
has no Ed25519 verifier and `update_keys.json` has no key yet, so the card
says it cannot verify updates and nothing is asked.

Everything that decides something is tested with fakes on any OS:

```
cargo test --manifest-path clients/Cargo.toml -p skynet-app --locked
```

Drive mode stays off until its consent flow (Phase 4). First runs on a
Windows 10 desktop: the disclosure, brain start-up, mode switch and the
confirm pill work; the full click-through is still being checked.
