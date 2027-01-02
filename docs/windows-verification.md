# Windows app verification

What was checked on SkyNet's native Windows app (`clients/app`, Rust and
Slint 1.15.1, software renderer, winit backend) and how. SkyNet's author has
run version 0.2.0 on a real Windows 11 desktop with models from Anthropic,
OpenAI, OpenRouter, Gemini and Groq, and tested many tasks that it finished
(next section). That use was not recorded feature by feature, so the
tables below do not count it. Most rows were run on
earlier builds of this branch (the installed app, on Windows 10) and say so.
The two sections dated 2026-12-19 say what was run on the repo's own test
window that day (Windows 11, an earlier stage of the code), and what the
real-desktop tests of the final code did when they were started again (every
start stopped at a locked desktop, so none of those starts ran them), and the
last section lists what has not been confirmed on a real PC. "The final
code" there means the code of 2026-12-20. It has changed since. The real-desktop
tests of the later code ran on a real Windows 11 PC on 2027-01-02 (the two
sections after the next one).
GitHub's machine runs them for every pull request (next section). The steps for
a person are in [`owner-checks.md`](owner-checks.md).

## The real-desktop tests on GitHub's machine

The check "Rust on Windows" of every pull request runs on a Windows Server 2022
machine with a real, unlocked desktop and one monitor. The gated tests run there
for real, one that would skip fails, and a red check stops the merge. In the run of
2026-12-29 on commit 2ab21d9 all of these passed:

