# SkyNet protocol

`skynet-protocol.v1.json` is the client-brain wire contract as JSON Schema
(draft 2020-12). One WebSocket per session at `ws://127.0.0.1:8765/v1/session`.
Each text frame is one JSON envelope `{type, id, session, ts, data}` and
validates against the schema; binary frames carry media with a 13-byte header
(`x-media`).

## What the file holds

- `$defs/Envelope`: the envelope, the list of event types, and which `data`
  schema each type uses. Brain frames always carry `id`, `session` and `ts`.
- One `$defs` entry per payload, with `x-events` (the event names that use it),
  `x-direction` (`client-to-brain` or `brain-to-client`), `x-swift` (the
  Swift type) and `examples`.
- `x-media`, `x-modes` (`dry-run` is the default), `x-capabilities`,
  `x-client-errors` and `x-observed-via`: the enumerations clients share.
- `x-draw`: drawing on screen (shapes, ink, the answer card): the lines, options,
  limits and user controls. The macOS client implements it, and so does the
  Windows app (`skynet.exe`: it sends the `draw` capability when its overlay
  started, and `draw.event` `cleared` on one Esc). The Linux client and the
  headless `skynet-windows` do not send `draw`.

`key-names.v1.json` is the one list of key names for `press`, `hold` and
`release` lines: each key, its other names (`del`, `pgdn`, `ctrl`) and the key
it presses on macOS, Windows and Linux. `delete` is forward delete everywhere;
the key that a Mac labels "delete" is `backspace`. The brain refuses a key its
system does not have (`fn` on Windows and Linux).

Unknown fields are rejected (`additionalProperties: false`), so a field added
on one side and not here fails the tests. The one field sent outside the
schema is `owner_token` (see below).

## Who checks it

| Implementation | Test |
|---|---|
| Python brain | `tests/test_protocol_spec.py`: the events the brain receives and emits match the spec, emitted keyword fields are known, every frame of a fake dry-run session validates, the media header and modes match |
| Swift client | `tests/test_protocol_spec.py` reads `Protocol.swift` (events, fields, JSON types, what may be null); `ProtocolSpecTests.swift` decodes every example into the Swift types |
| Rust clients | `clients/core/tests/spec.rs`: events, media header, modes, client payload keys, brain examples parse |
| Rust brain | `clients/protocol/tests/spec.rs`: every client example decodes for each of its events, every payload accepts all of its schema's properties and rejects unknown ones |

`make test-protocol` runs all four.

Each table of key names is checked against `key-names.v1.json`:
`tests/test_key_names.py` (Python brain, and `Keys.swift` as text),
`clients/brain/lines/src/keys.rs` (Rust brain), `clients/core/src/lines.rs`,
`clients/windows/src/keys.rs`, `clients/linux/src/keysyms.rs` and
`ParserTests.swift`. `clients/brain/server/tests/client_lines.rs` runs every
recorded line the brain accepts through the Rust clients' parser and compares
what it means. To add a name, change the list first; the tests then name every
table that lacks it.

## Changing the protocol

1. Edit the schema first, with an example for any new payload.
2. Update the brain, the Swift client and `clients/protocol/src/` (`lib.rs`
   for the clients, `brain.rs` for what the brain receives).
3. `make test-protocol`. A new optional field keeps v1; removing or renaming a
   field, or changing what a field means, needs v2 at a new path.

The client and the brain must be the same version: the Rust brain rejects
fields it does not know, so one from 0.2.0 or before refuses every element
table that carries the `unread` marker (`bad_event`). A newer brain accepts an
older client. Fields added since then are sent only to a brain that says it
takes them (`session.created.request_pointer`, below), so an older brain works
with a newer client as it did before.

## Rules every client keeps

- Dry-run is the default mode: plan every event, post nothing.
- Guide mode never acts: the client itself refuses every input-posting line
  (click, press, type, element lines) in a guide session, whatever the brain sends.
- `session.create.platform` (`macos`, `windows`, `linux`; absent: the brain
  assumes its own OS) tells the brain which keyboard to plan for: ctrl
  shortcuts on Windows and Linux, where `cmd` is the Windows or Super key.
- Full-screen capture is the default; Private mode binds to one app instance
  (pid plus start time) and fails closed (no window, no frame; a foreign frame
  or a reused pid stops capture for good).
- Accessibility reads only the bound target. Secure text fields and everything
  under them are never read or listed. With a target app, another app's name
  never goes to the brain (`client.state.frontmost_app` is the target's name or
  null), nor does another app's focus. Without one (full screen) both are told
  of an app whose window the captured display shows.
- Esc twice stops everything (`computer.input.nack` with scope `escape`). A client
  that draws clears its drawings on one Esc and says so (`draw.event` cleared).
