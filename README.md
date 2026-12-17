<p align="center">
  <img src="assets/skynet-banner.svg" alt="SkyNet: Talk. It clicks. The open-source OpenAI Skydive alternative for Windows, built in Rust." width="100%">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-native%20Rust%20app%20in%20progress-0078D6?style=for-the-badge&logo=windows" alt="Windows: native Rust app in progress">
  <img src="https://img.shields.io/badge/Built%20with-Rust-B7410E?style=for-the-badge&logo=rust" alt="Built with Rust">
  <img src="https://img.shields.io/badge/macOS-14%2B-111111?style=for-the-badge&logo=apple" alt="macOS 14 or later">
</p>
<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/models-OpenAI%20%7C%20Anthropic%20%7C%20Gemini%20%7C%20OpenRouter%20%7C%20local-8b5cf6?style=flat-square" alt="Models: OpenAI, Anthropic, Gemini, OpenRouter, local">
  <img src="https://img.shields.io/badge/Linux-preview-FCC624?style=flat-square&logo=linux&logoColor=black" alt="Linux preview">
  <img src="https://img.shields.io/badge/MCP-server-f97316?style=flat-square" alt="MCP server">
  <a href="CONTRIBUTING.md"><img src="https://img.shields.io/badge/PRs-welcome-ff69b4?style=flat-square" alt="PRs welcome"></a>
</p>

<h3 align="center">You talk. It clicks. On Windows, in Rust, with any model.</h3>

<p align="center">
  <b>SkyNet</b> is an open-source voice and screen agent. Say what you want, and it watches your screen,<br>
  plans with the model <i>you</i> pick, and clicks, types and scrolls for you, with a safety gate on every step.
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#why-skynet-on-windows">Why Windows</a> ·
  <a href="#built-in-rust-for-speed">Rust</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#use-any-model">Models</a> ·
  <a href="#safety">Safety</a> ·
  <a href="#roadmap">Roadmap</a>
</p>

---

<a id="why-skynet-on-windows"></a>
## 🪂 Why SkyNet on Windows

OpenAI Skydive brought "talk to your computer and it acts" to the ChatGPT desktop app, but only on macOS with Apple silicon, only with OpenAI models, and only on a paid plan (as of December 2026). **SkyNet is the open-source alternative, built for Windows first**: free, MIT licensed, any model, including one running on your own machine.

<table>
<tr>
<td width="33%" valign="top">

### 🎙️ Talk, it clicks
Hold the talk key and say it. SkyNet starts acting **while you are still talking**: each command runs the moment its line is written.

</td>
<td width="33%" valign="top">

### ⚡ Rust-fast
The Windows and Linux clients, the safety gate and the command parser are Rust. Instant commands like "scroll down" run in about **a millisecond** with no model call.

</td>
<td width="33%" valign="top">

### 🧠 Any model
OpenAI, Anthropic, Gemini, OpenRouter, Ollama, LM Studio, vLLM, or your ChatGPT plan through the Codex CLI. One `vendor:model` string.

</td>
</tr>
<tr>
<td valign="top">

### 🛡️ Safety in code
Sends, deletes, payments and passwords always ask first. Raw risky text is blocked by rules, not by asking the model nicely. **Esc twice** stops everything.

</td>
<td valign="top">

### 🫥 Works in the background
Background mode acts inside the target app through UI Automation while **your pointer stays put**. Dry-run shows what it would do and clicks nothing.

</td>
<td valign="top">

### 🔌 Agent-ready
`skynet mcp` lets Claude Code, Codex or Cursor watch the screen and act through the same safety gate.

</td>
</tr>
</table>

### SkyNet vs OpenAI Skydive

| | **SkyNet** | OpenAI Skydive |
|---|---|---|
| 💸 Price | **Free**, you pay only your model usage | ChatGPT Pro, from $100 a month |
| 🔓 Open source | **Yes, MIT** | No |
| 🧠 Models | **Any**: OpenAI, Anthropic, Gemini, OpenRouter, local | OpenAI only |
| 🪟 Windows | **Preview today, native Rust app in progress** | Not yet |
| 🍎 macOS | Yes, native app | Yes, Apple silicon |
| 🐧 Linux | Preview | No |
| 🔌 MCP server for other agents | **Yes** | No |

<sub>Details for OpenAI Skydive as of December 2026. SkyNet is an independent project and is not affiliated with OpenAI.</sub>

<a id="built-in-rust-for-speed"></a>
## 🦀 Built in Rust for speed

SkyNet is moving to **one native Rust codebase** on Windows: no Python runtime to install, one small binary, and direct Windows APIs for capture, accessibility and input.

| Part | Status |
|---|---|
| Windows client: Windows.Graphics.Capture, UI Automation, background messages, `SendInput`, low-level hooks | ✅ In the repo, preview ([`clients/windows`](clients/windows/README.md)) |
| Linux client: X11 and Wayland | ✅ In the repo, preview ([`clients/linux`](clients/README.md)) |
| Safety gate and command-line parser in Rust, checked case by case against the reference rules | ✅ In the repo ([`clients/brain`](clients/brain)) |
| Full brain in Rust (`skynet-brain`): planner and providers, memory and routines, speech to text, Live mode, MCP server and CLI, checked against the Python brain | ✅ In the repo ([`clients/brain/server`](clients/brain/server/README.md)) |
| Native Windows tray app: popover, onboarding, settings, confirm prompt, launch at login | 🚧 Built and unit-tested ([`clients/app`](clients/app/README.md)); first runs on a real desktop next |
| Companion overlay and drawing (`x-draw`, `draw.event`) | 🚧 Built on Windows ([`windows-overlay`](clients/windows/src/win/overlay.rs)) |
| Voice and Live in the app, Drive mode with consent | 🗓️ Planned |
| Signed installer | 🗓️ Planned |

