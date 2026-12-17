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
| History, Memory, notes | `history.rs`, `memory.rs`, `journal.rs`, `notes.rs`, `panels.rs` | Past tasks and their actions, the local memory sent as `memory.set`, per-app notes through the brain |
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
  back first. Your mode setting is never changed. It waits while a task
  runs. *Copy log* puts the task's lines on the clipboard, one per action
  with its time as the Mac copies it (`click 712 116<TAB>0.42 s`; the time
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

Everything that decides something is tested with fakes on any OS:

```
cargo test --manifest-path clients/Cargo.toml -p skynet-app --locked
```

Drive mode stays off until its consent flow (Phase 4). First runs on a
Windows 10 desktop: the disclosure, brain start-up, mode switch and the
confirm pill work; the full click-through is still being checked.
