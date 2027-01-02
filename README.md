<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/skynet-banner-dark.png">
    <img src="assets/brand/skynet-banner-light.png" alt="SkyNet: Talk. It clicks. An open-source desktop agent for Windows, built in Rust." width="100%">
  </picture>
</p>

<h3 align="center">You talk. It clicks.<br>An open-source desktop automation agent for Windows, written in Rust, with macOS and Linux previews.</h3>

<p align="center">
  SkyNet is an AI desktop agent that controls your PC by voice or text (computer use).<br>
  Windows 10 and 11 are the main platform. macOS and Linux have <a href="#-download">preview downloads</a>,<br>
  built and checked on GitHub's machines, not yet run on a real Mac or Linux desktop.
</p>

<p align="center">
  Ask in plain words. SkyNet looks at your screen, plans with the model <b>you</b> pick<br>
  (Claude, OpenAI, Gemini, OpenRouter, DeepSeek or a local model)<br>
  and clicks, types and points for you, with a safety gate on every single step.<br>
  The offline Demo needs no key and only shows a plan.
</p>

<p align="center">
  <a href="https://github.com/Muminur/SkyNet/releases/latest/download/SkyNet-Setup.exe"><img src="https://img.shields.io/badge/Download-SkyNet--Setup.exe-f97316?style=for-the-badge" alt="Download SkyNet-Setup.exe for Windows"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?style=for-the-badge&logo=windows" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/macOS-preview-555555?style=for-the-badge&logo=apple" alt="macOS: preview">
  <img src="https://img.shields.io/badge/Linux-preview-555555?style=for-the-badge&logo=linux&logoColor=white" alt="Linux: preview">
  <img src="https://img.shields.io/badge/Rust-B7410E?style=for-the-badge&logo=rust" alt="Written in Rust">
</p>
<p align="center">
  <a href="https://github.com/Muminur/SkyNet/releases/latest"><img src="https://img.shields.io/github/v/release/Muminur/SkyNet?style=flat-square&logo=github" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="License: MIT"></a>
  <a href="https://github.com/Muminur/SkyNet/stargazers"><img src="https://img.shields.io/github/stars/Muminur/SkyNet?style=flat-square&logo=github&color=yellow" alt="GitHub stars"></a>
  <img src="https://img.shields.io/badge/MCP-server-8b5cf6?style=flat-square" alt="MCP server">
  <img src="https://img.shields.io/badge/Windows%20setup-no%20Python%2C%20no%20admin-0ea5e9?style=flat-square" alt="Windows setup: no Python, no admin rights">
  <a href="https://github.com/sponsors/Muminur"><img src="https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa?style=flat-square&logo=githubsponsors&logoColor=white" alt="Sponsor SkyNet"></a>
</p>

<p align="center"><a href="assets/demo/SkyNet-promo.mp4"><img src="assets/demo/SkyNet-promo.gif" alt="SkyNet in a minute: you talk, it clicks; Dry-run is the default; four modes; open source" width="820"></a><br><a href="assets/demo/SkyNet-promo.mp4">Watch the one-minute video (with sound)</a></p>

<p align="center">
  <b>⭐ If SkyNet saves you a click, give it a star. It helps others find it.</b>
</p>

<p align="center">
  <a href="#-download">Download</a> ·
  <a href="#-quick-start">Quick start</a> ·
  <a href="#-how-it-works">How it works</a> ·
  <a href="#-what-it-looks-like">Pictures</a> ·
  <a href="#-four-modes-you-stay-in-charge">Modes</a> ·
  <a href="#-safety-and-privacy">Safety</a> ·
  <a href="#-use-any-model">Models</a> ·
  <a href="#-build-from-source">Build from source</a> ·
  <a href="#-roadmap">Roadmap</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/popover-dark.png">
    <img src="assets/windows/popover-light.png" alt="The SkyNet popover: an ask field (Ask SkyNet, or hold Ctrl+Space to talk), the mode switch with Dry-run, Background, Guide and Drive, Notepad picked as the app, a Live switch, and three sample tasks: one working, one done, one stopped." width="360">
  </picture>
  &nbsp;&nbsp;
  <img src="assets/windows/real/background-notepad.png" alt="Notepad on a real Windows 10 PC, in an earlier build, with the text Hello from SkyNet, typed by SkyNet in Background mode while the mouse pointer stayed where it was. Windows draws a yellow border around the shared window." width="440">
</p>
<p align="center"><sub>Left: the popover, one click on the tray icon away, drawn by SkyNet 0.4.0 with sample tasks. Right: a real screenshot from an earlier build: Background mode typed into Notepad on a Windows 10 PC; the pointer never moved.</sub></p>

---

## 📥 Download

