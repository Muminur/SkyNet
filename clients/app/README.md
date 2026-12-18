# skynet-app: SkyNet for Windows (`skynet.exe`)

The tray app. A click on the SkyNet icon opens the popover: ask field, mode
switch (Dry-run, Background, Guide, Drive), task list and Stop. Settings
holds the model, the safety checker, API keys, voice, the confirmation
countdown, Drive mode's consent, Private mode's monitor, launch at login
and the theme.

| Part | File | What it does |
|---|---|---|
| Brain supervisor | `supervisor.rs` | Starts `skynet-brain` on a free loopback port in a Job Object (it dies with the app), restarts it when keys or the model change, logs to `%LOCALAPPDATA%\SkyNet\Logs\brain.log` |
| Keys | `providers.rs`, `secrets.rs` | One table of every provider the pickers offer and the key it needs (the brain's env names); Windows Credential Manager (`SkyNet/<ENV NAME>`), handed only to the brain's environment |
| Settings | `settings.rs` | `%APPDATA%\SkyNet\settings.json` |
| History, Memory, notes | `history.rs`, `memory.rs`, `journal.rs`, `notes.rs`, `panels.rs` | Past tasks and their actions, the local memory sent as `memory.set`, per-app notes through the brain |
| Session | `session.rs` | The core `Client` against the brain on its own thread; frames are captured only while a request runs, up to four a second, and an unchanged screen is not sent again (once a second as a heartbeat) |
| Monitors | `monitors.rs` | Which monitor is shared: the pointer's on the whole screen, the app's or the one picked in Settings in Private mode |
| Confirm pill | `pill.rs` | Countdown with Cancel and Now; running out of time means no, hovering pauses |
| Disclosure | `disclosure.rs` | Shown once before anything is shared |
| Drive consent | `drive.rs` | Asked before Drive is first used; stored versioned in Settings, revocable there |
| Onboarding | `onboarding.rs`, `accounts.rs` | First-run steps: what is sent, model and key (agents signed in on this PC, the Demo), voice, launch at login, a dry run |
| Launch at login | `login.rs` | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` |
| UI | `ui.rs`, `main.rs`, `icon.rs` | The Slint windows, the tray icon, placement and theme |

| Light | Dark |
|---|---|
| ![Popover](../../assets/windows/popover-light.png) | ![Popover, dark](../../assets/windows/popover-dark.png) |
| ![Confirm pill](../../assets/windows/confirm-pill-light.png) | ![Confirm pill, dark](../../assets/windows/confirm-pill-dark.png) |
| ![Settings](../../assets/windows/settings-light.png) | ![Settings, dark](../../assets/windows/settings-dark.png) |
| ![History](../../assets/windows/history-light.png) | ![History, dark](../../assets/windows/history-dark.png) |
| ![Disclosure](../../assets/windows/disclosure-light.png) | ![Disclosure, dark](../../assets/windows/disclosure-dark.png) |

The look follows the Mac app: the orange canopy accent, rounded cards, a
segmented mode switch, task cards with state chips, a confirm pill with a
countdown ring, and Settings as sections in a sidebar (General, Models,
Voice, Safety, Privacy) that scroll above a fixed Save. **Settings >
General > Appearance** picks System (the default: follow Windows, Settings
> Personalization > Colors, checked every two seconds), Light or Dark; it is
saved in settings.json (`"theme"`) and every window, title bars included,
changes at once. Every colour is a token of `ui.rs`' `Theme`, and all text
meets WCAG AA contrast in both themes. Each control can be reached with Tab
(a ring shows the focus) and used with Space or Enter, arrows move segmented
controls and pickers, Enter is a dialog's default button and Esc closes it
(the confirm pill: Esc is Cancel, and no key ever confirms). Windows fit a
768 px high screen at 150 %: they open no taller than the work area and
scroll inside. `skynet --shots DIR` renders every window in both themes as
opaque PNGs (how the pictures above were made); nothing is started or sent.

**Onboarding.** A first run opens a short setup (`onboarding.rs` decides,
`ui.rs` draws): Welcome; what leaves your computer (the disclosure, word
for word; agreeing records its version); the model; voice (on-device Parakeet
by default; Groq, OpenAI or Gemini in the cloud, with their key; or none.
Hold Ctrl+Space to talk; the microphone and spoken replies are in
Settings > Voice); then launch at login,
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
provider (OpenRouter, OpenAI, Anthropic, Gemini, DeepSeek, Groq) and its key
row, or Skip, I'll add it in Settings, or
**No key yet? Use the Demo model**: the brain's scripted model (`fake:demo`),
no key and no network; it plans and never acts.

**Key rows.** Wherever a provider is picked (Settings > Models: the planner
and the safety checker; Settings > Voice: speech to text and the Live model;
setup's model and voice steps) a key row sits right under the picker when
that provider needs a key, and only then (`providers.rs`; a test walks every
option of every picker, and a brain test checks the table against the env
names the brain reads). With no key saved: a masked field with Show, Paste,
**Test key** and Save. Test key is one GET of the provider's models list
over WinHTTP (8 s timeout, the key in its header only); the row shows the
answer in plain words and app.log gets the provider and "accepted" or "not
accepted", never the key. Save checks the key's shape and stores it in
Credential Manager. Once saved, the field goes away: the provider, a masked
preview (a known prefix, dots and the last four characters, such as
`gsk_••••••••3XHH`; only dots under 12 characters), Saved ✓ (Tested ✓ after
a test that worked), Replace, and Remove, which asks once more inline. A
saved or removed key restarts the brain. Settings > Models also lists every
key the brain reads (Vercel AI Gateway, TypeSafe, Deepgram, DashScope, an
OpenAI-compatible server's) under All API keys. Live runs only on Gemini Live
or OpenAI Realtime, so its row says an Anthropic key can't run Live.

**Try it** on the last step saves the choices and runs one task, *Find the
most obvious button on screen and say what it does*, through the session in
dry-run (it plans on the real screen and clicks nothing), then shows the
planned command lines; when it ends, the session goes back to the mode you
picked. With no model to plan with (a provider whose key is not saved) it
explains that instead and sends nothing.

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

**Voice.** Hold Ctrl+Space anywhere to talk (the Mac's ⌃Space); let go
to send. The popover shows Listening while the keys are down, and a tap
shorter than a quarter of a second sends nothing. The microphone (WASAPI,
converted by Windows to PCM16 mono 24 kHz) is open only while the keys are
held, or while Live is on; Settings > Voice picks it, and one that is
unplugged falls back to the Windows default. With speech to text off
(Settings > Voice empty, or None in setup) Ctrl+Space does not open the
microphone: the popover says so and points to Settings > Voice
(`voice::talk_blocked`). Speak replies (off by
default) reads answers aloud with the voice Windows has (SAPI): no key,
nothing leaves the PC. Ctrl+Space, Stop and Esc silence it at once.

| Part | File | What it does |
|---|---|---|
| Push to talk | `hotkey.rs` | A low-level keyboard hook; the Space of Ctrl+Space is swallowed, other keys pass |
| Voice | `voice.rs` | The tap gate, the microphone stream into the session, the microphone picker, what is spoken and when it stops |
| Sound | `../windows/src/win/audio.rs`, `../windows/src/playout.rs` | Microphone, speaker (with a small cushion against stutter) and SAPI |

**Live.** The Live switch in the popover starts a spoken conversation:
the microphone streams to the Live model (Settings > Voice > Live model:
Gemini Live by default, OpenAI Realtime, or `fake:fixture` offline), which
watches the screen and acts through the same safety gate and modes. It
answers in its own voice when Speak replies is on. The popover shows the
last six turns (You / SkyNet): words in progress are grey and replaced as
they firm up, and a reply cut short by you talking over it ends in a dash.
Talking over SkyNet stops its voice at once (the brain's `live.activity`
with `interrupted`). Live ends with the switch, Stop, Esc twice, Quit, a
brain restart (new settings) or a lost connection, and the microphone
closes with it; a refusal (no key, voice kept on this PC) shows why and
turns the switch back off. Push to talk waits while Live is on, and turning
Live on ends a push to talk.

| Part | File | What it does |
|---|---|---|
| Live | `live.rs` | The brain's `live.state` against what was asked (its echoes never flip the switch), the switch, the transcript (partial to final, six turns of up to 400 characters) and the Live models the app starts |

The real microphone is checked by an ignored test:
`cargo test -p skynet-windows --test audio_check -- --ignored --nocapture`.

**History, Memory and per-app notes.** As on the Mac:

- *History* (popover's History button, tray menu, Settings) lists past tasks
  newest first, 25 to a page with search, and one task's actions (plain
  words, the line, ok or not). Kept only on this PC in
  `%LOCALAPPDATA%\SkyNet\history.json`: the newest 200 finished tasks plus
  this session's unfinished ones, at most 300 actions each (`history.rs`).
  *Replay in Dry-run* sends the task's request again, marked as a replay
  (the brain starts it as a model task, so it is never remembered), in a
  dry-run session with the same app scope: nothing is clicked or typed.
  Once it has run (or is stopped, or Esc is pressed twice) the session goes
  back to your own mode; asking something in the popover meanwhile goes
  back first (so does push to talk or turning Live on; a replay ends Live).
  Your mode setting is never changed. It waits while a task runs. *Copy
  log* puts the task's lines on the clipboard, one per action with its
  time as the Mac copies it (`click 712 116<TAB>0.42 s`; the time
  is the command's clocks from `clock.report`, 0.00 s when none came)
  (`panels.rs`, `session.rs`).
- *Memory* (Settings switch, on by default) keeps the tasks you start and
  the preferences you state ("remember that I use Teams") in
  `%LOCALAPPDATA%\SkyNet\memory.json`; anything that looks like a key or a
  password is dropped. Each session gets a short summary with `memory.set`;
  turning Memory off or clearing it (Settings > Memory and app notes, asks
  first) sends an empty one. Tasks the model added are never remembered
  (`memory.rs`, `journal.rs`).
- *Notes for one app*: pick a running app (named as Windows shows it, with
  its executable when that differs), then add, edit or remove its notes.
  The brain stores them (`app-notes.json`) and sends them only while
  SkyNet works in that app; the app runs `skynet-brain notes --json` for
  every change and never edits the file itself. Notes are keyed by the
  executable (`notepad`, `olk`), the name the client reports for its target
  (`notes.rs`; the app list is `skynet-windows`' `apps.rs` and
  `win/desktop.rs`).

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
`update_win.rs` is WinHTTP, CNG SHA-256, msiexec and the card. Signatures
are verified with Ed25519 (`ed25519-dalek`). `update_keys.json` has no
public key yet, so until one ships the card says this build cannot verify
updates and no update is offered.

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

**Drive mode** posts real mouse and keyboard input (SendInput, tagged so
the input monitor knows it from yours). Choosing Drive in the mode switch or
the tray's Mode menu first shows a consent dialog: SkyNet will move the
pointer, click and type; moving the mouse, a click or a key press takes over
and lets go of anything it holds; Esc twice or Stop stops everything;
confirmations still apply. Allow stores the consent's version in
`settings.json` (`drive_consent`); Settings > Safety > Allow Drive mode
takes it back, and Drive falls back to Dry-run. Without consent nothing
changes: the settings never load as Drive, the session tells the brain
`drive_consent: false` and the core refuses every drive command. Before
every command the session reads your input first, and on a takeover, Esc
twice, a failed post or Quit it lets go of every key and button the agent
holds. The headless `skynet-windows` client still refuses Drive: it has no
consent dialog.

First runs on a Windows 10 desktop: the disclosure, brain start-up, mode
switch and the confirm pill work; the full click-through is still being
checked. Drive is tested with fakes only so far; it still needs a run on a
real desktop (takeover by mouse moves while input is posted, letting go on
Quit, drags on mixed-DPI monitors). Inside one long typed line, a key, click
or scroll stops it at once; pointer moves alone stop it before the next
command.
Several monitors (negative origins, mixed scales, replugging) are tested
with fakes; `cargo test -p skynet-windows --test capture_check -- --ignored
--nocapture` checks them on a real desk.
