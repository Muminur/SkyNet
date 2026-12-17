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
| Onboarding | `onboarding.rs`, `accounts.rs` | First-run steps: what is sent, model and key (agents signed in on this PC, the Demo), voice, launch at login, a dry run |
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

**Onboarding.** A first run opens a short setup (`onboarding.rs` decides,
`ui.rs` draws): Welcome; what leaves your computer (the disclosure, word
for word; agreeing records its version); the model; voice (on-device Parakeet
by default, or none; Ctrl+Space push-to-talk shown); then launch at login,
Try it and Done, which opens the popover. Back and Next move between steps;
Esc or the close box asks before leaving, and leaving before agreeing quits
with nothing shared. Finishing stores `onboarding` (a version) in settings, so
a later onboarding with new steps runs again; Settings > Run setup again
starts it over. `skynet --shots DIR` includes each step.

The model step shows agents already **signed in on this PC** first
(`accounts.rs`, the same rules as the brain's `accounts.py` and the Mac
app): each CLI's own status command runs once, all at once, off the UI
thread with a 5 s deadline each (`codex login status`, `claude auth status`,
`agy login --status`), found only in the usual per-user install folders and
absolute PATH folders, with a trimmed environment (no API keys), no console
window and the home folder as working folder. A CLI that is not installed is
simply not found. Only a category is kept; SkyNet never opens another tool's
credential files. A ChatGPT sign-in in Codex offers the ChatGPT plan
(`chatgpt:`, no key); a signed-in Claude Code leads to an Anthropic API key
(other apps may not use a Claude plan); Antigravity to a Gemini key. Then the
provider and its API key (saved straight to Credential Manager, checked for
its shape only, never sent to test it), or Skip, I'll add it in Settings, or
**No key yet? Use the Demo model**: the brain's scripted model (`fake:demo`),
no key and no network; it plans and never acts.

**Try it** on the last step saves the choices and runs one task, *Find the
most obvious button on screen and say what it does*, through the session in
dry-run (it plans on the real screen and clicks nothing), then shows the
planned command lines; when it ends, the session goes back to the mode you
picked. With no model to plan with (a provider whose key is not saved) it
explains that instead and sends nothing.

**Drawings and the companion.** The session offers the `draw` capability:
the model's boxes, circles, arrows, step badges, labels, cards, pen and
highlighter ink and answer cards are drawn on a click-through layer over
every monitor (Direct2D), never as input; one Esc clears them (`draw.event`).
The companion (the SkyNet drop with its state) rides beside the pointer and
flies to where a command acts. `skynet --overlay-demo` shows it for five
seconds.

![Drawings on the overlay](../../assets/windows/overlay-drawings.png)

Everything that decides something is tested with fakes on any OS:

```
cargo test --manifest-path clients/Cargo.toml -p skynet-app --locked
```

Drive mode stays off until its consent flow (Phase 4). First runs on a
Windows 10 desktop: the disclosure, brain start-up, mode switch and the
confirm pill work; the full click-through is still being checked.
