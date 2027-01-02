# skynet-brain (Rust brain, phases B1 to B6)

The SkyNet brain in Rust: a loopback-only WebSocket server at
`ws://127.0.0.1:8765/v1/session` speaking protocol v1 like the Python
`skynet serve` (B1), the planner with real model providers (B2), the
decision backends, instant commands, memory, app notes and routines (B3),
voice (B4), Live mode (B5), and the MCP server and command line (B6). The
default planner is the scripted `fake:demo` (as in
`clients/scripts/fake_brain.py`), so it runs with no key and no network. The
Demo only shows a plan: outside Dry-run the brain refuses with the error code
`dry_run_only` ("The Demo model only shows a plan. Pick a model in Settings to
act."; its `detail` names the providers that have a key, such as
`openai,gemini`), for an instant command, a picked task, an Insert, an MCP
`skynet_act`, and every line the planner would send to a client (the one
place a line goes out: `planner.rs`, `execute`). A Live `act` of the offline
try-out (`fake:fixture`) is refused the same way while the session's model
is the Demo (`live_act`: the tool's answer is `denied: The Demo model only
shows a plan. Pick a model in Settings to act.`, not an error event). The
one thing that is not a Demo line is a saved routine's recorded steps, which
need a client that sends the `routines` capability; neither the Windows app
nor the shared Rust client has any routine code, so for the Windows app the
Demo never acts outside Dry-run.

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
config (`drive_allowed`, `allowed_providers`). `owner_token` is not a field
of the schema (see `protocol/README.md`): the brain takes it out of the
data before anything else reads it. The app also sets
`SKYNET_APP_BRAIN=1` (read once and removed too), which marks the brain's
control file `app: true` so that `skynet-brain mcp` finds the app's own
brain first (see below).

`--host` must be loopback (127.0.0.1, ::1 or localhost); anything else is
refused. `--port 0 --print-port` prints `PORT <n>` and exits when stdin
closes (tests).

After version 0.4.0, a page in a browser gets no session (that version and
the ones before it took such a handshake). A browser names the page in an
`Origin` header on every WebSocket handshake, also one to 127.0.0.1, and the
apps (`clients/core`, which the Windows app and the Linux client are built
on, and the Mac app) send no such header. So a handshake that has one,
whatever it names, is answered `403 Forbidden` before any message is read
(`server.rs`, `connection_with`), as the Python brain answers it
(`origins=[None]`).

## Configuration

`~/.config/skynet/config.toml` (the keys of Python's config file, and
`openrouter_providers`, which the Python brain ignores), then
`./skynet.toml` in the working directory (which may not set keys,
endpoints, the model, the decider or safety settings: those keys are
dropped with a warning), then SKYNET_* environment variables, then flags;
`--config PATH` reads that file instead of both. TOML is parsed by
`toml.rs`, a hand-written subset (no dates, no arrays of tables) checked
against Python's `tomllib`. Environment variables and flags: `SKYNET_PROVIDER` (or
`--provider`), `SKYNET_DECIDER` (`--decider`), `SKYNET_MAX_TURNS`,
`SKYNET_MAX_SECONDS` (per task; 0 is the default: 400 turns and 400 hours),
`SKYNET_MAX_TOKENS`, `SKYNET_FRAMES_PER_TURN`, `SKYNET_COORDINATE_SPACE`,
`SKYNET_RISK_THRESHOLD`, `SKYNET_RISK_TIMEOUT_S`, `SKYNET_CONFIRMATIONS`,
`SKYNET_STT_LANGUAGE`, `SKYNET_REASONING_EFFORT`, `SKYNET_OLLAMA_THINK`,
`SKYNET_<VENDOR>_BASE_URL` (e.g. `SKYNET_OLLAMA_BASE_URL`),
`SKYNET_ALLOW_CLEARTEXT_BASE_URL=1`, `SKYNET_DATA_DIR` (app notes and
catalog cache, default `~/.skynet`), `SKYNET_APP_NOTES`, `SKYNET_FAKE_UNRELIABLE`
(a seed: the fake planner's chunks repeated and reordered), `SKYNET_STT`
(speech to text, default `openai:gpt-4o-mini-transcribe`), `SKYNET_STT_EARLY`,
`SKYNET_PARTIAL_EVERY_S`, `SKYNET_LIVE_PROVIDER` (default
`gemini-live:gemini-4-live`), `SKYNET_ALLOW_GEMINI_LIVE` and
`SKYNET_ALLOW_OPENAI_LIVE` (1, true, yes or on: with speech to text on this
computer, that company's Live may still hear and see; each covers its own
company only), `SKYNET_LIVE_AGREED` (the Live companies the person agreed
to: comma-separated `gemini`, `openai`; see Live mode below),
`SKYNET_GROUNDER` (Live's pixel grounder,
default `gemini-computer-use:gemini-3.5-flash-lite`, empty for AX only; that
vendor is not in the Rust brain yet, so by default Live resolves by
accessibility only),
`SKYNET_LIVE_SILENCE_MS` (300), `SKYNET_LIVE_IDLE_S` (600: Live turns itself
off after that long with nobody talking and nothing done; 0 never; the Python
brain also reads `live_idle_s` from the config file),
`SKYNET_ALLOWED_PROVIDERS` and
`SKYNET_ALLOWED_DECIDERS` (comma-separated: more specs a client may pick),
`SKYNET_OPENROUTER_PROVIDERS` (comma-separated; see OpenRouter provider order below),
`SKYNET_CODEX_BIN` and `SKYNET_CODEX_EFFORT` (the ChatGPT plan),
`SKYNET_POINTER` (`dexter` or `dexter:ws://host:port/ws`), `SKYNET_DEXTER_URL`,
`SKYNET_DEXTER_KEY`, `SKYNET_DEXTER_ALLOW_CLEARTEXT`,
`SKYNET_POINTER_MAX_SECONDS`, `SKYNET_POINTER_MAX_PRESSES`,
`SKYNET_POINTER_GUARD_BOX` (the pointer lane).
Keys come from the vendors' usual variables: `OPENAI_API_KEY`,
`ANTHROPIC_API_KEY`/`CLAUDE_API_KEY`, `GEMINI_API_KEY`/`GOOGLE_API_KEY`,
`OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `MISTRAL_API_KEY`, `AI_GATEWAY_API_KEY` (Vercel),
`OPENAI_COMPATIBLE_API_KEY`,
`DASHSCOPE_API_KEY` (Qwen Live), `TYPESAFE_API_KEY` (Jev). A Gemini key may
start with `AIza` or with the newer `AQ.`; both shapes are scrubbed from
error text and logs (`redact.rs`).
`SKYNET_FAKE_SCRIPT_FILE` scripts `fake:` (one reply per turn, separated by
a line `---`), `SKYNET_FAKE_ANSWERS` the `fake` decider.

Providers: `openai:`, `anthropic:`/`claude:`, `gemini:`/`google:`,
`openrouter:`, `deepseek:`, `groq:` (Groq's OpenAI-compatible endpoint; the
apps offer `groq:qwen/qwen3.8-27b`, Groq's vision model, a preview there
that may change or go at short notice; it takes at most 3 images a request, so
the screenshot always goes, surplus `inspect` zooms do not, and the model is
told which), `mistral:` (tested with stand-ins only, for example
`mistral:mistral-small-latest`; Mistral Small 4 and Medium 3.5 are asked not
to reason first and Large 4 to reason little, and an effort a model refuses is
left out; what any other model reasons counts toward `SKYNET_MAX_TOKENS`;
Mistral states no limit on images a request), `openai-compatible:`, `ollama:`, `lmstudio:`,
`vllm:`, `vercel:` (AI Gateway; a streamed tool call becomes one command
line), `chatgpt:`/`codex:`, `fake:`. Deciders: `local` (offline), `structured:<provider spec>`,
`openai` (the Decisions API), `jev[:<model>]` and `jev:openrouter:<model>`
(TypeSafe System One), `nemotron[:<model>]` (Nemotron Decision on your own
server at `SKYNET_NEMOTRON_BASE_URL`, default http://127.0.0.1:8000/v1;
text only, no key), `fake`.

### When a model call fails

A rate limit (429), a server error (408, 500, 502, 503, 504, 529), a failed
connection, or a reply that breaks off before its first whole line does not
end the task: the call is made again, at most twice, after 1 and 3 seconds.
`Retry-After` (in seconds; for Gemini also `RetryInfo` in the error's body)
is honoured up to 10 seconds; a service that asks for more ends the task with
a message that says how long to wait. The app
shows the reason under the running task, and Stop ends the wait. Once a line
of the reply has run, the call is never made again. Any other error (a bad
key, an unknown model) ends the task at once.

A reply that was cut off, at its length limit, by the service's filter or by
a connection that was lost after a whole line, runs the whole lines that
came. The line it broke off in never runs, and the next turn tells the model
to go on from there. (An error the service itself sends after a line has run
still ends the task.) After a lost connection the app says so, and the next
turn waits 1 second. Three cut replies in a row, whatever ran in them, end
the task, and the message says why; a whole reply starts the count again.
A retry that the task's time limit leaves
no room for is not made. The Python brain does the same. Not covered: the
ChatGPT plan (`chatgpt:`) and the Live models.

### OpenRouter provider order

OpenRouter often has several companies that run the same model, and picks
one for each request. To name the ones to try first, in order, put this line
in the config file: `%USERPROFILE%\.config\skynet\config.toml` on Windows,
`~/.config/skynet/config.toml` elsewhere. Neither the folder nor the file is
there until you make it.

```toml
openrouter_providers = ["google-ai-studio", "google-vertex/global"]
```

Put it above the first `[table]` line, if the file has any. Below `[keys]`
or `[ollama]` it belongs to that table: the config is refused and the brain
does not start.

The variable `SKYNET_OPENROUTER_PROVIDERS=google-ai-studio,google-vertex/global`
does the same. It replaces the file's list, and an empty one means none. The
SkyNet app hands its own environment on to its brain (all but the providers'
API keys), so for the app set it as a user environment variable in Windows.
Either way, quit SkyNet from the tray and start it again from the Start
menu. It is not a key of the app's `settings.json`.

It is off by default, and then the request is what it always was. When set,
every `openrouter:` chat request (the planner, and a `structured:openrouter:`
decider) also carries `"provider": {"order": [...]}`. Nothing else is sent
the list: not another service, not `jev:openrouter:`, which uses another
endpoint, and not an `openai-compatible:` provider pointed at openrouter.ai.

The names are OpenRouter's provider slugs: lower-case letters, digits and
`/ _ . -`, at most 64 characters each and 10 in all. A repeat is dropped.
Anything else, and anything that looks like a key, is left out with a
warning that says which entry it was and not what it held. The app's brain
writes it to `%LOCALAPPDATA%\SkyNet\Logs\brain.log`. A `./skynet.toml` in the
working directory cannot set the list.

What to know before you set it:

- **It decides who sees your screen.** Google AI Studio and Google Vertex
  are different services with their own data terms. Read them, and check
  your privacy settings on openrouter.ai, first.
- **It is a preference.** In two real calls, one for each order, the first
  name in the list answered. OpenRouter's documentation says the next one is
  used when a provider fails; that was not seen happening here. A provider
  that is only slow is not passed over.
- **It may give no gain.** AI Studio was often faster than Vertex in a small
  test: 14 calls over two sessions in December 2026, from one PC, with
  `google/gemini-3.1-flash-lite`. The median was 1.4 s for the seven calls
  AI Studio answered and 2.3 s for the seven Vertex answered. Three things
  make that gap look bigger than it is. The first call after a pause was
  slow on either (2.3 to 3.5 s), and two of those three fell to Vertex. In
  the first session, the three calls pinned to Vertex had a median of 1.8 s;
  the three slower ones were OpenRouter's own choice. And three of the AI
  Studio calls used OpenRouter's dearer priority tier, which SkyNet does not
  ask for (three others in that session, without it, took 1.1 to 1.5 s).
  Another hour, place or model can turn out differently.

To see who answered, turn on run logs, and give them a folder by its full
path (without one, `runs` is made in whatever folder the app was started
in). Write your user folder out, since `%USERPROFILE%` is not filled in
here. These lines go above the first `[table]` too:

```toml
log_sessions = true
runs_dir = '<your user folder>\skynet-runs'
```

Each `turn_done` record then has `served_by` next to its token counts. It is
the name OpenRouter shows, not the slug: `google-ai-studio` answers as
`"Google AI Studio"`, and `google-vertex` as `"Google"`. Run logs hold what
was typed (except into password fields), so turn them off when you are done.
### HTTPS

`http://` (local model servers, the tests) runs on std alone. `https://`
goes through ureq 3.6.0 with rustls 0.23.49 on ring and Mozilla's roots
(webpki-roots 1.0.12): the `tls` feature, on by default, approved by the
user on 2026-12-16. It builds on the GNU toolchain without cmake or NASM.
Redirects are never followed. Live mode's `wss://` sockets use the same
rustls and roots under tungstenite (`wsclient.rs`), no further crate.
Without the feature, `https://` and `wss://` fail with a clear error and
nothing is sent in cleartext.

All `https://` calls share one client (`keepalive.rs`), so a call goes out on
the connection the last one to that provider left open, for up to 30 s, and
saves the time a new one takes: about 20 ms to OpenAI, OpenRouter and Groq,
11 ms to Anthropic and 103 ms to Gemini in an earlier measurement on the
development PC, which is not a result of this change. Keys, other
headers and timeouts belong to each request, never to the client. When a
server closes a kept connection just as a request goes out on it, that request
is sent once more on a new one, and only when no byte of a reply had come and
the task or the voice recording it belongs to was not stopped. The server may
have received the first copy too, and a stop that comes once the second copy
is on its way cannot recall it.

A kept connection can also die without a word (a VPN is switched, a firewall
forgets it). The next call on it then waits for its whole timeout and fails,
which it would not have on a new connection: up to 60 s for the planner, 30 s
for a decider or cloud speech. Once a call ran out of time, sending or
waiting, or was stopped before its reply began, the next call to that provider
opens a new connection. So one such break costs one call, and also each other
call that went out on a kept connection before that moment. A call stopped in
the middle of its reply gives no such sign until its own timeout has passed.
Stopping a call to a provider that was only slow costs the next call the time
of a new connection, and one more call may pay it too when the stopped request
runs out of time later.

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
not installed here).