| System | File | State |
|---|---|---|
| **Windows** 10 or 11, x64 | [`SkyNet-Setup.exe`](https://github.com/Muminur/SkyNet/releases/latest/download/SkyNet-Setup.exe) (about 25 MB) | The main version. Not signed yet. |
| **macOS** 14 or later, Apple silicon only | [`SkyNet-macOS.dmg`](https://github.com/Muminur/SkyNet/releases/latest/download/SkyNet-macOS.dmg) (about 150 MB) | **Preview**, unsigned |
| **Linux**, x86_64, glibc 2.39 or newer | [`SkyNet-linux-x86_64.AppImage`](https://github.com/Muminur/SkyNet/releases/latest/download/SkyNet-linux-x86_64.AppImage) (about 78 MB) | **Preview**, command line only |

**macOS and Linux are a preview: built and checked on GitHub's machines, not yet run on a real Mac or Linux desktop.**

These links lead to the latest release, 0.4.0. [Release notes and all files](https://github.com/Muminur/SkyNet/releases/latest) · [`SHA256SUMS.txt`](https://github.com/Muminur/SkyNet/releases/latest/download/SHA256SUMS.txt) · [Check the download](#check-the-download)

SkyNet's author has run version 0.2.0 on a real Windows 11 desktop with models from Anthropic, OpenAI, OpenRouter, Gemini and Groq, and tested many tasks that it finished. Version 0.3.0 fixes two faults of 0.2.0: it could request the text of a masked field inside an editable combo box, and it could overwrite a history or memory file that it could not read. In 0.3.1, a stop in Live also drops the actions that had not started yet. Version 0.4.0 closes a privacy gap on Windows: every version before it could read the hidden copy of a password that some login windows keep ([what to do](docs/release-notes/v0.4.0.md#privacy-hidden-password-boxes-windows-all-versions-up-to-031)); [some copies remain](docs/release-notes/v0.4.0.md#known-limits) that it cannot tell from ordinary text. The new code since 0.2.0 passed the automated tests, but nobody has run it with everyday apps, a real microphone or real providers yet. What was and was not checked: [0.4.0](docs/release-notes/v0.4.0.md#what-was-and-was-not-checked), [0.3.1](docs/release-notes/v0.3.1.md#what-was-and-was-not-checked), [0.3.0](docs/release-notes/v0.3.0.md#what-was-and-was-not-checked), [0.2.0](docs/release-notes/v0.2.0.md#what-was-and-was-not-checked-on-a-real-pc).

### 🪟 Download for Windows

1. **Download** [`SkyNet-Setup.exe`](https://github.com/Muminur/SkyNet/releases/latest/download/SkyNet-Setup.exe). It is the only file you need.
2. **Run it.** The setup is not signed yet, so Windows SmartScreen may show "Windows protected your PC". [Check the file](#check-the-download) first, then choose **More info** and **Run anyway**.
3. **Install.** Choose **Install**, or **Options** first if you want to leave out on-device speech. Then choose **Launch SkyNet**. Its icon is in the system tray near the clock, and **SkyNet** is in the Start menu.
4. **Set it up.** [Five short steps](#first-run-five-short-steps) show what is sent and to whom, and let you pick a model. Paste that provider's key, or pick **Demo**, which needs no key and only shows a plan. SkyNet starts in Dry-run: it plans, and clicks and types nothing.

**What the setup does**

- It installs SkyNet for your Windows account only, in `%LOCALAPPDATA%\Programs\SkyNet`. It needs no administrator rights and no Python.
- It downloads the optional Parakeet v3 speech model (about 670 MB) from Hugging Face, so your voice can be turned into text on your PC. This is on by default. With it, the install needs about 1.3 GB of free space while it runs. If the download fails, SkyNet is still installed, and **Settings > Voice > Download** gets the model later.
- It does not make SkyNet start when you sign in to Windows. You can turn that on in the last step of the first run, or in Settings.

### 🍎 Download for macOS (preview)

You need macOS 14 or later on Apple silicon. The app is unsigned and Apple has not checked it, so macOS blocks it the first time. [Check the file](#check-the-download) first, then:

1. **Download** [`SkyNet-macOS.dmg`](https://github.com/Muminur/SkyNet/releases/latest/download/SkyNet-macOS.dmg), open it and drag **SkyNet** to **Applications**.
2. **Try to open SkyNet.** macOS says that it cannot check the app. Close that message, and do not move the app to the Trash.
3. **Allow it.** Open **System Settings > Privacy & Security**, scroll down, and click **Open Anyway** next to the message about SkyNet. If the button is not there, try to open SkyNet again first.
4. **Confirm** that you want to open it. macOS may ask for your password. After that it opens like any other app.

Setup then asks for the macOS permissions SkyNet needs and lets you pick a model. **On a Mac, SkyNet shares the whole screen by default while it runs.** A new install starts in Dry-run: it plans, and clicks nothing until you pick another mode. An update does not change the mode you use: older versions started in Background mode, which acts, so choose Dry-run if you only want to see a plan.

### 🐧 Download for Linux (preview)

This is a command-line client for X11 and Wayland, with no window and no voice. You need glibc 2.39 or newer (Ubuntu 24.04 or newer, for example) and the system library `libpipewire-0.3` (package `libpipewire-0.3-0t64` on Ubuntu, `pipewire-libs` on Fedora). Download [`SkyNet-linux-x86_64.AppImage`](https://github.com/Muminur/SkyNet/releases/latest/download/SkyNet-linux-x86_64.AppImage), [check it](#check-the-download), then:

```sh
chmod +x SkyNet-linux-x86_64.AppImage
SKYNET_PROVIDER=fake:demo SKYNET_DECIDER=local ./SkyNet-linux-x86_64.AppImage --text "show me a dry run"
```

This runs the scripted Demo model, which needs no key and clicks nothing. Dry-run is the default. Without FUSE, put `APPIMAGE_EXTRACT_AND_RUN=1` in front of the command. Options and limits: [`clients/README.md`](clients/README.md#linux-client).

On Wayland, your desktop first asks to share the screen. Sharing the whole screen is tested in Dry-run on a virtual screen of Mutter, GNOME's compositor, on GitHub's machine, with a stand-in for the dialog that asks you. A full GNOME, KDE or wlroots desktop has not been run, nor has `--private` on Wayland. X11 is tested more widely, also on a virtual screen.

The client shares your whole screen with the model you set, unless you name one app with `--private NAME`. Started in a terminal, it asks there before a step that needs your yes: type `yes` and Enter within 30 seconds. Anything else is a no. A run whose input or error output is not that terminal (input from a pipe or a file, for example), or that runs in the background, is not asked: there such a step is refused. A run lasts until the task ends. `--seconds N` sets a limit; the time a question waits does not count. Ctrl+C in the terminal stops it, and so does Esc twice on X11.

### Check the download

Compare the SHA-256 of your file with its line in [`SHA256SUMS.txt`](https://github.com/Muminur/SkyNet/releases/latest/download/SHA256SUMS.txt) from the same release (capital or small letters do not matter). If they differ, do not open the file. Run the line for your system in the folder where you saved the file:

```powershell
Get-FileHash .\SkyNet-Setup.exe -Algorithm SHA256    # Windows, in PowerShell
```

```sh
shasum -a 256 SkyNet-macOS.dmg                       # macOS
sha256sum SkyNet-linux-x86_64.AppImage               # Linux
```

GitHub Actions builds the files, and GitHub attests where they came from. With the [GitHub CLI](https://cli.github.com) you can check that too, for any of them:

```sh
gh attestation verify SkyNet-Setup.exe --repo Muminur/SkyNet
```

### Update, uninstall, install without a window (Windows)

- **Update:** 0.4.0 is the first version with an update key. Versions up to 0.3.1 have none and cannot update themselves: download the newer `SkyNet-Setup.exe` and run it. It replaces the installed version and keeps your settings, history and keys. From 0.4.0 on, **Settings > General > Updates > Check now** asks GitHub for a newer release, and **Install update** installs it once that release is signed with SkyNet's update key. A release is signed after it is published, on the owner's own PC (the private key is not on GitHub); until then SkyNet names the new release with its link and does not offer to install it. Nobody has installed an update this way yet: the first will be the one from 0.4.0 to the release after it.
- **Uninstall:** open **Settings > Apps > Installed apps** (**Apps & features** on Windows 10) and select **SkyNet > Uninstall**. Your settings, history and API keys stay unless you tick **Remove my data too**, which deletes them for good (the last page names a list of what was removed and of any file that was in use and stays).
- **Without a window:** this installs everything by default, the speech model included. Add `InstallSpeechModel=0` to leave the model out.

  ```powershell
  .\SkyNet-Setup.exe /quiet /norestart
  ```

To build SkyNet yourself, see [Build from source](#-build-from-source).

## 🪂 Why SkyNet

This section and the ones below describe the Windows app. The macOS and Linux previews [differ](#macos-and-linux).

- **🎙️ Talk, it clicks.** Hold <kbd>Ctrl</kbd>+<kbd>Space</kbd> anywhere and say it, or type in the popover. A dry run with Claude Haiku planned *"Open the Start menu and find Notepad"* (`press win`, `type "notepad"`, `wait`, `done`) in about **2 seconds**.
- **🦀 Small, native, written in Rust.** Two programs: `skynet.exe` (about 21 MB) and `skynet-brain.exe` (about 28 MB with on-device speech). One setup of about 25 MB (`SkyNet-Setup.exe`, per user), **no admin rights, no Python**, nothing else to install; it fetches the on-device speech model for you, or leaves it out if you untick it.
- **🫥 Works without stealing your mouse.** Background mode acts inside one app through UI Automation and posted messages. Your pointer stays where it is and you keep working. Typing into a classic Windows text field by its element number (`type #N`) goes by window messages and normally leaves that app where it is (tried on Windows' plain edit control only). Other kinds of fields, and buttons pressed by their number (`press #N`), go through UI Automation, and that can bring the app to the front: in SkyNet's own test it did with Microsoft Edge and with a WPF window.
- **🔒 Your voice stays on your PC.** On-device speech (Parakeet, a one-click download in Settings): a spoken request became text in about **0.9 s** once the model was loaded, on a 4-core laptop. The model starts to load when you first push to talk, not when SkyNet starts, so that first request is slower (27.7 s in one early measurement on that laptop, not repeated on this build; [details](docs/windows-verification.md)).
- **🛡️ Safety in code, not in a prompt.** Every command passes a safety gate. Sending, deleting, paying and passwords wait for a confirm pill, and waiting it out means no. **Esc twice** or Stop ends a running task (about **0.6 s** on a real PC, with an earlier build).
- **🧠 Any model, your key, your PC.** Claude, OpenAI, Gemini, OpenRouter, DeepSeek, Ollama / LM Studio / vLLM, or your ChatGPT plan through the Codex CLI. Keys live in Windows Credential Manager. Other agents (Claude Code, Codex, Cursor) can drive it through MCP.

## 🚀 Quick start

On Windows, [download and install](#-download-for-windows) SkyNet first, then open it from the setup's last page or the Start menu.

### First run: five short steps

| Step | What happens |
|---|---|
| 1. Welcome to SkyNet | What SkyNet is, in one screen. **Get started**. |
| 2. What is sent, and to whom | The disclosure, in plain words. Nothing is shared until you choose **I understand**. |
| 3. Pick your model | OpenRouter, OpenAI, Anthropic, Gemini, DeepSeek, Groq or Demo. Paste a key (stored in Credential Manager; Gemini keys start with `AIza` or `AQ.`), use an agent already signed in on this PC (a ChatGPT sign-in in Codex offers your ChatGPT plan), skip the key and add it later in Settings, or pick **Demo**: no key, no network. The Demo only shows a plan and never acts. |
| 4. Talk to it | Speech to text: On this PC (Parakeet), Groq, OpenAI or Gemini in the cloud (with that provider's key), or No voice. Hold <kbd>Ctrl</kbd>+<kbd>Space</kbd> to talk. |
| 5. All set | Start SkyNet when you sign in to Windows if you like, then **Try it**: a real dry run on your screen that plans and clicks nothing. **Done** opens the popover. |

Then type a request and press Enter. Dry-run is the default, so the first thing you see is the plan, not a click.

### Background and Live

- Type commands in **Ask SkyNet**. For **Background**, first open the target
  app, then pick it from **Choose an open app** under the Background tab.
  Click **Refresh** if you just opened it. A minimized app works too: SkyNet
  shows its window again, without giving it focus, and places it behind your
  other windows.
- SkyNet remembers the app you chose. If it is closed or minimized at startup,
  on a mode switch or on Refresh, Background stays selected and the status
  shows **Open** and the app name. Nothing is sent until the app is open. After
  you close and reopen the app, SkyNet binds to the new copy on your next
  request, on Refresh, or when you choose the same app in the list again. While
  the copy it is using is still running, it stays with that copy, even if
  another copy of the same app is open in front.
- Background cannot press shortcuts with Ctrl, Alt, Shift or Win on Windows.
  SkyNet uses the app's menus, buttons and numbered elements instead, and tells
  you when a step needs Drive mode. Plain keys such as Enter, Tab, Backspace,
  Escape and the arrows work. Clicks by position do not reach a window's title
  bar, menu bar or scroll bars, or a window waiting behind its own dialog, and
  SkyNet says so instead of clicking.
- When SkyNet uses a button or field by its number, it reads it again right
  before. It must still be there with the same name and place, in the same
  window, and in a dialog also with the same title and text around it: an "OK"
  in the next dialog is not the one the safety check looked at. Else nothing is
  pressed and the model looks again. So in a dialog whose text keeps changing
  (more than a percentage or a countdown, for example the name of each copied
  file) only "Cancel" can be pressed by number, and after five such refusals in
  a row the task ends. A dialog that a web page draws without saying that it is
  one is not recognised, and on Linux a text that an app reports without a name
  is not compared.
- Typing into a **password field** always asks first. Before SkyNet types or
  presses a key, it checks where the keys would go: a classic Windows text
  box says for itself whether it is a password field, and any other control
  (a browser, a WPF or Store app) is asked through UI Automation. If the focus
  is in a password field, or SkyNet cannot tell (the window holds a password
  field and the focused element is unknown, a browser does not show its page
  to UI Automation yet, Firefox says only that its page, or a part of it that
  takes no keys, has the focus while the page holds a password field, or UI
  Automation fails or times out), it counts as a password field and asks you, even with confirmations
  turned off. Waiting out the countdown means no. When SkyNet cannot check the
  field, you approve text you cannot read, and only the hard deny rules have
  run on it. What you type is shown as dots in the pill, in History and in the
  logs, unless SkyNet has checked that the keys go into an ordinary field. A
  Dry-run checks no field, so there the lines that type text or press
  character keys are stored as dots, while your own request and the model's
  sentences are stored as written. If SkyNet could not check and you say yes,
  the line stays dots, and once it is typed its text (three characters or
  more) is shown as dots in that task's title and in what SkyNet shows and
  keeps until it is closed; no earlier record is rewritten. If SkyNet then finds an ordinary field, that yes does not count:
  the line is checked again like any other line (and you are asked again if
  that check asks), nothing is learned from it, and it is shown as written
  once it ran. Only text meant for a field known to be a password field is
  also taken out of the rest of History, Memory and task titles. SkyNet can
  only see what an app reports to UI Automation: an app that exposes no
  accessibility tree (a remote desktop or virtual machine window, a terminal
  asking for a password, a custom-drawn or Java window) can look as if it had
  no password field when it has one.
- To use **Live** (Gemini Live or OpenAI Realtime), save that company's key
  (a Gemini API key from Google AI Studio, or an OpenAI key), pick the Live
  model in **Settings > Voice** and turn **Live** on in the popover. The first
  time for each company, SkyNet asks "Use Gemini Live for Live?" (or OpenAI
  Realtime) and names who receives what: Live sends your microphone and screen
  to Google (Gemini Live) or OpenAI (OpenAI Realtime) while it is on, and the
  planner and safety-checker models you chose also see the screen while Live
  acts. Nothing is streamed until you choose **Use**; **Cancel** leaves Live
  off. With on-device speech to text, **Use** also switches on **Allow Gemini
  Live with local push-to-talk** (or **Allow OpenAI Realtime with local
  push-to-talk**) in Settings > Voice, for that company only. SkyNet never
  switches the company Live uses by itself: a running Live stays with its
  company, and with only the other company's key saved it asks before using
  that one.
- To withdraw your agreement, press **Ask again before using Live** in
  Settings > Voice: it forgets every agreement and stops Live if it is on.
  Turning a company's **Allow ... with local push-to-talk** switch from on to
  off and saving also forgets that company's agreement. SkyNet then asks
  again before the next start.
- A Gemini subscription cannot be signed in: Gemini Live needs a Gemini API
  key, and a Google AI Pro or Ultra subscription does not replace it. Provider
  charges may apply. Turn Live off to stop streaming. Ordinary push-to-talk
  still uses your selected speech to text.

## 🧭 How it works

<p align="center">
  <img src="assets/readme/how-it-works.svg" alt="How SkyNet works. 1, you ask by voice or text, and SkyNet shares change-gated screen frames only while a request runs or Live is on. 2, skynet-brain on your PC asks the model you picked to plan one command per line, such as press win, type notepad, done; every line passes the safety gate, and risky steps such as send, delete, pay or password wait for the confirm pill, where waiting means no. 3, skynet.exe acts in your mode: Dry-run shows the plan, Background uses UI Automation and posted messages in one app, Guide points and draws on a click-through overlay, Drive uses SendInput after you allow it. New frames come back and the loop continues. Esc twice or Stop ends everything." width="100%">
</p>

1. **You ask.** Hold <kbd>Ctrl</kbd>+<kbd>Space</kbd> and talk, type in the popover, or turn on Live and just keep talking.
2. **The brain plans.** `skynet-brain.exe` runs on your PC, listens on loopback only, and sends the newest frame and your request to the model you picked. The model answers one command per line, and each line runs as soon as it is written.
3. **The gate checks every line.** Deny rules in code first, then a quick decision model for risk. Anything that sends, deletes, pays or types a password asks you first.
4. **The app acts in your mode.** Dry-run shows it, Background does it inside one app, Guide points at it, Drive does it with the real mouse and keyboard. Fresh frames go back, and the loop runs until the task is done.
5. **You stop it any time.** Esc twice, or Stop, in every mode.

### Windows architecture

<p align="center">
  <img src="assets/readme/windows-architecture.svg" alt="SkyNet on Windows. skynet.exe, the tray app in Rust and Slint, holds the popover, settings, first-run setup, history and replay, memory and app notes, the confirm pill, the drawing overlay, the Ctrl+Space hotkey, microphone and speaker, and the Esc-twice watch; it sees through Windows.Graphics.Capture and acts through UI Automation, posted messages and SendInput. It talks over a WebSocket on 127.0.0.1 to skynet-brain.exe, which holds the planner and model providers, the safety gate and decision model, memory and notes, instant commands, on-device speech, Live mode, the MCP server and the command line. Only the brain talks to your model, over HTTPS. Other agents connect to its MCP server. API keys live in Windows Credential Manager and go only to the brain, when it starts. Both ship in one per-user MSI with no admin rights and no Python." width="100%">
</p>

The app starts the brain on a free loopback port inside a Windows Job Object, so the brain never outlives it. Keys are read from Credential Manager and handed only to the brain's environment. Details: [`clients/app/README.md`](clients/app/README.md) (the tray app), [`clients/brain/server/README.md`](clients/brain/server/README.md) (the brain), [`clients/windows/README.md`](clients/windows/README.md) (capture, UI Automation, input and hooks).

## 📸 What it looks like

The app drew these pictures itself, with sample text (`skynet --shots`). They show version 0.4.0, in light or dark like your GitHub theme. They are not screenshots of a real PC: the tasks, notes, keys and sign-ins in them are made up.

<table>
<tr>
<td width="33%" align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/onboarding-1-dark.png">
    <img src="assets/windows/onboarding-1-light.png" alt="SkyNet setup, step 1 of 5: Welcome to SkyNet, with a Get started button." width="100%">
  </picture><br>
  <sub><b>First-run setup</b> in five steps, all by keyboard if you like.</sub>
</td>
<td width="33%" align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/onboarding-3-dark.png">
    <img src="assets/windows/onboarding-3-light.png" alt="SkyNet setup, step 3 of 5: Pick your model. ChatGPT and Claude are shown as signed in on this PC (sample content); under them are provider tabs for OpenRouter, OpenAI, Anthropic, Gemini, DeepSeek, Groq and Demo, a field for the key, and a Skip button." width="100%">
  </picture><br>
  <sub><b>Pick your model.</b> The key goes to Credential Manager. No key? Use the Demo.</sub>
</td>
<td width="33%" align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/onboarding-5-dark.png">
    <img src="assets/windows/onboarding-5-light.png" alt="SkyNet setup, step 5 of 5: All set, with a switch to start SkyNet at sign-in and Try it showing Planned 2 steps. Nothing was clicked." width="100%">
  </picture><br>
  <sub><b>Try it</b> plans on your screen and clicks nothing. The two steps here are a sample.</sub>
</td>
</tr>
<tr>
<td align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/history-dark.png">
    <img src="assets/windows/history-light.png" alt="SkyNet History: a search field, three tasks, and one task with its four actions in plain words, a tick or a cross on each, and Replay in Dry-run and Copy log buttons." width="100%">
  </picture><br>
  <sub><b>History:</b> every step in plain words, search, Replay in Dry-run, Copy log.</sub>
</td>
<td align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/memory-dark.png">
    <img src="assets/windows/memory-light.png" alt="SkyNet Memory and notes: a preference and two remembered tasks with a Clear memory button, two notes for Outlook with Remove and Edit, and a list of running apps." width="100%">
  </picture><br>
  <sub><b>Memory and per-app notes</b>, kept on this PC. Notes go only with their app.</sub>
</td>
<td align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/drive-consent-dark.png">
    <img src="assets/windows/drive-consent-light.png" alt="Allow Drive mode? dialog explaining that SkyNet uses the real mouse and keyboard, that moving the mouse takes over, and that Esc twice stops everything, with Not now and Allow Drive buttons." width="100%">
  </picture><br>
  <sub><b>Drive asks first.</b> Real mouse and keyboard only after you allow it.</sub>
</td>
</tr>
<tr>
<td align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/settings-dark.png">
    <img src="assets/windows/settings-light.png" alt="SkyNet Settings, General: Appearance (System, Light, Dark), start with Windows, the show and hide shortcut Ctrl+Alt+S, and Updates with SkyNet 0.4.0." width="100%">
  </picture><br>
  <sub><b>Light, dark or follow Windows</b>, every window at once.</sub>
</td>
<td align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/settings-models-dark.png">
    <img src="assets/windows/settings-models-light.png" alt="SkyNet Settings, Models: the planner Anthropic with a masked sample key marked Tested, and the safety checker On this PC, which needs no key." width="100%">
  </picture><br>
  <sub><b>Models:</b> one plans, one checks for risk. Test a key before you use it.</sub>
</td>
<td align="center" valign="top">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/settings-voice-dark.png">
    <img src="assets/windows/settings-voice-light.png" alt="SkyNet Settings, Voice: the microphone with a Test microphone button, and speech to text set to Groq with a field for its key." width="100%">
  </picture><br>
  <sub><b>Voice:</b> pick the microphone, and speech to text in the cloud or on this PC.</sub>
</td>
</tr>
</table>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/windows/confirm-pill-dark.png">
    <img src="assets/windows/confirm-pill-light.png" alt="The confirm pill: a countdown ring at 3, the step in plain words, Press Send in Mail, Cancels in 3 s, and Cancel and Allow buttons." width="460">
  </picture><br>
  <sub><b>The confirm pill.</b> Risky steps wait for you. Hovering pauses the countdown; Esc is Cancel; no key ever confirms; running out of time means no.</sub>
</p>

### On a real PC, from an earlier build

These two, and the Notepad picture at the top of this page, are real screenshots of an earlier build on a Windows 10 PC. The Notepad pictures show what a drawn window cannot: SkyNet at work in another app. The last one shows Live switched on. What was checked, and how: [`docs/windows-verification.md`](docs/windows-verification.md).

<p align="center">
  <img src="assets/windows/real/guide-drawing.png" alt="Guide mode on a real PC, in an earlier build: in Notepad, a red circle drawn around the Format menu and an arrow labelled Format menu pointing to it, on a click-through overlay." width="620"><br>
  <sub><b>Guide draws on your screen.</b> "In Notepad, circle the Format menu and draw an arrow to it": a circle and a labelled arrow, about 3 s, nothing clicked. Real screenshot, earlier build.</sub>
</p>

<p align="center">
  <img src="assets/windows/real/live-on.png" alt="The popover of an earlier build on a real PC with Live on: Listening and watching." width="360"><br>
  <sub><b>Live:</b> talk and SkyNet acts while you speak (Gemini Live or OpenAI Realtime). Real screenshot, earlier build, in Dry-run: nothing is clicked.</sub>
</p>

## 🚦 Four modes. You stay in charge.

| Mode | What it does | Your pointer |
|---|---|---|
| 🧪 **Dry-run** (default) | Plans on your real screen and shows every step. Clicks and types nothing. | untouched |
| 🫥 **Background** | Acts inside the one app you pick, through UI Automation and messages posted to that app's windows. It remembers the app and can bring back a minimized one behind your windows. No Ctrl, Alt, Shift or Win shortcuts. You keep working elsewhere. Typing by element number (`type #N`) normally leaves a classic text field's app where it is; other kinds of fields, and buttons pressed by number, go through UI Automation, and an app can come to the front there. Typing into a password field always asks first. | never moves |
| 🧑‍🏫 **Guide** | Explains and points: boxes, arrows, step badges and labels on a click-through overlay. Never clicks or types. | never moves |
| 🚗 **Drive** | Uses the real mouse and keyboard (`SendInput`), behind a one-time consent dialog. Move the mouse, click or press a key and you take over at once. | moves |

Confirmations and **Esc twice** work the same in every mode.

## 🔐 Safety and privacy

**What leaves your computer.** This is what SkyNet tells you before anything is shared (word for word from the app):

> - While a request runs, SkyNet shares your screen (or, in Background, only the app you pick) and what you type with the model you choose in Settings. Windows draws a yellow border around what is shared.
> - Your API keys stay in Windows Credential Manager. Only the SkyNet brain on this PC receives them, when it starts.
> - Dry-run is the default: SkyNet plans and shows what it would do, and clicks or types nothing.
> - Background acts only in the app you pick, without moving your pointer. Guide only points and explains.
> - Before sending, deleting, paying or entering credentials, SkyNet asks. Waiting out the countdown means no.
> - Press Esc twice, or Stop, to stop everything at once.

And the rest:

- **Voice.** The microphone opens only while you hold <kbd>Ctrl</kbd>+<kbd>Space</kbd>, or while Live is on. With on-device speech (Parakeet) your voice is turned into text on this PC. Live streams voice and screen to the Live model (Gemini Live: Google; OpenAI Realtime: OpenAI) while it is on, and SkyNet asks once per company before the first use. Live turns itself off when the PC is locked or goes to sleep, and after ten minutes in which nobody talks to it and nothing runs. The macOS preview has the ten-minute rule too. It is also made to end Live, and to drop a push to talk that is still open (which also stops a running task), when the Mac is locked, goes to sleep, turns its screens off or switches to another user, but that was tested only with simulated notifications, never on a real Mac, and Apple does not document the lock notification: turn Live off yourself before you leave. On both, Live stays off until you turn it on again. A lost connection is tried again for a minute; what you say meanwhile is not heard.
- **Passwords stay out.** SkyNet never asks Windows for the text of a field that Windows reports as a password field. It checks that again right before it reads a field's text, also for a password field inside that field (an editable combo box holds one), and a check that fails counts as a password field. SkyNet checks again after the read and drops the text when the field is a password field then. A field that is unmasked again in that instant is still read; its text is on the screen then. A password field is never typed into by element number either. Typing into one always asks first, even with confirmations turned off, and what was typed is shown as dots in the pill, in History and in the logs, unless SkyNet has checked that the keys go into an ordinary field (a Dry-run checks no field, so there the lines that type text or press character keys are stored as dots, and your own request and the model's sentences as written). SkyNet can only see what an app reports to UI Automation, so an app with no accessibility tree (a remote desktop or virtual machine window, a terminal asking for a password, a custom-drawn or Java window) can hide a password field from it. Some login windows keep the password in a second, hidden text box, for "show password". SkyNet neither reads nor types into a text field that has no size, nor, in a window that holds a password field, one that Windows calls off-screen or that lies outside the window. In such a window it also leaves out a label that cannot be seen. It cannot tell a hidden copy that is transparent, lies behind something, is only a pixel in size, is cut off by a part of its window, or is in another window than the password field. And a web page that turns its only password field into plain text ("show password") has no password field meanwhile. More gaps remain: a secret that an app puts in the name or help text of a control can be read. A password field inside another field can be missed when it does not answer Windows, which may then skip it without saying so. The list of a combo box with many choices is not searched again right before or after the read, so a password field inside that list can be missed when it appeared or was masked after SkyNet listed the window's controls, when Windows does not count it as a control, or when Windows left it out of the controls of a window made of more than some 500 child windows. Any other field that holds too much to check quickly, and most fields that hold something once a window has taken four seconds to read, is shown to the model as "text not read".
- **The confirm pill.** Sending, deleting, paying and entering credentials ask first. Hovering pauses it, Esc is Cancel, no key ever confirms, and running out of time means no.
- **Esc twice, or Stop.** Ends everything in every mode, and lets go of any key or button the agent holds. Measured on a real PC with an earlier build: about 0.6 s. On the macOS preview, stopping the screen sharing does the same: the running task and Live end, and SkyNet acts again only after you choose "Share again" in its menu and ask for something.
- **Your input wins in Drive.** Moving the mouse, a click or a key press takes over, also between two steps and while the model thinks (in the Windows and Linux app, in the first second after your request only a click or a key does, so your hand can leave the mouse; the macOS preview has no such pause). Whatever the model had already sent is refused. With Live on it is the same between two of Live's steps, once it has clicked, typed or done anything else for your request (not when it only drew: you can click what it shows you), until its model ends its turn, you say something new, or ten seconds pass without a sign of it (a move of the mouse then stops nothing, because nothing runs). If Live is on it stays on, but it should do nothing more until you speak or type again ([rare exceptions](docs/release-notes/v0.3.1.md#known-limits); that page is about 0.3.1, where typing did not wake Live yet). What you type after a stop goes to the Live model (Gemini, OpenAI), which may act to answer it; at any other time typing starts a normal task.
- **No telemetry.** SkyNet has no analytics and no phone-home. It connects only to the model provider you pick, to Hugging Face when it downloads a speech model, and to GitHub when you check for updates: when you choose **Check now** (on a Mac, **Check for Updates…**), or once a day if you turn that on (it is off by default). A check sends no cookies, no sign-in and no id, and SkyNet offers to install only a release that is signed with its update key. A version without an update key (0.3.1 and older) never contacts GitHub: it could not verify an update. History, memory and run logs stay on your PC. A local model keeps everything on your machine.
- **Loopback only.** The brain listens on 127.0.0.1. Its MCP HTTP server needs a bearer token.

Report vulnerabilities privately: [SECURITY.md](SECURITY.md).

## 🧠 Use any model

The model step in setup offers **OpenRouter, OpenAI, Anthropic, Gemini, DeepSeek, Groq** and the **Demo**. Settings > Models takes any of these provider strings:

| Provider string | Uses |
|---|---|
| `anthropic:<model>` | Anthropic Messages API (Claude), streamed |
| `openai:<model>` | OpenAI Responses API, streamed |
| `gemini:<model>` | Google Gemini, streamed |
| `openrouter:<model id>` | any model on OpenRouter |
| `deepseek:<model>` | DeepSeek, streamed |
| `groq:<model>` | Groq's OpenAI-compatible endpoint. Its one vision model open to everyone, `qwen/qwen3.8-27b`, is a preview at Groq: it may change or go at short notice |
| `mistral:<model>` | Mistral, for example `mistral:mistral-small-latest`. Tested with stand-ins only, not yet with a Mistral account, so setup and the model list do not offer it: choose Custom in Settings > Models and type it |
| `ollama:`, `lmstudio:`, `vllm:`, `openai-compatible:` | local or self-hosted servers, no key needed. At an `http://` address, a model gets up to 5 minutes to load before its first word |
| `vercel:<model>` | Vercel AI Gateway |
| `chatgpt:` | your ChatGPT plan, no API key, through the Codex CLI you signed in with; locked down to one tool that returns command lines. Codex starts when SkyNet opens a session (also for `structured:chatgpt:` as the decision model), and a later `codex login` counts from the next task on |
| `fake:demo` | the scripted Demo: no key, no network. It only shows a plan; outside Dry-run it says so and does nothing |

**Live models:** `gemini-live:` (default) and `openai-realtime:` (each needs that provider's API key, and SkyNet asks before the first use of each; a Gemini subscription cannot be signed in), and the **Offline try-out** (`fake:fixture`), a fixed script of clicks and typing that never acts in your apps, with no key and no Live provider contacted (a cloud safety-checker model you chose still sees the screen while it runs); it starts in Dry-run only. **Decision models** for the quick yes/no questions: `local` (offline), `structured:<provider>`, `openai`, `jev`, `nemotron`. **Speech to text:** on-device Parakeet or Whisper, or a cloud model.

<details>
<summary><b>🔌 Use it from other agents (MCP)</b></summary>

`skynet-brain mcp` serves MCP over stdio, and over HTTP with a bearer token. It finds the running SkyNet app by itself: the app's brain writes `control-<port>.json` in `%USERPROFILE%\.skynet`, and `skynet-brain mcp` uses the brain whose port proves it holds that file's token (the app's own brain first). So the setup below reaches the app you have open, with the same brain and the same safety gate: a line that types into a password field asks you in the app, like any other risky step. With the app not running (or no app connected), it answers in dry-run with no screen: a task ends with a message that no app is connected, and nothing is clicked. A brain that is running but does not answer is reported as an error; it never falls back to a local dry-run. So is a brain run as administrator when `skynet-brain mcp` is not, if it is the one that would be used: it cannot be checked as yours, nothing is sent to it, and the error says to run both as administrator, or neither.

Claude Code:

```powershell
claude mcp add skynet -- "$env:LOCALAPPDATA\Programs\SkyNet\skynet-brain.exe" mcp
```

Codex (`~/.codex/config.toml`) or Cursor (`.cursor/mcp.json`): point `command` at the same `skynet-brain.exe` with `args = ["mcp"]`.

HTTP: set `SKYNET_MCP_TOKEN` to a random secret of 32 or more characters, run `skynet-brain mcp --http 127.0.0.1:8766`, and send `Authorization: Bearer <token>` on every request to `/mcp`.

| Tool | What it does |
|---|---|
| `skynet_observe` | Latest screen frame plus mode and tasks |
| `skynet_run_task` | Start a task; returns a task id |
| `skynet_task_status`, `skynet_tasks` | Follow one task or list them |
| `skynet_elements` | What is in the app you chose in SkyNet, as numbered lines (`#3 button "Save" @120,40`): the same list the model gets, without password fields. No app chosen, no list |
| `skynet_act` | Send command lines, through the safety gate. With the `table` that `skynet_elements` gave, lines such as `press #3` are sent only if those numbers still hold when the call begins; else nothing is sent. That is checked once, not again before each line of the call; each `#N` is still used only in the same window and dialog |
| `skynet_wait` | Wait up to 50 seconds until a task ends or SkyNet asks you something ("Waiting for you"). The other program is told that you are asked; only you can answer, in SkyNet |
| `skynet_decide` | Ask the decision model typed questions about the frame |
| `skynet_point` | Hand one pointer step to the optional pointer lane |
| `skynet_stop` | Stop the planner and cancel pending commands, at once even while another call still runs. Live stays on, but should do nothing more until you speak or type again ([rare exceptions](docs/release-notes/v0.3.1.md#known-limits); that page is about 0.3.1, where typing did not wake Live yet) |
| `skynet_set_mode` | Switch between dry-run, background, drive and guide |

</details>

<details>
<summary><b>⌨️ Command line</b></summary>

`skynet-brain.exe` sits next to `skynet.exe` in `%LOCALAPPDATA%\Programs\SkyNet`.

```powershell
skynet-brain --version                                      # the version (--help lists every command)
skynet-brain doctor --ping                                  # keys (names only), local servers, voice, Live (and whether its company is allowed); pings each keyed vendor
skynet-brain models openrouter                              # list a provider's models (also vercel)
skynet-brain models ollama                                  # what a local server serves (also lmstudio, vllm, openai-compatible; --json)
skynet-brain notes list                                     # per-app notes (also: add APP TEXT, replace APP OLD [NEW], remove APP, clear; replace without NEW removes that note, an empty NEW is an error)
skynet-brain speech-model install parakeet:v3               # download an on-device speech model (status, remove)
skynet-brain replay runs/                                   # timing table of a run log (--runs-dir DIR writes them)
skynet-brain bench --provider anthropic:<model>             # time a provider
```

`models ollama` (and `lmstudio`, `vllm`, `openai-compatible`) asks the server at its configured address which models it serves, and says so when nothing answers there; plain `http://` is accepted only for this computer. `skynet-brain run --text "..."` is a developer command: it needs the developer client `skynet-windows.exe` (built from `clients/windows`; the installer does not include it), so to give SkyNet a task use the SkyNet app.

Keys come from the usual environment variables (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `MISTRAL_API_KEY`, ...). Every option: [`clients/brain/server/README.md`](clients/brain/server/README.md).

</details>

### macOS and Linux

Windows is the main platform. The other two are previews, built and checked on GitHub's machines, not yet run on a real Mac or Linux desktop:

- **macOS:** the original menu-bar app in Swift ([`app/`](app)), for macOS 14 or later on Apple silicon. [Download the DMG](#-download-for-macos-preview), or build the app with `make app` and the DMG with `make dmg`.
  History is `~/Library/Application Support/SkyNet/history.json` and Memory is
  `~/.skynet/memory.json`. SkyNet never writes over one it has not been able
  to read. It tries again every 5 seconds (a file over 8 MB only when there is
  something to save or you open History or Settings), at each save and at quit,
  and then adds the new entries to it. If it stays unreadable until you quit,
  the file is untouched and what you did in that run is lost.
  The same goes for an unreadable file that goes missing: it has 5 seconds to
  come back, from the first try that finds it missing, and quitting before that
  loses what is new. One that is away for longer, or was already away when
  SkyNet started, counts as gone: a new file is started, and if the old one
  comes back while SkyNet runs, it is merged like any other change.
  When another program changed the file since SkyNet read or wrote it, SkyNet
  merges it before the next save, when you open History or Settings, and at
  quit: the newest entries of both are kept (200 tasks, 12 remembered requests
  and 12 preferences). "Newest" goes by the clock of the Mac that wrote the
  entry, so a wrong clock can push out or keep the wrong ones. An entry you delete in the file by hand while SkyNet
  runs comes back: quit SkyNet first. A change in the very instant of a save
  can still be lost. A changed file that SkyNet cannot understand may be half
  written: it counts as damaged once it has stayed the same for 5 seconds, or
  when you quit.
  A file that is damaged or from a newer SkyNet is renamed to
  `<file>.unreadable-<time>` in the same folder (the oldest and the newest four
  are kept) and a new one is started. The popover says so. **Clear memory** in
  Settings and **Clear history** in the History window delete the renamed and
  half-written copies too. Both ask first; Clear history keeps only a task that
  is running. A copy of the file that is put back while SkyNet is running is
  deleted as well, if it holds only what you cleared, and the popover says so.
  To restore a backup, put it back while SkyNet is closed: it is read normally
  at the next start. If the copy also holds something else, older or newer,
  that is merged, and what you cleared stays gone. Clearing on one of two Macs
  that sync the file does not clear the other: do it on both, or the other Mac
  brings back what you cleared once SkyNet has started again here. If SkyNet had not
  been able to read the file before you cleared it, only the dates tell: everything up to the clear
  counts as cleared, and if the file was missing then and cannot be read when it
  comes back, it is deleted unread, unless SkyNet has saved something new in
  its place since. If the file is a link, clearing removes the link only: the
  file it points to keeps what it holds.
  All this was tested on GitHub's Macs with changes made by the tests, never
  with a real sync tool.
- **Linux:** a command-line client in Rust, for X11 and Wayland ([`clients/README.md`](clients/README.md)). [Download the AppImage](#-download-for-linux-preview), or build it with `make appimage-linux`.

Both use the Python brain, which is inside the download, over the same loopback protocol as the Windows app. The speed changes and the password-field fix of 0.3.0 are in the Windows app and its Rust brain; the Linux client got only the parts in the shared client code. The Mac app also got the fix for history and memory files.

## 🔨 Build from source

This is for developers. To use SkyNet, [download it](#-download) instead. The steps below are for Windows; for the other systems see [macOS and Linux](#macos-and-linux). Tests, checks and the rules for changes: [CONTRIBUTING.md](CONTRIBUTING.md).

Needs [Rust](https://rustup.rs) (MSVC toolchain for on-device speech) and, for the MSI, WiX v4 or later (for `SkyNet-Setup.exe`: WiX 5 with `wix extension add -g WixToolset.Bal.wixext/5.0.2` and `wix extension add -g WixToolset.Util.wixext/5.0.2`).

The app and the brain also build with the GNU toolchain (`x86_64-pc-windows-gnu`) and a MinGW-w64 GCC, when you do not need on-device speech. Use the same command with `cargo +stable-x86_64-pc-windows-gnu build --locked --manifest-path clients/Cargo.toml -p skynet-app -p skynet-brain`. This was verified on Windows 11.

```powershell
git clone https://github.com/Muminur/SkyNet; cd SkyNet
cargo build --release --locked --manifest-path clients/Cargo.toml -p skynet-app -p skynet-brain   # then run clients\target\release\skynet.exe
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -Speech                      # optional: the MSI with on-device speech
powershell -ExecutionPolicy Bypass -File packaging\windows\build-setup.ps1                          # optional: SkyNet-Setup.exe, and SkyNet-Setup-Offline.exe with the model inside (-OnlineOnly leaves it out)
```

The setups you build are in `clients\target\dist` (or `dist` under `CARGO_TARGET_DIR`). `skynet.exe` finds `skynet-brain.exe` next to itself and starts it for you. Packaging details, signing and what an uninstall keeps: [`clients/app/installer/README.md`](clients/app/installer/README.md).

## 🆚 SkyNet vs OpenAI Skydive

| | **SkyNet** | OpenAI Skydive |
|---|---|---|
| Open source | **Yes, MIT** | No |
| Models | **Any**: Anthropic, OpenAI, Gemini, OpenRouter, DeepSeek, local | OpenAI only |
| Local models | **Yes**: Ollama, LM Studio, vLLM | No, OpenAI models |
| Windows | **Yes**, native Rust app | Yes, in the ChatGPT desktop app for Mac and Windows (macOS 26 or later on a Mac) |
| Availability | **Anywhere** you can run it | Pro plans do not include it in the EEA, UK or Switzerland; a Business Premium seat includes it anywhere ChatGPT is available |
| Cost | **Free**; you pay only your own model usage | Included in Pro 100, Pro 200, Pro 500 and Business Premium; extra use is charged in credits by the second (50 credits per minute at Default speed) |
| MCP server for other agents | **Yes** | Not documented |

<sub>OpenAI Skydive details as of December 2026, from OpenAI's help page [Using Skydive](https://help.openai.com/en/articles/20001745-using-skydive) and announcement [Meet Skydive](https://openai.com/index/meet-skydive/). SkyNet is an independent project and is not affiliated with OpenAI.</sub>

## 📍 Roadmap

**Done**

- [x] Native Windows tray app in Rust: popover, first-run setup, settings, history, memory and app notes, light and dark
- [x] The whole brain in Rust (`skynet-brain`): planner and providers, safety gate, decision models, memory, voice, Live, MCP, CLI
- [x] One per-user setup, released as `SkyNet-Setup.exe`: no admin rights, no Python
- [x] Dry-run, Background and the confirm pill, checked on a real Windows 10 PC (an earlier build); Background and the password-field checks were re-run on Windows 11 against the project's own test window, on an earlier stage of the code only. The real-desktop tests now run on GitHub's Windows Server 2022 machine for every pull request, against the project's own test windows and test page; on a real PC they were last started on 2026-12-20, nine times, and stopped at a locked desktop each time. The 0.2.0 setup was installed on a Windows 11 PC by 2026-12-21, where the app started and its windows were looked through, and a newer build on 2026-12-22. The author has also run 0.2.0 on a real Windows 11 desktop with models from Anthropic, OpenAI, OpenRouter, Gemini and Groq, and tested many tasks that it finished (2026-12-22). See [`docs/windows-verification.md`](docs/windows-verification.md)
- [x] Esc twice and Stop, checked on a real PC (an earlier build)
- [x] On-device speech (Parakeet) and spoken replies with Windows voices
- [x] Drive mode behind a consent dialog
- [x] Live mode with Gemini Live and OpenAI Realtime, asking before the first use of each (not yet confirmed with a real account)
- [x] MCP server and command line
- [x] Guide drawings on a real desktop (circle, arrow, answer card)
- [x] Speech model download from Settings > Voice; the model loads on the first push to talk
- [x] The app reconnects to its brain by itself
- [x] Preview downloads for macOS (DMG, unsigned) and Linux (AppImage), built and checked on GitHub's machines

- [x] More providers: `mistral:` in both brains, and `groq:` on macOS and Linux too (tested with stand-ins only)
- [x] More MCP tools: `skynet_elements` and `skynet_wait` (tested with a scripted app, a stand-in for yours)
- [x] The Linux client asks in the terminal before a step that needs a yes, and a run lasts until its task ends (on GitHub's machine, with a stand-in for the person)
- [x] An update key, from 0.4.0: SkyNet can install a later release that is signed with it (tested with keys of the tests and a stand-in for GitHub; no real update has been installed yet)

**Next**

Most of what is left needs a person at a real desk. [`docs/owner-checks.md`](docs/owner-checks.md) lists it step by step, the quick checks first: anybody can help.

- [ ] The new code since 0.2.0 run on a real Windows desktop with real apps, a real microphone and real providers. So far only the project's automated desktop tests have run there, on a Windows 11 PC on 2027-01-02, with test windows and a test page of their own; the last changes of 0.4.0 came after that ([checklist](docs/owner-checks.md#windows-quick-5-minutes-each))
- [ ] The macOS and Linux previews run on a [real Mac](docs/owner-checks.md#a-mac-about-30-minutes) and a [real Linux desktop](docs/owner-checks.md#a-linux-desktop-about-30-minutes)
- [ ] Drive mode and several monitors checked on a [real desk](docs/owner-checks.md#windows-with-one-of-your-apps-about-10-minutes-each) (today: fakes, and the project's own test window on one monitor, on GitHub's machine and on a real Windows 11 PC on 2027-01-02)
- [ ] Live with a real Gemini or OpenAI account, a Gemini `AQ.` key against Google, and password fields in UWP apps, in Firefox, and in a person's own pages and apps, checked on a real PC. Checked so far, with a page and a WPF window of the test's own: Microsoft Edge, Google Chrome, Brave and the WPF window on a real Windows 11 PC on 2027-01-02, and Edge, Chrome and the WPF window on GitHub's Windows machine too. UWP apps are not checked at all. In Firefox only this is checked, with version 127.0 on that PC and 162.0 on GitHub's machine: the password is not read and no key is typed without a yes ([checklist](docs/owner-checks.md#with-an-account-at-a-provider-about-15-minutes-each), and the not-verified list in [`docs/windows-verification.md`](docs/windows-verification.md))
- [ ] The first update installed from the app, from 0.4.0 to the release after it, once the owner has signed that release with the update key ([checklist](docs/owner-checks.md#only-the-owner-of-the-repository-about-60-minutes-each-once))
- [ ] Code-signed Windows setup, and a signed and notarized macOS app. Prepared: the places in the build where the Windows files get their signature (tried with a test certificate), and separate jobs that sign and notarize the macOS app once there is a certificate. To do by the owner: the certificates ([checklist](docs/owner-checks.md#only-the-owner-of-the-repository-about-60-minutes-each-once))
- [ ] `mistral:` tried with a real Mistral account, then offered in setup ([checklist](docs/owner-checks.md#with-an-account-at-a-provider-about-15-minutes-each))

## 🤝 Contributing

Pull requests are welcome. Tests run offline, with no network and no real input:

```powershell
cargo test --manifest-path clients/Cargo.toml --locked
```

Read [CONTRIBUTING.md](CONTRIBUTING.md) for setup and the rules that keep SkyNet safe to run on people's machines. Good first places to look: [`clients/app`](clients/app/README.md) (the Windows app) and [`clients/brain/server`](clients/brain/server/README.md) (the brain).

## 📄 License

MIT. See [LICENSE](LICENSE).

SkyNet is based on [Freefall](https://github.com/walidboulanouar/freefall) (MIT); its copyright notice is kept in [LICENSE](LICENSE).

---

<h3 align="center">⭐ Like where this is going? Star SkyNet.</h3>

<p align="center">
  Stars help other Windows users find an open-source agent that runs on their own PC, with their own model.<br>
  And if SkyNet saves you time, <a href="https://github.com/sponsors/Muminur"><b>sponsoring</b></a> keeps it moving.
</p>

<p align="center">
  <a href="https://github.com/Muminur/SkyNet/stargazers"><img src="https://img.shields.io/github/stars/Muminur/SkyNet?style=for-the-badge&logo=github&label=Star%20SkyNet&color=yellow" alt="Star SkyNet on GitHub"></a>
  <a href="https://github.com/sponsors/Muminur"><img src="https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor on GitHub"></a>
</p>

<p align="center">
  <a href="https://star-history.com/#Muminur/SkyNet&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Muminur/SkyNet&type=Date&theme=dark">
      <img src="https://api.star-history.com/svg?repos=Muminur/SkyNet&type=Date" alt="Star history of Muminur/SkyNet" width="600">
    </picture>
  </a>
</p>
