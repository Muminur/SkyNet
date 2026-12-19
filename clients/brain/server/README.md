# skynet-brain (Rust brain, phases B1 to B6)

The SkyNet brain in Rust: a loopback-only WebSocket server at
`ws://127.0.0.1:8765/v1/session` speaking protocol v1 like the Python
`skynet serve` (B1), the planner with real model providers (B2), the
decision backends, instant commands, memory, app notes and routines (B3),
voice (B4), Live mode (B5), and the MCP server and command line (B6). The
default planner is the scripted `fake:demo` (as in
`clients/scripts/fake_brain.py`), so it runs with no key and no network.

```
cargo run --manifest-path clients/Cargo.toml -p skynet-brain            # ws://127.0.0.1:8765/v1/session
cargo run --manifest-path clients/Cargo.toml -p skynet-brain -- --provider ollama:qwen3-vl:8b --decider local
cargo run --manifest-path clients/Cargo.toml -p skynet-brain -- models openrouter
cargo run --manifest-path clients/Cargo.toml -p skynet-windows -- --fake --text "show me a dry run"
cargo test --manifest-path clients/Cargo.toml -p skynet-brain --locked
```

The app that starts the brain may put a fresh random token (32+
characters) in `SKYNET_OWNER_TOKEN`: it is read once and removed from the
environment, and a session that presents it as `owner_token` in
session.create may turn confirmations off, grant Drive and pick any Live
provider; every other client can only make settings stricter than the
config (`drive_allowed`, `allowed_providers`).

`--host` must be loopback (127.0.0.1, ::1 or localhost); anything else is
refused. `--port 0 --print-port` prints `PORT <n>` and exits when stdin
closes (tests).

## Configuration

