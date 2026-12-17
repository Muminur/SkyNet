# skynet-app: SkyNet for Windows (`skynet.exe`)

The tray app. A click on the SkyNet icon opens the popover: ask field, mode
switch (Dry-run, Background, Guide), task list and Stop. Settings holds the
model, the safety checker, API keys, the confirmation countdown, Private
mode's monitor and launch at login.

| Part | File | What it does |
|---|---|---|
| Brain supervisor | `supervisor.rs` | Starts `skynet-brain` on a free loopback port in a Job Object (it dies with the app), restarts it when keys or the model change, logs to `%LOCALAPPDATA%\SkyNet\Logs\brain.log` |
| Keys | `secrets.rs` | Windows Credential Manager (`SkyNet/<ENV NAME>`), handed only to the brain's environment |
| Settings | `settings.rs` | `%APPDATA%\SkyNet\settings.json` |
| Session | `session.rs` | The core `Client` against the brain on its own thread; frames are captured only while a request runs, up to four a second, and an unchanged screen is not sent again (once a second as a heartbeat) |
| Monitors | `monitors.rs` | Which monitor is shared: the pointer's on the whole screen, the app's or the one picked in Settings in Private mode |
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

**Monitors.** On the whole screen SkyNet shares the monitor the pointer is
on when a request starts (as the Mac app does), and stays on it until the
next request. In Private mode, Settings > Private mode · Monitor lists
"Follow the app" and every monitor by name, resolution and scale (for
example `DELL P2419H · 1920 × 1080 · 100 %`). Follow the app shares the
monitor showing most of the app's top window and moves with it, frame by
frame. A picked monitor shares only the app's windows on that monitor;
it is remembered by its device path (`private_monitor` in
`settings.json`), so it survives replugging and other monitors coming and
going, and while it is not connected SkyNet follows the app. Monitors left
of or above the main one and monitors at different scales work the same:
frames, clicks and drawings all use the physical pixels of the virtual
desktop.

**Unchanged frames.** While a request runs the screen is looked at four
times a second; a frame is sent only when something changed (a 256 x 160
luma grid, as on the Mac, `core/src/frame_gate.rs`) or once a second as a
heartbeat, and its `changed_rect` says where.

**Drawings and the companion.** The session offers the `draw` capability:
the model's boxes, circles, arrows, step badges, labels, cards, pen and
highlighter ink and answer cards are drawn on a click-through layer over
every monitor (Direct2D), never as input; one Esc clears them (`draw.event`).
The companion (the SkyNet drop with its state) rides beside the pointer and
flies to where a command acts. `skynet --overlay-demo` shows it for five
seconds.

![Drawings on the overlay](../../assets/windows/overlay-drawings.png)

## Install

`SkyNet-<version>-x64.msi` installs SkyNet for the current user on Windows
10 or 11 (x64): no admin rights, no Python, nothing else to install. It
puts `skynet.exe` and `skynet-brain.exe` side by side in
`%LOCALAPPDATA%\Programs\SkyNet` and adds SkyNet to the Start menu; a newer
MSI upgrades in place. Uninstalling (Settings > Apps) removes the program,
the shortcut and the launch at login item, and keeps the settings
(`%APPDATA%\SkyNet`), the log and the API keys in Credential Manager.

Build it with WiX v4 or later (the MSI is not signed yet):

```
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -BrainWorkspace <a clients folder with brain\server>
```

How it is built, what stays after an uninstall and how to sign a release:
[installer/README.md](installer/README.md).

## Tests

Everything that decides something is tested with fakes on any OS:

```
cargo test --manifest-path clients/Cargo.toml -p skynet-app --locked
```

Drive mode stays off until its consent flow (Phase 4). First runs on a
Windows 10 desktop: the disclosure, brain start-up, mode switch and the
confirm pill work; the full click-through is still being checked. Several
monitors (negative origins, mixed scales, replugging) are tested with fakes;
`cargo test -p skynet-windows --test capture_check -- --ignored --nocapture`
checks them on a real desk.