- After a Stop or takeover (`computer.input.nack`) nothing the brain had
  already sent runs: `computer.commands` and `confirm.request` are refused until
  the label is Paused or Listening or the user asks for something new. The Rust
  client answers them as failed (`bad_command: stopped by the user`) and not
  approved; the macOS client leaves them unanswered. The Rust client also ends
  the refusal after 3 seconds when the label was already Paused (the brain sends
  a label only when it changes), and it refuses lines planned on a frame from
  before the stop also after Listening or a new request, until Paused or for 10
  seconds.
- Drawings never post input and are never drawn over a password field.
- A client without UI denies every `confirm.request`. The Linux client asks in
  the terminal it was started in, and denies when there is none, when no `yes`
  is typed within 30 seconds, and when it could not run the line anyway.
- The brain listens on loopback only unless the user opts into a remote brain.

## Password fields

A client that can tell whether the keyboard focus is a password field offers
the `focus.kind` capability in `session.create`. Before the brain gates a line
that types into the focus (Background and Drive only) it sends that client
`ax.query` with `focus: true`, and the client answers `ax.result` with no
elements and `focus`: `password`, `plain`, or `unknown` when it could not
check. The brain waits 7 s; no answer, no `focus` or a value it does not know
counts as `unknown`. A client without the capability is never asked.

`password` and `unknown` make the brain ask the user in the confirm pill
before any risk check, with confirmations off too (the reasons are `enters
text into a password field` and `SkyNet could not check whether this is a
password field`). The yes goes to the client as `secure_ok: true` on the
`computer.commands` line, and only then. Without it a client never posts keys
or text to a password field or to a focus it could not check: it refuses the
line with a fixed `bad_command: secure text fields are never ...` sentence,
and `observed.typed` on that result says how many characters of the line's
text it had sent already (0 when none; the text is never echoed). The brain
then asks and sends the line, or what is left of it, again with `secure_ok`.
With `secure_ok` the client still checks: at a focus it knows is not a
password field it refuses with `bad_command: not a password field: ...`. When
the question had only been "could not check" and nothing was typed, the brain
then runs the line through its gate again as an ordinary line. An element
action (`type #N`, `press #N`) on an element that is a password field is
refused whatever `secure_ok` says (`bad_command: secure text fields are never
read or typed by element`) and is never confirmed. The sentences are fixed
(`SECURE_FIELD_KEYS`, `SECURE_FIELD_UNCHECKED`, `SECURE_FIELD_ELEMENT` and
`NOT_SECURE_FIELD` in `clients/protocol/src/lib.rs`), and for a line that
types or presses keys a client's error is shown and kept only if it is such a
fixed sentence or a known code, else as `bad_command` or `failed`
(`safe_key_error`). The Windows app and `skynet-windows` implement this; the
Linux client does not offer `focus.kind`.

## Lines that went out in part

A line can end part way: a press closes the window the rest was for, a dialog
opens under a long scroll. A client that knows says so in `error`:

- `input: post: ...` when part of the line may have reached the app. The brain
  tells the model to look first and never plays the line again by itself.
- `off_target_window: nothing was sent to the app` when the point, or every
  window, was not the app's and nothing went out (`OFF_TARGET_UNSENT` in
  `clients/protocol/src/lib.rs`). `off_target_window` with nothing after it
  comes from older Windows clients, which also say it part way: the brain
  takes it for a line that may have acted.

A `scroll` longer than a client does in one line (100 notches, 12,000 pixels,
on Windows and Linux) succeeds with `observed.scroll_left`, the pixels it left
out as `[across, down]` with the line's signs. The brain tells the model. Both
are additions: an older brain knows `input: post:` and the code
`off_target_window`, and does not read `scroll_left`.

## The client's state and the pointer

`client.state` tells the brain what is held, which app is in front and what has
the keyboard focus (`ax_focus`: role and name, never a value; a password field
by its role alone). It is what lets the brain press Return without asking, and
notice that an opened app is not in front. A client that cannot tell what has
the focus leaves `ax_focus` out, and the brain then asks as for an unknown one;
the Windows app does so too for a focus in a dialog (its name does not say what
"OK" does), for a browser's page as a whole and in a window that is kept out of
screen captures. The Windows app and `skynet-windows` send it with each request,
0.12 s and 1.35 s after commands (the focus only then: it counts for the brain
only 1.2 s after a line that may have moved it) and, while the brain plans, when
a look once a second finds a change. When nothing runs nobody looks, and the
focus told last is taken back after 2.5 s. After `open` the app in front before
it is no longer told at once, before the line's result; so is what a failed line
made the client let go of, which the Rust brain then no longer counts as held.
The Linux client does not send it.

`pointer` on `input.text.append` and `input.audio.end` is where the pointer was
when the person asked, in the global coordinates of `session.create.displays`.
"click", "double click", "right click" and "scroll down" said without a target
land there, for that request only, through the same gate as any other line.
The client leaves it out over another display, over another app in Private mode
and over its own windows; "click" then says that the pointer is not over the
screen.

