# SkyNet clients for Windows and Linux

Rust workspace: `core` (shared, OS-neutral), `windows`, `linux`. The macOS
client is the Swift package in `app/` (moving to `clients/macos/`). Layout,
technology choice and first tasks: `MONOREPO.md`.

```
make test-clients       # every Rust test, plus end-to-end runs against the real brain with the fake model
make test-windows       # Windows crate only
make check-windows      # type-check the real Windows backends from any OS (needs the msvc target in rustup)
make test-linux         # Linux crate only
make check-linux        # type-check the Linux backends for x86_64 Linux from any OS (rustup target)
make lint-linux         # Linux only: clippy, with Wayland capture (libpipewire-0.3-dev and clang)
make e2e-linux          # Linux only: real backends against Xvfb, at-spi2-core and GTK windows
make e2e-wayland        # Linux only: the shared screen of a headless Mutter, with the desktop portal and PipeWire
make appimage-linux     # Linux x86_64 only: AppImage with the bundled brain (publishes nothing)
make build-clients      # release binaries
```

The Windows client's real backends, its fixture app, end-to-end test and MSI
packaging: `windows/README.md`.

Almost every test runs on any OS (the app's windows, `app/src/ui.rs` and
`panels.rs`, are built and tested on Windows only): the OS seams
(`core/src/backend.rs`: capture, accessibility, input, process identity) have
fakes (`core/src/fakes.rs`) that never capture the real screen or touch the real pointer or keyboard. The
end-to-end tests start the brain with the scripted fake model
(`scripts/fake_brain.py`, loopback only, no key) when `SKYNET_PYTHON` points
at a Python with the brain installed; `make test-clients` sets it. Without
it they print "skipped: ..." and pass, unless `SKYNET_REQUIRE_E2E=1` is set
(the Windows CI job sets it): then they fail.

Try a client against a local brain, with the fakes:

```
cargo run --manifest-path clients/Cargo.toml -p skynet-linux -- --fake --text "show me a dry run"
```

Modes: dry-run (the default), background, guide (explain, point and draw;
the client refuses every acting command itself) and drive (needs the app's
consent flow, so the headless binaries refuse it).

## Linux client

A release has it as `SkyNet-linux-x86_64.AppImage`, a preview: built and checked
on GitHub's machines, not yet run on a real Linux desktop. The AppImage starts
its own brain on 127.0.0.1:8765 unless one already runs there, and takes the
flags below. The model and the keys come from environment variables
(`SKYNET_PROVIDER`, `SKYNET_DECIDER`, `OPENROUTER_API_KEY`, ...). How to get it:
[the repository README](../README.md#-download-for-linux-preview).

```
skynet-linux [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME|pid:N] [--seconds N]
```

| Part | X11 | Wayland |
|---|---|---|
| Full screen (default) | root window, RandR monitors | ScreenCast portal, monitor source, PipeWire (`pipewire` feature) |
| Private mode (fail closed) | the target's own window pixmaps (Composite) on a black frame; windows whose `_NET_WM_PID` the X server confirms (XRes 1.2; without it the window's own word is taken, and a note says so) plus /proc start time; a window shows only after Damage reports the app redrew all of it since its pixmap was made (first redirect, map, resize) | ScreenCast portal, window source (the compositor streams that one window) |
| Accessibility (Private mode only) | AT-SPI over zbus, only connections whose pid (and start time) is the target, checked again for every bus name met while walking; password text never read; one read takes about 2 s at most (an app that hangs costs one more call timeout, 1.5 s), and what was not read by then is marked `truncated`; full-screen runs never touch AT-SPI | same |
| Background mode | AT-SPI Action (a press-like action only, never "action 0"), EditableText (the text is read back, and an error says when the field did not take all of it; Chromium and Electron apps have no EditableText, so nothing can be typed into them this way), Component.GrabFocus; pointer and keyboard untouched; coordinate input refused | same |
| Drive mode | XTest (refused while the user holds a modifier) | RemoteDesktop portal |
| Esc twice | XInput2 raw events; XTest input is tagged as the agent's | GlobalShortcuts portal stop shortcut (default Super+Esc), stops everything at once; counts only when the compositor reports the keys it bound; the portal closing its session or restarting is a stop too |

In Drive a `scroll` line's pixels become wheel lines, 40 pixels each, and
three lines are one wheel click: at least one for an amount that is not zero,
and at most 100 on each axis for one command.

Background mode needs a working stop monitor: without one (no XInput2, or a
stop shortcut the compositor did not bind) only dry-run and guide run.
Portal calls time out (10 s for a call, 120 s for a dialog answer, 10 s for the
first picture of the shared screen).

A step the brain asks about (sending, deleting, paying) becomes a question in
the terminal (`linux/src/ask.rs`). Only `yes` or `y` with Enter, typed after the
question appeared and within 30 s, lets it run. Any other line, keys typed
ahead, the end of input, Esc twice, the end of the time and a terminal that
fails are a no. Nothing is asked, and the step is refused, unless standard
input and the error output are the same terminal and the client is in its
foreground. The step's words come from the model and the app: they stand on
lines that begin with `  | `, characters that move the cursor or cannot be seen
become `?`, and more than 600 characters are cut, with a note. The text of a
`type #N` is shown, since it is often the danger itself. It is not when the
field's name or the brain's reason speaks of a password, a code, a card, a key
or another credential: then the question says so, with the length of the text
and whether a line break is in it. (The Rust brain sends dots instead of the
text; the Python brain in the AppImage sends the text.)

