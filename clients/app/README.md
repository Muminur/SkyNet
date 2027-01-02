# skynet-app: SkyNet for Windows (`skynet.exe`)

The tray app. A click on the SkyNet icon opens the popover: ask field, mode
switch (Dry-run, Background, Guide, Drive), task list and Stop. Settings
holds the model, the safety checker, API keys, voice, the confirmation
countdown, Drive mode's consent, Background's monitor, launch at login
and the theme.

| Part | File | What it does |
|---|---|---|
| Brain supervisor | `supervisor.rs` | Starts `skynet-brain` on a free loopback port in a Job Object (it dies with the app), restarts it when keys or the model change and, once the disclosure is accepted, when it stopped by itself (after a wait that grows); one that hangs is stopped and started again (only the process this app started), logs to `%LOCALAPPDATA%\SkyNet\Logs\brain.log` |
| Keys | `providers.rs`, `secrets.rs` | One table of every provider the pickers offer and the key it needs (the brain's env names); Windows Credential Manager (`SkyNet/<ENV NAME>`), handed only to the brain's environment. The same variables set on the PC itself are not passed on: the app's brain uses only the keys saved in the app |
| Settings | `settings.rs` | `%APPDATA%\SkyNet\settings.json`. One that cannot be understood is kept as `settings.broken.json`, a box says so, and SkyNet starts with the defaults: the disclosure and every consent are asked again |
| One SkyNet | `instance.rs` | A second start shows the first one's popover and ends, or says so when that one does not answer; one started while the old one quits (an update) waits for it |
| Show / hide shortcut | `shortcut.rs` | Ctrl+Alt+S, or another in Settings > General: shows SkyNet from anywhere, or hides it with History and Memory |
| Changes | `changes.rs` | When a changed setting, key, mode or app reaches the running session: never before the disclosure is accepted, after the running task, or at once when it takes something away from SkyNet |
| History, Memory, notes | `history.rs`, `memory.rs`, `userfile.rs`, `journal.rs`, `notes.rs`, `panels.rs` | Past tasks and their actions, the local memory sent as `memory.set`, per-app notes through the brain |
| Session | `session.rs` | The core `Client` against the brain on its own thread; frames are captured only while a request runs, up to four a second, and an unchanged screen is not sent again (once a second as a heartbeat). It waits for the brain, and stops waiting for a request of yours (Stop included) or when the next frame is due. After a command it looks sooner (50 ms, then every 80 ms until 0.3 s after the last change, for about 0.6 s at most on a screen that goes on changing: `looks.rs` of the core), so the brain sees what it did |
| Monitors | `monitors.rs` | Which monitor is shared: the pointer's on the whole screen, the app's or the one picked in Settings in Background |
| Confirm pill | `pill.rs` | The question in full (the pill grows with it), Cancel and Allow, and "Cancels in 3 s"; running out of time means no, hovering pauses. Esc twice and Stop say no at once; Allow answers only the question on screen, and only once it has been there for half a second; a no is never taken back; and the window you worked in gets the keyboard back first |
| Disclosure | `disclosure.rs` | Shown once before anything is shared |
| Drive consent | `drive.rs` | Asked before Drive is first used; stored versioned in Settings, revocable there |
| Onboarding | `onboarding.rs`, `accounts.rs` | First-run steps: what is sent, model and key (agents signed in on this PC, the Demo), voice, launch at login, a dry run |
| Agent CLI check | `cli_trust.rs` | Decides which command-line tool a "signed in on this PC" card may start: only a native `.exe` that no one but this user, SYSTEM, Administrators or TrustedInstaller can change |
| Launch at login | `login.rs` | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`; Settings shows what Windows does, a turning off in Task Manager > Startup apps included |
| UI | `ui.rs`, `main.rs`, `icon.rs` | The Slint windows, the tray icon, placement and theme |
| Popover text | `popover.rs` | What the popover's header and task list say, decided apart from the window: Ready, or Listening while the keys are down or Live is on and SkyNet is idle; a finished Dry-run task is Planned, with what it would do listed under the newest one; the Use and Cancel buttons under Live's question |

The app drew these itself, with sample text (`skynet --shots`, version 0.4.0):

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
controls and the highlight in an open picker's list (Enter picks, Esc closes
the list), Enter is a dialog's default button and Esc closes it
(the confirm pill: Esc is Cancel, and no key ever confirms; the Drive
dialog: Esc is Not now, and Enter does not allow). Windows fit a
768 px high screen at 150 %: they open no taller than the work area and
scroll inside. `skynet --shots DIR` renders every window in both themes as
opaque PNGs (how the pictures above were made); nothing is started or sent.

**Changes while a task runs.** A session starts again only when something
it uses changed (the theme, for one, changes nothing in it), and never ends
a running task without a word (`changes.rs`). A changed model, a new key, a
more powerful mode or another Background app waits until the task ends, and
the popover says so; until then a new request, push to talk or Live is not
sent. Stop ends the task, and the change applies then, even if the brain
does not answer. What takes something away from SkyNet applies at once and
ends the task, and the popover says that too: a less powerful mode (Drive,
Background, Guide, Dry-run, in that order), Background without an app,
confirmations turned on, a key in use removed, and Live's permission taken
back while Live is on. Until the disclosure is accepted, any of these opens
setup and connects nothing.

**When something goes wrong.** Esc twice and Stop also drop what was asked
for just before and had not gone out yet, and Esc twice ends a push to talk
that is open: neither runs in the session that follows. Esc twice counts
while the brain starts or a mode changes too: what was asked before it is
dropped, what is asked after it runs (Live is turned off and has to be
turned on again). A push to talk of
which the brain did not get every piece (the connection was lost while you
spoke) is not sent at all, and the popover says "Talking was cut off, try
again.": half a sentence can mean the opposite. A typed request that could
not be sent goes back into the field. The app pings its brain every 5
seconds; after 15 seconds without any answer the connection is lost and made
again, and a brain that leaves three connections in a row unanswered is
stopped and started again. A brain that waits for its model answers pings all
the same. If the session's own thread fails, SkyNet lets go of what it holds,
says "SkyNet had a problem" and starts a fresh session with your settings and
memory; nothing asked for before that runs (`session.rs`).

**Onboarding.** A first run opens a short setup (`onboarding.rs` decides,
`ui.rs` draws) in five steps: Welcome to SkyNet (Get started); What is sent,
and to whom (the disclosure, word for word; I understand records its
version); Pick your model; Talk to it (speech to text: On this PC with
Parakeet v3, selected on a first run, or Groq, OpenAI or Gemini in the
cloud with their key, or No voice. Hold Ctrl+Space to talk; the microphone
and spoken replies are in Settings > Voice); and All set (Start SkyNet when
I sign in to Windows, Try it, and Done, which opens the popover). Back goes
to the step before; Esc or the close box asks "Leave setup?" (Keep going or
Leave), and leaving before agreeing quits with nothing shared. Finishing
stores `onboarding` (a version) in settings, so a later onboarding with new
steps runs again; Settings > Privacy > Run setup again starts it
over, and changes only what you pick in it. `skynet --shots
DIR` includes each step.

The model step shows agents already **signed in on this PC** first
(`accounts.rs`, the same rules as the brain's `accounts.py` and the Mac
app): each CLI's own status command runs once, all at once, off the UI
thread with a 5 s deadline each (`codex login status`, `claude auth status`,
`agy login --status`), with a trimmed environment (no API keys), no console
window and the home folder as working folder. A CLI is looked for only in the
usual per-user install folders and then the absolute PATH folders (never an
empty, relative or current-folder entry), and only a vetted native program is
started (`cli_trust.rs`, a port of the brain's rule for the Codex CLI): a
`.exe` whose file and every folder up to the drive root can be changed only
by this user, SYSTEM, Administrators or TrustedInstaller. A deny entry never
makes a path trusted, and a network or device path, an owner or access list
that cannot be read, or a missing (NULL) access list, which lets everyone do
anything, all refuse. A `.cmd`, `.bat` or `.ps1` is never run: an npm shim
is only read (at most 64 KiB) and mapped to the native `.exe` it starts (for
`@openai/codex`, the `codex.exe` under its `vendor` folder), which is then
checked the same way. A CLI that is not installed, or that fails the check,
is simply not found: it gets no card. Only a category is kept; SkyNet never
opens another tool's credential files. A ChatGPT sign-in in Codex offers the
ChatGPT plan (`chatgpt:`, no key); a signed-in Claude Code leads to an
Anthropic API key (other apps may not use a Claude plan); Antigravity to a
Gemini key. The Check again button repeats the look. Then the provider tabs
(OpenRouter, OpenAI, Anthropic, Gemini, DeepSeek, Groq) and the key row, or
Skip, I'll add it in Settings, or **No key yet? Use the Demo model**: the
brain's scripted model (`fake:demo`), no key and no network. The Demo only
shows a plan: outside Dry-run the brain refuses with `dry_run_only` ("The
Demo model only shows a plan. Pick a model in Settings to act."), and when a
key is saved the app words it as "You have an OpenAI key saved. Choose
OpenAI in Settings > Models." (for a service the model list does not offer,
Mistral or Vercel: "Choose Custom in Settings > Models and type
mistral:<model>."). Continue on this step needs a pasted key or
one already saved (else "Paste your ... key, or skip and add it later in
Settings.").

**Key rows.** Wherever a provider is picked (Settings > Models: the planner
and the safety checker; Settings > Voice: speech to text and the Live model;
setup's model and voice steps) a key row sits right under the picker when
that provider needs a key, and only then (`providers.rs`; a test walks every
option of every picker, and a brain test checks the table against the env
names the brain reads). With no key saved: a masked field with Show, Paste,
**Save key** and **Test key**; Save settings, and setup's Continue, save a
pasted key too. Test key is one GET of the provider's models list
over WinHTTP (8 s timeout, the key in its header only); the row shows the
answer in plain words and app.log gets the provider and "accepted" or "not
accepted", never the key. Test key and Save key both check the key's shape first
(Gemini keys start with `AIza` or the newer `AQ.`, with at least 16 more
characters; another provider's key on the wrong row is refused, except that
the OpenAI-compatible server's row also takes an OpenAI project key,
`sk-proj-`, for a gateway that passes requests on to OpenAI), and Save key
stores the key in Credential Manager. Once saved, the field goes away: the
provider, a masked preview (a known prefix, dots and the last four
characters, such as `gsk_••••••••3XHH` or `AQ.••••••••WXYZ`; only dots under
12 characters), a tick and Saved (Tested after a test of that very key that
worked), Replace, and
Remove, which asks once more inline. A saved or removed key restarts the
brain (after a running task, unless the removed key is in use). In Settings > Models, while the Demo is both the saved and the shown
planner, saving a provider's key also picks that provider's model ("Saved.
... is now the planner."); a key saved on the Voice pane changes no planner.
Settings > Models also lists every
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
next request. In Background, Settings > Safety > Background · Monitor lists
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

**Password fields.** Before a line types or presses a key in Background or
Drive, the brain asks the client where the keys would go (`focus.kind`:
password, plain or unknown; the client's rule is in `../windows/README.md`).
A password field, or a focus the client could not check, makes the brain
ask you first in the confirm pill, with confirmations off too; running out
of time means no. The app shows such a line as seven dots wherever it shows
or keeps text (the pill, the popover, setup's Try it, History and
`history.json`; `session.rs`, `masked`). A line that types or presses keys
stays masked until the client's result says it went into an ordinary
field. A Dry-run session checks no field, so there such a line is always
masked: its typed text and its character keys are stored as dots (named
keys and shortcuts such as Enter or Ctrl+S stay as written), while your own
request and the model's sentences are stored as written. A step error on a
masked line is kept as the client's fixed words only. A text is learned as a
password, and taken out of History, Memory and task titles from then on
(three characters or more, `retitle`), only when it is known to be one: the
client refused the line for a password field, or you said yes to "enters
text into a password field". A yes to "could not check" keeps the line
masked, and once the client typed it, its text (three characters or more)
is masked in this session's own records from then on and the running
task's title is told again masked (`learn_unsure`), with no other record
rewritten and nothing learned as a password. A learned text is also masked
as a command line spells it (with `\"`, `\\`, `\n`). The confirm pill masks
only known passwords, in the text that would be typed; a text typed after
"could not check" is shown there in full, so you see what you approve. If the client then finds an
ordinary field it refuses the confirmed line, the brain runs it through
the gate again as an ordinary line (the whole typed line, with the held
keys as they were before it first ran), nothing is learned, and it is
shown as written once it ran (`session.rs`, `secure_entry`). When SkyNet
cannot check the field, you approve text you cannot read, and only the
hard deny rules have run on it. Limit: the client can only ask an app what
it exposes to UI Automation (see `../windows/README.md`).

**Drawings and the companion.** The session offers the `draw` capability:
the model's boxes, circles, arrows, step badges, labels, cards, pen and
highlighter ink and answer cards are drawn on a click-through layer over
every monitor (Direct2D), never as input; one Esc clears them (`draw.event`).
The companion (the SkyNet logo with its state in words, "SkyNet" when it
is ready) rides beside the pointer and
flies to where a command acts. `skynet --overlay-demo` shows it for five
seconds. Neither is in SkyNet's own screenshots, nor in those of other
programs: screen recorders and screen sharing do not show them (Windows 10
version 2004 and later).

![Drawings on the overlay](../../assets/windows/overlay-drawings.png)

**Voice.** Hold Ctrl+Space anywhere to talk (the Mac's ⌃Space); let go
to send. The popover's header says Listening while the keys are down, or
while Live is on and SkyNet is idle; otherwise it shows the current status
(Ready when nothing is running). A tap shorter than a quarter of a second
sends nothing. The microphone (WASAPI,
converted by Windows to PCM16 mono 24 kHz) is open only while the keys are
held, or while Live is on; letting go sends what it heard up to that moment
and then the end of the request, without waiting for the device to close.
Settings > Voice picks it, and one that is
unplugged falls back to the Windows default. **Test microphone** under the
picker opens it for a few seconds and shows the level; nothing is sent. It does
not start while push to talk or Live listens, and ends when one of them does
or Settings closes (`voice::MicTest`). With speech to text off
(No voice in Settings > Voice or in setup) Ctrl+Space does not open the
microphone, and the popover says so and points to Settings > Voice
(`voice::talk_blocked`). Speak replies (off by
default) reads answers aloud with the voice Windows has (SAPI): no key,
nothing leaves the PC. Ctrl+Space, Stop and Esc silence it at once. When the
lock screen or a UAC prompt takes the keyboard while the keys are down, or
after two minutes, the recording is dropped and nothing of it is sent
(`hotkey::Hold`).

| Part | File | What it does |
|---|---|---|
| Push to talk | `hotkey.rs` | A low-level keyboard hook; the Space of Ctrl+Space is swallowed, other keys pass, and so do the keys SkyNet itself sends; going down and up wakes the UI thread, which does not wait for its 50 ms timer. Installed again every 15 s, because Windows drops a hook that once answered too late and tells nobody |
| Voice | `voice.rs` | The tap gate, the microphone stream into the session, the microphone picker, what is spoken and when it stops |
| Sound | `../windows/src/win/audio.rs`, `../windows/src/playout.rs` | Microphone, speaker (with a small cushion against stutter; open only while there is something to play, on the default device of that moment) and SAPI |

**Live.** The Live switch in the popover starts a spoken conversation:
the microphone streams to the Live model (Settings > Voice > Live model:
Gemini Live by default, OpenAI Realtime, or the offline try-out
`fake:fixture`), which watches the screen and acts through the same safety
gate and modes. Gemini Live needs a Gemini API key from Google AI Studio (a
Google AI Pro or Ultra subscription can't be signed in here); OpenAI
Realtime needs an OpenAI key. The offline try-out needs no key and no Live
provider is contacted (a cloud safety-checker model you chose still sees the
screen while it runs). It runs in Dry-run only: its fixed script of clicks
and typing never acts in your apps, so in any other mode the switch stays
off and the popover says to switch to Dry-run or choose a Live model in
Settings > Voice (`live::start`, `Start::DryRunOnly`). A Live model typed in
by hand must start with `gemini-live:`, `openai-realtime:` or `fake:`
(`gemini:` is read as `gemini-live:`, and `openai:` and `realtime:` as
`openai-realtime:`, for the key and for the company's permission), or
nothing is saved; a settings.json that names a model the app cannot run is
read with the default in its place, which is not recorded as your choice,
and the popover says so once (`Settings::load_noting`). Gemini Live and
OpenAI Realtime answer in their own voice when Speak replies is on; the
try-out has no voice. The popover shows the last six turns (You /
SkyNet): words in progress are grey and replaced as they firm up, and a
reply cut short by you talking over it ends in a dash. Talking over SkyNet
stops its voice at once (the brain's `live.activity` with `interrupted`).
Live ends with the switch, Stop, Esc twice, Quit, a brain restart (new
settings) or a lost connection, and the microphone closes with it; a
refusal (no key, a company not agreed to or not allowed) shows why and
turns the switch back off. Live also ends when the PC is locked or goes to
sleep (`../windows/src/win/lockwatch.rs`) and after ten minutes in which
nobody talked to it and nothing ran (the brain's `SKYNET_LIVE_IDLE_S`). A
microphone that goes away is replaced by the Windows default (`voice::Steady`);
with none left Live ends, and the popover says so. Push to talk waits while
Live is on, and turning Live on ends a push to talk.

*Asking first.* Live sends the microphone and the screen to a company
(Google for Gemini Live, OpenAI for OpenAI Realtime), so the first time for
each company the popover asks "Use Gemini Live for Live?" (or OpenAI
Realtime), names who receives them, and says that the planner and
safety-checker models you chose also see the screen while Live acts; with
speech to text on this PC it adds that Use also allows that company with
local push-to-talk. Nothing is streamed before **Use**; **Cancel** changes
nothing. Use stores that company's agreement (`live_agreed` in
settings.json), makes it the Live model if it was not, turns on that
company's "Allow ... with local push-to-talk" switch when speech to text
runs on this PC, restarts the brain with the new settings and turns Live
on. If the settings cannot be saved, nothing is agreed, the Live model stays
as it was, Live stays off and the popover says why (`live::use_answer`).
Live starting right after the restart that agreeing causes is tested
only in pieces, not end to end. Each company is asked about separately:
agreeing to one never counts for the other. A settings file written before
agreements existed counts a company whose Allow switch was on as agreed.

*Never by itself.* SkyNet never switches the company Live uses by itself.
With a key for only the other company it asks "Use ... for Live?" before
using that one; with no key for either it says which keys work (Settings >
Models) and stays off. While Live is on, its model never moves. With Live
off, the Live model follows the planner's company until you choose the Live
model yourself, and following agrees to nothing: turning Live on with a
company you have not agreed to asks first. After a brain restart Live comes
back only for the same agreed company (or the offline try-out); otherwise it
stays off and says "Live is off: the Live model is now Gemini Live. Turn
Live on to use it." The brain checks it too: it gets the agreed companies in
`SKYNET_LIVE_AGREED` and refuses a start for any other
(`live_needs_consent`), and refuses a company that is not allowed while
speech to text stays on this PC; the popover then says "... is off until you
agree to it: turn Live on and choose Use when SkyNet asks", or names
Settings > Voice > Allow ... with local push-to-talk.

*Withdrawing.* Settings > Voice > **Ask again before using Live** forgets
every agreement, stops Live if it is on and restarts the brain; the next
start asks again. Turning one company's Allow switch from on to off and
saving forgets that company's agreement only. (With speech to text in the
cloud, Use does not turn the Allow switch on, so the button is the way to
withdraw there.)

| Part | File | What it does |
|---|---|---|
| Live | `live.rs` | The brain's `live.state` against what was asked (its echoes never flip the switch), the switch, the ask-first question, agreements and what a restart brings back, the transcript (partial to final, six turns of up to 400 characters) and the Live models the app starts |

The real microphone is checked by an ignored test:
`cargo test -p skynet-windows --test audio_check -- --ignored --nocapture`.

**History, Memory and per-app notes.** As on the Mac:

- *History* (popover's History button, tray menu, Settings) lists past tasks
  newest first, 25 to a page with search, and one task's actions (plain
  words, the line, ok or not). Kept only on this PC in
  `%LOCALAPPDATA%\SkyNet\history.json`: the newest 200 finished tasks plus
  this session's unfinished ones, at most 300 actions each: the first 100 and
  the newest 200, with a line that says how many are missing in between
  (`history.rs`). While a task runs, a thread of its own saves it about once
  a second; the end of a task, Stop, Esc twice, a new session, closing SkyNet
  (Windows closing it too) and a crash's own message save what is left, so a
  power loss costs about the last second (`journal.rs`).
  A task whose session ended under it (a new session, a lost brain, SkyNet
  closed) is *Stopped*.
  A Dry-run task that ran to its end is *Planned*, not Done, and its
  actions read as plans ("Would click", "Would type"), because nothing was
  clicked or typed; lines that type or press keys are masked as described
  under Password fields. A planned wait is listed but not waited for.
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
- *Every save* of settings, History and Memory writes a new file beside the
  old one, puts it on the disk and then swaps it in, so a power loss leaves
  the old file or the new one, whole. A file another program holds is waited
  for, a quarter of a second (`paths.rs`).
- *A history or memory file SkyNet cannot use* is never written over
  (`userfile.rs`); only a file that is not there counts as empty (a link to
  a file that is not there does not). At start a file another program holds
  is waited for, up to 0.8 s each. If it still cannot be read (held, no
  permission), what you do is kept for this run and memory still goes to the
  planner. SkyNet tries again before every save, every five seconds and when
  it closes; once it works, the old entries go below the new ones and both
  are saved. If it never works before SkyNet closes, that run's entries are
  lost, and a password learned in that run is not masked in the old file. A
  save that fails is tried again the same way.
  A sync or restore tool may take such a file away and put it back: a new
  one takes its place only when there is something to save and the file has
  been gone for five seconds, and SkyNet goes on looking for it until then.
  A file that was simply missing at start gets no such wait: the first save
  makes a new one.
  One that comes back later, over the new file, is replaced by the next save
  without being read.
  A file that is damaged or from a newer SkyNet is renamed to
  `history.json.unreadable-<time>` (or `memory.json.unreadable-<time>`) and a
  new one is started. Five copies of each are kept: the oldest, which may be
  the only full one, and the newest four. The popover and `app.log` say when
  a file cannot be read or was set aside, and the History window says when
  earlier tasks cannot be read or new ones are not saved yet. Copies set aside
  stay as they were, except that a password SkyNet learns later is masked in
  them too (one that is held is tried again every five seconds and when
  SkyNet closes). Delete History's by hand when you do not need them. Clearing Memory
  deletes `memory.json` and its copies. What it cannot delete is named in the
  Memory window and tried again every five seconds and when SkyNet closes.
  Clearing it while the file is away is final too: one that comes back is
  replaced by the next save without being merged, on purpose, because you
  asked to forget it (with no save before SkyNet closes, the next start
  reads it).
- *Memory* (Settings switch, on by default) keeps the tasks you start and
  the preferences you state ("remember that I use Teams") in
  `%LOCALAPPDATA%\SkyNet\memory.json`; anything that looks like a key or a
  password is dropped. Each session gets a short summary with `memory.set`;
  turning Memory off or clearing it (Settings > Privacy > Memory and app
  notes, asks first) sends an empty one. Tasks the model added are never remembered
  (`memory.rs`, `journal.rs`).
- *Notes for one app*: pick a running app (named as Windows shows it, with
  its executable when that differs), then add, edit or remove its notes,
  one at a time or all of them. Each change is one step of the brain's
  (`notes --json replace`): it is made whole or not at all.
  The brain stores them (`app-notes.json`) and sends them only while
  SkyNet works in that app; the app runs `skynet-brain notes --json` for
  every change and never edits the file itself. Notes are keyed by the
  executable (`notepad`, `olk`), the name the client reports for its target
  (`notes.rs`; the app list is `skynet-windows`' `apps.rs` and
  `win/desktop.rs`).

**Updates.** Settings > General > Updates shows this version, when GitHub last
answered a check and what was found (an automatic check that failed is tried
again after an hour), with "Check now", "Install update" and a
daily check toggle (off by default). Same scheme as the Mac app and
`src/skynet/update.py`: the GitHub releases of `Muminur/SkyNet` (drafts
never, pre-releases only with `"update_prereleases": true` in
settings.json), a newer `vX.Y.Z` release whose `skynet-update.json` is
signed with Ed25519 by a key in `src/skynet/update_keys.json`, and its
`windows-x64` file, `SkyNet-Setup.exe`. A newer release without a signed
manifest is named with its link, never offered. Every request and redirect is HTTPS to a GitHub host
(WinHTTP, Windows' certificates and proxy), with only `Accept` and
`User-Agent: SkyNet-update-check`. Nothing installs on its own: "Install
update" downloads the setup into a new folder of its own in
`%LOCALAPPDATA%\SkyNet\Updates`, keeps it only if its size and SHA-256 match
the signed manifest, checks the hash again while no other program can change
the file, runs `SkyNet-Setup.exe /passive /norestart InstallSpeechModel=1` (`0`
when the setup's speech model is not installed; per user, no elevation) and
quits SkyNet and its brain so the setup can replace the files. Never while a
task runs. The setup does not start SkyNet again: open it from the Start menu
once its progress window closes (or at the next sign-in with
launch at login on). Older downloads are removed at the next start.
`update.rs` decides everything (tested with a fake GitHub, offline);
`update_win.rs` is WinHTTP, CNG SHA-256, starting the setup and the card. Signatures
are verified with Ed25519 (`ed25519-dalek`). `update_keys.json` has one
public key since 0.4.0, the first release built with it. A build without a
key (0.3.1 and older) says on the card that it cannot verify updates, asks
GitHub nothing and offers no update. No update has been installed with the
real key yet; the owner signs each release after it is published
([the update key](installer/README.md#the-update-key)).

**Closing for an installer.** When the setup (through Windows' Restart
Manager), a sign-out or a shutdown asks SkyNet to close, it does what Quit
does, brain included (`endsession.rs`), so an upgrade over a running SkyNet
can replace its files.

## Install

To use SkyNet, download `SkyNet-Setup.exe` from the
[latest release](https://github.com/Muminur/SkyNet/releases/latest) and run it
(steps: [the repository README](../../README.md#-download-for-windows)). The MSI
described next is inside it.

`SkyNet-<version>-x64.msi` installs SkyNet for the current user on Windows
10 or 11 (x64): no admin rights, no Python, nothing else to install. It
puts `skynet.exe` and `skynet-brain.exe` side by side in
`%LOCALAPPDATA%\Programs\SkyNet` and adds SkyNet to the Start menu; a newer
MSI upgrades in place. Uninstalling (Settings > Apps) removes the program,
the shortcut and the launch at login item, and keeps the settings
(`%APPDATA%\SkyNet`), the log and the API keys in Credential Manager.

`SkyNet-Setup.exe` (about 25 MB) chains that MSI with the optional
Parakeet v3 speech model (about 670 MB, downloaded and checked file by
file); it is the one Windows file a release has. `build-setup.ps1` can also
build `SkyNet-Setup-Offline.exe` (about 471 MB), which carries the model inside
(`packaging/windows/bundle.wxs`). Neither the setup programs nor the MSI are
code-signed yet, so Windows SmartScreen may warn the first time;
compare each file's SHA-256 with `SHA256SUMS.txt` from the same release.

Build it with WiX v4 or later (the MSI is not signed yet):

```
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -BrainWorkspace <a clients folder with brain\server>
```

How it is built, what stays after an uninstall and how to sign a release:
[installer/README.md](installer/README.md).

## Tests

Everything that decides something is tested with fakes on any OS, except
the Slint windows and what fills them (`ui.rs`, `panels.rs`): Windows only.

```
cargo test --manifest-path clients/Cargo.toml -p skynet-app --locked
```

`brain_pair.rs` runs this app's session against the real `skynet-brain.exe`
(with a scripted `fake:` model, a temporary home and no keys; nothing on
the PC is clicked or typed into). Its checks include masking after a No, a
timeout and a Yes, Drive opening only with the owner token, the Demo and
MCP lines acting in neither Background nor Drive, and a cloud-speech Live
start refused until agreed. The brain is `SKYNET_BRAIN_EXE`, else the
`skynet-brain.exe` in the same target folder (`target/<profile>`, above the
test programs' `deps`). It must be this workspace's build: its `--version`
says `skynet-brain` and the app's version, and the
file is newer than every source of the brain (`brain/server`, `brain/gate`,
`brain/lines`, `brain/pycompat` and `protocol`). With none, or with another
or an older build, these tests print "skipped: ..." and pass, unless
`SKYNET_REQUIRE_BRAIN=1` is set: then they fail. So build `skynet-brain` in
the same run: `cargo test -p skynet-app -p skynet-brain`.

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
holds. It reads it after the last command too, and your input is a takeover
as long as the brain says Thinking or Working, not only while a command runs;
in the first second after your request or answer, and after any click of
yours, pointer motion alone is not, so the hand can leave the mouse. After a takeover or Stop the session
refuses commands and confirmations the brain had already sent, until the
brain says Paused or Listening or you ask for something new. Pressed while
the brain is already Paused, Stop brings no new label, so there it refuses
for 3 seconds. A line planned on a frame from before the stop stays refused
after Listening or a new request too, until the brain's Paused or for 10
seconds. When you stop, ask and stop again quickly, the first stop's Paused
does not end the second one's refusal. With Live on the brain says Thinking
between two of Live's steps in Drive, so input there is a takeover too, and
what you say to Live while nothing runs counts as a request: for the first
second after it pointer motion alone is no takeover. The headless
`skynet-windows` client still refuses Drive: it has no consent dialog.

First runs on a Windows 10 desktop: the disclosure, brain start-up, mode
switch and the confirm pill work; the full click-through is still being
checked. The tests of Drive use fakes; it is not confirmed on a
real desktop yet (takeover by mouse moves while input is posted, letting go on
Quit, drags on mixed-DPI monitors). Inside one long typed line, a key, click
or scroll stops it at once; pointer moves alone stop it before the next
command.
Several monitors (negative origins, mixed scales, replugging) are tested
with fakes; `cargo test -p skynet-windows --test capture_check -- --ignored
--nocapture` checks them on a real desk.

SkyNet's author has run version 0.2.0 on a real Windows 11 desktop with models
from Anthropic, OpenAI, OpenRouter, Gemini and Groq, and tested many tasks
that it finished (2026-12-22); which features that used was not
recorded. The code that is new since 0.2.0 has not been run with real
apps, a real microphone or real providers. Before the author's own run, the 0.2.0
setup was installed, started and looked through on Windows 11 (by 2026-12-21). Every other recorded real-PC result is
from an earlier build (the installed app, on Windows 10) or from the repo's
own test window on an earlier stage of the code (Windows 11). Not confirmed
one by one on a real PC with this build: the password
question in the app's own pill (the tests answer it themselves), the Demo's
refusal outside Dry-run and the offline try-out's Dry-run-only start (unit
tests, and tests with a real brain for the refusal), Live against a real
Gemini or OpenAI account (the ask-first question's Use and Cancel buttons,
and Live starting again after the restart that agreeing causes, are tested
in pieces only), a Gemini `AQ.` key against Google, Esc twice, the Ctrl+Space
hotkey, a spoken request through a real microphone, password fields in UWP
apps, in Firefox as in the other browsers, and in a person's own pages and
apps (a page and a WPF window of the tests' own were checked on a real PC on
2027-01-02, in Edge, Chrome and Brave), the error for a brain run as administrator (unit
tests only), **Remove my data too** in the uninstaller, and the real-desktop
tests on the code of 0.4.0 as released (the code before its last fixes ran
them on a Windows 11 PC on 2027-01-02: in the first run 8 of the 41 Background
tests failed while other builds were running on the PC, in the two runs after
it all 41 passed; the Drive tests passed; one capture test failed, for the
fault that one of those fixes is for). What was and
was not checked is listed in `../../docs/windows-verification.md`.