What the brain knows of the focus is always a little old, and the app may open a
dialog of its own meanwhile. So `ax_focus` has an `id`, and a line that nobody was
asked about because of that focus carries it as `expect_focus`. The client reads
the focus anew right before it posts (after the password-field check, and again
before each later part of typed text) and compares window, element, role, name
and process. When another element has the focus, or it cannot tell within a
second, it posts nothing more and answers `focus_changed: ...`; the brain then
asks the user, as for an unknown focus. With a key or button held the line
fails instead and is not sent again: the client let go of it, and the line
would be another one. A told focus vouches for one line only, and never for
text with a Tab or line break in it. In Drive the client also looks while it
types: before each space and every 250 ms. When the focus moved it stops with
`focus_moved: ...` (or the password-field refusal), and `observed.typed` says
how much was typed. A suggestion that is reported as focused (a list, tree or menu
item) stops nothing while the field the text goes to says itself that it has the
keyboard focus, or that it controls the list the item is in (`aria-controls`).

A client with the capability `focus.id` tells every focus with an `id`, or does
not tell it. The Rust brain then counts on nothing else for what a Return, Space
or spaced text presses; what it planned itself (a field that was clicked) does
not count. It waits up to 2.2 s for the report that follows the line before. The
Windows client reports a text field 0.25 s after a click or text, and any other
focus 1.35 s after a command.

A brain that reads both says `request_pointer: true` in `session.created`. The
Rust clients send neither to a brain that does not. One that sends
`expect_focus` says `expect_focus: true`; the Rust clients tell any other (the
Python brain) of a focus only when it is a password field.

## Other optional fields

All optional, so v1 stays v1:

- `error.detail`: more for a client to act on. With the Demo model's refusal
  (`code: dry_run_only`) it lists the providers whose key the brain has,
  comma separated (`openai,gemini`), never a key; with no key at all it is
  left out.
- `live.state.code` and `live.state.detail`, with `error` when Live is
  refused: a stable reason a client can match. `live_needs_consent` (this
  company is not in the list of those the user agreed to that the app gives
  the brain when it starts it, or speech stays on this computer and this
  provider was not allowed; `detail` is the company, `gemini` or `openai`, or
  the vendor's name for any other) or `missing_key` (`detail` is the
  environment variable the key is read from).
- `ax.query.focus`, `ax.result.focus`, `secure_ok` on a `computer.commands`
  line and `typed` in a result's `observed`, as above.

## The owner token (not in the schema)

`session.create` may carry `owner_token`, but the schema does not define it:
`SessionCreate` there has `additionalProperties: false`, so a `session.create`
that carries it does not validate against `skynet-protocol.v1.json`, and it is
not a field of the Rust `SessionCreate` type either. The Rust client core and
the macOS app add it to the JSON, and the brain removes it before it decodes
anything else of the event. The app that starts the brain gives it a fresh
random token (32 characters or more, in `SKYNET_OWNER_TOKEN`, read once and
removed from the environment) and presents the same token. A session that
presents it, compared in constant time, is the owner: its `drive_consent:
true` grants Drive (any other client gets Drive only when the brain's own
config allows it), its `confirmations: false` turns confirmations off (any
client may turn them on), and it may name any Live provider (any other client
only one the config allows, or a local one).

## The macOS client and these fields

The macOS client (`app/Sources/SkyNetCore/Protocol.swift`) does not implement
the optional fields above yet: it has no `secure_ok`, no `focus` on `ax.query`
or `ax.result`, no `focus.kind` capability, no `detail` on an error and no
`code` or `detail` on `live.state`. It does send `owner_token`. The brain asks
a client without `focus.kind` no focus question, so the password-field check
above does not apply to it. `tests/test_protocol_spec.py` requires every
Swift field to be in the schema and every required schema field to be in
Swift, but not every optional schema field, so these gaps pass it.

## Saved routines

A client that owns local routines advertises `routines` in `session.create`.
Wait for `session.created.routines == true` before sending `routines.set`.
That message replaces the named plans in this session only. An empty list
clears them. Registration never starts a task or reads another client's files.

In Private mode, the last `task.updated` for a successful, user-started
planner task can include a `routine` candidate. Offer it for review before
saving. A done status alone is insufficient. Each step names a role and
label, or explicitly returns control to the planner. A search step references
a one-based word in the original request. No element numbers, coordinates,
field values or raw typing commands belong in a routine. A single left click
can become a press on the named element under it. For other gestures the
element, when known, is only a hint for the planner.

The user can type or say `run <name>` in the same target app. An explicit Run
button sets `input.text.append.routine_only` to reject a missing routine
instead of treating the stale name as a new request. A unique,
enabled target in the current table goes through normal safety checks,
confirmation and client acknowledgment. An unresolved step passes the
original request and progress to the configured planner. A denial, a stop
or an uncertain acknowledgment ends the run. Guide never acts. Clients
without this capability keep the ordinary task flow.
