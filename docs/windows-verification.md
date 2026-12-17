# Windows app verification

What was checked on SkyNet's native Windows app (`clients/app`, Rust and
Slint 1.15.1, software renderer, winit backend) and how.

## UI

Every window was rendered with `skynet --shots assets/windows` (offscreen
sample content, light then dark; no brain, no session, no network, no
settings read or written) and looked at, and again with
`SLINT_SCALE_FACTOR` set to 1.0 and 1.5 (Slint's winit backend honours it;
the shots size each window in physical pixels so the override draws the
whole window). The committed PNGs are at this machine's 125 %. They are
opaque (alpha 255 everywhere, with the window's real background).

Common to all windows:

- **Theme.** Settings > General > Appearance: System (default), Light, Dark.
  Saved as `"theme"` in settings.json (unknown or missing: System; tested
  round trip). Applied at once to every window and to the title bars
  (DWM immersive dark mode); with System, a Windows theme change is picked
  up within two seconds and every window re-checks when shown.
- **Colours.** Every colour is a `Theme` token in `ui.rs` (no `rgb()`
  literal outside it). Text tokens were measured against every surface
  they sit on: ink, ink2 and ink3 are at least 4.5:1 in both themes (ink3,
  the faintest, is 5.1:1 light and 4.8:1 dark on raised); orange text uses
  `canopy-ink` (5.8:1 light, 5.5:1 dark), status text its own `*-ink` token
  (green, red, amber, blue all at least 4.5:1, chips included). The primary
  button is white on a deeper orange in light (4.7:1) and near-black on
  the bright orange in dark (7.0:1), as Windows 11 does; the off switch
  track is 3.2:1 / 3.6:1 against the surface.
- **States.** Buttons: rest, hover, pressed, disabled (45 % and no hover),
  keyboard focus ring. Fields: hover border, 2 px focus border. Switches,
  segmented controls, pickers, radio choices, list rows and sidebar items:
  hover, pressed, selected, focus ring.
- **Keyboard.** Tab reaches every control in reading order (buttons,
  switches, segmented controls, pickers and rows take focus from the
  keyboard only, so a click leaves no ring); Space or Enter activates;
  Left and Right move a segmented control, Up and Down a picker; a control
  that takes the focus inside a scrolling area is scrolled into view.
- **Small screens.** Windows open no taller than the work area of the
  primary screen (a 768 px screen at 150 % leaves about 440 logical px) and
  scroll inside with a visible, draggable scrollbar; footers with the main
  buttons stay put.

| Window | Elements | Checked | Result | Evidence |
|---|---|---|---|---|
| Popover | Logo, status dot and label, Settings (gear) button, ask field, Listening banner, mode switch (Dry-run, Background, Guide, Drive), Live switch, Live detail and transcript, mode hint, app field (Background), message banner, task cards (state chip, Stop), History, Stop | Each control traced to its handler in `main.rs` (ask, mode change with Drive consent, app change, Live, Settings, History, Stop); focus opens in the ask field; Esc hides it and hushes speech; task list scrolls with a scrollbar; contrast of chips and hints; no clipping at 1.0/1.25/1.5 (titles elide) | Pass. Fixed: gear became a focusable button with hover/pressed; message banner sized by its text; chips and transcript names use AA text tokens; list scrollbar; size fitted to the work area | `popover-light.png`, `popover-dark.png` |
| Confirm pill | Countdown ring, summary, seconds, Cancel, Now | Cancel and Now answer the pill (`pill.answer`); hover pauses; Esc is Cancel; Enter deliberately does nothing (a stray key must never confirm) | Pass. Added Esc = Cancel; themed | `confirm-pill-light.png`, `confirm-pill-dark.png` |
| Settings | Sidebar (General, Models, Voice, Safety, Privacy); Appearance segmented control; launch at login; Updates (Check now, Install and restart, daily check); planner and safety checker fields; key provider tabs, key field, Save key, Remove, key status; microphone picker, speech to text, Speak replies, Live model; confirmations, Allow Drive, countdown − / +; Private-mode monitor choices; Memory switch, Memory and app notes…, History…, Run setup again; footer status, Close, Save settings | Was 2104 px tall with no scrolling: now sections like the Mac, each in a scroller, 760 × 560 at most, Save always visible. Every callback traced (`save`, `save-key`, `delete-key`, `theme-changed`, `check-updates`, `install-update`, `update-auto-changed`, `open-memory`, `open-history`, `run-setup`, new `close`). Enter saves, Esc closes. | Pass. Fixed: Save's message showed in the keys card (now in the footer next to Save); Save key disabled while the field is empty, Enter in the key field saves it; − and + disabled at 1 s and 10 s; daily-check switch reports user flips only; speech-to-text field says when voice is off; Remove styled as destructive | `settings-light.png` (General), `settings-models-*.png`, `settings-voice-*.png`, `settings-safety-*.png`, `settings-privacy-*.png` (each `-light`/`-dark`) |
| Onboarding (5 steps) | Progress dots, hero (step 1), heading and subtitle, disclosure points (2), signed-in agents with Use / Add key, Check again, provider tabs, key field, Demo link (3), keycaps and speech-to-text choice (4), launch at login and Try it with the planned steps (5), error line, Leave setup bar (Keep going, Leave), Back, Skip, Continue / Done | Callbacks traced to `onboarding.rs` through `main.rs`; Enter is the step's primary button, Esc asks to leave (again: keep going); content scrolls; window fitted to the work area (it was a fixed 660 px) | Pass. Fixed: hero has a dusk variant and themed text in dark; Try it disabled while planning; "Selected" uses AA green and a check mark | `onboarding-1-light.png` … `onboarding-5-light.png`, `onboarding-1-dark.png` … `onboarding-5-dark.png` |
| Drive consent | Heading, points, Not now, Allow Drive | Allow stores consent (and switches mode when asked from the popover); Not now restores the Settings switch; Enter allows (the user chose Drive to get here), Esc is Not now; long heading wraps | Pass. Added keyboard and dark title bar | `drive-consent-light.png`, `drive-consent-dark.png` |
| Disclosure | Hero, heading, numbered points, Quit, I understand, continue | Themed (shown by onboarding step 2 in the running app; this standalone window is kept for the shots); Enter accepts | Pass | `disclosure-light.png`, `disclosure-dark.png` |
| History | Search field, task rows (state dot, title, when, duration), Newer / Older and page label, detail title, meta, notes, actions list (✓ / ✕), Replay in Dry-run (disabled while a task runs), Copy log, status | Callbacks traced to `panels.rs` (search, page, select, replay, copy-log); rows reachable by Tab and Enter; search focused on open; Esc closes; both lists scroll with scrollbars | Pass. Fixed: rows got pressed/focus states and a selected weight, the "when" text keeps AA on the selected tint, ✓ / ✕ use AA tokens | `history-light.png`, `history-dark.png` |
| Memory and notes | Memory explanation, remembered items, Clear memory → confirm (Cancel, Clear), per-app notes with Remove → confirm and Edit, Running apps list with Refresh, note field, Cancel, Add note / Save change, status lines | Callbacks traced to `panels.rs`; Esc steps back (confirm, edit, then closes); Enter in the note field adds or saves; Edit puts the focus in the field | Pass. Fixed: Clear memory disabled when nothing is remembered, Add note disabled while empty or working, Refresh disabled while working, "Looking for apps…" while the list loads | `memory-light.png`, `memory-dark.png` |
| Overlay drawings | Boxes, arrows, step badges, labels, answer card | Drawn by `skynet-windows` over whatever is on screen with its own fixed high-contrast card (white, dark ink), independent of the app theme; unchanged | Pass (not themed by design) | `overlay-drawings.png` |

Also fixed: push to talk with speech to text off (Settings > Voice empty,
or None in setup) no longer opens the microphone; the popover says so and
points to Settings > Voice (`voice::talk_blocked`, tested).

### Needs a look on a real screen

- Title bar colour switching live (DWM) and the two-second follow of the
  Windows theme: correct by construction, not visible in offscreen shots.
- Tab order and focus rings end to end with a keyboard, and scroll into
  view in Settings at 150 % on a 768 px screen.
- `Segoe UI Variable Text` is not on Windows 10; there the text falls back
  to the default UI font (metrics checked only at this machine's fonts).

## Features on a real PC

Checked on the installed MSI (`SkyNet-0.2.0-x64.msi`, built with
`build-msi.ps1 -Speech`: first from `main` at 1165c93, 21.4 MB, then re-checked
with every fix from this branch, 21.5 MB) on Windows 10 Home 19045,
one 1366 × 768 screen at 125 %, model `anthropic:claude-haiku-5-5`. The app
was driven like a person would: clicks and keys sent only while a SkyNet
window (or, for Esc and Ctrl+Space, Notepad) was in front, and read back from
the screen, `history.json`, `settings.json` and the brain's answers.
Screenshots are in [`assets/windows/real`](../assets/windows/real).

| Feature | How it was tested | Result | Evidence |
|---|---|---|---|
| Install, per user | `msiexec /i … /qn`: 9 files in `%LOCALAPPDATA%\Programs\SkyNet`, Start menu shortcut, HKCU keys; the installed brain starts with its speech DLLs | Pass | install log; file list |
| Uninstall | `msiexec /x`: folder, shortcut and keys gone, settings kept; another copy's launch-at-login value left alone (fixed during this check) | Pass | 9641a0a |
| Reinstall a rebuilt MSI | A second build of the same version installed beside the first (two entries). Fixed with AllowSameVersionUpgrades (1cfed3d); a rebuilt MSI now replaces the installed one: one product, new files | Pass (after fix) | — |
| Tray icon | Left click shows and hides the popover; right click opens Open, Settings, Mode, History, Quit | Pass | — |
| First-run setup | All five steps by keyboard: welcome, what is sent, model (found the saved Anthropic key), voice (Parakeet), launch at login; Done opens the popover; the Run value points at the installed exe | Pass | `setup-welcome.png`, `setup-model.png` |
| Setup's Try it | A real dry run with Claude on this screen: planned `say` + `done` in about 2 s, nothing clicked | Pass | `setup-try-it.png` |
| Window sizes at 125 % | Setup opened 872 px tall on a 768 px screen (Next hidden) and the popover reached under the taskbar | Fixed (33b619b), re-checked | `setup-welcome.png` |
| Popover task, Dry-run | "Open the Start menu and find Notepad": `press win`, `type "notepad"`, `wait 800`, `done` in 2.2 s, nothing typed | Pass | `popover-tasks.png` |
| Background in one app | Notepad picked; "type Hello from SkyNet": `click`, `type`, `done` in 3.5 s; the text landed in Notepad, the pointer did not move, Windows' yellow capture border only around Notepad | Pass | `background-notepad.png` |
| Background guard | With Notepad mostly off screen and under the popover, the click was refused (`off_target_window`) and the task stopped | Pass | history |
| Confirm pill | "Delete all the text … and save …": the pill asked before the first action and counted down 3 s; waiting it out meant no, the task stopped, no file written. After the fix it reads in plain words ("Click in Notepad — the safety …"; long reasons are shortened) | Pass | `confirm-pill.png` |
| Stop | Stop in the popover during a 20-step task: stopped in 0.6 s | Pass | history |
| Esc twice | Esc, Esc (Notepad in front) during a 20-step task: stopped in 0.65 s; the next request ran normally | Pass | history |
| Guide | First run: 6 turns, nothing drawn (the Rust brain refused drawings and `point_at`). After porting drawings (brain-drawings): "In Notepad, circle the Format menu and draw an arrow to it" drew a circle exactly on Format, a labelled arrow and an answer card on the overlay in about 3 s | Pass (after fix) | `guide-drawing.png` |
| Drive | The consent dialog opens from the mode switch; Not now keeps Dry-run. Allowing Drive is the owner's own decision, so Drive itself was not run here | Consent: pass. Drive: owner to try | `drive-consent.png` |
| Push to talk (Ctrl+Space) | Held over Notepad: the hook swallowed the Space (Notepad unchanged) and the audio reached the brain. First run: the app then went Offline for good. After the fix (reconnect, unreadable messages skipped) it answered "No speech heard" and stayed connected. The microphone did not pick up audio played from the speakers, so a spoken request through the microphone needs a person | Pass (after fix); real voice: owner to try | — |
| On-device speech (Parakeet) | The installed brain transcribed a spoken request ("Open the start menu and search for notepad.") correctly: 0.87 s once warm. The first request after start took 27.7 s with no preload and 8.5 s with preload alone; with the preload also running one second of silence through the model, the first request took 1.17 s | Pass | brain answers |
| Speech model download | Settings > Voice has a picker, a status line and Download (≈ 670 MB). The first try failed with HTTP 404: the model repository's history had been rewritten upstream, so the pinned commit was gone. Re-pinned to the commit holding exactly the pinned files and SHA-256s (0cd69d3); the download then showed progress and finished in about 100 s: "Parakeet v3 is on this computer." | Pass (after fix) | `settings-voice.png` |
| Spoken replies | Turned on, "say: SkyNet is ready" ran with SAPI voices present (David, Zira); sound not observable remotely | Pass (no error) | history |
| Live | With the offline `fake:fixture` model: Live on shows "Listening and watching", off again cleanly. No Gemini or OpenAI key on this PC, so real Live was not run | Pass (fake) | `live-on.png` |
| History | List, search ("count"), detail with plain-words steps, Copy log (Mac format, tab and seconds), Replay in Dry-run (a new dry-run task) | Pass | `history.png`, `history-detail.png` |
| Memory and app notes | Remembered tasks listed; running apps listed (Claude, FxSound, Notepad); a note added for Notepad and removed again, checked with `skynet-brain notes --json list` | Pass | `memory-notes-dark.png` |
| Theme | Dark applied at once to every open window, title bars included; back to System turns everything light again, title bars too (fixed) | Pass | `settings-dark.png` |
| Updates | Check now: "This build has no update key, so it cannot verify updates" (no public key shipped yet) | Pass (as designed) | `settings-updates.png` |
| Tray after some actions | Looked dead after several restarts. Cause: the test killed SkyNet repeatedly, leaving ghost icons in the ^ overflow (8 of them), and Windows had moved the live icon into the overflow, where the test's simulated clicks are ignored. A real click on the live icon always toggles the popover; every show and hide is now logged in `%LOCALAPPDATA%\SkyNet\Logs\app.log` | Pass | app.log |
| Multi-monitor | One monitor on this PC | Not testable here | — |
