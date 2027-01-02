# SkyNet for Windows

The Windows client: the shared Rust core (`../core`) plus real Windows
backends. One binary, `skynet-windows`, talks to the brain over the loopback
WebSocket like the macOS app does.

This is the headless developer client. The SkyNet app (`skynet.exe`, see
`../app/README.md`) uses the same core and the same Windows backends; the
installers ship the app and `skynet-brain.exe`, not `skynet-windows.exe`.

```
skynet-windows [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
                 [--mode dry-run|background|guide] [--private APP] [--seconds N]
skynet-windows --fake ...      # fake backends, any OS: nothing captured or touched
```

Dry-run is the default. Full screen is the default capture scope; `--private
APP` (the executable name, e.g. `notepad`) binds the session to the topmost
running instance of that app (pid plus process creation time). The client
prints what it shares before the first frame, and Windows draws its yellow
capture border around it while the run lasts. Esc twice stops everything.

Command results and replies go to stdout as they come. Without `--seconds` a
run lasts until the task ends, and the brain's own limits are wide (400 turns
and 400 hours): give a script `--seconds N`. Esc twice or Ctrl+C in the
terminal stops a run: what is held is let go of, and the brain is told. `--mode background` needs `--private`. The exit status
tells how the run ended (0 only when the task is done; Esc twice is 3); the
table is in [`clients/README.md`](../README.md#linux-client), for the Linux
client (`skynet-linux`) shares this runner.

If every build script fails on Windows with `LNK1104: cannot open file
...build_script_build-*.exe`, the checkout path is too long: files under
`clients\target` add about 130 characters, and the linker cannot open paths
over 260. Clone to a shorter path, or point Cargo at a short folder for the
session:

```powershell
$env:CARGO_TARGET_DIR = "C:\ft"
```

## What each part does

| Part | Windows API | Decisions (tested on any OS) |
|---|---|---|
| Process identity, window list | `OpenProcess` + `GetProcessTimes` (exited processes refused), `EnumWindows`, `IsWindowVisible`, `IsIconic`, `DWMWA_CLOAKED`, `DWMWA_EXTENDED_FRAME_BOUNDS` | `winlist.rs` |
| Monitors | `EnumDisplayMonitors`, `GetMonitorInfoW` (`MONITORINFOEXW`), `GetDpiForMonitor` (effective DPI), `QueryDisplayConfig` + `DisplayConfigGetDeviceInfo` (the monitor's name and device path) | `monitors.rs` (names, keys, ids that stay with each monitor, which streams a new layout closes), core `displays.rs` (the monitor under a point, the display rule) |
| Capture, full screen | Windows.Graphics.Capture monitor item, D3D11 staging readback, WIC JPEG; a stream with nothing new from Windows reuses its last frame; when the newest picture Windows queued is from before the look, a newer one is waited for up to 50 ms; the queue is emptied whenever a picture arrives, since Windows drops what comes while it is full, and a frame says when its pixels were taken; the JPEG is made only for a frame that is sent; a stream that Windows closed, that fails or that nobody read for 5 s is opened again, and a graphics device that is gone (a GPU reset, a driver update) is replaced, so an old picture never stands for the screen | `frame.rs` (`stream_state`, crop, downscale to 1920 wide), core `frame_gate.rs` (unchanged frames are not sent again) |
| Capture, Private mode | one capture item per top-level window of the target, composited on black; no window means no frame; a window that closed meanwhile, such as a menu, is left out; a dialog that Windows.Graphics.Capture refuses (Windows Server 2022 does, for windows with an owner) is printed with `PrintWindow`, which also gives its own pixels only, except one that is protected from capture, see-through or drawn at another scale than its monitor's; one that cannot be captured any more is black; the picture of a see-through window with an alpha of its own (`WS_EX_LAYERED` without `SetLayeredWindowAttributes`: it draws with `UpdateLayeredWindow`, or has not drawn yet) is laid over the target's windows below it as Windows lays it over them on the screen, so the window below shows where it has drawn nothing, and half of it where it is half there (Windows 11 sends a picture with nothing in it of a window that never painted; before, such a picture was painted solid, black where nothing was drawn); a see-through window that Windows itself fades or cuts a colour out of (`SetLayeredWindowAttributes`) is painted solid, as before; a see-through one that Windows gives no picture of is left out, with what it has drawn (Windows Server 2022 took no capture of any see-through window of the tests, with an owner or without; told once in the log, tried again soon, then ever more rarely, at least every 5 s, and never told to the brain as a change of the screen); after a window changed size its first whole picture is waited for up to 200 ms; `Frame.owner` is the target. Who owns each window is checked on every look; the finished frame is used again only while everything that decides its pixels is the same | `frame.rs` (composite, `enough`, `Key`), `winlist.rs` (paint order, `Unseen`) |
| Accessibility | `IUIAutomation`, `ElementFromHandleBuildCache` on the target's windows, one cache request (control view, subtree) | `uia.rs` (`to_ax`, rect mapping, re-locating an element) |
| Secure fields | `IsPassword` cached; the value is never in the cache request and is read afterwards for plain fields only, each asked for `IsPassword` again right before (a field can turn into a password field after the tree was read, and one that cannot answer for itself, or whose search fails, counts as one), never for a password field or under one. An editable combo box answers with the text of the edit inside it and says itself that it is no password field, so everything inside a field is asked too, and one password field there makes the whole field count as one. Once a value was asked for the check is made again, and the value is dropped when the field is a password field then or cannot answer. It is the same check as before the read; when the read has taken 4 s by then (6 s for a field that one step showed to hold nothing) the value is dropped and the field is marked `unread`. A field that cannot be seen is not read at all and is marked `unread`, and `type #N` refuses it (`uia::can_be_seen`): one without a size, and, in a window whose tree holds a password field, one with `IsOffscreen` or wholly outside the rectangle of the nearest top-level window around it (a classic control there does not say `IsOffscreen`; a dialog is also listed inside the window that owns it). By the same rule a text (label) there loses its name, and so does everything inside a field that cannot be seen. A button, a link, a list row or a table cell keeps its name, also when it cannot be seen: the brain's safety check judges `press #N` by the name, and a "Delete" that lost it would be pressed unasked. So a hidden copy of the password that is the text of such a control is listed (a known gap, in every app). Some login windows bind a second text box to the password for "show password"; hidden, it is still in the tree and gives its text to whoever asks. In a window without a password field a field that is only scrolled away keeps its text. Not known: a copy that is transparent, behind something, one pixel in size, a classic control cut off by its parent panel but inside the window, or in another top-level window than the password field, and a web page whose only password input is switched to plain text, which has no password field meanwhile. A field is not searched when it holds more than 25 elements and the fields of that size searched in the read would together hold more than a tenth of the elements read (inside a searched field: when it holds more than 25), or when the read has already taken 4 s. Its value is then not requested, unless nothing at all is inside it, which one step shows (until the read has taken 6 s); that also goes for a field inside one that was not searched. Such a field is still listed, marked `unread` (the model sees `(text not read)`, so it does not look empty), and `type #N` on it still works. A combo box over the 25 with at most 25 elements beside its list, entries right under it included, is checked another way before the 4 s are over: the tree that was read must show no password field inside, and what is right under it is asked and searched now, except inside a list and its entries. `type #N` searches its one field whatever that holds, inside its 8 s limit, and makes the check last, right before it reads the current text, and once more after that: a password field then is refused and nothing is written. Limits: UI Automation has no call that checks and reads at once, so a field that is masked and unmasked again between the two checks is still read (its text is on the screen then), a password field inside the list part of a combo box over the 25 is missed when it appears or is masked after the tree was read, when only the raw view shows it, or when Windows left it out of the tree (see Known limit: many child windows, below), one the app does not report is not known, an element inside a field that cannot answer may be skipped by Windows during the search without an error, `type #N` does not ask the elements above the field again (the tree is read again right before it), and names and help texts are read for every control, so a secret an app puts there is seen. A field known to be a password field is never acted on by element. Typed keys are checked too, before they are posted, in Background and Drive (see Password fields and typed keys, below) | `uia.rs` (`reads_value`, `can_be_seen`, `Time`, `look`, `field_answer`, `live_answer`, `password_now`, `checked_value`, `plan_act`), `win/ax.rs`, `secure.rs`, `win/input.rs` |
| State for the brain | The app in front (`GetForegroundWindow`; behind SkyNet's own window, the one that gets the front back), the focused element (`GetFocusedElement` in Drive, the focused control of the target in Background: one element and its parents, no search of the window, on a thread of its own for at most 1 s; a dialog, a page or a failed read is "unknown") and, with a request only, the pointer and the app under it. The core decides what of it is sent (`privacy.rs`) | `win/focus.rs` |
| Act, background | `InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue` (not for a classic edit control: see Typing by element number, below), `SetFocus` (not in Background: a focus, or a press on a text field, is refused there with `background_focus`); raw lines as messages posted to the target's own windows. A mouse point goes to the target's control under it: `WindowFromPoint` where the target is on top, else a search of the target's own windows, so clicks and scrolls work while another app covers it and never reach a window of another app. A point where another process draws inside the target (an embedded web view) is refused: use its numbered elements. Keys go to the focused control of the target window the last Background click landed in, else of its topmost window (the target thread's focus window, or, when Windows reports none because the app is in the background, its caret window, active window, then the clicked control). A minimized target is shown again without activating it and placed behind the other windows (`winlist::window_to_restore`; a trace of the foreground window during the restore, on the fixture, showed no change); the session stays with the instance it bound while that still runs, and binds the new one after it was closed and reopened. The pointer never moves. Posted messages cannot carry modifier keys, so shortcuts with Ctrl, Alt, Shift or Win are refused and need drive mode; plain keys work. | `uia.rs` (`plan_act`), `background.rs`, `winlist.rs` (`first_window`) |
| Act, drive | `SendInput`, every record tagged `EVENT_TAG` in `dwExtraInfo`; typed text goes one character per call with a 15 ms pause (one burst lost and repeated characters in Windows 11 Notepad, public #939), shorter for lines over 801 characters so all pauses of a line stay within 12 s (6 ms at the 2,000-character cap); before each character after the first, a user key or button press, a scroll, lost hooks, a held modifier or another window in front stops the line and lets go of held keys; refused while the user holds left or right Shift, Ctrl, Alt or Win (keys the agent holds itself are left out); in Private mode every point and press must be on the target's window and keys go out only while it is in front; in full screen no key goes out while a window of SkyNet itself is in front, and nothing is pressed or scrolled on one; punctuation through `VkKeyScanExW` on the foreground layout | `keys.rs` (`drive`, `pace_typing`, `wheel_deltas`, `modifier_guard`, `require_on_target`, `refuse_own_windows`) |
| Held keys and buttons | what the agent holds (`hold control`, `hold mouse`) is tracked and let go of (a key as the key that went down, whatever the layout is now) on Esc twice, takeover, `release all`, a `SendInput` that Windows cuts short (including a character left half typed) and exit; `computer.input.nack` lists what was released | core `plan::Held`, `Input::release_all`; `keys.rs` |
| Esc twice, takeover | `WH_KEYBOARD_LL` and `WH_MOUSE_LL` on their own thread, never swallowing input; holding Esc down counts as one press; the session polls them between brain messages, before every command and while a confirmation waits (Esc twice answers it with No); a line posted in Background ends between two messages on Esc twice or the app's Stop; if the hook loop fails (`GetMessageW` returns -1) the session stops as if Esc was pressed twice | `hooks.rs`, core `safety.rs`, `session.rs` (`poll_user`) |

**Known limit: many child windows.** In a window made of more than some 500
child windows (classic Win32 and WinForms controls), Windows leaves the
controls inside the later containers out of the tree it returns in one
request; the containers are listed, the controls inside them are not, and the
model has to use the screenshot there. Apps that draw everything in one window
are not cut.

**Typing by element number in Background** (`uia.rs`, `win/edit.rs`). UI
Automation's `SetValue` brought the app of user32's plain `Edit` control to the
front in every run of the fixture. A classic edit control (that one, RichEdit,
WinForms' text boxes) therefore gets the text by window messages: its length
(`WM_GETTEXTLENGTH`), the caret to the end (`EM_SETSEL`), and the text
(`EM_REPLACESEL`, which Windows copies into the other process). The field's own
text is not read. Before the text goes out: Stop, the app's process and start
time, a disabled field or window, read-only, a field for digits (`ES_NUMBER`,
which stops keys but not a message; Windows' own digits count), and the whole
password check; what can change is looked at once more right before it. While
the text goes in the foreground is locked, as for a click, when Windows lets
SkyNet lock it: an app may move its focus when its text changes.

Tried on the plain `Edit` control only, in test windows. Not tried: RichEdit in
an app, WinForms, Notepad of Windows 11.

- Each message has 2 s. When the text is not answered in time it may still be
  typed, so the line says that it may have taken effect, and it is not
  sent again.
- The length afterwards shows whether all of it arrived. "The field took only
  N of M characters" is said only when the field is full to its limit. A text
  that came out shorter for another reason (a field that does not scroll takes
  only what fits, an app may take out spaces or dashes) is reported as not
  certain, and the model looks at the screen before it goes on.
- A line break is sent as CR LF. A one-line field refuses one, and the model is
  told to click the field and type instead.
- Limits: an app that listens for keys only does not notice such a text (nor
  one from `SetValue`), the caret moves to the end of the field, and Undo there
  takes the whole text back. A field of an app that is not Unicode can turn
  characters its code page lacks into "?", which the length does not show. Other
  controls (a browser, WPF, a Store app, a
  combo box) still go through `SetValue`, and buttons through `Invoke`. Both
  brought the app to the front within 25 ms in `tests/real_apps`, with Edge and
  with a WPF window, on GitHub's Windows Server 2022 runner; the window in front
  belonged to the test, which also made the calls. It was the same with another
  program's window in front. Locking the foreground around the call, as is done
  for a click, did not help: Windows granted the lock, and the app came to the
  front all the same (8 of 8 times, 4 for each app, within 18 ms).

**Password fields and typed keys** (`secure.rs`, `win/input.rs`). In
Background and Drive, keys and typed text never go to a password field, or
to a focus that could not be checked, unless the user confirmed that line
for it (the brain's `secure_ok`; core `safety::secure_entry`). A confirmed
line is refused at a field known not to be one. Clicking a password field
(giving it the focus) is allowed; what is typed next is what is checked. The
answer is a `FocusKind` (password, plain or unknown), and the same answer
goes to the brain when it asks before gating a line (the `focus.kind`
capability), so the brain asks the user first, with confirmations off too.

- A classic edit control (user32's `Edit`, the RichEdit classes and WinForms'
  `WindowsForms10.EDIT.*` and `WindowsForms10.RichEdit*`, by class name, not
  by a name that merely contains "edit") says itself whether it is a
  password field, by its `ES_PASSWORD` style. Any other control (a browser, a
  WPF or Store app) is asked through UI Automation (`IsPassword`), and a
  failure there is never taken for "plain".
- Background first asks whether the window the keys go to, or the top-level
  window it sits in, holds any password field. None: the receiver is plain.
  Some: the element that has the keyboard focus decides; a window that is not
  in front usually has none, and then the focus is unknown. UI Automation
  failing or timing out is unknown too. Drive reads the system focus only.
  The field's value is never read.
- A browser (window classes `Chrome_*` and `Mozilla*`, also inside another
  app, or the frameworks `Chrome` and `Gecko`, which the window or its focused
  element names) builds its page's tree only once it is asked. While the page is not
  in the tree, or the focus is the browser's window, its pane or an empty
  document, SkyNet asks again for up to 1.5 s, and then the focus is unknown.
  With the page there, its body is an ordinary place to press keys.
- Not so in Firefox. Firefox 127.0 said that its page had the focus while the
  page's password input had it, and a key sent then went into that input
  (`tests/real_apps`; why was not found out). So in a Firefox window that holds
  a password field, a focus on the page is unknown, in Background and in Drive:
  the line is refused and the person is asked, also where the keys would only
  have scrolled the page. The same goes for a focus on a part of the page that
  takes no keys itself: everything but a text field, combo box, spinner,
  button, link, check box, radio button, slider, tab and menu item
  (`secure::takes_keys`). A row or an item of a list or tree and a cell of a
  table are not in that list, because a field can be inside them. Without a
  password field in the
  window these are ordinary places there too. Limit: when Firefox names one of
  the controls in that list while a password field has the focus, SkyNet
  believes it (never seen).
  Firefox 127.0 also reported a text of a page as an edit control named by the
  text, so there a field nobody can see beside a password field
  loses its name, as a text does in every app.
- How Gecko, Firefox's engine, is recognised (`secure::Engine`): by a window
  class `Mozilla*` or by the framework `Gecko`, either is enough. For the
  focus, in Background and in Drive: the class of the window the keys go to, of
  one around it or of a visible one inside it, the framework that window or its
  top-level window names,
  and the class and the framework of the focused element. For the names in the
  element list: the class of the top-level window or of a window inside it
  that the element is in, and the element's own framework. Only Firefox was
  checked (`docs/windows-verification.md`), not Thunderbird, Tor Browser,
  LibreWolf or another program with that engine.
- While Drive types a text, the focus is looked at again before each space and
  every 250 ms. A focus that was unknown at the start (a page as a whole) and
  still is, or that Firefox puts on a row or a cell, gets the whole password
  check again, at most every 250 ms and never
  past the end of the line, and only "no password field" lets the text go on
  (a check without an answer is made once more). In Firefox that is a search of
  the window each time, so a long text typed into a page as a whole takes
  longer there, and on a very large page it can reach the limit of 20 s and
  stop part way.
- Drive looks again right after each check, before the keys go out: a key or
  click of the user, a held modifier or another window in front since the
  check began stops the line.
- Unknown counts as a password field: the line is refused, and the brain asks
  the user, unless the user said yes. Each UI Automation search runs on a
  thread of its own with a 5 s deadline, and at most 3 run at once in one app
  (more in that app are refused at once; other apps are asked as ever),
  because UI Automation's own timeouts did not bound a window whose app did
  not answer: one search took 140 s. Stop and Esc twice end the wait at once.
- Cost: while the focus is unknown, each line that types costs one search of
  the window's UI Automation tree (one also where a browser engine draws its
  page in a window inside another, which took two), measured on the fixture only: about 20 ms
  with no other controls in the window, 0.6 s with 500 more and 1.9 s with
  2,000 more. A classic edit control decides from its style in a few
  milliseconds.
- Typed text is checked again before each part after a Tab or line break
  (100 ms after it, and 8 s for the whole line plus 200 ms for each later
  part. Past that it is unknown). A refusal says how many characters went out
  before it. The brain asks once and, on yes, sends only what was not typed
  yet. The checks and the typing of one line share one limit of 20 s
  (`keys::LINE_LIMIT`); the brain waits 30 s for a line's result.
- Limit: the check and the key are two steps. After a click, a Tab or a line
  break, and after an action by element number through UI Automation (press,
  focus or fill), the check waits 100 ms for the focus to settle, which
  narrows the gap and does not close it: an app that moves its focus later
  than that is not seen.
- Limit: UI Automation knows only what an app reports. A window with no UI
  Automation provider for its content (a remote desktop or VM console, a
  terminal asking for a password, a custom-drawn or Java UI) can answer "no
  password field" for one that is there. Only the fixture was run against
  this, not real browsers, UWP or WPF apps (`docs/windows-verification.md`).

**Scrolling.** A `scroll X Y DX DY` line gives pixels of the frame, DY > 0
down and DX > 0 right. The core turns pixels into wheel lines
(`plan::scroll_lines`, the same 40 pixels per line as on macOS), and a dry run
reports those lines, negative for down and right. Three lines are one wheel
notch, Windows' default (`plan::scroll_notches`): `scroll X Y 0 360` is 9
lines, 3 notches down. As a real wheel does, each wheel message (Background)
or input (Drive) carries one notch, 120 (`keys::wheel_deltas`). One line sends
at least one for an amount that is not zero, and at most 100 on each axis; of a
longer scroll the result tells how much is left (`observed.scroll_left`), and
the brain tells the model. Between two notches the app gets 2 ms, and Stop or
Esc twice ends the scroll there. In Background every notch goes to the control
the first one found; it is not looked for again, only checked (still the
app's, shown, not behind a dialog). How far a notch goes is up to the app and the
user's mouse settings; the distance in real apps was not measured.

**A line that ends part way.** Stop and Esc twice are looked at right before
every message a Background line posts, after everything that was asked of the
app for it; only the key up of a key that went down still goes out. When a line
ends because of the app (its window closed on the first press, a dialog opened
under a scroll), the error says what is known: `input: post: only part of the
line reached the app: ...` (or how many notches a scroll went), or
`off_target_window: nothing was sent to the app`. The loop that decides this is
pure (`background.rs`, `post_line`). Keys and buttons a line holds (`hold w`,
`hold mouse`) are reported as held, and come up in the window they went down in
on Stop, `release all`, a failed line, another target app and exit. After a
click, keys wait for the app to move its focus (250 ms at most for each
question, for 2 s after the click); where a browser engine draws the window the
focus never leaves it, so there they wait once.

A drag in Drive waits 50 ms after the press and then travels in 8 steps of
12 ms, as in the Python brain; Stop or your own input takes it back to where it
began and lets go there. Every point it passes has to be on the app (Private
mode) and not on SkyNet's own windows, checked before the press and again at
each step; so is the point of a scroll at each notch. Another window that comes
under a drag or scroll, or to the front of typed text, ends the line with
`input: post: only part of the ... went out: ...` as in Background.

**Where input is refused.** In Background a window that its app's own modal
dialog disabled gets no click and no key: keys go to the topmost window that
is enabled and is no tooltip, shadow or glow, and a point on a disabled
window is refused. So is a click on a window's frame (title bar, border, menu
bar, scroll bar), which a posted message does not reach: use the numbered
elements. A Store app's frame belongs to another process and counts as the
app in Drive. A key or button that Windows would not let go of (a `SendInput`
blocked by an elevated window) stays held and is let go of on a later poll;
until then Drive lines are refused. A window of an app that runs as
administrator is refused before anything is sent: Windows drops input for it,
and `SendInput` does not say so
([Microsoft's page](https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-sendinput)).
`PostMessage` does, so the client asks with a message that means nothing
(`probe::shuts_us_out`). Not tried with a real elevated window yet.

**An app that does not answer.** Reading an app's elements may take 8 s and an
element action 8 s, each on a thread of its own, so a hung app never holds the
session longer than that. Stop and Esc twice do not wait for it: they end the
wait at once (`bounded.rs`). An action that ran out of time, or was stopped,
says whether nothing was done or it may have taken effect. At most 3 such calls
run in one app, those given up on included; other apps are not held up. A
minimized window is asked to show itself again and waited for half a second at
most, and not asked while its app hangs: requests would pile up in the app and
all be done when it wakes, also after a stop.

**Elements that were not read.** One read takes at most 3,000 elements, 40
levels deep. When there are more, or a window of the app cannot be read, the
list the model gets says "more not listed" (`truncated`). When no window can be
read the read fails. A request goes on from the picture then, and the reason is
logged. The brain keeps its last list for the first two failures in a row, and
the next frame is read again. From the third, or when it has no list yet, it gets
an empty one marked `truncated`, which that of an app without elements is not.
From the third on the app is tried again after 1, 2, 4 and then every 8 frames,
and at once for a new request. While the list is empty a click by position has no
element name for the rule that asks before a "Delete" or "Send". A line by element number gets `stale_target`, so the
brain takes a fresh frame and goes on. The answer to `ax.query` has no such mark:
its list is just empty, and only the log says why.

Esc twice stops the session in every mode, and in Background it also releases a key or mouse button the agent holds, where the press went down. Takeover (user input interrupting
the agent) applies while commands run or the agent holds a key or button, in
Drive also while the brain plans or Live's model decides its next step, and
not in background or guide mode, as in the macOS app: the rest of the batch never runs and held keys are let go.
What the brain sent before it learned of a takeover or Stop is refused.

A line can act on a frame or element table sent up to two minutes ago (a
table less long when a large app changes all the time), so a model may think
for long on a screen that never stands still. A position on a frame more than
16 frames old whose region has moved since gets `stale_target`, and so does an
element number from more than 8 tables ago when the app has several elements
of that name. An element is read again right before a line acts on it. It must
still be there with the same role, name and place, in the same window, and in a
dialog also with the same title and text around it (only a percentage or a
countdown may go on, and not one in a question): an "OK" in the next dialog is not the one the safety check
judged. Any other change of a dialog's text gives `stale_target` too, also a
harmless one such as the file name in a progress line, except for a "Cancel";
the line can be written again for the new table. Of several alike, as in two
maximized windows, the one at exactly that place is acted on (`uia::locate`),
and the window that was compared is the one it is in. The one in the window
behind may be refused as `stale_target`: the check before it looks at the first
that fits, which is the one in front. Keys and text need no position, only a frame from the last two
minutes (or the newest one sent).

Windows takes a low-level hook away when it once answers too late, and tells
nobody ([Microsoft's page](https://learn.microsoft.com/windows/win32/winmsg/lowlevelkeyboardproc)).
So the hooks that see Esc twice and your own input are put in anew every 15 s,
the one before staying in for one more round so that no key falls in between
(`hooks::Renewed`). When that fails three times in a row the session stops.

Esc twice may not reach SkyNet while a window running as administrator
has focus: Windows does not pass input meant for an elevated window to a
non-elevated process's hooks. Click a normal window first, or close the
terminal running `skynet-windows`. The client says so before the first frame.

Drive mode needs a consent UI the headless binary does not have, so
`skynet-windows` refuses `--mode drive` today (TODO in
`clients/core/src/runner.rs`). The drive fixes above are tested with fakes on
any OS and, on a Windows desktop, by `tests/e2e_windows.rs`; none is
confirmed on a real desktop yet.

The session sends `platform: "windows"` in `session.create`, so the brain plans
ctrl shortcuts (`cmd` is the Windows key there), the safety gate confirms
Shift+Delete and checks other combos for risk, and typed text goes through
the Windows shell deny rules.

Coordinates: the client is per-monitor DPI aware (v2), so global points are
physical pixels of one virtual desktop and every display reports scale 1:
a monitor left of or above the primary has a negative origin, and monitors
at 100 % and 150 % share the same space. Frames (`plan::Mapping`), input
(`keys::absolute` over the virtual desktop) and the overlay
(`overlay_geom::to_layer`) map through it. Monitor ids stay with their
monitor while the process runs (display 1 is the primary at startup; a
monitor that comes back gets its old id, a new one the next), so a frame of
a monitor that went away is never mapped onto another.

SkyNet's own badge and drawings are kept out of its screenshots
(`WDA_EXCLUDEFROMCAPTURE`, Windows 10 version 2004 and later): the model sees
the app under them, and the badge's way to a click is no change of the screen.
Windows keeps them out of every capture, so other screen recorders and screen
sharing (Teams, OBS, the Snipping Tool) do not show them either. On an older
Windows they are in the pictures. Checked in the pixels of real captures on
Windows Server 2022 (the CI job); on Windows 11 only that Windows takes the
setting; on Windows 10 not at all.

Once a minute, while a task runs, `app.log` gets a line on the looks at the
screen: how many, how many found nothing new, and how long reading back,
putting together and encoding took. Numbers only.

Which monitor: the `skynet-windows` binary captures the primary monitor
(display 1) on the whole screen; `--private APP` picks, at startup, the
monitor showing the largest part of the app's topmost visible window and
stays there. The app (`skynet.exe`) follows the macOS rule: the pointer's
monitor when a request starts, and in Private mode the app's monitor frame
by frame or the one picked in Settings (`clients/app/README.md`).

## Tests

```
make test-windows      # every decision above, on any OS
make check-windows     # the real backends type-check for x86_64-pc-windows-msvc, warnings denied
make test-clients      # plus the real brain: tests/brain_platform.rs checks ctrl is planned for this client
```

`tests/e2e_windows.rs` runs on a real Windows desktop only (it needs
`SKYNET_WINDOWS_E2E=1`, and `SKYNET_PYTHON`, a Python for the test brain
`clients/scripts/fake_brain.py`): it starts that brain
with a scripted fake model and the fixture app (`src/bin/fixture.rs`: a Name
field, a Password field holding a known secret, a button), binds to the
fixture in Private mode, types into the field and presses the button through
UI Automation, and checks that the fixture saw the press, the secret never
appeared in any tree, every read and frame was the fixture's, a full-screen
frame is a JPEG of the primary display, and the hooks turn the user's Esc
twice into a stop while ignoring the agent's own tagged Esc. Hooks renewed all
the time lose no key and count none twice, a Drive drag is seen to travel, and
a Drive scroll ends at a stop.

Without those variables the gated tests print "skipped: ..." and pass, unless
`SKYNET_REQUIRE_E2E=1` is set: then they fail. The Windows CI job sets all of
them and runs both files on its runner's desktop.

`tests/e2e_background.rs` also runs on a real Windows desktop only
(`SKYNET_WINDOWS_E2E=1`, on a desktop that is not locked: on the lock screen
it stops with "the desktop is locked; unlock it and run again"). It checks
Background mode against the fixture app: input reaches the fixture while
another window is in front or covers it; the real pointer is not sent to a
point a line clicked, and no window the test started takes the foreground
(the foreground is sampled every 2 ms while a window is restored). A
foreground change to a window of another program, which the person may have
made, is reported in the output with a "note:" line and not failed, and so
is a pointer that moved elsewhere. `type #N` must leave the front window where
it is; it is also tried on a field with line breaks, a full one and a
read-only one. It also checks
minimized and restarted fixtures; plain keys and refused modifier shortcuts;
double click and held buttons; a held key that comes up; a line whose window
closes part way; a long scroll, whole and stopped part way; radio buttons; and the password field: never
read, listed or acted on by element, keys refused after a click on it unless
the user confirmed the line, a confirmed line refused at a plain field, a Tab
inside typed text that reaches it, a field that turned into a password field
after the tree was read, an unknown focus (typed only where the window holds
no password field), a window whose UI Automation never answers (refused after
about 5 s, and stopped at once by Stop), and what the unknown-focus check costs.
It reads what `client.state` tells as well: the focused control with its role
and name, a password field by its role alone, neither for another app in
front, nothing for an app that does not answer; and what one read costs. With `SKYNET_BRAIN_EXE`
set it also runs the real brain, including its question before typing into
the password field. Run it with:

```
$env:SKYNET_WINDOWS_E2E='1'; $env:SKYNET_BRAIN_EXE='<path to skynet-brain.exe>'
cargo test --locked --manifest-path clients/Cargo.toml -p skynet-windows --test e2e_background -- --test-threads=1
```

Its `real_apps` tests make the password checks again in apps that are not the
fixture: a WPF window, and a page of their own in each of Microsoft Edge,
Google Chrome, Brave and Mozilla Firefox that the PC has. Firefox gets the
first part only (the password is never read, and no key is typed without a
yes), because it does not tell which field of its page has the focus. Each
browser is started with a new, empty profile folder, without first-run pages
and without network, and is ended with everything it started. A browser that is not
installed is no failure: its test prints "skipped: ... is not installed" and
passes, also with `SKYNET_REQUIRE_E2E=1`. CI fails for every such line that
`scripts/ci/rust_skips.py` does not list with its reason (GitHub's runner has
no Brave), and `clients/scripts/desktop-checks.ps1` names those browsers in its
table.

`tests/capture_windows.rs` (same variables, same rules; it sends no input)
reads the pixels of real captures: the badge and the drawings are on screen
and in no frame, a Private frame holds the app alone at its place and is whole
after the window grew, a see-through window that never painted covers nothing
and holds nothing up (the frame shows the window below it, as the screen does,
whether this Windows has no picture of such a window or one with nothing in
it: the test asks Windows which, reads the screen too, and looks all the while
until the window paints), a see-through window that gives Windows its picture
itself shows the window below it as the screen does (drawn by the alpha of
each pixel, all solid, and with one colour cut out; where Windows has no
picture of such a window it has to be left out and the log has to say so), no
frame is older
than it says, and an unchanged app is neither put
together nor encoded again (with the times before and after). Run it with
`--test capture_windows -- --test-threads=1 --nocapture`.

See `docs/windows-verification.md` for what was checked and the known
limits.

## What has run on real Windows, and what is not confirmed

The real backends under `src/win/` run for real in the installed SkyNet app
and in the gated tests against the fixture app. `docs/windows-verification.md`
has the dates, builds and results; in short:

- On GitHub's Windows Server 2022 runner, which has a real, unlocked desktop
  with one monitor: every gated test (`e2e_background`, `e2e_windows`,
  `capture_windows`, `brain_platform`), for every pull request. A test that
  would skip fails there (the test of a browser that machine does not have,
  Brave, says so instead). The targets are the fixture, a page of the tests' own
  in Edge, Chrome and Firefox and a WPF window of their own, never another
  program of a person.
- On a Windows 11 PC, on 2027-01-02, at commit 0501992: `tests/e2e_windows.rs`
  passed 6 of 6 in two runs, and `tests/e2e_background.rs` 41 of 41 in two
  runs, after a first run in which 8 failed while other builds were running on
  the PC.
- On a Windows 11 PC, on 2027-01-02: the password tests of `tests/real_apps`
  with that page in Edge, Chrome and Brave and with the WPF window passed. In
  Firefox 127.0 the test of the other browsers does not pass (Firefox does not
  tell which field has the focus); a test of its own, that the password is not
  read and no key is typed without a yes, passed.
- On a Windows 10 PC, with the installed app (earlier builds): capture of the
  full screen and of one app's windows (Private mode, with Windows' yellow
  border), JPEG frames, UI Automation reads, Background messages posted into
  Notepad, the Esc-twice and Ctrl+Space hooks, the Guide overlay, the MSI and
  the setup programs.
- On a Windows 11 PC, on 2026-12-19, `tests/e2e_background.rs` against the
  fixture: all 21 tests passed at an earlier stage of the tree. The final
  tree has 23, and every one of the 12 starts of those 23 on record was
  blocked by a locked desktop (twice on the evening of 2026-12-19 and once on
  2026-12-20, on slightly older code, and nine times on 2026-12-20, on the
  final code): each had 22 stop at the "desktop is locked" check and 1, which
  does not need the desktop, pass. `clients/scripts/desktop-checks.ps1` runs them: it
  moves the real mouse and presses real keys, and asks before it starts.
- On a Windows 11 Pro PC (build 26300, one monitor, 100 % scaling), on
  2027-01-02, `tests/capture_windows.rs`: 7 of the 8 tests it had passed on
  commit 0501992 and the one about a window that never painted failed, twice
  the same way. Windows 11 sends a picture of such a window where Windows
  Server 2022 takes no capture of it, and SkyNet painted that picture as a
  black block over the window below. With that put right, and a ninth test
  for a see-through window that has drawn something, all 9 passed there on
  commit 2fe644d, in four runs in a row. In five of the eight runs before,
  while the change was made, the test about the badge stopped at its own
  check, because the mouse pointer was at an edge of the screen.
  `docs/windows-verification.md` has the pixels and the limits that stand.
- On a Windows 11 PC the 0.2.0 setup was installed, started and looked
  through (by 2026-12-21), and a newer build installed (2026-12-22).
- SkyNet's author has run version 0.2.0 on a real Windows 11 desktop with
  models from Anthropic, OpenAI, OpenRouter, Gemini and Groq, and tested many
  tasks that it finished (2026-12-22). Which features that used
  was not recorded; the task checks above are from earlier builds, on
  Windows 10.
- The code that is new since 0.2.0 has not been run on a person's desktop
  with real apps, a real microphone or real providers.

Not confirmed on a person's PC: Drive beyond its consent dialog (SendInput, takeover by
mouse moves, letting go on Quit, drags on mixed-DPI monitors, several
monitors) but for what `tests/e2e_windows.rs` does in the fixture, password
fields in other people's pages and apps, Esc twice and
Ctrl+Space with the current build, Live against a real Gemini or OpenAI
account, and the real-desktop tests on the code of 0.4.0 as released. What a
person can check, step by step:
`docs/owner-checks.md`. The OS-neutral modules listed above are tested with
fakes on any OS.

## Packaging

This section describes the older developer package of the headless client
with the Python brain. It is not what users install: SkyNet itself, the tray
app and the Rust `skynet-brain.exe`, ships as `SkyNet-Setup.exe`, around the
MSI built by `clients/scripts/build-msi.ps1` (see the repository README and
`../app/installer/README.md`). Of the Windows packages, CI
builds and publishes only that; nothing builds this older package or runs its install check any more.

`packaging/build-msi.ps1` builds `SkyNet-<version>-x64.msi` (WiX 5, pinned):
the release client in `bin\` (added to PATH), the python.org Windows
embeddable Python in `brain\python\` (version and SHA-256 pinned in the
script), the brain and its dependencies next to it, `skynet-brain.cmd`
to start it on loopback, and `skynet.cmd`, the Start menu entry.

- **What a user sees.** The installer shows the license, its progress and a
  last page that says where SkyNet was installed and that it is in the
  Start menu (WiX's UI extension, pinned to the WiX version). The Start menu
  entry "SkyNet" (all users) runs `skynet.cmd`. It first says that the
  Windows preview plans each task and shows what it would do, and does not
  click or type yet. It starts the brain in its own minimized window through
  `skynet-brain.cmd`, unless a brain already answers. It waits up to a
  minute for the connection check to pass (`skynet-windows --fake` with no
  task: fake backends, so the check installs no input hooks and captures no
  screen), then asks for tasks and runs each one with `skynet-windows` in
  dry-run. `cmd.exe` runs both launchers, so no new program ships for them;
  the build writes them with CRLF line ends. Apps and features lists SkyNet
  with links to the project and its issues, and removes it.
- **Install check.** `packaging/check-msi.ps1` is run by hand on a PC you can
  give to it, after the build. It installs the
  MSI silently and checks the Apps and features entry (name, version,
  publisher, uninstall command), the Start menu entry and its target, the
  installed files, and that the installed brain imports. Then it uninstalls
  and checks that the entry, the Start menu entry and the folder are gone.

- **Signed Python.** Windows Smart App Control, which runs only signed or
  reputable code, blocked the unsigned `_asyncio.pyd` and `_overlapped.pyd` of
  the earlier standalone CPython, so the brain could not start (public #810).
  python.org's embeddable Python is signed, and the build fails unless every
  `.exe`, `.dll` and `.pyd` in it has a valid signature from an exact,
  expected signer, matched by certificate thumbprint and common name: the
  Python Software Foundation for everything except `vcruntime140.dll` and
  `vcruntime140_1.dll`, which are Microsoft's: their own signature ("Microsoft
  Windows Software Compatibility Publisher"), or the Windows system catalog's
  ("Microsoft Windows"), which Windows can report instead because it ships the
  same DLLs. The SHA-256 pin on the archive fixes the files themselves. A
  failed check lists every file that did not match.
- **Hash-locked dependencies,** as the macOS DMG does: every dependency is an
  exact pin in `pyproject.toml` (with `pywin32`, mcp's Windows-only
  dependency, under a `sys_platform == 'win32'` marker), installed from
  `scripts/brain-lock-windows.txt` (`python3 scripts/dmg_brain.py lock`
  regenerates it with `uv pip compile --python-platform x86_64-pc-windows-msvc
  --generate-hashes`) with `--require-hashes --no-deps`, wheels only, from
  PyPI only, with `PIP_CONFIG_FILE` set to the null device and no `PIP_*`
  variable from the build machine. The build fails if the lock and the pins
  differ or if pip installed anything that is not an exact pin. The embeddable
  Python has no pip, so a host Python of the same minor version installs into
  its `Lib\site-packages` through a throwaway build venv, and the brain itself
  is built offline (`--no-build-isolation --no-index`) with the locked
  setuptools.
- **Only what the brain runs,** as the macOS DMG does (`PRUNE_SITE` in
  `scripts/dmg_brain.py`). setuptools is left out after the build: its
  unsigned launchers would ship, and its `distutils-precedence.pth` would run
  at every brain start. Of pywin32 only what mcp imports stays: `pywintypes`,
  `win32api`, `win32con` and `win32job` (with `_win32sysloader` and the
  pywintypes DLL). Pythonwin, COM, ISAPI, the service host, the demos, tests,
  headers and the other extension modules are left out. The build, and the
  install check on the installed copy, import these modules and fail if they
  do not load.
- **Still unsigned:** the client and the compiled parts of some dependency
  wheels (cffi, cryptography, msgpack, pillow, pydantic-core, pywin32,
  rpds-py, websockets). The build prints them; Smart App Control judges those
  by reputation.
- **Isolated brain:** `skynet-brain.cmd` runs `python.exe -I -B`, so user
  site-packages, `PYTHONPATH` and `PYTHONUSERBASE` cannot load code into it.
- **No build-machine paths:** the client is built with `--remap-path-prefix`
  for the checkout and the cargo home, pip installs with `--no-compile`,
  `direct_url.json` and the console-script launchers are removed, byte-code is
  compiled once with
  `python -B -m compileall -f -s <stage> -p brain\python --invalidation-mode unchecked-hash`,
  and the build fails if any staged file still names the checkout, the stage
  folder or the cargo home.

It builds a file; it does not sign, upload or publish. It is meant to run in CI
on every pull request, with Python 3.13 as the host (the workflow files are not
in this checkout).

```
pwsh clients/windows/packaging/build-msi.ps1 -HostPython python
```