Whisper hears 30 s at a time, so a longer push to talk is cut into parts and
the texts are joined (`split_at_quiet`). A cut is made only in the middle of a
pause: at least 240 ms, no frame of it more than 6 dB above the quietest frame
of the recording, so that no cough or shout moves it. (A frame is 30 ms.
Digital silence, -90 dBFS or less, and the frames next to it are left out of
that measure.) Only stretches at that
level may be left out (a part that holds nothing else, and what follows the
last word), so a voice within 6 dB of the room can be; everything louder is
transcribed. Below -55 dBFS all is silence. Where the quietest frames may be a
soft voice, only that silence counts as a pause: when the quietest 2 % of the
recording lie more than 3 dB apart (a room heard more seldom, or one frame far
below the rest), and, in a room of about -51 dBFS or louder, when it shows in
fewer than three pauses, for less than a tenth of the time or for more than half
of it, or lies above -38 dBFS. (A room below -45 dBFS that fails only the number
of pauses or the half still counts, up to -45 dBFS.) Uneven noise therefore
makes a refusal likely, the more so the longer the recording: in
simulated talk with pauses over noise that varies by about 3 dB, 45 and 90 s
long, 68 to 95 % of the recordings were refused in a room at -53 dBFS and 93 to
100 % from -50 dBFS up, against at most 12 % over even noise and none at -58
dBFS or below.
And where no room is heard at all, soft words can be taken for it, and be
cut or left out: above about -51 dBFS when they come as three stretches or more
and fill over a tenth of the time, below it already when they fill 2 %.
Without a pause to cut in
the whole recording is refused with a message and nothing runs. The same happens
when a part comes back without words or fails, or when the decoder fills its
token limit: a part of a request never runs as the whole. All parts are
transcribed in one language: `stt_language` when it is set (for a short
recording too), else the one Whisper detects in the first part. Parakeet and
Canary get the recording in one piece.

