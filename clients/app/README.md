# skynet-app: SkyNet for Windows (`skynet.exe`)

The tray app. A click on the SkyNet icon opens the popover: ask field, mode
switch (Dry-run, Background, Guide, Drive), task list and Stop. Settings
holds the model, the safety checker, API keys, voice, the confirmation
countdown, Drive mode's consent and launch at login.

| Part | File | What it does |
|---|---|---|
| Brain supervisor | `supervisor.rs` | Starts `skynet-brain` on a free loopback port in a Job Object (it dies with the app), restarts it when keys or the model change, logs to `%LOCALAPPDATA%\SkyNet\Logs\brain.log` |
| Keys | `secrets.rs` | Windows Credential Manager (`SkyNet/<ENV NAME>`), handed only to the brain's environment |
| Settings | `settings.rs` | `%APPDATA%\SkyNet\settings.json` |
| Session | `session.rs` | The core `Client` against the brain on its own thread; frames are captured only while a request runs |
| Confirm pill | `pill.rs` | Countdown with Cancel and Now; running out of time means no, hovering pauses |
| Disclosure | `disclosure.rs` | Shown once before anything is shared |
| Drive consent | `drive.rs` | Asked before Drive is first used; stored versioned in Settings, revocable there |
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

**Voice.** Hold Ctrl+Space anywhere to talk (the Mac's ⌃Space); let go
to send. The popover shows Listening while the keys are down, and a tap
shorter than a quarter of a second sends nothing. The microphone (WASAPI,
converted by Windows to PCM16 mono 24 kHz) is open only while the keys are
held, or while Live is on; Settings > Voice picks it, and one that is
unplugged falls back to the Windows default. Speak replies (off by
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