A step that Background mode on Linux cannot run anyway (a click at a position,
`press` with keys, `type` without an element, `open`, anything that takes the
focus) is refused at once, with the reason and without a question. After two
questions in a row without an answer every further one is refused, too. A
waiting question does not use up `--seconds`. The run's own output
(`say:` lines and results) is cleaned the same way and broken at the terminal's
width, on a terminal and wherever a question can be put, for a pipe may end in
the same terminal. Only a run that cannot ask gives a pipe the text as it is.

A run lasts until the task ends; `--seconds N` limits it. At the start the
client says how to stop it: Ctrl+C in the terminal, Esc twice on X11, the stop
shortcut on Wayland (the last two only when they work). `--mode background`
needs `--private`. Results and `say:` lines are printed as they come; written to
the terminal itself, never between a question and its answer (behind a pipe such
as `| tee log` the other program decides when they show). The exit status, shared
with `skynet-windows`, tells how a run ended; the reason of a failure is on stderr:

| Status | The run |
|---|---|
| 0 | the task is done, or there was no `--text` (a connection check). Also when the model ended with a question to you: its last `say:` line has it, and the answer is a new request |
| 1 | failed: no brain, no picture of the screen, a lost connection, the app was closed, or the brain did not take the request (a missing key) |
| 2 | bad arguments |
| 3 | you stopped it with Esc twice or the stop shortcut (on Windows also with Ctrl+C) |
| 4 | the task stopped at a step that got no yes |
| 5 | the brain stopped the task for another reason |
| 6 | `--seconds` ran out |
| 7 | the brain hangs: it takes nothing more, or answered no ping for 10 minutes (a slow model is no reason: the brain answers while it waits) |
| 8 | nobody reads the output any more (`\| head -1`): the run stopped, as with 3 |

On Linux Ctrl+C ends the program by its signal, which a shell reports as 130.
Tasks that the model adds for itself do not end the run, only the one you asked for.

While a task runs the client looks at the screen every 250 ms and right after
each command: 50 ms after it, then every 80 ms until 290 ms after the last change,
for about 0.6 s at most (`core/src/looks.rs`). An unchanged picture is sent again only
once a second, and frames are at most 1920 pixels wide. A capture that fails is skipped and tried
again; the run ends when at least 5 in a row failed over at least 5 s, or at
once when the screen is no longer shared (Wayland). When the app of `--private`
exits, the brain has 10 s to end the task (it may have been to close the app);
a minimized app is waited for. A window that names another process as its own (an app
shown over `ssh -X`, or one in a sandbox with its own pids, such as some
Flatpak apps) cannot be used with `--private` on X11.

`--private NAME` matches /proc comm, the executable name, X11 WM_CLASS or the
AT-SPI application name; two running instances are refused (use `pid:N`).
The client sends `platform: "linux"` in session.create (the core derives it
from the client name).

What has run where:

- macOS: every pure part (pixels and JPEG, window ownership, paint tracking,
  the AT-SPI walk over a scripted bus, key maps, XInput2 mapping, portal
  parsing, the end of a portal session and of a shared picture, target
  resolution, the stop-monitor rule) is unit-tested;
  `make check-linux` type-checks and clippy-checks all Linux code except the
  `pipewire` module.
- Real Linux (Ubuntu 24.04, Xvfb, throwaway machine): `scripts/e2e.sh`
  passes; the AppImage script has run there (see the PR). Two parts of the
  portal code run there against a stand-in portal: the stop shortcut
  (`linux/tests/portal_e2e.rs`) and asking to share a screen, with a refusal,
  a wrong pick and the end of the sharing (`linux/tests/screencast_bus_e2e.rs`).
- Wayland (Ubuntu 24.04 on GitHub's machine): `scripts/e2e-wayland.sh` shares
  the virtual screen of a headless Mutter (GNOME's compositor) through the
  real xdg-desktop-portal and PipeWire, does a dry run against the brain, and
  checks that the run ends when the portal goes away
  (`linux/tests/wayland_e2e.rs`). Only the dialog is a stand-in, which always
  says yes (`linux/fixtures/portal_backend.py`). Not run at all: GNOME's own
  dialog, KDE, wlroots desktops, Private mode on Wayland, a stop shortcut
  bound by a real desktop, and Drive's RemoteDesktop input.
- The terminal question: the Linux CI job runs it on a pseudo-terminal, with the
  real binary and a stand-in brain (`linux/tests/ask_tty.rs`); its words are
  unit-tested on any OS. Nobody has answered one by hand in a desktop's
  terminal yet.
- Wayland Private mode: the portal does not say which process owns the
  window the user picked, so the binding is the user's pick in the dialog.

The AppImage script remaps build paths in the binary (`--remap-path-prefix`),
drops pip's `direct_url.json`, and fails if the home or repo path appears in
the client, the brain or its metadata.

Dependencies are pinned exactly in `Cargo.toml` and fixed with checksums in
`Cargo.lock`; build with `--locked`. Add one only pinned, with a reason.
Linux: `x11rb` 0.13.2, `zbus` 6.10.0 (pure Rust), `jpeg-encoder` 0.6.1 (pure
Rust, all OSes), `rustix` 1.1.6 (terminal calls), `pipewire` 0.9.2 (optional,
needs libpipewire-0.3 and clang).