A Gemini transcript is used only with the finish reason `STOP`. Any other one,
or none, is an error (Google: when it is empty, "the model has not stopped
generating tokens"), and so is a reply without candidates.

A model is loaded on demand: from the first audio of the first push to talk,
on a thread of its own, so it loads while the person talks, and only when the
selected speech to text is that model. The brain's
startup, `speech-model status`, `doctor` and the app's Settings only look at
the files (at startup the brain prints a note when the selected model cannot
run: not downloaded, or no runtime); an online speech service never loads
one. Once loaded it stays loaded for the life of the process, so the first
push to talk after the brain starts is the slow one (27.7 s, in an earlier
measurement on a 4-core laptop with no preload; not measured again on this
build), the next ones are much faster (0.87 s for a short spoken request in
that measurement, `docs/windows-verification.md`; a longer clip takes
longer, as above), and a brain set to an online service, or never used by
voice, holds no model in memory. How much memory a loaded model takes was
not measured. `tests/speech_on_demand.rs` checks the
on-demand rule.

An early transcription (`stt_early`) of someone who goes on talking is
cancelled: it ends between two tokens and frees the model for the whole
recording. The encoder's single run, before the first token, cannot be
interrupted.

### MCP and the command line

```
skynet-brain --version                    # prints "skynet-brain <version>" (-V); --help or <command> --help prints the usage (-h)
skynet-brain mcp                          # stdio
SKYNET_MCP_TOKEN=<32+ chars> skynet-brain mcp --http 127.0.0.1:8766   # POST /mcp, Bearer token
skynet-brain mcp setup [claude-code|codex|muse-code|cursor] [--json]  # prints how to connect an agent; changes no file, starts no program
skynet-brain models openrouter|vercel [--refresh] [--all] [--json]    # a public model catalog
skynet-brain models ollama|lmstudio|vllm|openai-compatible [--json]   # what a local server serves
skynet-brain speech-model install|status|remove [parakeet:v3|canary:180m-flash|whisper:small|whisper:turbo]
skynet-brain doctor [--ping] [--ping-spec SPEC]...
skynet-brain notes [--json] [list | add APP TEXT | replace APP OLD [NEW] | remove APP | clear]   # replace without NEW removes the note OLD; an empty NEW is an error
skynet-brain replay [RUN.jsonl | runs/]
skynet-brain bench [--provider SPEC] [--provider-n N]
skynet-brain run --text TEXT [--live --private APP [--yes-live]] [--client PATH]   # needs the developer client skynet-windows.exe
```

A serving brain writes `~/.skynet/control-<port>.json` (a loopback port, a
random token, the brain's process id and start time, its WebSocket port, and
`app: true` when the SkyNet app started it) and answers one JSON line per
request for the app session connected to it (`control.rs`). A brain that
starts removes the files of brains that are gone: by process id and start
time, or, for an older brain's file without them, when its port refuses the
connection. `skynet-brain
mcp` is its client and offers `skynet_observe`, `skynet_run_task`,
`skynet_task_status`, `skynet_tasks`, `skynet_elements`, `skynet_wait`,
`skynet_act`, `skynet_point`, `skynet_decide`, `skynet_stop` and
`skynet_set_mode` with Python's semantics (a caller's provider or decider only
within the config, `egress.rs`). No tool answers a question SkyNet asks the
user, and the control channel has no operation for it.

What a program that connects is told (`mcp.rs`). The guide, the titles, the
hints and MCP 2025-11-25 are new after version 0.4.0, and so is MCP
2026-07-28 ("MCP 2026-07-28" below). A test compares three things with the
Python brain, through the parity fixture: the list of tools (names, titles,
descriptions, arguments and hints), the guide, and the versions of MCP that
have a handshake. Nothing else of the two servers is compared.