`~/.config/skynet/config.toml` (same keys as Python's config file), then
`./skynet.toml` in the working directory (which may not set keys,
endpoints, the model, the decider or safety settings: those keys are
dropped with a warning), then SKYNET_* environment variables, then flags;
`--config PATH` reads that file instead of both. TOML is parsed by
`toml.rs`, a hand-written subset (no dates, no arrays of tables) checked
against Python's `tomllib`. Environment variables and flags: `SKYNET_PROVIDER` (or
`--provider`), `SKYNET_DECIDER` (`--decider`), `SKYNET_MAX_TURNS`,
`SKYNET_MAX_TOKENS`, `SKYNET_FRAMES_PER_TURN`, `SKYNET_COORDINATE_SPACE`,
`SKYNET_RISK_THRESHOLD`, `SKYNET_RISK_TIMEOUT_S`, `SKYNET_CONFIRMATIONS`,
`SKYNET_STT_LANGUAGE`, `SKYNET_REASONING_EFFORT`, `SKYNET_OLLAMA_THINK`,
`SKYNET_<VENDOR>_BASE_URL` (e.g. `SKYNET_OLLAMA_BASE_URL`),
`SKYNET_ALLOW_CLEARTEXT_BASE_URL=1`, `SKYNET_DATA_DIR` (app notes and
catalog cache, default `~/.skynet`), `SKYNET_APP_NOTES`, `SKYNET_FAKE_UNRELIABLE`
(a seed: the fake planner's chunks repeated and reordered), `SKYNET_STT`
(speech to text, default `openai:gpt-4o-mini-transcribe`), `SKYNET_STT_EARLY`,
`SKYNET_PARTIAL_EVERY_S`, `SKYNET_LIVE_PROVIDER` (default
`gemini-live:gemini-4-live`), `SKYNET_GROUNDER` (Live's pixel grounder,
default `gemini-computer-use:gemini-3.5-flash-lite`, empty for AX only),
`SKYNET_LIVE_SILENCE_MS` (300), `SKYNET_ALLOWED_PROVIDERS` and
`SKYNET_ALLOWED_DECIDERS` (comma-separated: more specs a client may pick),
`SKYNET_CODEX_BIN` and `SKYNET_CODEX_EFFORT` (the ChatGPT plan),
`SKYNET_POINTER` (`dexter` or `dexter:ws://host:port/ws`), `SKYNET_DEXTER_URL`,
`SKYNET_DEXTER_KEY`, `SKYNET_DEXTER_ALLOW_CLEARTEXT`,
`SKYNET_POINTER_MAX_SECONDS`, `SKYNET_POINTER_MAX_PRESSES`,
`SKYNET_POINTER_GUARD_BOX` (the pointer lane).
Keys come from the vendors' usual variables: `OPENAI_API_KEY`,
`ANTHROPIC_API_KEY`/`CLAUDE_API_KEY`, `GEMINI_API_KEY`/`GOOGLE_API_KEY`,
`OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `AI_GATEWAY_API_KEY` (Vercel),
`OPENAI_COMPATIBLE_API_KEY`,
`DASHSCOPE_API_KEY` (Qwen Live), `TYPESAFE_API_KEY` (Jev).
`SKYNET_FAKE_SCRIPT_FILE` scripts `fake:` (one reply per turn, separated by
a line `---`), `SKYNET_FAKE_ANSWERS` the `fake` decider.

Providers: `openai:`, `anthropic:`/`claude:`, `gemini:`/`google:`,
`openrouter:`, `deepseek:`, `groq:` (Groq's OpenAI-compatible endpoint; the
apps offer `groq:qwen/qwen3.8-27b`, Groq's vision model, which takes at most
3 images a request), `openai-compatible:`, `ollama:`, `lmstudio:`,
`vllm:`, `vercel:` (AI Gateway; a streamed tool call becomes one command
line), `chatgpt:`/`codex:`, `fake:`. Deciders: `local` (offline), `structured:<provider spec>`,
`openai` (the Decisions API), `jev[:<model>]` and `jev:openrouter:<model>`
(TypeSafe System One), `nemotron[:<model>]` (Nemotron Decision on your own
server at `SKYNET_NEMOTRON_BASE_URL`, default http://127.0.0.1:8000/v1;
text only, no key), `fake`.

### HTTPS

`http://` (local model servers, the tests) runs on std alone. `https://`
goes through ureq 3.6.0 with rustls 0.23.49 on ring and Mozilla's roots
(webpki-roots 1.0.12): the `tls` feature, on by default, approved by the
user on 2026-12-16. It builds on the GNU toolchain without cmake or NASM.
Redirects are never followed. Live mode's `wss://` sockets use the same
rustls and roots under tungstenite (`wsclient.rs`), no further crate.
Without the feature, `https://` and `wss://` fail with a clear error and
nothing is sent in cleartext.

### On-device speech (`onnx` feature)

`speech.rs` holds what needs no runtime: NeMo's and Whisper's log-mel
front ends (own FFT and Slaney filters), the NeMo and Whisper tokenizers,
and greedy Parakeet TDT, Canary AED and Whisper decoding over a model
trait; all unit-tested. `speech_onnx.rs` runs the networks with ort
2.0.0-rc.10 (approved 2026-12-16) behind `--features onnx`, off by
default: ort's prebuilt ONNX Runtime exists for the MSVC toolchain only.
With Visual Studio's C++ tools installed it builds and the brain's tests
pass: `cargo +stable-x86_64-pc-windows-msvc test -p skynet-brain --features
onnx --locked`. On the GNU toolchain it type-checks with `cargo check -p
skynet-brain --features onnx,ort/alternative-backend`.
Without the feature an installed model reports NO_RUNTIME as before.
Measured on a 4-core Windows 10 PC (release build), a 4.1 s clip of
Windows text-to-speech: Parakeet v3, the default on-device model, 2.6 s
once loaded (10.6 s with the first load); Whisper small 14 s, word for word.
Both transcripts were right. `tests/local_speech_live.rs` reruns this on a
model and WAV of your choice. Parity with onnx-asr is not checked (it is
not installed here). The app should load the model in the background when
on-device voice is on (Windows app Phase 3).

### MCP and the command line

```
skynet-brain mcp                          # stdio
SKYNET_MCP_TOKEN=<32+ chars> skynet-brain mcp --http 127.0.0.1:8766   # POST /mcp, Bearer token
skynet-brain doctor [--ping] [--ping-spec SPEC]...
skynet-brain notes [--json] [list | add APP TEXT | remove APP | clear]
skynet-brain replay [RUN.jsonl | runs/]
skynet-brain bench [--provider SPEC] [--provider-n N]
skynet-brain run --text TEXT [--live [--yes-live] [--private APP]] [--client PATH]
```

A serving brain writes `~/.skynet/control-<port>.json` (a loopback port
and a random token) and answers one JSON line per request for the app
session connected to it (`control.rs`). `skynet-brain mcp` is its client
and offers `skynet_observe`, `skynet_run_task`, `skynet_task_status`,
`skynet_tasks`, `skynet_act`, `skynet_point`, `skynet_decide`,
`skynet_stop` and `skynet_set_mode` with Python's semantics (a caller's
provider or decider only within the config, `egress.rs`). With no brain or
no app, a local session answers in dry-run without screen frames (this
brain does not capture). HTTP is stateless Streamable HTTP on 127.0.0.1
only; every request needs exactly `Authorization: Bearer <token>`, and
`SKYNET_PORT` names the brain's port (8765).