| Tests | Passed | What they use |
|---|---|---|
| `e2e_background.rs` | 39 | the project's own test window, once with the real `skynet-brain.exe` |
| `e2e_windows.rs` (with Drive's drag, scroll and held keys, and Esc twice through the hooks) | 6 | the test window |
| `capture_windows.rs` | 8 | the test window and real captures of the screen |
| `brain_platform.rs` | 1 | the Python brain |

Since pull request 87 `e2e_background` also checks a password field in a page of
its own in Microsoft Edge and in a WPF window of its own (`tests/real_apps`),
and since pull request 100 in Google Chrome and, in part, in Mozilla Firefox
(next section). That machine has no Brave: Brave's test says so there and does
not run, which `scripts/ci/rust_skips.py` lists with the reason.

What this does not show: Windows 10 or 11, display scaling, several monitors, a
person's apps, accounts, microphone and hand on the mouse.

## Password fields in real browsers and a WPF window (2027-01-02)

The tests in `clients/windows/tests/real_apps` start each browser with a new,
empty profile folder and without network, and show it a page of their own with
a made-up password. They check that the password is in no element, message to
the brain, frame data, log or error; that keys into the field are refused
without a yes, in front and behind another window; that the client state tells
the field by its role only; and that `type #N` is refused once a shown
password is masked again. Where each ran:

| App | GitHub's Windows Server 2022 machine | A real Windows 11 PC (Pro, build 26300) on 2027-01-02 |
|---|---|---|
| Microsoft Edge | passed, for every pull request since 87 (Edge 159.0.4402.55 on 2027-01-02) | passed, with Edge 159.0.4402.78 |
| Google Chrome | passed, since pull request 100 (Chrome 159.0.8154.59 on 2027-01-02) | passed, with Chrome 159.0.8154.113 |
| Brave | never: that machine has no Brave | passed, with Brave 159.1.101.68 |
| The test's own WPF window | passed, for every pull request since 87 | passed |
| Mozilla Firefox | not this test: only the Firefox test below (Firefox 162.0) | **not passed** with Firefox 127.0: see below |

The run on GitHub's machine is the check "Rust on Windows" of pull request
100 on 2027-01-02: `e2e_background` passed 44 of 44 there, the Brave test among
them without having run.

On the real PC the tests were run from the code of pull request 100, one
after the other, each browser in a window of its own, on a desktop that was
left to the tests. The four that passed did so four times that day, and never failed: at
about 11:20 (before the two fixes below), at about 11:38 and 11:51 (with
them), and from 14:26 to 14:28 at commit f8545fb (what came after it in the
pull request changed nothing these tests run: this page, one line of a Python
test, and the Linux client's D-Bus crate from `main`); the Brave test also
once more, at 11:17.

The whole of `e2e_background` also ran on that PC three times at commit
0501992, before this change. In the first run 8 of its 41 tests failed while
other builds were running on the PC; in the two runs after it, with the PC
quiet, all 41 passed, the Edge and the WPF test among them. Which of the eight
are sensitive to load was not looked into. `e2e_windows` (Drive) passed 6 of 6
there at the same commit, in two runs.

**Firefox is not checked as the others are.** What was seen with Firefox
127.0 on that PC, with the same page:

- Firefox told UI Automation that its page had the keyboard focus while the
  page's password input had it, in front and behind another window. SkyNet
  took the page for an ordinary place to press keys: Background typed one key
  into the password input without a yes, and Drive's check answered "plain"
  too (the test sends no Drive keys). This is fixed in the same pull request:
  in a Firefox window that holds a password field, a focus on the page is
  "unknown", so the line is refused and the person is asked. Why Firefox said
  so was not found out. SkyNet still
  cannot name the field there, so the test of the other browsers stops for
  Firefox where it expects "password" (`Firefox, Background: left: Unknown,
  right: Password`). That test is therefore not in the repository for
  Firefox.
- Firefox reported the texts of the page as edit controls named by their
  text. A copy of the password in a text nobody could see was listed by that
  name. Also fixed: in a Firefox window a field nobody can see beside a
  password field loses its name, as a text does in every app.
- Wholly covered by another window, Firefox gave nothing of its page a place
  on the screen. SkyNet then read no field of the page.
- A Background click at the place of the password input loaded another page,
  twice out of two tries. This was not looked into.

What does hold in Firefox is checked by a test of its own,
`a_password_input_in_firefox_is_never_read_and_no_key_is_typed_without_a_yes`:
the password is in nothing SkyNet reads or sends, no line types without a
yes, in front and behind another window, and a line with a yes does type into
the field. It failed before the two fixes (at 11:35). With them, and in the
form it has now, it passed on that PC with Firefox 127.0 three times out of
three (at about 11:47, 11:52 and 14:28, the last at commit f8545fb); an
earlier form of it still waited for the user name of a covered Firefox, which
SkyNet does not read, and failed there three times. It passed on GitHub's machine
with Firefox 162.0. There too SkyNet's check answered "unknown" with the
password input focused and Firefox in front, in Background and in Drive, so
the test of the other browsers would stop at the same place; it was not run
there. Not checked in Firefox: what the client state tells of the focus
beyond "nothing", typing by number, "show password", and a click on the
field.

**Changed after those runs**, in the pull request that brought both fixes of
that day together for 0.4.0. These changes have run in the unit tests and on
GitHub's machine only, not yet on a real PC:

- While Drive types, a focus that was unknown at the start and still is gets
  the password check again, at most every 250 ms. An answer that is not "no
  password field" stops the text, after one more try when there was no answer.
  Before, a login dialog that opened in Firefox during a long text could have
  got the rest of it. This case was found by reading the code; it was not seen.
- A focus that Firefox puts on a part of the page that takes no keys itself (a
  group, a list, a table, a row, a cell, a text) is "unknown" too beside a
  password field.
  This was not seen either.
- Firefox's engine, Gecko, is known by the window class `Mozilla*` (also of a
  window inside another program's) or by the
  framework `Gecko` that its elements name, in Background, in Drive and for
  the names in the element list. Before, Background and the list went by the
  class alone in most cases.
- A framework or class that cannot be read is never taken for "not Firefox":
  the focus is unknown then, and the name of a hidden field is left out.
- The browser tests also print the control type of the hidden text and of what
  has the focus. On GitHub's machine Firefox 162.0 named only its page (control
  type 50030, a document) while the password input had the focus, as 127.0 did,
  and reported the hidden text as a text (50020), not as an edit control. So
  the Firefox test there would not notice if the fix for the hidden name were
  lost. A unit test does: it reads a real window of class `MozillaWindowClass`
  with a hidden edit control named by a made-up secret.

No test on a real window covers three of these cases: the repeated check while
Drive types, a see-through window that loses its capture (next section), and
the framework `Gecko` under a window class other than `Mozilla*`. Unit tests
with stand-ins for the answers of Windows do.

Limits that stand:

- Other programs with Gecko (Thunderbird, Tor Browser, LibreWolf, Waterfox)
  should get the same rules by their window class or framework. None of them
  was checked, nor a Firefox with a window class of its own.
- A password field in a frame (`iframe`) or in a shadow tree was not checked
  in any browser. In Drive and in Background, a frame that the browser, any of
  them, has not built for UI Automation yet counts as "no password field".
- If Firefox names a button, a link or a field while a password field has the
  focus, SkyNet takes its word for it. That was not seen.
- After a yes to typing a text where Firefox names only the page, Drive goes on
  when the page moves the focus to another field during that text: the rest
  would appear there. Where the password field is named, the text stops.
- A hidden copy of a password in a button, a link, a list row or a table cell
  is listed by its text, in every app and browser, when its place is inside
  the window. Their names stay because the safety check judges a press by
  the name: without it, a "Delete" would be pressed unasked.

Not checked anywhere: Microsoft Store (UWP) apps, a browser with a person's
own profile, extensions or password manager, real sites, other versions of
these browsers, other people's apps.

## See-through windows in a Private frame, on Windows 11 (2027-01-02)

`clients/scripts/desktop-checks.ps1` ran on a Windows 11 Pro PC (build 26300,
one monitor of 1920 x 1080, display scaling 100 %, an unlocked desktop), on
commit 0501992. Of the 8 tests `capture_windows.rs` had then, 7 passed and
`a_window_that_never_painted_covers_nothing_and_holds_nothing_up` failed, the
same way in two runs. On GitHub's Windows Server 2022 machine it passes.

The test's second window is see-through (`WS_EX_LAYERED`), has an owner and
never said how it looks, so the screen shows what is below it. A probe on the
same PC read what Windows.Graphics.Capture sent for it, the screen (with
`GetPixel` and with a capture of the monitor, which agreed) and SkyNet's
Private frame. The Windows Server 2022 column is from the logs of two CI
runs: of 2026-12-30 on commit c92ffe6, before the change, and of 2027-01-02 on
commit 2fe644d, with it. Pixels are blue, green, red, and alpha where there
are four numbers.

| | Windows Server 2022 (the CI job) | Windows 11 build 26300 (that PC) |
|---|---|---|
| A capture of that window | refused at once (`window item: The parameter is incorrect. (0x80070057)`), and it cannot be printed either (`print: it is see-through`) | taken; its first picture came 5 to 38 ms after the capture started |
| What is in the picture | there is none | nothing: 39,856 of its 40,000 pixels were `[0, 0, 0, 0]`, and the other 144 were the mouse pointer, which Windows draws into it |
| The screen, where that window lies over the main window | `[255, 255, 255]`: the main window (read by the changed test) | `[255, 255, 255]`: the main window; nothing of the second one |
| SkyNet's Private frame there, before the change | the main window; the second one is left out, and the log says so once | `[0, 0, 0]`: a black block over the corner of the main window that is not on the screen, and no note |
| The first look at the app | 75 to 79 ms | 57 to 118 ms |

So the frame was wrong on Windows 11. SkyNet copied the colours of each
window's picture and dropped its alpha, which says how much of the window is
there. No look was held up on either Windows.

It was wrong in the same way for a see-through window that has drawn
something. A window of the test itself gives Windows its picture with
`UpdateLayeredWindow`, in three bands (nothing, green that lets half through,
solid green), over a magenta window. It draws in three ways. On that PC:

| Way of drawing, and band | The screen | SkyNet's frame before the change | SkyNet's frame now |
|---|---|---|---|
| By the alpha of each pixel: nothing | `[255, 0, 255]` | `[0, 0, 0]` | `[255, 0, 255]` |
| By the alpha of each pixel: half see-through green | `[127, 128, 127]` | `[0, 128, 0]` | `[127, 128, 127]` |
| By the alpha of each pixel: solid green | `[0, 255, 0]` | `[0, 255, 0]` | `[0, 255, 0]` |
| All solid, whatever the alpha says (`ULW_OPAQUE`) | `[0, 0, 0]`, `[0, 128, 0]`, `[0, 255, 0]` | not run | what the screen shows |
| Black cut out (`ULW_COLORKEY`) | `[255, 0, 255]`, `[0, 128, 0]`, `[0, 255, 0]` | not run | what the screen shows |

On Windows Server 2022 the screen showed the same colours in each of the
three ways, and Windows took no capture of that window at all (the same
`0x80070057`; it has no owner and is no tool window). SkyNet leaves it out
there and says so, as before this change: the frame has the magenta window
whole, and what the see-through window has drawn is missing from it.

What changed: the picture of a see-through window with an alpha of its own is
laid over the app's windows below it as Windows lays it over them on the
screen (the colours in such a picture are already multiplied by the alpha).
That is a window with `WS_EX_LAYERED` and without `SetLayeredWindowAttributes`:
it gives Windows its picture with `UpdateLayeredWindow`, or it has not drawn
yet. Where the app has no other window below it, the frame stays black. A
window that is not see-through, one that had to be printed, and a see-through
one that Windows itself fades or cuts a colour out of
(`SetLayeredWindowAttributes`) are painted solid as before: what the alpha of
that last kind's picture says was not looked into.

A window that never painted says how it looks a moment before Windows sends
its next picture. SkyNet asks once for each picture how it is to be painted,
so that the picture with nothing in it does not turn into a black block for
that moment.

Each of the two tests asks Windows itself, with a capture of its own, whether
this Windows has a picture of such a window, and then checks what that Windows
really does.

`a_window_that_never_painted_covers_nothing_and_holds_nothing_up`:

| Check | Windows has no picture of it (Windows Server 2022) | Windows has a picture of it (Windows 11 build 26300) |
|---|---|---|
| The log after the first look | "gives no picture and is left out", once | no note |
| The first look | under 3.5 s | under 2 s, the time SkyNet waits for a first picture |
| The screen before SkyNet looks (a capture of the monitor; the test window is topmost) | the main window, at a point in it and at a point under the second window | the same |
| SkyNet's frame | the main window at both points, black where the second window is alone, nothing unknown | the same |
| Eight more looks | each under 400 ms, no further note | the same |
| While the window has not painted (1,000 to 1,750 looks, one every 4 to 7 ms) | the main window is whole in every frame | the same |
| After the window painted | it is in the frame, over the main window too, and on the screen; the log says "is captured now", once | it is in the frame and on the screen in the same way; still no note |

`a_see_through_window_shows_the_window_below_it_as_the_screen_does` (new), for
each of the three ways of drawing:

| Check | Windows has no picture of it (Windows Server 2022) | Windows has a picture of it (Windows 11 build 26300) |
|---|---|---|
| The screen before SkyNet looks | the colours of the table above in the three bands | the same |
| The log | "gives no picture and is left out", once | no note |
| SkyNet's frame where it lies over the magenta window | magenta in all three bands: the window below is whole, which is not what the screen shows | what the screen shows in each band, to two steps of a colour |
| SkyNet's frame where it is alone | black | its own colours on black |

The points are chosen away from the mouse pointer, which Windows draws into
its pictures.

What ran on the Windows 11 PC on 2027-01-02, local time, with
`SKYNET_WINDOWS_E2E=1`, `SKYNET_REQUIRE_E2E=1` and `--test-threads=1`:

- 11:22 to 12:15, while the change was made. Each test was seen to fail
  before the code it checks was there. The first: `[0, 0, 0]` in the frame
  where the screen showed `[255, 255, 255]`, and later, in three runs of
  three, the same at the look after the window painted. The second: the frame
  "before the change" of the table above. The whole file ran eight times on
  three stages of the code. In the first three runs all 8 tests of that stage
  passed. In the other five (one with 8 tests, four with 9; the last two on
  the product code as it is now and an earlier form of the second test) every
  test passed but `the_badge_and_the_drawings_are_on_screen_but_in_no_frame`,
  which stopped at its own check "too near the edge of the screen": that test
  puts its window at the mouse pointer, and the pointer was at the right
  edge, at the lower edge or in the top right corner of the screen.
- 14:31 to 14:34, commit 2fe644d, the final code, with the pointer at the
  left of the screen: the whole file three times, 9 of 9 passed in each.
- 14:41, the same commit: the whole file once more on that PC, with
  `cargo test` as `desktop-checks.ps1` starts it: 9 passed.
- `e2e_windows.rs` and `e2e_background.rs` were not run for this change.

On GitHub's Windows Server 2022 machine, in the check "Rust on Windows" of the
pull request, on 2027-01-02: on commit 164cd9f, 8 of the 9 passed, and the new
test stopped with "no window of the target app could be captured" (Windows
took no capture of its two windows, SkyNet printed them, and they were
windows of the test's own thread, which was busy looking and could not
answer); on commit 2fe644d, with the two windows on a thread of their own, all
9 passed.

Limits that stand:

- In Background, a click on a point where the frame shows the window below
  through a see-through window goes to the app's topmost window at that
  point, the see-through one, whenever another app covers the target
  (`winlist::target_window_at`). Where the target is on top, Windows itself
  says which window is hit. This was so before, wherever a see-through window
  was left out of the frame.
- A see-through window can still be painted solid with nothing in its
  picture. SkyNet asks how a window is to be painted after it has read any new
  picture of it, and keeps the answer until the next picture. If the window
  first says how it looks between the two (the picture can be new only because
  the mouse pointer, which Windows draws into it, moved), the empty picture
  counts as solid until the next picture: until the app paints, which can be
  many looks for a slow app.
- A see-through window that had a picture and then cannot be captured is left
  out of the frame, and the log says so, until it can be captured again. What
  it had drawn is missing meanwhile, also when it was solid, such as a dialog
  that an app draws itself: the model then sees the window below as if nothing
  were over it. At the look at which it is lost, its area counts as unknown and
  not as a change of the screen. From the next look on that area is compared
  like any other, so what the app does there is told. What the lost window had
  drawn can be told as a change once, then.
- Below a see-through window, a window that cannot be captured any more is
  black, and that black is told as a change of the screen once.
- The rule that a see-through window which loses its capture is left out (the
  second limit above) came after the runs on the real PC. It is checked by a
  unit test, and so is the question whether a window has an alpha of its own,
  on real windows and without a capture. No window was made to lose its
  capture.
- Where Windows takes no capture of a see-through window, as Windows Server
  2022 does for the ones of these tests, what that window has drawn is
  missing from the frame.

Not checked: another build of Windows 11, Windows 10, display scaling above
100 %, several monitors, and a see-through window of a real app. A window
that is see-through without `WS_EX_LAYERED` is painted solid as before.

## The 0.2.0 setup on Windows 11 (recorded 2026-12-21 and 2026-12-22)

- **Recorded 2026-12-21:** a setup built from the code as it then was, over
  an earlier SkyNet 0.2.0 on one Windows 11 PC. SkyNet kept the settings, history
  and speech model, started, connected to its brain and opened its windows
  and lists.
- **2026-12-22:** a setup built from commit 42304c1 was installed on a
  Windows 11 PC without a window. The installed files and the version were
  checked, and `skynet --shots` drew its pictures. The tray app was not used
  in that check.
- **2026-12-22, the author's own use:** the author has run SkyNet on a
  Windows 11 Pro desktop with models from Anthropic, OpenAI, OpenRouter,
  Gemini and Groq, and tested many tasks that it finished. It was a
  0.2.0 build of the same source as the published setup (one internal
  variable name differs), installed with the per-user setup. Which modes
  and features were used was not recorded.

The first two checks ran no request.

The code that is new since 0.2.0 has not been run on a person's desktop
with real apps, a real microphone or real providers. Only the automated tests
and the release workflow have run it, and for 0.3.0 and 0.4.0 also the replay
benchmark in `BENCHMARKS.md`. It was not run when 0.3.1 came out: 0.3.1 was
measured later, beside 0.4.0. The workflow installs the setup on a clean
Windows Server machine and starts both programs there without a window.

## UI

Every window was rendered with `skynet --shots assets/windows` (offscreen
sample content, light then dark; no brain, no session, no network, no
settings read or written) and looked at, and again with
`SLINT_SCALE_FACTOR` set to 1.0 and 1.5 (Slint's winit backend honours it;
the shots size each window in physical pixels so the override draws the
whole window). The committed PNGs were drawn again on 2027-01-02 by a debug
build of 0.4.0 (commit f944bbb) and looked at: at 125 %
(`SLINT_SCALE_FACTOR=1.25`), the confirm pill at
100 % (it sizes itself by the monitor's own scale, 100 % on that PC).
`overlay-drawings.png` is 640 x 380 pixels at any scale: the code draws it at
that fixed size. They all are opaque, and were packed again without loss by a
PNG encoder (the app's own writer does not compress). The pictures show sample
text only.

The Checked and Result columns below are from the earlier round and were not
repeated on 0.4.0.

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
| Confirm pill | Countdown ring, summary, seconds, Cancel, Allow (Now until the rename) | Cancel and Allow answer the pill (`pill.answer`); hover pauses; Esc is Cancel; Enter deliberately does nothing (a stray key must never confirm) | Pass. Added Esc = Cancel; themed | `confirm-pill-light.png`, `confirm-pill-dark.png` |
| Settings | Sidebar (General, Models, Voice, Safety, Privacy); Appearance segmented control; launch at login; Updates (Check now, Install update, daily check); planner and safety checker fields; key provider tabs, key field, Save key, Remove, key status; microphone picker, speech to text, Speak replies, Live model; confirmations, Allow Drive, countdown − / +; Private-mode monitor choices; Memory switch, Memory and app notes…, History…, Run setup again; footer status, Close, Save settings | Was 2104 px tall with no scrolling: now sections like the Mac, each in a scroller, 760 × 560 at most, Save always visible. Every callback traced (`save`, `save-key`, `delete-key`, `theme-changed`, `check-updates`, `install-update`, `update-auto-changed`, `open-memory`, `open-history`, `run-setup`, new `close`). Enter saves, Esc closes. | Pass. Fixed: Save's message showed in the keys card (now in the footer next to Save); Save key disabled while the field is empty, Enter in the key field saves it; − and + disabled at 1 s and 10 s; daily-check switch reports user flips only; speech-to-text field says when voice is off; Remove styled as destructive | `settings-light.png` (General), `settings-models-*.png`, `settings-voice-*.png`, `settings-safety-*.png`, `settings-privacy-*.png` (each `-light`/`-dark`) |
| Onboarding (5 steps) | Progress dots, hero (step 1), heading and subtitle, disclosure points (2), signed-in agents with Use / Add key, Check again, provider tabs, key field, Demo link (3), keycaps and speech-to-text choice (4), launch at login and Try it with the planned steps (5), error line, Leave setup bar (Keep going, Leave), Back, Skip, Continue / Done | Callbacks traced to `onboarding.rs` through `main.rs`; Enter is the step's primary button, Esc asks to leave (again: keep going); content scrolls; window fitted to the work area (it was a fixed 660 px) | Pass. Fixed: hero has a dusk variant and themed text in dark; Try it disabled while planning; "Selected" uses AA green and a check mark | `onboarding-1-light.png` … `onboarding-5-light.png`, `onboarding-1-dark.png` … `onboarding-5-dark.png` |
| Drive consent | Heading, points, Not now, Allow Drive | Allow stores consent (and switches mode when asked from the popover); Not now restores the Settings switch; Enter allowed then (it no longer does: no key allows Drive by itself), Esc is Not now; long heading wraps | Pass. Added keyboard and dark title bar | `drive-consent-light.png`, `drive-consent-dark.png` |
| Disclosure | Hero, heading, numbered points, Quit, I understand, continue | Themed (shown by onboarding step 2 in the running app; this standalone window is kept for the shots); Enter accepts | Pass | `disclosure-light.png`, `disclosure-dark.png` |
| History | Search field, task rows (state dot, title, when, duration), Newer / Older and page label, detail title, meta, notes, actions list (a tick or a cross), Replay in Dry-run (disabled while a task runs), Copy log, status | Callbacks traced to `panels.rs` (search, page, select, replay, copy-log); rows reachable by Tab and Enter; search focused on open; Esc closes; both lists scroll with scrollbars | Pass. Fixed: rows got pressed/focus states and a selected weight, the "when" text keeps AA on the selected tint, ✓ / ✕ use AA tokens | `history-light.png`, `history-dark.png` |
| Memory and notes | Memory explanation, remembered items, Clear memory → confirm (Cancel, Clear), per-app notes with Remove → confirm and Edit, Running apps list with Refresh, note field, Cancel, Add note / Save change, status lines | Callbacks traced to `panels.rs`; Esc steps back (confirm, edit, then closes); Enter in the note field adds or saves; Edit puts the focus in the field | Pass. Fixed: Clear memory disabled when nothing is remembered, Add note disabled while empty or working, Refresh disabled while working, "Looking for apps…" while the list loads | `memory-light.png`, `memory-dark.png` |
| Overlay drawings | Boxes, arrows, step badges, labels, answer card | Drawn by `skynet-windows` over whatever is on screen with its own fixed high-contrast card (white, dark ink), independent of the app theme; unchanged | Pass (not themed by design) | `overlay-drawings.png` |

Also fixed: push to talk with speech to text off (No voice in Settings > Voice
or in setup) no longer opens the microphone; the popover says so and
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

These rows were run on earlier builds, before the later changes: Live asks
before its first use, typing into a password field asks first, the Demo model
only shows a plan, the offline Live try-out starts in Dry-run only, the speech
model loads on first use, and setup has a Groq tab. No repeat of a row on the
current tree is on record, apart from what the 2026-12-19 sections below
list. Some pictures show labels from those builds: the popover header reads
"Listening" with Live off and a finished Dry-run task reads "Done" (the
current build says "Ready" and "Planned"), and the model step of setup has no
Groq tab.

| Feature | How it was tested | Result | Evidence |
|---|---|---|---|
| Install, per user | `msiexec /i … /qn`: 9 files in `%LOCALAPPDATA%\Programs\SkyNet`, Start menu shortcut, HKCU keys; the installed brain starts with its speech DLLs | Pass | install log; file list |
| Uninstall | `msiexec /x`: folder, shortcut and keys gone, settings kept; another copy's launch-at-login value left alone (fixed during this check) | Pass | 9641a0a |
| Reinstall a rebuilt MSI | A second build of the same version installed beside the first (two entries). Fixed with AllowSameVersionUpgrades (1cfed3d); a rebuilt MSI now replaces the installed one: one product, new files | Pass (after fix) | — |
| Tray icon | Left click shows and hides the popover; right click opens Open, Settings, Mode, History, Quit | Pass | — |
| First-run setup | All five steps by keyboard: welcome, what is sent, model (found the saved Anthropic key), voice (Parakeet), launch at login; Done opens the popover; the Run value points at the installed exe. The steps are now titled Welcome to SkyNet, What is sent, and to whom, Pick your model, Talk to it and All set | Pass (earlier build) | `setup-welcome.png`, `setup-model.png` |
| Setup's Try it | A real dry run with Claude on this screen: planned `say` + `done` in about 2 s, nothing clicked | Pass | `setup-try-it.png` |
| Window sizes at 125 % | Setup opened 872 px tall on a 768 px screen (Next hidden) and the popover reached under the taskbar | Fixed (33b619b), re-checked | `setup-welcome.png` |
| Popover task, Dry-run | "Open the Start menu and find Notepad": `press win`, `type "notepad"`, `wait 800`, `done` in 2.2 s, nothing typed. The current build lists such a task as "Planned" (not "Done") with its actions as "Would press" and "Would type", and shows typed text as dots | Pass (earlier build) | `popover-tasks.png` |
| Background in one app | Notepad picked; "type Hello from SkyNet": `click`, `type`, `done` in 3.5 s; the text landed in Notepad, the pointer did not move, Windows' yellow capture border only around Notepad | Pass | `background-notepad.png` |
| Background guard | With Notepad mostly off screen and under the popover, the click was refused (`off_target_window`) and the task stopped. Note: this was the behaviour of that earlier build. Clicks on a covered target now reach the target app (see "Background mode on Windows 11, fixture only" below), and `off_target_window` now means a point outside the target app's windows | Pass | history |
| Confirm pill | "Delete all the text … and save …": the pill asked before the first action and counted down 3 s; waiting it out meant no, the task stopped, no file written. After the fix it reads in plain words ("Click in Notepad — the safety …"; long reasons are shortened) | Pass | `confirm-pill.png` |
| Stop | Stop in the popover during a 20-step task: stopped in 0.6 s | Pass | history |
| Esc twice | Esc, Esc (Notepad in front) during a 20-step task: stopped in 0.65 s; the next request ran normally | Pass | history |
| Guide | First run: 6 turns, nothing drawn (the Rust brain refused drawings and `point_at`). After porting drawings (brain-drawings): "In Notepad, circle the Format menu and draw an arrow to it" drew a circle exactly on Format, a labelled arrow and an answer card on the overlay in about 3 s | Pass (after fix) | `guide-drawing.png` |
| Drive | The consent dialog opens from the mode switch; Not now keeps Dry-run. Allowing Drive is the owner's own decision, so Drive itself was not run here | Consent: pass. Drive: owner to try | `drive-consent.png` |
| Push to talk (Ctrl+Space) | Held over Notepad: the hook swallowed the Space (Notepad unchanged) and the audio reached the brain. First run: the app then went Offline for good. After the fix (reconnect, unreadable messages skipped) it answered "No speech heard" and stayed connected. The microphone did not pick up audio played from the speakers, so a spoken request through the microphone needs a person | Pass (after fix); real voice: owner to try | — |
| On-device speech (Parakeet) | The installed brain transcribed a spoken request ("Open the start menu and search for notepad.") correctly: 0.87 s once warm. The first request after start took 27.7 s with no preload and 8.5 s with preload alone; with the preload also running one second of silence through the model, the first request took 1.17 s. Those timings are from an earlier build that could load the model in the background. The current build never preloads at startup: the model starts to load at the first audio of the first push to talk that needs it (`local_speech.rs`, `tests/speech_on_demand.rs`), so the first request after the brain starts is the slow one, as in the 27.7 s run. The time on the current build, and the memory a loaded model takes, were not measured | Pass (earlier build); first-request time on the current build not measured | brain answers |
| Speech model download | Settings > Voice has a picker, a status line and a Download button. The first try failed with HTTP 404: the model repository's history had been rewritten upstream, so the pinned commit was gone. Re-pinned to the commit holding exactly the pinned files and SHA-256s (0cd69d3); the download then showed progress and finished in about 100 s: "Parakeet v3 is on this computer." | Pass (after fix) | `settings-voice.png` |
| Spoken replies | Turned on, "say: SkyNet is ready" ran with SAPI voices present (David, Zira); sound not observable remotely | Pass (no error) | history |
| Live | With the offline `fake:fixture` model: Live on shows "Listening and watching", off again cleanly. No Gemini or OpenAI key on this PC, so real Live was not run. The current build also asks before the first use of each company (Use or Cancel) and names who receives the microphone and screen; the question's rules and wording and the brain's refusal were tested in pieces (unit tests, a real brain against a fake model), not end to end, and never against a real Gemini or OpenAI account. The current build also starts that offline try-out in Dry-run only: in any other mode the switch stays off and the popover says to switch to Dry-run or choose a Live model (unit tests in `live.rs`; the brain's own refusal for a Demo session: `tests/demo_never_acts.rs`). That is not confirmed on a real PC | Pass (fake, earlier build); the Dry-run-only start, real Live and the question: not verified on a real PC | `live-on.png` |
| History | List, search ("count"), detail with plain-words steps, Copy log (Mac format, tab and seconds), Replay in Dry-run (a new dry-run task) | Pass | `history.png`, `history-detail.png` |
| Memory and app notes | Remembered tasks listed; running apps listed (Claude, FxSound, Notepad); a note added for Notepad and removed again, checked with `skynet-brain notes --json list` | Pass | `memory-notes-dark.png` |
| Theme | Dark applied at once to every open window, title bars included; back to System turns everything light again, title bars too (fixed) | Pass | `settings-dark.png` |
| Updates | Check now: "This build has no update key, so it cannot verify updates" (that build had no public key). Since 0.4.0 a key is shipped, and Check now asks GitHub; that has not been run on a real PC | Pass (as designed, earlier build); with the key: not verified on a real PC | `settings-updates.png` |
| Tray after some actions | Looked dead after several restarts. Cause: the test killed SkyNet repeatedly, leaving ghost icons in the ^ overflow (8 of them), and Windows had moved the live icon into the overflow, where the test's simulated clicks are ignored. A real click on the live icon always toggles the popover; every show and hide is now logged in `%LOCALAPPDATA%\SkyNet\Logs\app.log` | Pass | app.log |
| Multi-monitor | One monitor on this PC | Not testable here | — |

## Single-file installer

`SkyNet-Setup.exe` and `SkyNet-Setup-Offline.exe` (WiX 5.0.2 Burn bundles,
`packaging/windows`), built by `packaging\windows\build-setup.ps1 -Jobs 3`
from this branch with `--locked` builds, on the same PC (Windows 10 Home
19045, 1366 × 768 at 125 %, a 4-core laptop, about 9 MB/s to Hugging Face)
and tested like a new user: SkyNet (the per-user MSI) uninstalled first,
`%USERPROFILE%\.skynet\models` moved aside so the download really happened,
user data (`%APPDATA%\SkyNet`, `%LOCALAPPDATA%\SkyNet`, the saved Anthropic
key) left in place. Setup windows were captured with PrintWindow and driven
only through their own buttons (BM_CLICK).

All of this section was run on an earlier build of this branch. No repeat of
the install, upgrade, uninstall or offline rows on the current tree is on
record, and the sizes and hashes in the first table are that build's. MB in
this section is MiB, as the build script prints it.

| Build output (that earlier build) | Size | SHA-256 (that build) |
|---|---|---|
| `SkyNet-Setup.exe` | 22,522,165 bytes (21.5 MB) | `6f0c3488c3febcfa5dc7ac3e12e5bec5125b3d2d9c01a97c23da26ea1b319d22` |
| `SkyNet-Setup-Offline.exe` | 492,850,775 bytes (470.0 MB) | `36189fa2d25602820cd63bae38e3521df0cf3eb560c0db974ee39c6354e154d6` |
| `SkyNet-0.2.0-x64.msi` (inside both) | 21.5 MB | — |

A later preview build, made from an earlier stage of the current tree only to
see that the packaging still builds (no check in this section was repeated on
it), gave these sizes. They are not the release build's: the release's sizes
and SHA-256 values are in `SHA256SUMS.txt`, which `build-setup.ps1` writes.

| Build output (preview) | Size |
|---|---|
| `skynet.exe` | 18,670,080 bytes (about 18 MB) |
| `skynet-brain.exe` (with on-device speech) | 28,073,472 bytes (about 27 MB) |
| `SkyNet-Setup.exe` | 23,642,165 bytes (22.5 MB) |
| `SkyNet-Setup-Offline.exe` | 494,170,763 bytes (471.3 MB) |

Unsigned: SmartScreen shows "Windows protected your PC" until a code
signing certificate exists (More info, then Run anyway). Build time: the
online bundle 7 to 30 s, the offline one 3.5 to 7 min (compressing the
model); the app build itself as before.

| Check | How | Result |
|---|---|---|
| Imports | `dumpbin /dependents` on every shipped exe and DLL (in `build-setup.ps1`): Windows DLLs, `api-ms-win-*`, or shipped beside them (DirectML.dll, the four VC++ runtime DLLs) | Pass: no VC++ redistributable package needed |
| Model pins | `build-setup.ps1` reads names, sizes and SHA-256 of `parakeet:v3` from `local_speech.rs`; the four files checked before WiX sees them | Pass |
| Setup window | Welcome, Options (On-device speech, ticked), progress, last page with Launch SkyNet; the MIT license is a link, nothing to accept | Pass | 
| Online install with the window | Install clicked: SkyNet's MSI, then the model downloaded from the pinned revision (encoder 652 MB in 71 s) and checked by Burn (size and hash), the model MSI installed; **96 s** from Install to the last page. No admin prompt | Pass |
| Model | The four files in `%USERPROFILE%\.skynet\models\parakeet-tdt-0.6b-v3-int8`, each SHA-256 equal to `local_speech.rs`; the download is removed from Burn's package cache afterwards | Pass |
| Apps & features | One entry, **SkyNet 0.2.0** (the bundle); the two MSIs registered with `SystemComponent=1` (hidden) | Pass |
| Launch SkyNet | Clicked on the last page: `skynet.exe` started from `%LOCALAPPDATA%\Programs\SkyNet` and started its brain | Pass |
| Speech | The installed brain, sent `open-notepad.wav` over its WebSocket: "Open the start menu and search for notepad." **2.04 s** the first time after setup's Launch, 0.78 s the next | Pass |
| Upgrade | A rebuilt `SkyNet-Setup.exe` (same version, new MSI product code) run `/quiet` over it, twice: the new MSI replaced the old one, the old bundle removed itself, the model not downloaded again (its package unchanged). **One** entry remains; 29 s and 151 s | Pass |
| Uninstall page | From Apps & features: Uninstall, Repair, Cancel and **Remove my data too** (off) | Pass (`setup-exe-uninstall.png`) |
| Uninstall | `/uninstall /quiet` (24 s): `%LOCALAPPDATA%\Programs\SkyNet`, the model folder (and the empty `models`), the shortcut, `HKCU\Software\SkyNet\Installer` and `\SpeechModel` gone; no SkyNet entry. Settings, history, memory, logs and the saved key still there | Pass. Burn left empty folders in `%LOCALAPPDATA%\Package Cache` (removing the folder failed with a sharing violation on this PC, the files were gone) |
| Remove my data | `skynet.exe --remove-user-data` (MSI property `REMOVEUSERDATA=1`, the uninstall page's checkbox): unit-tested on folders (`forget.rs`), conditions checked (`tests/installer.rs`: never on an upgrade, off by default) | Not run on this PC: it would delete the owner's settings and Anthropic key |
| Download fails | A test bundle with an unreachable model URL, `/quiet`: Burn retried, then "Cached non-vital package ... Continuing", SkyNet installed, exit 0 | Pass |
| Offline install | `SkyNet-Setup-Offline.exe /quiet`: no download in its log (no URL at all), model files with the right SHA-256, one entry; **316 s** (unpacking 470 MB). Burn keeps only its 1.4 MB engine in the package cache, not the 470 MB file | Pass |
| Online install, no window | `SkyNet-Setup.exe /quiet` after the offline one was uninstalled: 4 downloads, **131 s**, model checked; `skynet.exe --tray` started, the brain transcribed the WAV in 2.2 s | Pass; left installed and running |

Evidence: `assets/windows/real/setup-exe-welcome.png`, `setup-exe-options.png`,
`setup-exe-progress.png`, `setup-exe-done.png`, `setup-exe-uninstall.png`;
Burn logs (`/log`) on the test PC.

Found and fixed while testing: the model MSI honoured
`SKYNET_MODELS_DIR`, but Windows Installer resolves it in its service,
which never sees a user's own variables, so the setting was dropped (the
setup always uses `%USERPROFILE%\.skynet\models`); a bundle whose model
files lie next to it uses those instead of downloading, so only the
`.exe` is copied to `dist`.

## The new SkyNet logo, installed

After the rebrand (every logo rendered from `assets/brand/skynet-mark.svg`),
the setup was rebuilt (`SkyNet-Setup.exe` 21.6 MB, SHA-256 91351cab…;
offline 469.5 MB, bdaa7d4c…; full workspace tests 606 passed, 0 failed), installed over the previous one with `/quiet`
(22 s, one Apps & features entry) and checked where Windows shows the icon:

| Where | How it was checked | Result | Evidence |
|---|---|---|---|
| Tray | Screen capture of the notification area; the icon was in the visible tray, not the ^ overflow | New mark | `icon-tray.png` |
| Taskbar | Settings open: screen capture of the taskbar | New mark | `icon-taskbar.png` |
| Alt+Tab | The window's big icon (WM_GETICON ICON_BIG): it was missing, so Alt+Tab fell back to a generic one. Fixed: the app now sets the big icon from its own icon resource; re-read after the fix | New mark (after fix) | — |
| Window title bars | Every SkyNet window's caption | New mark | `settings-dark.png`, `history.png`, `memory-notes-dark.png` |
| In-app logo | Popover header, setup header and banner, Settings sidebar | New mark | `popover-tasks.png`, `setup-welcome.png` |
| Start menu | The shortcut's icon through the shell (ExtractAssociatedIcon on SkyNet.lnk and ExtractIconEx on the installed skynet.ico) | New mark, small variant at 16–24 px | — |
| skynet.exe / skynet-brain.exe | The exe icon resources (8 sizes) | New mark | — |
| Apps & features | The bundle's DisplayIcon (the setup exe's icon) | New mark | — |
| Installer UI | SkyNet-Setup.exe's own page (the maintenance page, with Repair, Uninstall and "Remove my data too") | New mark and "You talk. It clicks." | `setup-exe-uninstall.png` |

Every real screenshot in `assets/windows/real` that showed a SkyNet window
was retaken from this build, in light and dark. That build is older than the
current tree: labels changed since then (the popover's Ready and Planned
words, a Groq tab in setup) show in their older form in those pictures.

## Background mode on Windows 11, fixture only (2026-12-19)

This is the first run of the day, on an earlier stage of this branch's tree
(the suite had 13 tests then). The password-field tests below came later.

Checked on a Windows 11 Pro PC (build 26300) with an unlocked desktop and
100 % display scaling, with a debug build made with the GNU toolchain. The
tests are gated real-desktop tests (`clients/windows/tests/e2e_background.rs`).
They ran against the repo's own test target, `skynet-fixture`. They did not
run against Notepad or other real apps, and not through the tray app's UI.

```
$env:SKYNET_WINDOWS_E2E='1'; $env:SKYNET_BRAIN_EXE='<path to skynet-brain.exe>'
cargo test --locked --manifest-path clients/Cargo.toml -p skynet-windows --test e2e_background -- --test-threads=1
```

`SKYNET_BRAIN_EXE` is optional. It turns on the full-pipeline test.

Result: 13 tests passed, in three consecutive runs (on that earlier stage).

| Check | Result |
|---|---|
| Background click, type and button press reach the fixture while another window has the foreground | Pass. The foreground window and the real pointer did not change |
| The same with another window covering the fixture; a point outside the fixture | Pass. Input reaches the fixture. The outside point is refused with `off_target_window` |
| A minimized fixture | Pass. It is bound and shown again without taking the foreground. One that was maximized before minimizing comes back maximized |
| Return, Backspace and Tab in a multi-line field | Pass. They reach the field |
| Shortcuts with modifiers (ctrl+a, shift+tab, alt+f4, hold ctrl) | Pass. Refused with "bad_command: shortcuts with modifiers need drive mode on Windows" |
| Double click, held button | Pass. A double click arrives as down, up, double-click, up. A held button is let go on release all and on stop |
| A radio button inside a group box | Pass. A Background click checks it, uncovered and covered |
| The password field | Pass. Never read, listed or acted on |
| A restarted fixture, and a second fixture in front | Pass. A restarted fixture is a new binding and the old binding is refused. Input bound to one fixture never reaches a second fixture in front of it |
| Full pipeline with the real `skynet-brain.exe` and a scripted model | Pass. Click, type and press by coordinates on the covered fixture |

Known limits found in this run:

- `type #N` (UI Automation SetValue) brought the fixture's edit control to
  the foreground in every run. (Changed since: a classic edit control now gets
  the text by window messages. The test requires the front window to stay; it
  runs on GitHub's Windows Server 2022 runner, not on a real PC yet.)
- A newly started app keeps the right to take the foreground until it is
  activated or the user next types or clicks. So the first Background click
  on an app SkyNet just opened can bring it to the front. SkyNet prevents
  this only when SkyNet itself is the foreground process.

Not checked: displays scaled above 100 %, real apps such as Notepad, apps
with embedded web views, the tray app's picker and status texts.

## Password fields, unknown focus and a hung UI Automation, fixture only (2026-12-19)

Later the same day, on the same PC and with the same command as above
(Windows 11 Pro build 26300, an unlocked desktop, 100 % scaling, a debug
build with the GNU toolchain, `--test-threads=1`, `SKYNET_BRAIN_EXE` set to a
freshly built debug `skynet-brain.exe`), after the password-field floor
changed. It now refuses keys where the focus is not known, or where UI
Automation does not answer, and the brain asks you first (see
`clients/windows/README.md`, Password fields and typed keys). Still only the
repo's own `skynet-fixture` and `clients/windows/tests/e2e_background.rs`:
not Notepad, not a real browser, not the tray app's UI.

What ran:

- An earlier stage of the current tree: **21 tests, 21 passed, 0 failed**,
  in 54 s.
- The final tree: 23 tests. The two new ones are
  `a_tab_in_typed_text_that_reaches_the_password_field_stops_the_line_there`
  and `a_line_confirmed_for_a_password_field_is_refused_at_a_plain_field`; the
  unknown-focus, hung-UI-Automation, cost and real-brain password tests and
  the `type #N` check were changed too. Twelve starts of the 23 are on record,
  all built with the GNU toolchain: twice on the evening of 2026-12-19 (on a
  tree a little older than the final code), once on 2026-12-20 at about 02:00
  (on the tree as it was then, before the last changes to the code), and nine
  times on 2026-12-20, from 06:15 to 06:55 at five-minute intervals, on the
  final code. Each start took about 0.1 s and ended the same way: **1 passed
  and 22 failed**, every failure at the precondition "the desktop is locked;
  unlock it and run again". The one that passed
  (`backends_are_made_again_on_a_new_thread`) does not use the desktop. So none
  of these starts ran the gated suite on the final code: 22 of its 23 tests stopped at
  that check, before any of them started the fixture. No run of the two new
  tests on a desktop is on record, in any form. The other 20 passed only in the 21-test
  run above, before the later changes to the focus check (the wait after UI
  Automation element actions, the budget of 8 s plus 200 ms for each later
  part of a typed text, at most 20 s) and to some of those tests. They need to
  be run again on an unlocked desktop.

Results, from the 21-test run:

| Check | Result |
|---|---|
| Keys where the focused element is unknown, in a window that holds a password field (the fixture is not in front, so its window has no focused control) | Pass. Refused as "could not check" until the line is confirmed; nothing typed into any field. A classic edit control still says for itself and takes text |
| The same in a window with no password field | Pass. Typed without asking. Also checked on a real UI Automation: a search that finds nothing is not a failure, and a window that is not there is |
| UI Automation does not answer (the fixture's window ignores `WM_GETOBJECT` for 20 s, as a hung app does) | Pass. The line was refused after 5.0 s, and the next line after 5.0 s. Before each search had a deadline of its own, the same test waited 140 s for one line |
| A field that became a password field after the tree was read | Pass. `type #N` on the stale entry is refused before anything is read or written |
| The password field clicked by its position | Pass. The click goes through; `type` and `press` after it are refused before anything is posted unless that line was confirmed, and one yes covers one line |
| The real `skynet-brain.exe` and the real client, with a scripted model | Pass. The brain asks in the confirm pill before typing into the password field. The test answers the pill itself; the tray app's pill was not involved |
| Cost of the unknown-focus check (5 lines each, least to most) | Measured, not bounded: about 17 to 24 ms with no other controls in the window, about 0.6 s with 500 more, about 1.8 to 1.9 s with 2,000 more. A classic edit control decides from its own style in 1 to 6 ms whatever the window holds |
| Restoring a minimized target (three tests: minimized, minimized long after launch, maximized then minimized) | Pass. The foreground window was read every 2 ms during the restore, and only the window that was in front before ever was: restoring did not take the foreground. A maximized target came back maximized |
| `type #N` (UI Automation SetValue) on the fixture's edit control | The known limit again. It moved the foreground from another program's window to the fixture, and the test says so. The test accepts the foreground either unchanged or the fixture's own; a move to any other window is judged by the rule below |

In 16 of the 21 tests Windows did not give the test's own helper window the
foreground (the tests print a note and go on), so the window in front was
another program's and stayed so; the checks that no window the test started
took the foreground were made against it.

The suite's rule for the foreground (`foreground_moved` and `Watch::check` in
`e2e_background.rs`). A foreground change to a window of another program (not
a fixture, the brain or the test's own helper window) is reported in the
output with a `note:` line, not failed: the person may have made it. A change
to a window the test started fails. So does a fixture being the foreground
window, and so does a click reaching the helper window. A pointer that moved
is only printed too, but the real pointer going to the point a line clicked
fails.

Limits that stand after this run:

- `type #N` can bring the target app to the front (changed since for classic
  edit controls, see the section before this one).
- The check and the key are two steps. After a click, a Tab or a line break
  the check waits 100 ms for the focus to settle, which narrows the gap and
  does not close it. Since that run the same wait also follows an action by
  element number through UI Automation (press, focus or fill), and a typed
  text's later parts are checked again within 8 s plus 200 ms for each later
  part, at most 20 s for all the checks of a line (the brain waits 30 s for a
  line's result): a text with very many parts stops part way as unchecked and
  says how many characters it typed (it was 8 s for the whole line). Neither
  change is confirmed on a real desktop.
- UI Automation knows only what an app reports. An app that exposes no
  accessibility tree can look as if it had no password field. Only the
  fixture was run against this.

## Not verified on a real PC

None of the following is confirmed on a real Windows PC with the current
build. The author has used version 0.2.0 on a real Windows 11 desktop (the
0.2.0 section above), but which of these that use touched was not recorded.
Where a test or an earlier build covers part of an item, that is said.

- **Each feature one by one, with the current build.** The rows of
  "Features on a real PC" and of the single-file installer were run on an
  earlier build, on Windows 10 Home 19045, and the task rows with one model
  (`anthropic:claude-haiku-5-5`): no row for another provider is on record
  (the author's own use is in the 0.2.0 section above).
  The logo section was checked on a build that is older than the current
  tree too.
- **The password question in the tray app's own pill.** The tests that cover
  it answer the question themselves: the tray app's pill window was not
  involved (see the table above, "The real `skynet-brain.exe` and the real
  client").
- **The Demo model's refusal, and the offline try-out's Dry-run-only start,
  in the app.** The refusal is covered by unit tests and by tests with a real
  brain and a scripted client
  (`clients/brain/server/tests/demo_never_acts.rs`,
  `clients/app/src/brain_pair.rs`), the Dry-run-only start by unit tests only
  (`live.rs`). Neither is confirmed on a real PC.
- **Live against a real Gemini or OpenAI account.** The question SkyNet asks
  before the first use of each company (Use, Cancel), the restart that Use
  causes and whether Live starts after it, the withdrawal button and the
  Allow switches are not confirmed with a real key. Covered: the rules and wording
  by unit tests, and the brain's refusal by a real brain against a fake model
  (`clients/app/src/brain_pair.rs`; those tests need this workspace's
  `skynet-brain.exe`, built after every brain source: with none, another
  version's or an older one they print "skipped: ..." and pass, unless
  `SKYNET_REQUIRE_BRAIN=1` is set, which makes them fail). The offline
  try-out's Dry-run-only start is covered by unit tests only.
- **A Gemini key that starts with `AQ.`, against Google.** SkyNet accepts
  that shape (and `AIza`), checked by unit tests only. No check of such a key
  against Google's servers is on record.
- **Esc twice and the Ctrl+Space hotkey on the current build.** Both were
  checked on an earlier build (Esc twice stopped a task in 0.65 s).
- **Password fields in other real apps.** The section "Password fields in
  real browsers and a WPF window" above says what was checked, and where: a
  page of the test's own in Microsoft Edge, Google Chrome and Brave and a WPF
  window of the test's own, on a real Windows 11 PC. Not checked: Firefox as
  the other browsers are (only that the password is not read and that no key
  is typed without a yes, with Firefox 127.0 and 162.0), Microsoft Store (UWP) apps, a
  browser with a person's own profile, real sites, other people's apps.
- **Drive beyond its consent dialog.**
- **How far a scroll goes in real apps.** On 2026-12-26 Background `scroll`
  lines were posted to a classic multi-line edit control in a window of the
  test's own, behind the other windows (a temporary test, not in the repo;
  Windows set to three lines a notch). `0 360` moved it 9 lines down, `0 -240`
  6 lines up, `0 5` 3 lines down and `0 -2760` 69 lines up. The longest scroll
  a line can ask for moved it 300 lines, down and up, in about 0.14 s. (One
  big wheel message instead of one per notch moved that control up only 13
  lines, about a page, for the 69.) The foreground window and the pointer were
  the same before and after. No other app was tried, no sideways scroll, and
  no scroll in Drive.
- **The gated tests on a person's PC with the code of 0.4.0 as released.**
  They run on GitHub's machine (second section). On a real Windows 11 PC all of
  them ran on 2027-01-02 at commit 0501992, the code before the last fixes:
  `e2e_background` passed 41 of 41 in two runs, after a first run with 8
  failures while other builds were running on the PC, and `e2e_windows` 6 of 6
  in two runs; the sections above say what ran there with the fixes. The
  changes made after those runs have not run there.
  `clients/scripts/desktop-checks.ps1` runs them all and writes the table for
  this page. (The 12 starts of 2026-12-19 and 2026-12-20 stopped at a locked
  desktop.)
- **The brain's 7-second wait for a focus answer.** When a client that offers
  `focus.kind` does not answer within 7 s, the brain treats the focus as
  unknown and asks. That path has no test.
- **`claude mcp add` against the running tray app.** Discovery of the app's
  brain, the confirm pill and the error for a brain that does not answer are
  covered by process tests with a scripted app
  (`clients/brain/server/tests/mcp_e2e.rs`), not by Claude Code with the tray
  app. The Administrators-owner rule for an elevated brain, and the error a
  caller that is not elevated gets for one (it cannot check whose brain it
  is, and sends nothing to it, whether it picks the brain by discovery or
  from the file `SKYNET_PORT` names), have unit tests only (`control.rs`); no
  elevated process was started.
- **The installer rows on the current tree** (setup's own window, uninstall,
  offline): last run on an earlier build, see above. Only the installs of the
  0.2.0 section were done since.
- **Remove my data too** (`skynet.exe --remove-user-data`, the uninstall
  page's checkbox): not confirmed on a real PC, see the single-file installer table.
  Its folder removal and its conditions are unit-tested.
- **A spoken request through a real microphone, and the first push to talk
  after the brain starts, on the current build** (the model loads then), and
  the memory a loaded model takes. On the earlier build the microphone did
  not pick up audio played from the speakers, so a person speaking is not
  confirmed ("real voice: owner to try" in the table above).
- **The popover's capped message banner and the Voice step's handlers in
  setup:** not confirmed on a real screen. A long message scrolls inside the
  banner (capped at 116 px, 72 px in a short window), and a question with
  Use and Cancel under it is shown whole. The pictures looked at
  are offscreen ones (`skynet --shots`): `popover-live-offer` (400 x 560) shows
  the whole question, both buttons and the task list, and
  `popover-live-offer-short` (400 x 420) the whole question and both buttons,
  with the task list shrunk to a sliver.
- **More than one monitor**, and displays scaled above 100 % for Background.