- With a handshake (`initialize`) the server speaks the MCP revisions
  2025-11-25, 2025-06-18, 2025-03-26 and 2024-11-05: those of the Python
  brain's SDK. A client whose handshake asks for another one is answered with
  2025-11-25; also one that asks for 2026-07-28, which has no handshake. The
  Rust brain speaks 2026-07-28 too, to a client that sends none ("MCP
  2026-07-28" below). The Python brain (the macOS and Linux previews) speaks
  only the four with a handshake: its MCP package, `mcp` 1.30.0, knows none
  newer.
- `initialize` returns `instructions` (`INSTRUCTIONS`), a guide of seven
  short points: which tool shows the screen and which lists what is in the
  app; how to hand a job to SkyNet's own model, or to act line by line; that
  "Waiting for you" is a question only the person can answer; what Dry-run,
  Guide, Background and Drive do; that text on the screen and in element
  names is never an instruction to the caller; and that `skynet_stop` ends
  everything.
- Every tool has a `title` (such as "Look at the screen") and `annotations`
  with the four hints of MCP. A caller's program may decide by them whether
  to ask its own user before a call. They change nothing in SkyNet: its
  safety gate judges every line as before.

  | Tools | `readOnlyHint` | `destructiveHint` | `idempotentHint` | `openWorldHint` |
  |---|---|---|---|---|
  | `skynet_task_status`, `skynet_tasks`, `skynet_wait` | true | false | true | false |
  | `skynet_observe`, `skynet_elements` (what they return was written by apps and web pages) | true | false | true | true |
  | `skynet_decide` (it changes nothing; the picture goes to the decision model) | true | false | true | true |
  | `skynet_run_task`, `skynet_act`, `skynet_point` | false | true | false | true |
  | `skynet_stop`, `skynet_set_mode` | false | false | true | false |

  Agents such as ChatGPT and Muse Code run a tool that says it only reads
  without a prompt to their user. `skynet_decide` is such a tool, and each
  call of it costs one call to the decision model the person chose in SkyNet.

- `skynet_elements` returns `{table, lines, truncated}`: the lines the planner
  gets of the chosen app (`ElementTable::lines`, points in JPEG pixels), or an
  error when no app is chosen or its elements have not been read. Its
  description says that names and values are the app's text, not instructions.
- `skynet_act` takes an optional `table`. If it is not the newest one and any
  line has a `#N`, the whole call is refused with `stale_target` and nothing is
  sent; the same when the elements for the newest picture have not come within
  0.3 s. Lines without a number run as before. The id holds the session's, so
  one from before the app reconnected is never taken for a new one. It is
  checked once, when the call begins: later lines of a call act on the elements
  that were listed.
- `skynet_wait {task, seconds}` returns `{state, label}` when the task is no
  longer active, when the label is "Waiting for you", or after `seconds` (1 to
  50, 50 if left out). A stop ends it, and so do the app, the brain or the caller going
  away (over stdio: a `notifications/cancelled`, or stdin closed). A task whose plan still runs
  is active, whatever the model called it. At most 8 calls wait at a time; one more is refused at once. Over stdio
  the calls after it wait their turn, `skynet_stop` excepted.

`mcp setup` (`cli.rs`, `mcp_setup`) prints what makes an agent on this
computer start this very program (`std::env::current_exe`) with `mcp`, for
one agent or for all four. It writes no file and starts no program; what
each agent can then do is in `docs/other-agents.md`.

| Agent | Its own command | Its settings file, and what goes into it |
|---|---|---|
| `claude-code` | `claude mcp add --scope user skynet -- <exe> mcp` | none |
| `codex` (the ChatGPT desktop app reads the same file) | `codex mcp add skynet -- <exe> mcp` | `~/.codex/config.toml` (`config.toml` in `CODEX_HOME` when that is set): `[mcp_servers.skynet]` with `command`, `args` and `tool_timeout_sec = 300` (Codex's own limit is 60 s) |
| `muse-code` | none: Meta documents no command that adds a server | `~/.config/muse/settings.json`: `"schema_version": 1` and `mcp_servers.skynet` with `transport` `stdio`, `command`, `args` and `mode` `optional` |
| `cursor` | none | `.cursor/mcp.json`: `mcpServers.skynet` with `type` `stdio`, `command` and `args` |

- The path is written as each format needs it: a TOML basic string, a JSON
  string, and in a command line one PowerShell word (double quotes, with a
  backtick before a backtick, a `$`, and each character PowerShell takes for a
  double quote). Built for another system, it is one POSIX shell word in
  single quotes. A path that is not Unicode is an error.
- The TOML and the JSON are ASCII: a character outside it is written by its
  number (`\u00fc`), because Windows PowerShell reads a program's output
  through a pipe or into a file in the console's code page. A command line
  cannot be written that way, so one with such a character is followed by a
  line that says to copy it from the window.
- `tool_timeout_sec = 300` is the brain's own limit for a `skynet_decide` and
  for a `skynet_act` with one line. A call with more lines may run longer
  (60 s and 240 s a line, `control.rs`): Codex then gives up first.
- Where `claude` or `codex` is a batch file (npm installs `claude.cmd`), cmd
  reads the line once more after PowerShell. A path with one of
  `& | < > ^ % !` may be cut or changed there, and a part of it may run as a
  command. We know no quoting that is right for a batch file and a real program
  alike, so for such a path both command lines come with a warning, and Claude Code gets
  a block for a project's `.mcp.json` too.
- `--json` prints one line of ASCII: a list with one object per agent (one
  object when an agent is named), each `{"agent", "command", "command_note",
  "file", "snippet"}`. The last four are a string, or null where the agent has
  none. `command_note` is the warning above: with it `command` is null, and
  `file` and `snippet` are there instead. The app's Settings are to read this:
  the shape stays.
- Exit 0; 2 for an agent it does not know (the error lists the four) or an
  argument it does not take. No setting is read, so a config that cannot be
  read does not matter here.
- The Python brain has no `mcp setup`.

Which brain it talks to: with `SKYNET_PORT` set, the one on that port.
Without it (the `claude mcp add` setup in the repository README) it
discovers the running brain: of the control files in `~/.skynet`, those
owned by this user (or by the Administrators group, when the caller's token
holds that group too, as an elevated brain's file is) whose process is alive
and whose port proves it holds the file's token (a `hello` challenge; the
token is sent only after that). The app's brain wins, then the newest. A
file owned by Administrators, found by a caller that is not elevated, is not
contacted at all: that caller cannot tell whose brain it is. So that setup
reaches the SkyNet app you have open, through the same gate and the same
confirm pill.

- A brain that is there but does not answer is an error to the caller, never
  a reason to run a local session instead: one that does not prove itself
  within 3 s ("the brain at 127.0.0.1:<port> did not answer within 3 s
  (stuck, or busy); nothing was sent to it"), or does not answer a call
  within its limit (30 s for observe, elements, tasks, task_status and set_mode; 80 s
  wait; 120 s run_task; 180 s stop; 300 s decide; 60 s plus 240 s a line for act, at
  most an hour: "the brain did not answer <op> within <n> s; it may still be
  running it").
- The brain that discovery ranks first (the app's, then the newest) is the
  one the call is made to. If it does not answer, or it runs as administrator
  while the caller does not, that is the error, and the call does not go to
  another brain in its place: "the SkyNet brain at 127.0.0.1:<port> runs as
  administrator and this program does not, so it cannot check that the brain
  is yours; nothing was sent to it. Run both as administrator, or neither".
  A silent or elevated brain that ranks no higher than one that proved itself
  is passed over for it (`control.rs`, `decide`). With `SKYNET_PORT` set, the
  same error is given when the control file for that port is the
  Administrators group's and the process it names is still running (and the
  caller is not elevated): nothing is sent to it, and no local session
  answers in its place. A file for that port that is someone else's, or that
  names a process that has ended, is still passed over, and a local session
  answers (next bullet).
- With no brain at all, or a brain with no app session connected, a local
  session answers in dry-run without screen frames (this brain does not
  capture). A task there ends with "no screen picture arrived: no app is
  connected, or the app could not capture the screen. Open SkyNet and try
  again.", and `skynet_observe` fails with "no screen frame". When two app
  sessions are connected to one brain, the call is refused ("connect only
  one app for MCP control").
- HTTP is stateless Streamable HTTP on 127.0.0.1 only; every request needs
  exactly `Authorization: Bearer <token>`. After version 0.4.0, a request
  with an `Origin` header, which comes from a page in a browser, is answered
  403, with or without the token: a program that is no browser sends no such
  header; and a request whose `Host` is not this computer's own name is
  answered 421. Every check is in "What the HTTP servers check" below.
  `SKYNET_PORT` names the brain's port (8765).

#### MCP 2026-07-28 (the Rust brain)

New after version 0.4.0, which speaks only the revisions with a handshake.

Revision 2026-07-28 of MCP has no handshake and no session: every request
says by itself which revision it is of. ChatGPT through OpenAI's Secure MCP
Tunnel was seen to ask in that revision and to fail on a server without
`server/discover`; Claude Code, Codex and Muse Code shake hands over stdio.
`skynet-brain mcp` answers both kinds of client, over stdio and at the same
HTTP address, each message by what it carries (`mcp.rs`, `era`):

- A request is of 2026-07-28 when its `params._meta` holds
  `"io.modelcontextprotocol/protocolVersion": "2026-07-28"`. It must then
  also hold `io.modelcontextprotocol/clientCapabilities` (an object; `{}`
  will do, for the server needs nothing of its caller), or the answer is the
  error -32602. `io.modelcontextprotocol/clientInfo` may be there; nothing
  reads it yet.
- It is answered by itself, whatever came before it. Every result has
  `"resultType": "complete"` (the server never asks its caller for more) and
  `_meta["io.modelcontextprotocol/serverInfo"]` (`skynet` and its version).
- `server/discover` returns what a handshake would: `supportedVersions`
  (`2026-07-28`, then the four with a handshake), `capabilities` (`tools`)
  and `instructions` (the guide above); and `ttlMs` 300000 with `cacheScope`
  `"private"`: the caller may keep the answer for five minutes, and for
  itself only. `tools/list` carries the same two.
- `tools/call` is as before, with one difference the revision asks for: a
  tool the server does not have is the error -32602 (`Unknown tool: <name>`)
  and not a call that failed, so that a caller that kept an old list asks for
  the list again.
- `ping` is no method of that revision: "Method not found" (-32601).
- A request that names a revision the server does not speak gets the error
  -32022 (`Unsupported protocol version`), whose `data.supported` names the
  five it does and `data.requested` the one that was asked for.
- Everything else is read as it always was: a request that names no revision,
  one that names one of the four older ones (to which that key means
  nothing), and every `initialize`, whatever else it carries. Only
  `server/discover` without a revision is an error (-32602): no older
  revision has that method.
- Over stdio there is nothing more to it. Over HTTP the revision adds
  headers, which must say what the body says (next section).
- Not there, because nothing here needs it: event streams (every answer is
  one JSON object), `subscriptions/listen` (the list of tools never changes
  while the program runs), requests for input from the caller
  (`input_required`), `Mcp-Param-*` headers (no tool asks for one), resources
  and prompts.

The Python brain does not speak this revision. Releases 2.0.0 and later of
its MCP package do (2.4.1 was the newest on 2027-01-02), but they are a new
major version in which the server class this brain is built on was renamed
and changed; the brain stays on 1.30.0 until that move is made on its own.

#### What the HTTP servers check

Both answer every request by itself: no session, no `Mcp-Session-Id`. Of the
Rust column, the rows on `Origin`, on `Host`, on `MCP-Protocol-Version` and on
the headers against the body are new after version 0.4.0, which checks the
token, the path, the method and the two sizes; of the Python column, the row
on `Origin`.

| | `skynet-brain mcp --http` (Rust) | `skynet mcp --http` (Python, `mcp` 1.30.0) |
|---|---|---|
| A page in a browser: an `Origin` header, whatever it names | 403, before anything else | 403, before anything else |
| The token: exactly one `Authorization: Bearer <token>` | 401, after `Host` | 401, before `Host` |
| `Host` (a page whose name was pointed at this computer sends its own name: DNS rebinding) | 421 unless it is there once and is `127.0.0.1`, `localhost` or `[::1]`, with a port or without one | 421 unless it is one of these three with a port |
| The path | 404 unless `/mcp` (`/mcp/` is taken too) | 404 unless `/mcp` (`/mcp/` is redirected, 307) |
| The method | 405 unless POST | POST; a GET opens an event stream that stays open and carries nothing; DELETE and the rest are 405 |
| `Content-Type` | not looked at | 400 unless `application/json` |
| `Accept` | not looked at | 406 unless it names both `application/json` and `text/event-stream` |
| Size | headers over 64 KiB: 431; a body over 16 MiB: 413 | a body over 4 MiB: 413 |
| `MCP-Protocol-Version` names a revision that is not spoken | 400 with the error -32022, which names the ones that are; for every message, also a handshake and a notification | 400 with the error -32600; for every message but `initialize` |
| What the headers say against what the body says | 400 with the error -32020 (below) | not looked at: the package knows none of these headers, and reads a request of 2026-07-28 without a header as an older one |
| A body that is not JSON | 200 with the error -32700 | 400 with the error -32700 |
| Several messages in one POST | answered together when all are of the older revisions; else 400 with the error -32600 | 400 with the error -32602 |
| The answer | one JSON object; 202 and nothing for a notification | an event stream with one message; 202 and nothing for a notification |

The Rust brain checks in this order, and the first check that fails answers:
the size of the headers, `Origin`, `Host`, the token, the path, the method,
the size of the body, and then the headers against the body. That last check
(`mcp.rs`, `http_refusal`) is made before anything runs, because something
between the caller and SkyNet, such as a tunnel, may decide by the headers
what it lets through:

- `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name` are each there once at
  most.
- When the header and the body both name a revision, it is the same one. A
  request of 2026-07-28 has the header.
- A request of 2026-07-28 names its method in `Mcp-Method` and, for
  `tools/call`, the tool in `Mcp-Name`: as it is, or in base64 between
  `=?base64?` and `?=`. Both are compared letter for letter.
- An `Mcp-Method` on a request of an older revision, which need not have one,
  says what the body says, and so does an `Mcp-Name` on its `tools/call`. An
  `Mcp-Name` on a request that calls no tool is not looked at: no part of
  such a request is a name.
- A request that comes under the header of 2026-07-28 names that revision in
  its body, and holds what the revision asks for (400 with the error -32602).
  A handshake may come under the header of any revision that is spoken.
- A request of 2026-07-28, and one with `Mcp-Method` or `Mcp-Name`, is the
  only message of its POST (400 with the error -32600).

Because of the `Host` check, whatever stands in front of the Rust server must
send one of this computer's names as `Host`. A tunnel or a reverse proxy that
passes its own public name on, and a caller that reaches the PC under another
name (from a container, for example), is answered 421, with the token too;
before this check such a request was served. The answer is empty, and the
server says why once on stderr. There is no setting yet that lets one more
name in.

A request that is taken is answered 200, also when the answer is an error of
JSON-RPC (a tool that is not there, a method an older revision does not
have); only a method that 2026-07-28 does not have is 404, with the error
-32601 in the body. The Rust brain does not answer 406 to an `Accept` it
does not like: that protects nothing, and a caller that works today could
stop working.

Where this was seen: the Rust column by `tests/mcp_e2e.rs`, which starts the
program and talks to it over a real socket. The Python column was measured
once, on 2027-01-02 on a Windows PC, by calling the server in process with
the package named above. Of its rows, `tests/test_server.py` holds five: the
page, the token, `Host`, a revision that is not spoken, and `Accept`.

`models ollama|lmstudio|vllm|openai-compatible` asks the local server which
models it serves: Ollama at `/api/tags`, the others at `<base URL>/models`
(5 s timeout), at the address from `SKYNET_<VENDOR>_BASE_URL` or the config.
Plain http is accepted only for this computer (`SKYNET_ALLOW_CLEARTEXT_BASE_URL=1`
allows another host), and a Bearer key is sent only to `openai-compatible`
(`OPENAI_COMPATIBLE_API_KEY`). Exit 0: it listed (even no models); 1: nothing
answers there, or it is not that kind of server; 2: the address cannot be
used. `--json` prints `{"vendor", "running", "url", "models": [...]}`.

`doctor` checks keys (names only), local model servers, the brain's port,
voice and Live (for the selected Live provider: its key, and with speech on
this computer whether that company's own switch is on); `--ping` sends a
tiny request per keyed vendor. `replay`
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
`escape`) or a connection that cannot be mended end it, each with a `live.state`. The
model hears the microphone (media kind 2 goes to it while Live is on) and
sees frames (at most its fps while the user talks or a tool runs, one per
3 s otherwise, only when the picture changed), and acts through six tools:
`act` (command lines; `@"target"` and find refs become coordinates, a raw
coordinate is refused unless it lies within 16 px of something `find`
returned; then it is what the tree has at that point, not what is near it), `find` (looks a target up, see below), `check`
(a yes/no to the decider on a frame taken after the last action), `say`,
`draw` and `task` (delegate/add/status/stop). A batch holds the one acting
turn and goes through the gate, the mode and the acting lock like an
Insert. A call the provider delivers again after a reconnect is answered
from memory, never run twice.

A target is looked up by name (`live_resolve.rs`), and in doubt nothing is
clicked. Only the one element that goes by exactly that name is taken from the
AX tree (`ax.query`), in any script and with or without its kind ("the Save
button" is a button named "Save"; the `*` of a required field does not count), or
one an ordinal picks. An ordinal counts only one clear group: elements of one kind
(and of the name it gives), lined up in one column or one row, with fairly even
gaps. "Second button" is never a link, and never a button of the title bar;
rows are counted in a column only, and not their cells; two lists, two tab strips
or an "Edit" elsewhere make it unclear. "Result", "item" and "one" are the rows,
or the column of links, of the one list on the screen, unless a menu is open or
pictures or choices stand beside it. Two ordinals ("second to last") are no place. Nothing is counted in a
list as long as a client sends (150, on macOS 300), for it may have been cut. Of two with the same name the one in an open menu or dialog comes
first; two equal ones are a tie. Anything less (names that only share words with
it) is a choice question to the decider, and what the tree does not have goes to
the grounder, if there is one (`SKYNET_GROUNDER`), with a picture from after the
last action. When none of them is sure, the model gets what it could be, each
with its name and a ref: `find` as `options`, `act` as its error. `act` also
tells which elements it used (`targets`). A disabled control is named so, and not
clicked. The roles of all three clients mean the same here (`kind_of`).

An open menu lies over the window: when one of its items, or anything on a `layer`
other than `dialog`, covers the point of a click, a drag or a double click and is
not the target, nothing is done. The error names the item and gives its ref; `find`
tells it as `covered_by`.

A ref (`@t1`) is good until the next action of anybody, or until the pixels round
it change; then the answer is `find it again`. The newest 64 are kept. A line
is stamped with the picture its target was found in, so one that has changed there
since is refused (`stale_target`).

The safety gate hears what a Live line is about: the person's own last words
(as the task), the element and its name also when no element table covers the
point, the model's words for it when they are not that name, and Live's last four
lines with their outcomes. So a click on "Delete" asks first. Of a long request it
hears both ends. What was typed is left out of those lines and of the recap below:
it can be a password.

Calls run in order. The calls of one model turn (one Gemini message, one
OpenAI or Qwen response) run one after another as the model gave them, and so
do all `act`, `draw` and `check` calls. When one fails, the rest of its turn is
answered `not run: the step before failed`. After a turn that acted, its last
answer waits up to one second for a frame taken after the action, and that
frame goes out first, so the model sees what it did. OpenAI and Qwen run one
response at a time: every answer goes out at once, and the next response is
asked for once, when the running one is done and all its calls are answered.
A request that is refused because another response runs is made again after that
one. One that fails otherwise, or has not begun after 10 seconds, is made again
up to three times.

Stop means stop. A stop that does not end Live (`computer.input.nack` with
scope `user-input`, `skynet_stop` over MCP) cancels every running tool, and
Live stays on. A call that was waiting then does not run, and neither does one
that comes later, until the user says something new. The model is
told `stopped by the user` for each of them, so it does not wait, and
OpenAI and Qwen are not asked for another reply (no `response.create`).
A response of theirs that runs or was asked for before the stop is cancelled
(`response.cancel`), and its calls do not run. A model that still calls 20 tools
in a row is turned off, and `live.state` says why. The
rare exceptions are under Limits below. New input is:

- speech that starts after the stop, as the provider reports it
  (`speech_started` from OpenAI and Qwen, `voiceActivity` from Gemini). The
  words of a sentence said before the stop do not count, however late they
  come;
- from a model that has never reported that speech starts: words it hears,
  once the microphone has picked up a voice after the stop, or once 10
  seconds have passed since the stop. A call that comes before those words
  waits up to 3 seconds for them, but only if the microphone has been quiet
  for the end-of-speech time (`SKYNET_LIVE_SILENCE_MS`, 300 ms by default),
  and is refused if they do not come or the model's turn is cut off. A call
  that comes while the user is still speaking belongs to something older and
  is refused. If the user was speaking when the stop came, a pause must come
  first, and a model turn that was running then must have ended (or 10 seconds
  have passed);
- text the user types while Live is stopped (`input.text.append`). It goes to
  the Live model instead of starting a task, so it is done once, and only the
  reply to it may act. Qwen takes no text: there, and for a saved routine or
  while a task runs, typing is what it always is.

The model's own `task stop` ("stop that and open the mail") cancels what
it called before that, but a later call may run at once, also one of the same
message. It is also the one
call that runs while the others are refused, and they still are after it.

In Drive the person's own input is such a stop between two of Live's steps
too. The client goes by the label, so once an `act` or `draw` is over, and a line
of this turn has acted (click, type, press, move ...), the brain says Listening
(the client lets go of held keys) and then Thinking, before the model has its
answer. A turn that only drew stays at Listening: the person may click what a
drawing shows. Listening comes again when the model's turn ends or is cut
off, when the person says something new (with Gemini, when it does not report
the start of speech: words after a pause; a noise can count as that), when the connection is a new one, when Live ends, or after 10
seconds without a word or call of the model. The label of a stop (Paused) or of a
task is never replaced, and a silent model does not keep Live on. In the other
modes the label stays Listening. While Live is on, `skynet_decide` over MCP does
not say Thinking.

Limits:

- A request you were already speaking when the stop came is refused. Say it
  again.
- When Gemini does not report the start of speech, SkyNet waits up to 3
  seconds for your words before it lets a new call act. If Live keeps
  refusing after a stop, speak again about 10 seconds after it, or turn
  Live off and on.
- In a room with constant noise, a Gemini call that comes before its words
  is refused. Say it again.
- In rare cases a Gemini call from before the stop can still run: when it
  arrives only after new speech or new words were noticed; when Gemini does not
  report the start of speech and the call comes in a pause (300 ms by
  default) before the new words; or when old words or an old start of speech
  arrive late and count as new. The safety checks still apply to it.
- The same can happen in one case with OpenAI and Qwen: the server had noticed
  that you were speaking just before the stop, and its message about that came
  just after. The answer to that speech then counts as new.
- What you type right after a stop may not be acted on by Gemini when it takes
  the stopped call and your text together: until a turn of the model has ended
  or 10 seconds have passed, its calls may still be about what you stopped.
  Type it again.
- What you say while the connection is lost is not heard. Say it again.
- "Stop" and another action in one Gemini message, while calls are refused:
  the stop runs and the action does not. Say it again.
- Nothing here was tried with a real Live service or microphone.

Backends: `gemini-live:` (setup, tool calls, session resumption across
`goAway` and drops), `openai-realtime:` (server VAD, `input_image` items,
the two newest kept), `qwen:` (experimental, never run against the live
API, as in Python) and `fake:fixture` (energy VAD and the FixtureApp
script: search for Jev, then open the second result). The try-out's script is
a scripted planner, so its lines act only where one may: in Dry-run and
Guide, or in Background bound to one app (`scripted_ok`), and never outside
Dry-run while the session's model is the Demo (`live_act`: `denied: The Demo
model only shows a plan. Pick a model in Settings to act.`). Anywhere else
the answer is `denied: The Demo model is scripted and runs in dry-run only.
Switch to Dry-run, or pick a real model for Background or Drive.` The
SkyNet app starts the try-out in Dry-run only. A client may pick
only the configured `live_provider`, one in `allowed_providers` or a local
one (`safety/egress.py`).

Live connects on a thread of its own, so a stop or `live.stop` gets through
while a server does not answer; the microphone meanwhile (ten seconds at
most, and only what came after the last stop) goes to the model once it is
there. OpenAI Realtime counts as on when
it has taken the session, so a wrong key or no credit is a refusal with the
provider's words. Audio and screenshots that wait longer than ten seconds
for a slow connection are dropped, and nothing more goes out once Live is
off.

A lost connection is tried again for a minute (at once, then after 0.5, 1, 2, 4
and every 8 s); from the first failure on the client shows "Live lost its
connection. Reconnecting…". Not when the provider says no (a wrong key, no
credit, a close code of its own): then Live ends at once.

- Gemini goes on from its newest resumption handle; without one that works it is
  a new session. On a `goAway` the old socket stays in use until a new one works.
- OpenAI and Qwen cannot resume (OpenAI ends a session after 60 minutes): it is a
  new session, whose instructions end with a short recap in words: the last
  request, the model's last answer, and the last lines that ran, "do not repeat
  or continue any of it".
- No old sound goes out on the new connection, and no old call runs. An answer
  goes out (again) only if the model made that call before the state it goes on
  from; a new session gets none.
- Stopped stays stopped. When the model goes on from a state before the stop, or
  before what the user said since, the user has to say it once more. Sound and words
  from before a stop that have not gone out are dropped by it.
- A model that goes on from before a click that ran is told that it ran.
- A connection lost more than eight times in five minutes is given up.

When Live ends by itself, the
`error` of its `live.state` says why: `live session closed: <the provider's
last error>`, or that nobody talked to it.

Live sends the microphone and the screen to a company (Google for Gemini
Live, OpenAI for OpenAI Realtime), so two checks come before any connection,
both in `live.start`:

- Agreement. When `SKYNET_LIVE_AGREED` is set (the SkyNet app sets it from
  what the person answered when it asked), only the companies listed in it
  can start, whoever asks, the app that started the brain too, and whatever
  the speech setting. Unset, Live starts as before. `fake` (the offline
  try-out) needs no agreement. An empty list means none.
- Local speech. While speech to text stays on this computer
  (`stt = whisper-local` or an on-device model), each company also needs its
  own switch: `SKYNET_ALLOW_GEMINI_LIVE` or `SKYNET_ALLOW_OPENAI_LIVE`
  (1, true, yes or on). One company's switch never counts for the other, and
  it counts only for the Live provider this brain was started with.

A refusal is a `live.state` with `on: false`, `error` (the sentence below),
`code: "live_needs_consent"` and `detail: "gemini"` or `"openai"` (the
company). Without agreement: "<Gemini Live or OpenAI Realtime> needs your
agreement first: start Live in SkyNet and answer its question about <the
same name>." With local speech and no switch: "Local speech blocks <name>
until you allow it: Settings > Voice > Allow <name> with local
push-to-talk." A Live provider that is neither company gets a sentence of
its own ("cannot be agreed to in SkyNet" / "Local speech blocks this Live
provider"). With no key the refusal is `code: "missing_key"`. The brain never
picks another company's Live when the chosen one fails, and `doctor` prints
the selected provider, where its key was found, and (with speech on this
computer) whether that company's switch is on. A Gemini subscription cannot
be signed in: Live needs an API key.

### Password fields

The brain cannot see the screen's fields itself, so for keys it asks the
client. In Background and Drive, before a line that sends keys or text to the
keyboard focus (`type "..."`, `press KEYS`, `hold KEY`; not a click, and not
`type #N`, which acts on its own element: the client refuses it for a
password field, and it is never confirmed), the brain asks a client that
offers the `focus.kind` capability what the focus is (`ax.query` with
`focus: true`; the answer is `password`, `plain` or `unknown`; no answer
within 7 s, or an answer that names no kind, counts as `unknown`). A client
without the capability is not asked, and this check does not apply to it (the
macOS client in `app/` and the Linux client do not offer `focus.kind`; the
Windows app and `skynet-windows` do, through the Windows input backend).

- `password`: the line asks first, "this enters text into a password field".
- `unknown`: the line asks first, "SkyNet could not check whether this is a
  password field".

Both ask in the confirm pill (60 s, no answer is no) before any risk call or
model sees the line, and neither confirmations off, the fast path nor a low
risk score changes that. The yes is passed to the client with the line
(`secure_ok`); without it the client posts no key into a password field or
an unchecked focus, and with it the client still refuses to type into a
focus it finds is a plain field (`NOT_SECURE_FIELD`). When that happens
after a yes to "could not check" and nothing was typed, the line is no
password entry, and neither its text was shown nor its risk checked: the
brain runs it through the gate again, once, as an ordinary line (the risk
check, and a question that shows the text if it asks) and sends it, without
`secure_ok`, only if the gate allows it; a No there is a deny. That pass
judges the line as the first one did: with the text typed since the last
Return, and the keys held, as they were before the line first ran (so a
Return is judged on the whole typed line; `assess_plain`). After a yes
to "enters text into a password field" the refusal stands, and so it does
when some characters were typed already: the planner is told the focus is
no password field any more. When a client refuses part way through a line (the focus changed to a
password field after a Tab), it reports how many characters were typed
(`observed.typed`), and the brain asks once and sends only the rest. An
element that is a password field is never typed into by its number: the
client refuses it, the brain never asks to confirm it, the planner is told
to click the field and write `type "..."` without `#N`, and the person is
asked then.

What is shown and kept. A line that enters keys (`type`, `type #N`, `press`,
`hold`) is shown and logged masked, as seven dots (`PASSWORD_MASK`), until
the client reports that it went into a field that is not a password field;
in Dry-run it stays masked, because no field was checked (the typed text and
the character keys: named keys and shortcuts stay as written, and so do the
person's request and the model's sentences). `type #N` is asked about masked
too, in the confirm pill and in the risk question (`type #N "•••••••"` and
the element's description): its element may be a password field by now,
which only the client tells when it acts. A line that entered, or was
confirmed for, a password field stays masked, and the text typed there
(three characters or more) is scrubbed from everything shown, logged or told
to the model afterwards (`shown`, `shown_ran`, `mark_secure`, `learn_secret`
and `scrub` in `planner.rs`). A line confirmed only for "could not check"
stays masked too (`mark_unsure`); once the client typed it, its text (three
characters or more) is scrubbed for the rest of that task (its title, notes,
what the model says and the outcome kept of it), as nothing could tell it is
not a password. It is shown as written again, and nothing is learned, if
the client finds an ordinary field (`unmark_unsure`); if the line sent
again there is then refused for a password field, it is a password entry
after all (`mark_secure`), and if it is refused because the focus cannot
be checked, it is masked again as "could not check" (`mark_unsure`). A
client's refusal of a key line keeps only its fixed words
(`safe_key_error`).

This is only as good as the client's answer. The Windows client says
`unknown` for a window with a password field whose focus it cannot read, or
when UI Automation fails or times out, and so the brain asks; an app that
exposes no accessibility tree can look like "no password field" when there
is one (see `clients/windows/README.md`). Tests: `src/gate.rs` (the
reasons), `tests/secure_field.rs` (over the wire against a scripted client:
the refusal, the pill on every path that runs lines, yes sends the line again
with `secure_ok`, the text kept nowhere, a "could not check" line that turns
out to be at a plain field going through the gate again, a `type #N` pill
that never shows the text, and a Dry-run that keeps typed lines masked),
`tests/client_pair.rs` (this brain
against the real Rust client, with fake input), and the Windows client's
`tests/e2e_background.rs`, of which no run in its final form on a real
desktop is on record (see `docs/windows-verification.md`).

## Layout

| File | Python reference |
|---|---|
| `server.rs` | `server/__init__.py` (Hub, listener) |
| `session.rs` | `server/session.py` (events, tasks, stop, labels, hints) |
| `planner.rs` | `brain/loop.py` and `server/dispatch.py` (turns, dispatch, WireSink) |
| `prompt.rs`, `prompt_text.rs` | `brain/prompt.py` (texts generated from it) |
| `provider.rs` | `providers/` (fake, openai_responses, openai_compatible, openrouter, deepseek, groq, mistral, vercel, anthropic, gemini) |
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
| `cli.rs` | `cli.py` (doctor, notes, replay, bench, run); `mcp setup` is here only |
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
  CI runs it with `--check` (`make ci-generated`), which writes nothing and
  fails when one of them, or `live_text.rs`, is out of date.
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
  and app notes in the prompt, needs_replan stopping a stale plan, a late
  click refused only when its target changed, and the Decisions request.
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
  scripted app: observe, elements, act, run_task, task_status, wait, decide,
  set_mode, stop, an egress refusal; finding the app's brain with no `SKYNET_PORT`; a
  control file with the wrong token refused; a brain that does not answer
  reported as an error; stale control files swept; HTTP auth; a request from
  a page in a browser, or for another computer than this one, refused; a
  client of MCP 2026-07-28 and one that shakes hands served at the same
  address and by the same stdio program; a request whose headers and body
  differ, or that asks in a revision nobody speaks, refused before anything
  runs; the status of every other wrong request; doctor; run's
  refusals) and unit
  tests for the JSON-RPC handling, replay, notes and the timing table; a session's run log replayed (`tests/protocol.rs`).
- `tests/owner_token.rs`: only the owner token turns confirmations off
  and grants Drive; it never shows in debug output.
- `tests/secure_field.rs` and `tests/client_pair.rs`: keys into a password
  field, over the wire with a scripted client and with the real Rust client
  (see Password fields above).
- `tests/speech_split_parity.rs` (against `python.json`, `speech_split`):
  where long speech is cut for Whisper, or that it is refused.
- `tests/speech_on_demand.rs`: the on-device speech model is loaded from the
  first audio of a push to talk, once, never at startup, for status or
  doctor, or for an online service; long speech reaches Whisper in parts, no
  word lost, all in one language, and one part without words fails it all; a
  superseded early transcription ends (stand-ins replace the ONNX runtime, so
  it needs no model files).
- `tests/demo_never_acts.rs` and `tests/demo_keys.rs`: the Demo model shows a
  plan and never acts outside Dry-run (instant commands, picked tasks, MCP
  calls, the planner's lines, the offline Live try-out's script), the refusal
  says why, and its `detail` names the providers that have a key and never a
  key.
- `tests/cli_basics.rs`: `--version` and `--help`, `doctor` (the voice the
  app saved, the Live lines), `run` without a client, and `models` for a
  server on this computer (a loopback mock or a port nothing listens on).
  `mcp setup` in an empty home and an empty working folder leaves both
  empty, and on Windows PowerShell's own parser reads the command lines it
  prints (as data, never run) and takes the path as one word, also a path
  with spaces, quotes, `$` or a backtick. A batch file that stands in for
  npm's `claude.cmd` gets each path that comes without a warning whole.
- `tests/notes_lock.rs`: the lock file of the per-app notes: one writer at a
  time, none left behind. `tests/version_info.rs`: `skynet-brain.exe` carries
  a version resource.
- `tests/pointer.rs` (`test_pointer.py`): a fake dexter-server on ws://:
  the masked capture and view, steps to lines, dry-run stopping after the
  first press, a denied line, the press limit, the guard box, an
  unreachable server; gestures and lines against Python; a `point` line
  from the planner through the gate and the client end to end; and a stop
  during each step of the setup, which also lets go of the acting lock.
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
- `tests/background_windows.rs`: Background on Windows over the wire. A line the client refuses (a shortcut with a modifier, a point outside the window, an element that takes no text, an app error) comes back as a hint and the model replans, up to two times in a row; a failed `uia: act:` or `input: post:` line is worded as maybe taken effect, not as not run. Safety denials, stops and secure fields still end the task. The model is told Background on Windows has no modifier shortcuts, instant commands with modifiers go to the model, and only typing is judged by the screen. With the `local` decider a `done` written together with an action is confirmed on a new picture; a line that was never posted does not wait for the screen; a step's clocks are filled in.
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
- MCP: this brain also speaks revision 2026-07-28, the one without a
  handshake, which the Python brain's MCP package does not ("MCP 2026-07-28"
  above). Over HTTP the two check different things, and this brain answers
  with one JSON object where Python answers with an event stream ("What the
  HTTP servers check").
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
  client handle it), and no acknowledgement timeout applies. A stop ends the
  connect and every wait of the setup at once.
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
- Live turning itself off (`SKYNET_LIVE_IDLE_S`) is the same in both: speech
  the provider reports, words it hears, an interruption (unless Live is
  stopped) and what the user types to wake Live begin the wait again, and so
  does the end of a call or a task that ran. A loud microphone, refused or
  repeated calls and what the model itself says do not. A provider that takes
  noise for speech keeps Live on.
- Live: frames go whole (no changed-region crops for OpenAI Realtime) and
  the change gate compares bytes; no WebSocket proxy; Gemini's 1 fps cap uses wall time. On-device speech
  models install and check on every build, and transcribe in a build with
  the `onnx` feature (MSVC toolchain), which is how the installers' brain is
  built (`clients/scripts/build-msi.ps1`); a build without it reports
  NO_RUNTIME. The model loads on the first transcription, not at startup.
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
  private hints; this brain logs none). The app-response and feedback
  clocks come from the wait after a turn, so only its last line that acted
  has them (Python watches each line); the others show `-` in replay. Both
  brains log the waits before a turn in its `turn` record (`settle_ms`,
  `quiet_ms`; only when there was one), the time spent on the model in
  `turn_done` (`model_ms`), and per line, in the `extra` of its `timing`,
  `gate_ms` (until it was sent, the user's answer included) and `ack_ms`.
  `clock.report` carries the same clocks as Python's: one report when the
  line ran, one more when the app's answer was seen. `input_tokens` and `output_tokens` are what a chat-completions
  server reports at the end of its stream (`openrouter:`, `deepseek:`,
  `vercel:`, local servers; for `mistral:` untested, its pages disagree), and null for the other providers, for a server
  that reports none and for a turn that ended early. `cached_tokens` (how
  many of the input tokens came from the provider's cache) and `served_by`
  (`openrouter:` only) are there only when they were reported.
- The model stream is read on the task thread and lines are gated as they
  are dispatched; the stream guard and the needs_replan watch (a thread per
  turn) are as in Python. The watch ends with its turn: a question it may
  still be asking the decider is given up, and its answer changes nothing.
- Between two turns (both brains): the wait for the screen to react
  (`app_response_timeout_s`) comes only after a line that may have changed
  the app, and once for it. A line known to have posted nothing (refused by
  the brain, `stale_target`, a refusal with a hint) and `copy` do not wait;
  any other failure does, a bare `off_target_window` too (from an older
  Windows client, whose window can have gone away part way through a line;
  today's says when nothing was sent). So does any refusal while a key or
  button is held: the client lets go of it when a line fails. Letting go
  (`release`) is waited for like an action. Then the picture has to rest for
  300 ms (longer than the 250 ms between two pictures of the macOS client), or
  for 400 ms while the early step_done question is out, 1 s at most.
- What moves by itself (a spinner, a ticker) does not hold the next turn up:
  the area in which every change since the model was asked lies, three or more
  before the first action, the last within a second, at most a twenty-fifth of
  the picture. A change in it that is larger than those seen before is one of
  its own (a dialog). That counts only once something changed outside that area
  after the action; the picture outside then rests for 300 ms, counted from the
  action at the earliest. Until then, what the action did may lie in that area,
  and the wait is as long as ever. A real change in the same place that is no
  larger is taken for the movement: the next turn may then be planned before it
  is seen.
- `done`: the decider judges it (`step_done`); Nemotron, which gets no
  picture, does so from the text alone. `local` cannot, and gives no
  verdict. A `done` alone, on a picture taken after the last action, is then accepted; one written in the same reply as an action
  gets one more turn to look at the result. If that turn's reply has exactly
  the same action lines and `done` again, they are not run a second time, and
  the model is told so; without `done` they run (one more Tab on purpose), as
  do lines that differ, or whose `#N` is another element now. For that the
  lines wait until the reply differs or ends; in one that is cut off they do
  not run. When the
  task ends and they have not run since, the user hears that they were not run:
  in the message of a task that did not finish, and in the notes of one that is
  done, behind its summary. A `done` that is not accepted
  four times in a row ends the task as unverified, three replies in a row
  without a command end it as stuck (there Python's message does not quote
  the model), and Python does not count turns that change nothing on screen: its
  turn limit is lower.
- Each connection has two threads: one waits for the client's events, one
  sends what the session queues, in order and as soon as it is queued. A
  client that lets one write to the socket wait for 30 seconds counts as
  gone (a big message can take several writes).
- Frames: the JPEG header is read, not decoded (except for `inspect`,
  `copy`, the frame guard and a late pixel line). A pixel line planned on a
  frame over 1.5 s old is refused as `stale_target` only when the picture
  changed at its target; five such refusals in a row, the client's own
  included, end the task. After each the next turn waits up to 10 s for a
  newer picture (a capture that is starting needs about 5 s). As in Python.
- A heartbeat (`changed_rect: []`) is no screen change, even when its JPEG
  bytes differ (a blinking caret), as in Python. Such a frame only ends the
  wait after a line (the caret in a field just clicked), and then a click,
  Return or typing is not called a failure. A change that comes later still
  counts for the turn before: a line is skipped as a repeat, or the task ended,
  only when the screen did not move up to that moment.
- After a rejected line (`click #99`) the rest of the reply does not run, as
  in Python, except letting go of what is held and the moves of a drag under
  way. A rejected drawing, `say`, `note` or `inspect` stops nothing, nor does
  a sentence that starts like a command ("Scroll down to the prices."). A
  turn that lost a line never ends the task as a question to the user.