`doctor` checks keys (names only), local model servers, the brain's port,
voice and Live; `--ping` sends a tiny request per keyed vendor. `replay`
reads a JSONL run log: this brain writes one per app session with
`--runs-dir DIR` (or `log_sessions = true` and `runs_dir`, also
`SKYNET_LOG_SESSIONS`, `SKYNET_RUNS_DIR`): task_start, turn, turn_done,
timing (each command's clocks) and run_done records, as Python's.
`bench` times providers (capture is the client's). `run` starts this brain
in-process and the Windows client (`--client`, `SKYNET_CLIENT`, or next to
this program) against it: dry-run by default; `--live` refuses scripted
models, asks you to type `live` (unless `--yes-live`), says Esc twice
stops it, and runs in Background mode (the headless client refuses Drive
until the app's consent flow exists).

### Live mode

`live.start` (optionally `{"provider": "...", "speak": true}`) connects one
realtime model; `live.stop`, Esc twice (`computer.input.nack` with scope
`escape`) or a provider disconnect end it, each with a `live.state`. The
model hears the microphone (media kind 2 goes to it while Live is on) and
sees frames (at most its fps while the user talks or a tool runs, one per
3 s otherwise, only when the picture changed), and acts through six tools:
`act` (command lines; `@"target"` and find refs become coordinates, a raw
coordinate is refused unless it lies within 16 px of something `find`
returned), `find` (AX tree via `ax.query`, then a choice question to the
decider, then the grounder), `check` (a yes/no to the decider on a frame
taken after the last action), `say`, `draw` and `task`
(delegate/add/status/stop). A batch holds the one acting turn and goes
through the gate, the mode and the acting lock like an Insert; a stop
cancels every running tool. A call the provider delivers again after a
reconnect is answered from memory, never run twice.

Backends: `gemini-live:` (setup, tool calls, session resumption across
`goAway` and drops), `openai-realtime:` (server VAD, `input_image` items,
the two newest kept), `qwen:` (experimental, never run against the live
API, as in Python) and `fake:fixture` (energy VAD and the FixtureApp
script: search for Jev, then open the second result). A client may pick
only the configured `live_provider`, one in `allowed_providers` or a local
one (`safety/egress.py`); Live stays off while voice stays on this
computer (`stt = whisper-local` or an on-device model).

## Layout

| File | Python reference |
|---|---|
| `server.rs` | `server/__init__.py` (Hub, listener) |
| `session.rs` | `server/session.py` (events, tasks, stop, labels, hints) |
| `planner.rs` | `brain/loop.py` and `server/dispatch.py` (turns, dispatch, WireSink) |
| `prompt.rs`, `prompt_text.rs` | `brain/prompt.py` (texts generated from it) |
| `provider.rs` | `providers/` (fake, openai_responses, openai_compatible, openrouter, deepseek, vercel, anthropic, gemini); `groq:` has no Python adapter |
| `chatgpt.rs` | `providers/chatgpt.py` (the ChatGPT plan through the user's Codex CLI) |
| `codex_trust.rs` | none (the Windows trust rule for the Codex CLI; Python trusts no Codex on Windows) |
| `http.rs` | `providers/_http.py` (SSE parsing, error text) |
| `decider.rs`, `decide_text.rs` | `decide/` (base questions, local, structured, openai_decisions, jev, nemotron, fake) |
| `gate.rs`, `risky.rs` | `safety/gate.py` (assess, risk, floor, fast path, ordered verdict, typed line), `decide/local.py` word lists; rules (deny, agent, keys) from `skynet-gate` |
| `config.rs` | `config.py` (keys, base URLs, checks), `cli._key_vendor` |
| `redact.rs` | `redact.py` |
| `catalog.rs` | `catalog.py` |
| `pyjson.rs` | Python's `json.dumps` formatting for prompt text |
| `instant.rs` | `instant.py`, `open_links.instant_link` |
| `stream_guard.rs` | `brain/stream_guard.py` (and `fake.unreliable`) |
| `acting.rs` | `safety/acting.py` (`~/.skynet/acting.lock`) |
| `app_notes.rs` | `app_notes.py` (`<data dir>/app-notes.json`, same format) |
| `routines.rs` | `tasks/routines.py`, `server/routines.py` |
| `toml.rs` | the TOML subset the config files use |
| `telemetry.rs` | `telemetry.py`, `clock.ActionTiming` (run logs) |
| `point.rs` | `point/` (dexter-server wire, gestures, DexterPointer), `cli.pointer_check` |
| `image.rs`, `privacy.rs` | `brain/loop.py` `_inspect` (Pillow crop, resize, JPEG), `server/dispatch.py` `crop_png`, `privacy.py` (frame guard) |
| `tasks.rs`, `frames.rs`, `jpeg.rs` | `tasks/__init__.py` (in memory), `capture/ring.py` |
| `stt.rs`, `audio.rs`, `voice.rs` | `audio/stt.py`, `vad.py`, `utterance.py`, `early.py`, `voice.py` |
| `local_speech.rs`, `sha256.rs` | `audio/local_speech.py` (catalog, install, checks) |
| `live.rs`, `live_text.rs` | `live/agent.py` (tools, pumps; prompt and tool table generated) |
| `live_backends.rs` | `live/base.py`, `fake.py`, `gemini.py`, `openai.py`, `qwen.py`, `providers/gemini_live.py` |
| `live_resolve.rs` | `live/resolve.py` |
| `wsclient.rs` | `websockets` client (ws:// and wss://) |
| `egress.rs` | `safety/egress.py` |
| `control.rs`, `mcp.rs` | `server/__init__.py` control channel, `mcp/__init__.py` |
| `cli.rs` | `cli.py` (doctor, notes, replay, bench, run) |
| `speech.rs`, `speech_onnx.rs` | onnx-asr's front ends and decoders (on-device speech) |

## Tests

All offline; every URL is http://127.0.0.1.

- `tests/client_parity.rs`: the six Rust client end-to-end runs of
  `clients/core/tests/brain_e2e.rs`, unchanged, against this brain.
- `tests/protocol.rs`: handshake rules, error events, the confirm flow,
  Guide mode, instant commands; every brain frame is checked against the
  protocol types.
- `tests/prompt_parity.rs`, `tests/redact_parity.rs`, the payload test in
  `tests/providers.rs`: Rust output against what the Python code produces
  for the same inputs. `tests/fixtures/python.json` (and `prompt_text.rs`,
  `decide_text.rs`) are written by `tests/fixtures/gen_fixtures.py`, which
  imports the pure Python modules from `src/` with the system Python and
  installs nothing: `python -I clients/brain/server/tests/fixtures/gen_fixtures.py`.
- `tests/providers.rs`: each adapter against a mock server replaying the
  API's stream and error shapes (Vercel's tool calls as command lines
  against Python's `tool_call_line`).
- `tests/chatgpt.rs`: the `chatgpt:` provider (`test_chatgpt_provider.py`):
  tool lines, turn input, the locked-down command line, sign-in categories
  and MCP lists against Python; the JSON-RPC client against an in-memory
  Codex (tool calls, other tools and approvals refused, interrupts, retries,
  timeouts, the MCP proof) and against a child process (the test binary
  re-run as a Codex stand-in that checks the lockdown on the wire).
- `tests/codex_trust.rs`: the Windows trust rule on a descriptor model
  (user folder, Program Files, the drive root, writers anywhere on the
  path, unreadable lists, NULL DACLs, deny, inherited and inherit-only
  entries, npm shims); a real-machine read is `#[ignore]`d.
- `tests/deciders.rs`: Jev (direct, with frames as assets, and through
  OpenRouter with inline images) and Nemotron (text only; bad replies fail
  closed) against a mock server; System One questions and answers against
  Python's `decide/jev.py`.
- `tests/gate_fast_path.rs`: the fast path (`test_gate_fast_path.py`):
  which lines skip the decider, a held key withdrawing it, field names
  against Python's `fast_name_ok` on every string of its tests; the
  "starts another agent" rule on one line and on the typed line.
- `tests/planner_e2e.rs`: the Rust client, this brain and `ollama:` against
  a mock model server, end to end.
- B3 parity (`fixtures/python.json` again): `instant_parity.rs` (every
  phrase of the Python instant-command tests, four contexts),
  `stream_guard_parity.rs`, `toml_parity.rs` (`tomllib`), `notes_parity.rs`
  (memory and history hints, Insert text, app notes), `routines_parity.rs`
  (field names, reading, resolving, catalog, recording).
- `tests/session_b3.rs`: over the wire, a routine replayed through the gate
  and handed to the planner, a second acting agent refused, memory, history
  and app notes in the prompt, needs_replan stopping a stale plan, and the
  Decisions request.
- B4: `audio_parity.rs` (levels, VAD, stop words, WAV, resampling against
  Python) and `voice_e2e.rs` (push to talk over the wire, `whisper-local`
  against a mock, the 120 s cap).
- B5: `live_parity.rs` (the resolver's matches, the Gemini setup message and
  socket URLs against Python) and `live_e2e.rs` (`fake:fixture` end to end
  with AX lookups and command batches; Gemini Live and OpenAI Realtime
  against local ws:// mocks that check setup, tools, frames, audio,
  resumption and a repeated call; refusals). Every Live frame is checked
  against the protocol types.
- B6: `mcp_e2e.rs` (the stdio MCP server against a running brain and a
  scripted app: observe, act, run_task, task_status, decide, set_mode,
  stop, an egress refusal; HTTP auth; doctor; run's refusals) and unit
  tests for the JSON-RPC handling, replay, notes and the timing table; a session's run log replayed (`tests/protocol.rs`).
- `tests/owner_token.rs`: only the owner token turns confirmations off
  and grants Drive; it never shows in debug output.
- `tests/pointer.rs` (`test_pointer.py`): a fake dexter-server on ws://:
  the masked capture and view, steps to lines, dry-run stopping after the
  first press, a denied line, the press limit, the guard box, an
  unreachable server; gestures and lines against Python; and a `point` line
  from the planner through the gate and the client end to end.
- `tests/draw_parity.rs` (against `python.json`, `draw`): Guide's verbs,
  which draw lines a client with or without `draw` gets and the draw
  budget's answers, `draw.event` feedback, and `copy`'s crop sizes.
  `tests/drawings.rs`: drawings over the wire in Dry-run, Background,
  Drive and Guide, element drawings, aliases, `clear`, `answer`, the
  budget, `draw.event` feedback, a client without `draw`, and `copy` (the
  PNG and the one clipboard notice). `tests/protocol.rs`: Guide pointing
  and drawing on the Rust client's overlay.
- `image.rs` and `privacy.rs` unit tests: the encoder round trip through
  the decoder, zoom sizes as Pillow computes them, lit-outside shares and
  the frame guard's hold, pass and trip.
- `tests/background_windows.rs`: Background on Windows over the wire. A line the client refuses (a shortcut with a modifier, a point outside the window, an element that takes no text, an app error) comes back as a hint and the model replans, up to two times in a row; a failed `uia: act:` or `input: post:` line is worded as maybe taken effect, not as not run. Safety denials, stops and secure fields still end the task. The model is told Background on Windows has no modifier shortcuts, instant commands with modifiers go to the model, and only typing is judged by the screen.
- Test brains run with a home folder of their own (USERPROFILE/HOME), so
  they never touch `~/.skynet` or the user's acting lock.

## What differs from the Python brain

- Not here: letting go of a held mouse button where it went down (the Background shortcut refusal is covered by `tests/background_windows.rs`); the CLI's
  own capture and input (`run` uses the client), `bench capture`, `bench
  live`, `update`, and doctor's macOS permission and agent-CLI
  checks.
- Refocusing (#236) is not ported: it belongs to the local terminal run
  (terminal confirmations, the OS front app); a session server has no
  terminal, and Python's server sessions do not refocus either. The Drive
  check that an opened app is in front (`_app_check`) is ported.
- Deciders: Rust deciders take no `state` (MCP's), so System One's
  `context` is always `{}`.
- ChatGPT plan (`chatgpt:`): on macOS and Linux a Codex CLI is trusted
  through POSIX owners and mode bits, as in Python. On Windows, where
  Python trusts none, the brain has its own rule (`codex_trust.rs`):
  `codex.exe` and every folder up to the drive root must be owned by, and
  writable only by, the user, SYSTEM, Administrators or TrustedInstaller
  (any write right for Users, Authenticated Users, Everyone or anyone else
  refuses; so do an unreadable access list, a NULL DACL and entry types the
  check does not know; deny entries are never credited). The one exception
  is Windows' default "Authenticated Users may create folders" on the drive
  root itself. An npm `codex.cmd` / `codex.ps1` shim is read, never run, and
  stands for the native `codex.exe` under its `@openai/codex` package's
  `vendor` folder, which is what is checked and started (never through
  `cmd.exe`). Doctor says why a Codex it found is not trusted. The
  app-server child is not killed at exit as Python's atexit does; it ends
  when its stdin closes with the brain.
- The pointer lane (`point.rs`, `point "..."` and MCP's `skynet_point`):
  dexter-server protocol 106 with this brain's own msgpack codec, Lane and
  gestures as Python's, frames cropped to the server's view with the
  cursor drawn and sent as JPEG at quality 50. As in Python, only a client
  bound to its target app (Private mode) gets a pointer. Python runs the
  pointer's lines on their own task while frames keep streaming; here a
  line runs between two frames (the stream pauses while the gate and the
  client handle it), and no acknowledgement timeout applies.
- `inspect` zooms (`image.rs`): the region is cut from the frame the line
  was planned on, enlarged up to 4x (longest side 640 px, bicubic as
  Pillow's resize) and sent with the next turn as JPEG at quality 80, from
  this brain's own small baseline encoder (4:4:4; Pillow uses 4:2:0), so
  the bytes differ from Python's; the AX chain under the region's centre is
  not added. Frames decode with zune-jpeg 0.5.17 (pure Rust, approved by
  the owner 2026-12-17).
- Drawings: a client that offers `draw` gets every draw line (Guide too),
  within the draw budget (12 a turn, 24 in 10 s, 8 kept, 2 answer cards a
  turn); a client without it gets only plain `circle`, `arrow`,
  `highlight` and `clear`, and the rest come back to the model as "not
  drawn" feedback. Drawings are never acted on or confirmed; a drawing the
  client could not show is feedback, and the run goes on. `draw.event`
  (Esc clears, dismissed, moved, paused) becomes the next turn's feedback,
  or the next task's hints between tasks. `copy X Y W H` sends the region
  of the turn's frame as a PNG (stored deflate blocks from this brain's own
  encoder, so the bytes differ from Pillow's; sizes are the same) and says
  once per task, outside Dry-run, that the clipboard changed.
- The frame guard (`privacy.rs`, `Session::set_frame_guard`) is ported:
  lit pixels outside the target's window rects (learned from `ax.query`
  answers per frame size) drop the frame and, once tripped, stop Live and
  the task. Like Python, only a bench installs one; the client's own window
  mask is what keeps Private mode private.
- Live: frames go whole (no changed-region crops for OpenAI Realtime) and
  the change gate compares bytes; no WebSocket proxy; Gemini's 1 fps cap uses wall time. On-device speech
  models install and check but do not transcribe yet (no ONNX runtime).
- Config: no HTTP proxy support; TOML dates and arrays of tables are
  refused; Python-only settings (capture) are read and ignored. Defaults are `fake:demo` and the `fake` decider.
- Gate: the fast path (`press #N` / `type #N` of one plain line on an
  ordinary named text field, no decider call; `risk_fast_path`,
  `SKYNET_RISK_FAST_PATH`) takes Python's roles, AXTextField and
  AXSearchField, so a client that names roles otherwise (the Windows
  client's `field`) always takes the normal path. A fast line goes out with
  `ax_only`; a client answer `ax_focus_failed` re-checks it the normal way.
  The "starts another agent" rule and backslash continuations are in
  `skynet-gate` (`agent.rs`). The decider timeout is the HTTP read timeout. Name checks fold the forms that
  matter (fullwidth, ligatures, case, marks, lookalikes) and read Unicode
  scripts by code point range, without full NFKC or name tables.
- Run logs: the `turn` record has no `context` (Python's leaves out
  private hints; this brain logs none), and timings have no app-response
  or feedback clocks (no screen-change watchers yet), so replay shows `-`
  there. Token counts are null.
- The model stream is read on the task thread and lines are gated as they
  are dispatched; the stream guard and the needs_replan watch (a thread per
  turn) are as in Python.
- Frames: the JPEG header is read, not decoded (except for `inspect` and
  the frame guard). A pixel line planned on an
  older frame counts as stale whenever the newer picture differs.