Why it feels fast, on every platform:

- ⚡ **Continuous screen, not screenshot turns.** Frames stream in as the screen changes, downscaled and timestamped.
- 🧵 **Commands run line by line.** The first click runs while the model is still writing the second line.
- 🎯 **Quick judgments on a decision model.** Yes/no questions go to a model built for them, not the big planner.
- 🛡️ **Risk checks overlap with streaming.** Each command is checked as soon as its line arrives.

Measured numbers: [BENCHMARKS.md](BENCHMARKS.md) (`make bench-speed`, offline, no model or network).

<a id="quick-start"></a>
## 🚀 Quick start

No ready-made downloads are published yet. Build from source in a few minutes.

<details open>
<summary><b>🪟 Windows (preview)</b></summary>

Needs [Rust](https://rustup.rs) with the MSVC toolchain and Python 3.11+ (the brain still runs on Python until the Rust brain lands).

```powershell
git clone https://github.com/Muminur/SkyNet; cd SkyNet
python -m venv .venv; .venv\Scripts\pip install -e .
$env:GEMINI_API_KEY = "..."                       # or any provider key, see "Use any model"
.venv\Scripts\skynet serve --provider gemini:gemini-3.1-flash-lite   # the brain, on 127.0.0.1:8765
```

In a second terminal:

```powershell
cargo run --release --manifest-path clients/Cargo.toml -p skynet-windows -- --text "open Notepad and type hello"
cargo run --release --manifest-path clients/Cargo.toml -p skynet-windows -- --mode background --text "search for Jev"
```

Dry-run is the default, so the first run only shows what it would do. Modes: `dry-run`, `background`, `guide` (explain and point, never act). Drive mode arrives with the native app's consent flow. Details: [`clients/windows/README.md`](clients/windows/README.md).

</details>

<details>
<summary><b>🍎 macOS 14+ (Apple silicon)</b></summary>

Needs the Command Line Tools (`xcode-select --install`, no Xcode) and Python 3.11+ or [uv](https://docs.astral.sh/uv/).

```bash
git clone https://github.com/Muminur/SkyNet && cd SkyNet
make app                      # Python brain in .venv + SkyNet.app, one command
open app/build/SkyNet.app
```

The app starts its own brain. Onboarding asks for three permissions, lets you pick a model and paste its key (saved in your login Keychain), tells you plainly what it will send and to whom, then runs a **dry run** that clicks nothing. No key yet? Pick **Demo**, a scripted model that needs no key and no network. Intel Macs are not supported ([FAQ](#faq)).

</details>

<details>
<summary><b>🐧 Linux (preview)</b></summary>

```bash
git clone https://github.com/Muminur/SkyNet && cd SkyNet
make brain-only                                   # Python brain in .venv
cargo run --manifest-path clients/Cargo.toml -p skynet-linux -- --fake --text "show me a dry run"
```

X11 and Wayland backends, AppImage packaging and end-to-end tests: [`clients/README.md`](clients/README.md).

</details>

<details>
<summary><b>⌨️ Command line only, no key</b></summary>

```bash
skynet run --provider fake:demo --decider local --text hi   # scripted demo, no key, no network
skynet doctor                                               # what is missing, and how to fix it
```

</details>

<a id="how-it-works"></a>
## 🧭 How it works

<p align="center">
  <img src="assets/skynet-feature-how-it-works.png" alt="How SkyNet works: the screen stream and voice feed a planner model that writes one command per line, a fast decision model answers quick questions, each line passes a safety gate and goes to the executor, and fresh frames flow back. Esc twice stops everything; touching the mouse or keyboard pauses it." width="90%">
</p>

```mermaid
flowchart LR
    S[🖥️ Screen stream<br/>change-gated, timestamped] --> P
    V[🎙️ Voice<br/>partial transcripts] --> D
    D{⚡ Decision model<br/>for me? done? risky?} --> P
    P[🧠 Planner model<br/>one command per line] -->|each line as it is written| G
    D --> G
    G[🛡️ Safety gate<br/>rules, risk, confirmation] --> E[🦀 Executor<br/>UI Automation, mouse, keyboard]
    E --> M[💻 Your PC]
    M -->|fresh frames| S
    U[You: Esc twice,<br/>mouse or keyboard] -.->|stop or pause| E
```

```mermaid
flowchart TB
    subgraph PC["Your computer"]
      W["🪟 skynet-windows (Rust)"]
      L["🐧 skynet-linux (Rust)"]
      A["🍎 SkyNet.app (Swift)"]
      B["🧠 Brain on 127.0.0.1<br/>planner · decision model · safety gate · tasks"]
      W & L & A <-->|loopback WebSocket| B
    end
    B <-->|HTTPS, only to the model you picked| C["☁️ or 🏠 your model<br/>OpenAI · Anthropic · Gemini · OpenRouter · local"]
```

### Four modes. You stay in charge.

<p align="center">
  <img src="assets/skynet-feature-modes.png" alt="Three of the modes. Dry-run shows what it would do and clicks nothing. Background works inside the target app; your pointer never moves. Drive uses your real mouse and keyboard; move to take over." width="90%">
</p>

| Mode | What it does |
|---|---|
| 🧪 **Dry-run** | Plans on your real screen and shows where it would act. Clicks nothing. |
| 🫥 **Background** | Acts inside the target app while your pointer stays put. |
| 🚗 **Drive** | Uses your real mouse and keyboard. Touch either to take over. |
| 🧑‍🏫 **Guide** | Explains, points and draws on screen. Never acts. |

<p align="center">
  <img src="assets/skynet-app-confirm-light.png" alt="A confirmation pill over a Directory window: Press Search in 30 seconds, with Cancel and Now buttons." width="45%">
  <img src="assets/skynet-app-onboarding-light.png" alt="SkyNet onboarding: Pick a model, with a provider menu and the Demo option that needs no key." width="45%">
</p>

<p align="center">
  <img src="assets/skynet-app-states-dark.png" alt="The SkyNet companion in seven states: Idle, Listening, Thinking, Working, Paused, Error and Done." width="90%">
</p>

<a id="features"></a>
## ✨ Features

- **Native macOS app.** A menu-bar app with push to talk (hold the talk shortcut, ⌃Space by default), an on-screen companion that shows where it is about to act, and four input modes: Dry-run, Background (works inside another app while your pointer stays put), Drive, and Guide (explains, points and draws, never acts). See [The macOS app](#the-macos-app).
- **Spoken replies, off by default.** Answers are written on screen. Turn on Speak replies (Settings > Voice) and every reply is spoken as it arrives, on your Mac with no key and no network. An OpenAI voice is optional. The talk shortcut (⌃Space by default) or Esc stops it at once.
- **Any model.** One `vendor:model` string picks the planner: OpenAI, Anthropic, Gemini, OpenRouter, Ollama, LM Studio, vLLM or any OpenAI-compatible server. Or your ChatGPT plan, with no API key, through the Codex CLI you already signed in with. No vendor SDKs; every adapter is a thin HTTP client.
- **Continuous screen.** ScreenCaptureKit capture that only sends changed frames, downscaled and timestamped. Retina and multi-display aware. Hide any app from capture with `--exclude-app <bundle id>`.
- **Voice in.** Live microphone or a WAV file. Partial transcripts are checked while you speak, and the agent starts as soon as the request is complete.
- **Voice that stays on your Mac.** `--stt whisper-local` (Settings > Voice > "Voice stays on this Mac") turns speech into text on a local Whisper server on 127.0.0.1; other hosts, redirects and proxies are refused. See [Voice that stays on your Mac](#voice-that-stays-on-your-mac).
- **Speak your language.** `--stt-language es` (or fr, de, pt-BR, ar, hi, zh, ja, ko, ru ...) goes to speech-to-text and tells the planner how to read you; commands stay English.
- **Instant commands, no model.** "Scroll down", "next tab", "zoom in", "press cmd+t", "click", "type hello", "open Safari", and "again" or "a little more" after a scroll run in about a millisecond with no model call and no key, through the same safety gate and mode as everything else. Anything else goes to the model. See [Command grammar](#command-grammar).
- **Commands run as they stream.** The planner writes one command per line (`click`, `type`, `press`, `drag`, `scroll`, ...) and each line runs the moment it is complete.
- **Fast decision model.** Bounded questions (is this speech for me, is the step done, is this action risky, is the plan stale) go to a typed decision backend: OpenAI Decisions, structured output from any provider, TypeSafe, or an offline heuristic.
- **Realtime and computer-use models.** OpenAI Realtime, Gemini Live and Gemini Computer Use are supported providers.
- **Live mode (preview).** An always-on voice and screen session: one realtime model hears you, watches the screen and acts through tools while you talk. See [Live mode](#live-mode-preview).
- **Six clocks.** Every action logs observation, transport, inference, dispatch, app response and feedback time to local JSONL. `skynet replay` prints the table; `skynet bench` measures capture and provider latency.
- **MCP server.** `skynet mcp` lets other agents (Claude Code, Codex, Cursor) watch the screen, start tasks and send commands through the same safety gate. See [Use it from other agents](#use-it-from-other-agents-mcp).
- **Brain server.** `skynet serve` runs the planner, decision model, safety gate and task list behind a local WebSocket. The macOS app streams frames and audio to it.
- **Out of your way.** The app acts in Background mode by default and asks only before sending, deleting, paying or entering a password. Esc twice stops everything. The command line stays dry-run unless you pass `--live`. See [Safety](#safety).

<a id="guide"></a>
## 📚 Guide

Everything below is reference. Open what you need.

<a id="command-line"></a>
<details>
<summary><b>⌨️ Command line</b></summary>

`make app` (or `make brain-only` to skip the app) puts the `skynet` command in `.venv`. To install by hand instead:

```bash
python3 -m venv .venv
source .venv/bin/activate
pip install -e ".[dev]"            # add ,voice for the microphone: ".[dev,voice]"
```

Grant Screen Recording, Accessibility and Input Monitoring to the terminal you run it from, then check your setup. `doctor` shows permissions, which API keys it can see (names only, never values), the selected model and whether its key is available (here, and in the app), and which models answer, then lists what to fix in plain words, with the exact System Settings page to open:

```bash
skynet doctor
```

Dry run on your real screen. It prints the commands and the OS events they would cause, and injects nothing:

```bash
export OPENROUTER_API_KEY=...       # and OPENAI_API_KEY for the decision model
skynet run --dry-run --text "search for Jev in the browser" \
  --provider openrouter:anthropic/claude-haiku-5.5 --decider openai:gpt-6-luna
```

When the dry run looks right, go live. SkyNet asks you to confirm first. Press **Esc twice** within one second to stop everything; touching the mouse or keyboard pauses the agent.

```bash
skynet run --live --text "search for Jev in the browser" \
  --provider openrouter:anthropic/claude-haiku-5.5 --decider openai:gpt-6-luna
```

Talk instead of typing:

```bash
skynet run --voice --provider gemini:gemini-3.1-flash-lite           # microphone
skynet run --voice-file hello.wav --provider gemini:gemini-3.1-flash-lite
skynet run --voice-file hola.wav --stt whisper-local --stt-language es   # voice stays on this Mac (below)
skynet replay runs/                                                  # timing table of the last run
```

### Voice that stays on your Mac

`--stt whisper-local` (in the app: Settings > Voice > "Voice stays on this Mac") turns speech into text on a Whisper server on this Mac. SkyNet sends the audio only to a literal loopback address (127.0.0.1 or ::1), never follows a redirect, ignores proxy settings for this call and sends no key. Live mode is refused while it is on, because Live streams the microphone to its model. The text of your request still goes to the model you picked. No model is bundled; install the server once (tested with whisper.cpp v1.9.5, commit `d1be6fde11ac6e0407606b4e42fe72d34add8037`):

```bash
git clone --depth 1 --branch v1.9.5 https://github.com/ggml-org/whisper.cpp
cmake -S whisper.cpp -B whisper.cpp/build -DCMAKE_BUILD_TYPE=Release -DWHISPER_BUILD_SERVER=ON -DWHISPER_SDL2=OFF -DWHISPER_CURL=OFF
cmake --build whisper.cpp/build -j 8 --target whisper-server
curl -L --fail -o whisper.cpp/models/ggml-base.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin
shasum -a 256 whisper.cpp/models/ggml-base.bin   # 60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe
whisper.cpp/build/bin/whisper-server --host 127.0.0.1 --port 8178 \
  --inference-path /v1/audio/transcriptions -l auto -m whisper.cpp/models/ggml-base.bin
skynet doctor --stt whisper-local --stt-language es   # does the local server answer?
```

Use a multilingual model (not `.en`) for other languages, and `-l auto` (the server's own default is English). Another port: `SKYNET_WHISPER_LOCAL_BASE_URL=http://127.0.0.1:PORT/v1`. `--stt-language` takes an ISO 639-1 code (`es`, `fr`, `de`, `pt-BR`, `ar`, `hi`, `zh`, `ja`, `ko`, `ru` ...).

Per-app notes are instructions the model follows in one app only. They are sent with a request only while that app is the target app or in front, never for other apps, and they never turn confirmations off. Up to 10 apps, 5 notes each; stored in `~/.skynet/app-notes.json`. In the app: Settings > Privacy > Notes for one app, which lists the apps that are running under the names your Mac gives them (so on a French Mac, Mail is Courrier). Set `app_notes = false` in the config to never send them:

```bash
skynet notes add Mail "Sign emails with 'Best, Sam'"
skynet notes                                                         # list them
skynet notes remove Mail                                             # or: skynet notes clear
```

</details>

<a id="live-mode-preview"></a>
<details>
<summary><b>📡 Live mode (preview)</b></summary>

Live mode keeps one realtime multimodal model connected: it hears you continuously, sees the screen as it changes (about one frame per second while you talk, fewer when idle) and acts through tool calls while you are still speaking. It is separate from the `--live` flag, which only turns off dry-run.

- **Tools.** `act` runs command lines, `find` resolves a described target from the target app's accessibility tree first and falls back to a grounding model, `check` asks the decision model whether something is done, `say` shows text in the speech bubble, and `task` hands longer multi-step work to the regular planner.
- **Same safety.** Every action goes through the same gate as the rest of SkyNet: confirmation for sends, deletes, payments and credentials, the Dry-run, Background and Drive modes, and Esc twice. Raw coordinates are only accepted near something `find` returned.
- **Privacy.** Live streams your voice and the whole screen to the Live model while it is on. In Private mode only the app you pick is captured and read: accessibility lookups read that app only and anything outside its windows is masked out of the frames. Password field values are never read in either mode.
- **Providers.** `live_provider` in `skynet.toml`: `gemini-live:<model>` (default) or `openai-realtime:<model>`. `qwen:<model>` (Qwen Omni realtime) is experimental and untested: the CLI can use it, the app never offers it. `fake:fixture` runs offline for tests.

Turn it on with **Live** in the app's popover, or headless with `app/build/skynet-client connect --target-app FixtureApp --mode background --live`. `skynet bench live` compares Live mode with the planner loop on `FixtureApp`. It reports the runs, success rate, and median and p95 latencies. For the first action it also splits the time into capture to model response, model response to input posted, and posted to result back. Add `--clients headless,overlay` to run the same requests with the companion overlay the app shows. Every run, failures included, goes to `results.json`.

Live mode is a preview. Results with real models are still being measured, and the OpenAI Realtime backend has not been run against the live API yet.

</details>

<a id="the-macos-app"></a>
<details>
<summary><b>🍎 The macOS app</b></summary>

SkyNet for Mac is a menu-bar app in `app/` (Swift, macOS 14 or later). It captures the screen, streams it with your voice to the SkyNet brain, and runs the brain's commands. Build it with the Command Line Tools; Xcode is not needed.

```bash
make app                             # .venv brain + app/build/SkyNet.app, ad-hoc signed
make app-debug                       # same with a faster debug build
```

Every ad-hoc build has a new signature, and macOS ties Screen Recording, Accessibility, Input Monitoring and Microphone to it, so after a rebuild those permissions quietly stop working (System Settings still shows them on, for the old build). If you rebuild often, use `make app-stable`: it creates a self-signed signing identity in its own keychain on the first run (`app/scripts/local-identity.sh`) and signs every later build with it, so the permissions you grant once are kept. The identity stays on your Mac and is not a Developer ID. Switching an existing install from ad-hoc to `make app-stable` needs one last round of granting.

When nothing answers at the brain URL (`ws://127.0.0.1:8765/v1/session` by default), the app starts the brain from this folder's `.venv` (or with `uv run`) using the model you picked, and stops it when you quit. The key you paste in onboarding or Settings is stored in your login Keychain and handed only to that brain process, as its environment: never over the network, never to files or logs. Saving a key or picking another model restarts that brain, so a pasted key works right away. If something is missing, the popover says what to run. The brain's log is `~/Library/Logs/SkyNet/brain.log`.

To run the brain yourself (another port, a remote machine, your own keys from the environment), start it first and the app uses it as is, or turn off "Start the brain automatically" in Settings. Keys saved in the app are not sent to a brain you started; export them before `skynet serve`:

```bash
skynet serve --provider openrouter:anthropic/claude-haiku-5.5 --decider openai:gpt-6-luna
```

**Talk: hold ⌃Space** (Control and Space) from any app, and let go when you are done. The default is ⌃⇧Space (Control+Shift+Space) on a Mac with more than one keyboard layout, because macOS switches the input source on ⌃Space there. Or type in the popover. The shortcut is shown on the last onboarding screen, under the popover's ask field and in Settings > Shortcuts. Before you have a model key, try an instant command such as "scroll down" from the onboarding dry run.

If short push-to-talk clips are transcribed in the wrong language, add an ISO 639-1 language code (such as `fr` for French or `zh` for Chinese) at the top level of the brain's `~/.config/skynet/config.toml`:

```toml
stt_language = "fr"
```

Restart the brain for the change to take effect (quit and reopen the app if it starts the brain for you). For a brain you start yourself, you can also set `SKYNET_STT_LANGUAGE=fr`. The code goes to speech-to-text (OpenAI, Groq, a compatible server, whisper-local or Gemini) and tells the planner how to read you; Live mode detects the language itself. Leave it unset or empty to keep automatic language detection.

The on-device Canary model uses this setting for English (`en`), French (`fr`), German (`de`) and Spanish (`es`). With `auto` or another language, Canary keeps its usual language preference. On-device Parakeet and Whisper still detect the language themselves.

**Permissions.** Onboarding walks you through each one and opens the right System Settings page.

| Permission | Why |
|---|---|
| Screen Recording | frames for the model |
| Accessibility | pressing buttons, focusing fields and inserting text; posting input; noticing when you touch the mouse or keyboard |
| Microphone | push to talk, open only while the talk shortcut (⌃Space by default) is held |
| Input Monitoring | only if macOS refuses the listen-only input tap without it |

If screen capture cannot start, the overlay says why. Check Screen Recording for SkyNet under System Settings > Privacy & Security; after granting it, quit and reopen SkyNet, since macOS applies the permission only to a new launch. In Private mode, select an app and keep its window visible on the current desktop, then reconnect. Private mode never falls back to sharing your whole display.

**Four modes.** Pick one in the popover.

| Mode | What it does | Your pointer | When you touch the mouse or keyboard |
|---|---|---|---|
| Dry-run | Plans the input and shows the companion at the target. Posts nothing. | untouched | the current command stops |
| Background (app default) | Acts in the app it is working on through Accessibility (press, focus, insert text), else sends input to that app only. Another app can stay in front. | never moves | nothing: keep working in other apps |
| Drive | Uses the real mouse and keyboard, like a person. Needs "Allow Drive mode" in Settings. | moves | you take over: the command stops and held keys and buttons are released |
| Guide | Answers "how do I...?" out loud, then flies the companion to the right spot with a label and can circle, highlight or draw an arrow. Never clicks or types: the app refuses every acting command in this mode. | never moves | nothing: you are meant to follow along |

In Drive and Dry-run, moving the mouse or typing can interrupt a request while the model is still planning. Use the confirmation prompt normally when SkyNet asks for approval.

In every mode, **Esc twice** within one second stops everything. Actions that need your confirmation show a countdown pill with Cancel and Now:

The companion shows what SkyNet is doing at a glance:

In Background mode, SkyNet checks that Cmd+A selected the entire text field before replacing its contents.

Background mode is tested end to end against `FixtureApp`, a small test app in the package: SkyNet typed into its search field and pressed Search, the result label read back "Results for Jev" through Accessibility, and the frontmost app stayed the same.

For scripts and CI there is a headless client with the same stack and no UI:

```bash
app/build/skynet-client doctor           # permissions, displays, keyboard layout
app/build/skynet-client connect --brain ws://127.0.0.1:8765 --mode background --target-app FixtureApp
```

Swift tests run offline (no capture, no microphone, no posted input; one test starts the brain from `.venv` on a free local port when it exists):

```bash
cd app && ./scripts/test.sh                # use this rather than plain `swift test` with only the Command Line Tools
```

</details>

<a id="use-it-from-other-agents-mcp"></a>
<details>
<summary><b>🔌 Use it from other agents (MCP)</b></summary>

`skynet mcp` serves MCP over stdio. For HTTP, set `SKYNET_MCP_TOKEN` to a random secret generated with `openssl rand -hex 32`, start `skynet mcp --http 127.0.0.1:8766`, and send `Authorization: Bearer <token>` on every request to `http://127.0.0.1:8766/mcp`. Put your provider keys in the environment the server starts in. If a client cannot find `skynet`, use the full path from `command -v skynet`.

Claude Code:

```bash
claude mcp add skynet -- skynet mcp
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.skynet]
command = "skynet"
args = ["mcp"]
```

Cursor (`.cursor/mcp.json`):

```json
{ "mcpServers": { "skynet": { "command": "skynet", "args": ["mcp"] } } }
```

Tools:

| Tool | What it does |
|---|---|
| `skynet_observe` | Latest screen frame plus label, mode and tasks |
| `skynet_run_task` | Start a task (`text`, `mode`, optional `provider` and `decider`); returns a task id |
| `skynet_task_status`, `skynet_tasks` | Follow one task or list them |
| `skynet_act` | Send command lines, validated and passed through the safety gate |
| `skynet_decide` | Ask the decision model typed questions about the current frame |
| `skynet_point` | Hand one mouse step (`Click the "Apply" button`) to the optional pointer lane |
| `skynet_stop` | Stop the planner and cancel pending commands |
| `skynet_set_mode` | Switch between `dry-run`, `background`, `drive` and `guide` while idle |

Run `skynet serve` with the app connected and the MCP server drives the app through the same brain. With no app connected, it captures the screen itself and runs in dry-run only.

</details>

<a id="use-any-model"></a>
<details>
<summary><b>🧠 Use any model</b></summary>

| Provider string | Uses |
|---|---|
| `openai:<model>` | OpenAI Responses API, streamed |
| `openai-realtime:<model>` | OpenAI Realtime over WebSocket |
| `anthropic:<model>` | Anthropic Messages API, streamed |
| `gemini:<model>` | Google Gemini, streamed |
| `gemini-live:<model>` | Gemini Live API (audio and frames in) |
| `gemini-computer-use:<model>` | Gemini Computer Use, actions converted to commands |
| `openrouter:<model id>` | any model on OpenRouter, e.g. `openrouter:anthropic/claude-haiku-5.5` |
| `deepseek:<model>` | DeepSeek Chat Completions, streamed with thinking off, e.g. `deepseek:deepseek-flash` (`deepseek-v4-pro` cannot read images) |
| `ollama:<model>`, `lmstudio:<model>`, `vllm:<model>`, `openai-compatible:<model>` | local or self-hosted servers |
| `chatgpt:` or `chatgpt:<model>` | your ChatGPT plan, no API key: runs the Codex CLI you installed and signed in with (`codex login`), locked down (no shell, apps, web search or MCP servers, read-only, ephemeral) to one tool that returns command lines. In the app: Settings > Models > Use my ChatGPT plan |

Decision models (`--decider`): `openai:gpt-6-luna` (OpenAI Decisions API), `structured:<provider string>` (JSON answers from any provider above), `jev` (TypeSafe), `jev:openrouter:typesafe/jev-1.14` (Jev through OpenRouter's Decisions API, same OpenRouter key as the planner), `nemotron` (NVIDIA Nemotron 3.5 Decision 8B on your own vLLM or SGLang server, no key, text only: frames are not sent, the safety gate keeps its offline check as a floor, a malformed or empty reply asks instead of running, and Live mode's `check` tool and MCP `decide` do not work; `SKYNET_NEMOTRON_BASE_URL`, default `http://127.0.0.1:8000/v1`), `local` (offline heuristics, used when no key is set).

With `run --voice`, SkyNet keeps listening if speech-to-text fails or the decision model cannot tell whether you were addressing it. While waiting for the first request, it reports each kind of failure once and points you to `--stt` or `--decider`.

With `run --voice-file`, the decision model checks whether you were addressing SkyNet. If the model gives no answer, SkyNet skips that utterance and keeps listening. When the file ends without an accepted request, the command exits with code 3 if transcription or a decision failed, or code 1 for silence or background speech alone.

Speech-to-text (`--stt`) for push to talk: `openai:gpt-4o-mini-transcribe` by default, `deepseek:asr`, `gemini:<model>`, or on this computer, with no key (table below). `skynet serve` and the app use `deepseek:asr` by themselves when DeepSeek is the model and no OpenAI key is set.

| Model | Download | Notes |
|---|---|---|
| `parakeet:v3` | 670 MB | recommended, 25 European languages |
| `canary:180m-flash` | 580 MB | English, French, German or Spanish, selected with `stt_language` or your system preference |
| `whisper:small` | 250 MB | 99 languages, weaker on single words |
| `whisper:turbo` | 1.1 GB | 99 languages, slow on Intel Macs |

In the app, download and pick one in Settings > Voice. From the command line: `skynet speech-model install parakeet:v3`, then `skynet serve --stt parakeet:v3`. The speech engine (ONNX Runtime, about 121 MB) is added by a source install when its Python is 3.12 or 3.13 (`make app`, or `pip install -e '.[local-stt]'`). Nothing installs Python packages later: Settings > Voice only downloads the model. While a model here is in use, your voice stays on this Mac and Live mode stays off. Files come from Hugging Face, pinned to a revision and checked by SHA-256; a copy already downloaded by Handy is reused. After that, transcription is offline. Parakeet and Canary are by NVIDIA (CC BY 4.0), Whisper by OpenAI; the ONNX files are by istupakov and onnx-community.

To remove a downloaded model, run `skynet speech-model remove <model>`, for example `skynet speech-model remove parakeet:v3`. If Windows says a file is in use, close the program using the model and retry. The command prints `missing` once the model folder is gone.

Keys are read from environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, ...) at call time and never written to disk. Use another variable name with `--key-env anthropic=MY_CLAUDE_KEY`.

Pointer lane (optional): with `SKYNET_POINTER=dexter` and `SKYNET_DEXTER_URL=ws://host:port/ws` pointing at a running Dexter-1 server, the planner can write `point "Click the \"Apply\" button"` and a small pointer model finds the target. The clicks, scrolls and drags it returns go through the same safety gate and modes. It only sees frames of the one app the client targets. On an M1 Pro (MLX) a step takes about 0.95 s; a 4090-class GPU is built for about 0.13 s. `skynet doctor` checks the connection. The instruction text and the app's frames go to that server: for a remote one use `wss://` or an SSH tunnel and set `DEXTER_SERVER_KEY` (server) and `SKYNET_DEXTER_KEY` (SkyNet); `ws://` to another host is refused unless `SKYNET_DEXTER_ALLOW_CLEARTEXT=1`.

</details>

<a id="command-grammar"></a>
<details>
<summary><b>📝 Command grammar</b></summary>

```
move X Y            click X Y [left|right|middle] [xN]     double X Y
drag X1 Y1 X2 Y2    scroll X Y DX DY                        type "text"
press KEY[+KEY]     hold KEY | release KEY                  wait MS
hold mouse [left|right|middle] | release mouse
inspect X Y W H     say "short spoken reply"                done "summary"
task add "..." | task activate ID | task done ID | note "..."
point "Click the \"Apply\" button"   (pointer lane, when configured)
press #N            type #N "text"      focus #N             (accessibility element N)
open "Safari"       open "Downloads"                        (open an app or a folder)
open "https://example.com"   open "mailto:hello@example.com"  (Mac app, web page or mail draft)
point X Y ["label"] | point #N ["label"]                     (Guide mode: show, never act)
circle X Y R        arrow X1 Y1 X2 Y2   highlight X Y W H    clear   (ink on the overlay)
```

**Instant commands.** These requests skip the model: the brain matches them first and sends the lines above through the same safety gate and mode.

| Say or type | Runs |
|---|---|
| scroll up / down [N], scroll down a bit | `scroll` at the pointer (push to talk) or the screen centre |
| next tab, previous tab | `press control+tab`, `press control+shift+tab` |
| zoom in, zoom out | `press cmd+=`, `press cmd+-` |
| press cmd+t, press return | `press ...` |
| click, double click, right click | at the pointer when you release the talk shortcut (⌃Space by default) |
| type hello, type "see you at 5, ok" | `type "..."` (quote text that reads like a task) |
| open Safari, open the Downloads folder | `open "..."`: Background opens without taking focus, Drive brings it forward, Dry-run only checks the name |
| open example.com, open github.com/trending | The Mac app adds `https://` to a bare domain and opens it in the default browser. Private mode requires the shared browser. |
| open mailto:hello@example.com?subject=Hello%20there | Start a draft in the default mail app. Only `subject` and `body` are supported. Private mode refuses mail drafts. |
| again, a little more | repeats the last scroll (or half of it) within 15 seconds |

On macOS, `open` can use an app's localized display name even when the Mac uses a different language. After trying filenames and running apps, SkyNet checks names and bundle identifiers in the usual Applications folders. A translated name never wins over another app's filename, bundle identifier or Info.plist name. If several installed apps match at the same level, nothing opens: use the exact filename or the bundle identifier. In Private mode, `open` still opens only the shared app, whichever of its names you use.

Coordinates are screenshot pixels; the executor maps them to screen points. When the app limits itself to one target app, each turn also lists that app's accessibility elements as `#N`, and the model can act on an element by its number instead of guessing pixels. The app checks the element again right before acting and refuses if it changed.

For models that use a 0–1000 grid, Guide scales each point of a pen or marker stroke to the screenshot. It clips the bounds of boxes, highlights, ellipses and eraser marks to the frame. If both ends of a line or arrow land on one pixel, Guide rejects it.

</details>

<a id="what-leaves-your-computer"></a>
<details>
<summary><b>🔒 What leaves your computer</b></summary>

While SkyNet runs, it streams your screen to the model you pick, like other screen agents. The first time, one screen says so before any frame is sent: "SkyNet sends your screen, your voice and the text of the app you are using to <provider>, while it is running." You accept it once. While it is connected, the menu bar shows what goes where: "Screen → OpenAI" while it works for you, "Shared with OpenAI when you ask" while idle, and "OpenRouter (Google model)" when a router passes your request on.

| What | Whole screen (default) | Private mode (one app) |
|---|---|---|
| Screen frames | Every window on the display you use | That app's windows only, the rest black |
| Voice | While you hold the talk shortcut (⌃Space by default), or always while Live is on | Same |
| Accessibility text | The app being acted on; never password fields | That app only; never password fields |

| Who gets it | What | How often |
|---|---|---|
| Your model (OpenRouter, OpenAI, Anthropic, Google, DeepSeek) | Newest frame, task, accessibility text, your notes for the app in use | Once per planning turn |
| Live model (Google by default, or OpenAI) | Voice and screen | While Live is on: about 1 frame a second while you talk |
| DeepSeek, if it is your model, no OpenAI key is saved and no speech model on this Mac is selected | Push-to-talk audio | Per push to talk |
| OpenAI, if its key is saved | Push-to-talk audio, unless a speech model on this Mac is selected; the action and frame for the safety check | Per push to talk; per click or typed text |

A local model keeps it all on your Mac. Settings > Privacy switches between the whole screen and Private mode.

</details>

<a id="safety"></a>
## 🛡️ Safety

SkyNet acts for you and stays out of your way, and you can always stop it:

- **Background by default in the app.** It acts in your apps while your pointer stays put. Dry-run (plans, posts nothing) and Drive (real mouse and keyboard, its own opt-in in Settings) are one click away. The command line stays dry-run unless you pass `--live` and confirm.
- **Asks only before what you cannot undo.** Sending a message or email, deleting, purchases and payments, and entering credentials ask first. Everything else runs without a prompt. Settings > Safety turns confirmations off entirely.
- **Esc twice stops everything.** Press it twice within one second; held keys are released. `--live` refuses to start if it cannot listen for this.
- **Your input wins.** In the CLI and in the app's Drive and Dry-run modes, moving the mouse or typing stops the agent. In Background mode you keep working in other apps while it acts, and Esc twice still stops it. With a gamepad, head pointer or other assistive pointer, set Settings > Safety > Pointer tolerance to Assistive: pointer drift no longer counts as taking over, while a deliberate move, a click or a key still does.
- **Passwords stay out.** Password and secure field values are never read or sent.
- **No telemetry.** Timing logs stay on your machine under `runs/`. Frames go only to the model providers you choose; use a local model if that is not acceptable.
- **MCP stays local.** HTTP binds to `127.0.0.1` and requires a bearer token. Anyone with the token can use the same brain and see screen images. Share it only with trusted clients.

Report vulnerabilities privately; see [SECURITY.md](SECURITY.md).

<a id="faq"></a>
## ❓ FAQ

**Do I need an API key?** Not to try it: the Demo model is scripted and runs offline, and a local model through Ollama needs no key. For real work, one OpenRouter key gives you most models; OpenAI, Anthropic and Gemini keys work directly.

**Where do my keys go?** The app keeps them in your login Keychain and passes the ones the brain needs (your model's key, the Live model's key, and OpenAI's for voice) to the brain it starts, as environment variables of that one process. A brain you start yourself, and the command line, read your environment instead. Keys are never written to files or logs, and provider errors that echo a key back are scrubbed before they are shown or logged.

**What leaves my Mac?** Your whole screen while SkyNet runs (or one app's windows in Private mode), your voice while you hold the talk shortcut (⌃Space by default) or while Live is on, and the text of the app you are using, sent to the providers you picked. See [What leaves your computer](#what-leaves-your-computer). There is no telemetry. Pick a local model if nothing should leave the machine.

**Will it take over my mouse?** Only in Drive mode, which you have to allow in Settings. Dry-run posts nothing, and Background acts in your apps while your pointer stays put. Esc twice stops everything in every mode.

**What does `network (cache write failed)` mean in `skynet models`?** The list is fresh, but SkyNet could not save it for offline use. Check that the `catalog` folder under your configured `data_dir` is writable, then retry with `--refresh`.

**Do I need Xcode?** No. The Command Line Tools build and test everything.

**The app says it cannot find its brain.** Run `make app` in the SkyNet folder (it records where the brain lives), then click Retry. `make doctor` explains anything else that is missing.

<a id="windows-linux"></a>**Windows or Linux?** In preview. The Windows and Linux clients are Rust programs in [`clients/`](clients/README.md) that connect to the same brain as the Mac app. Build them with `make build-clients`; the Windows MSI packaging and the Linux AppImage are described in [`clients/windows/README.md`](clients/windows/README.md) and [`clients/README.md`](clients/README.md). Neither is published as a download yet, and both need more testing on real machines. A Windows client in Rust with the same features as the Mac app is in progress.

<a id="intel-mac"></a>**Intel Mac?** Not supported, and not tested. A source install (`make app`) stops at the `cryptography` package: since version 49 it ships no ready-made wheel for Intel Macs, so pip builds it, which needs a Rust toolchain and OpenSSL 3 (macOS only has LibreSSL). SkyNet does not pin an older `cryptography` because those versions have known security advisories. To try anyway, at your own risk: install Rust with [rustup](https://rustup.rs) and OpenSSL 3 (for example Homebrew's `openssl@3` formula), then run `export OPENSSL_DIR="$(brew --prefix openssl@3)"` and `make app` (the [cryptography install docs](https://cryptography.io/en/latest/installation/#building-cryptography-on-macos) have the details). Other parts may still not work on an Intel Mac.

<a id="roadmap"></a>
## 🗺️ Roadmap

- [x] Rename to SkyNet, with a clean MIT codebase
- [x] Windows and Linux clients in Rust (preview)
- [x] Safety gate and command parser in Rust
- [x] Full brain in Rust (`skynet-brain`), checked against the Python brain
- [ ] One native binary on Windows: the installer ships the Rust brain, no Python
- [ ] Native Windows tray app: popover, onboarding, settings, confirm prompt
- [ ] Companion overlay, drawing, voice and Live mode in the Windows app
- [ ] Drive mode on Windows with a consent flow
- [ ] Signed installers and downloads for Windows and macOS
- [ ] More providers, decision backends and MCP tools

<a id="contributing"></a>
## 🤝 Contributing

Pull requests are welcome. Tests run offline with no network and no real input. Read [CONTRIBUTING.md](CONTRIBUTING.md) for setup and the rules that keep this safe to run on people's machines.

```bash
make test                     # Python tests, then Swift tests (Swift needs a Mac)
```

<a id="license"></a>
## 📄 License

MIT. See [LICENSE](LICENSE).

The optional pointer lane talks to [Dexter-1 0.8B](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B) by Steelman Labs, whose model and [server code](https://github.com/Steelman-Labs/dexter) are licensed under Apache 2.0. Neither is bundled; you run the server yourself.

<p align="center"><b>⭐ If SkyNet saves you clicks, star the repo so others find it.</b></p>
