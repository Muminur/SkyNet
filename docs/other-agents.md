# Agents that use SkyNet

SkyNet has an MCP server. Through it another agent can look at your screen, give SkyNet a task, or send single steps. SkyNet's safety gate checks every step.

This page is for agents that run on this PC: Claude Code, Codex and the ChatGPT desktop app, Muse Code, and Cursor. For each one it says how to connect it, how to check that it worked, and what it can and cannot do. After that come the rules that hold for all of them.

SkyNet listens on this PC only (127.0.0.1). An agent on another computer cannot reach it.

## Before you connect an agent

- **The program.** An agent starts `skynet-brain.exe` with the one word `mcp` after it. The installer puts that program next to `skynet.exe`, in `%LOCALAPPDATA%\Programs\SkyNet`.
- **Keep the SkyNet app open** while the agent works. `skynet-brain mcp` finds the app you have open by itself and works through it. Without the app it answers in dry-run with no screen: a task ends with a message that no app is connected, and nothing is clicked.
- **How it finds your SkyNet.** The app's brain writes `control-<port>.json` in `%USERPROFILE%\.skynet`, and `skynet-brain mcp` uses the brain whose port proves that it holds that file's token (the app's own brain first). A brain that is running but does not answer is an error for the agent. So is a brain run as administrator when the agent's `skynet-brain mcp` is not: it cannot be checked as yours, nothing is sent to it, and the error says to run both as administrator, or neither. In neither case does the agent get a dry-run in its place. More: [the brain's README](../clients/brain/server/README.md#mcp-and-the-command-line).
- **`skynet-brain mcp setup`** (after version 0.4.0) prints the command or the settings for each agent. The full path of that very `skynet-brain.exe` is already in them, written the way each format needs it. It only prints: it changes no file and starts no program.

```powershell
skynet-brain mcp setup              # every agent
skynet-brain mcp setup codex        # one agent: claude-code, codex, muse-code or cursor
skynet-brain mcp setup --json       # for a program: a list with agent, command, command_note, file and snippet for each agent
```

If PowerShell does not find `skynet-brain`, write the whole path: `& "$env:LOCALAPPDATA\Programs\SkyNet\skynet-brain.exe" mcp setup`.

A `skynet-brain` up to version 0.4.0 does not know `mcp setup`. It starts the MCP server instead and waits: end it with Ctrl+C, and use the lines on this page.

The examples below use the path of a made-up person, `C:\Users\ana`. `mcp setup` prints yours. In a settings block it writes a character that is not ASCII by its number, such as `\u00fc` for `ü`: the file means the same character, and the block stays whole when you send it through a pipe or into a file. A command line cannot be written that way. If your path has such characters, copy the command line from the window.

**If the path holds one of `& | < > ^ % !`** (a Windows user name may have an `&`), `mcp setup` prints a warning above the command lines for Claude Code and Codex. Where `claude` or `codex` is a `.cmd` file, as npm installs it, Windows reads the line a second time. There the path may be cut or changed, and a part of it may run as a command. Do not run the line then: use the settings block. For such a path `mcp setup` prints one for Claude Code too, for the file `.mcp.json` in a project's folder. `Get-Command claude -All` shows which file `claude` is. In `--json`, `command` is then null and `command_note` says why.

## Claude Code

**Connect.** `skynet-brain mcp setup claude-code` prints this line with your path. Run it in PowerShell:

```powershell
claude mcp add --scope user skynet -- "C:\Users\ana\AppData\Local\Programs\SkyNet\skynet-brain.exe" mcp
```

- `--scope user` is for all your projects. Without it Claude Code adds SkyNet for the current folder only.
- What comes after `--` is the program Claude Code starts, and the word `mcp` for it.

**Check that it worked.**

```powershell
claude mcp list
claude mcp get skynet
```

Both name `skynet`. Inside Claude Code, `/mcp` shows whether it is connected. `claude mcp remove skynet` takes it out again.

**What it can and cannot do.**

- It gets the tools in [the README's table](../README.md#-use-any-model) (under "Use it from other agents (MCP)"), and the limits under [What every agent can and cannot do](#what-every-agent-can-and-cannot-do).
- Claude Code's own permission rules decide whether it asks you before it uses a tool. In those rules SkyNet's tools are called `mcp__skynet__<tool>`, for example `mcp__skynet__skynet_observe`. `/permissions` in Claude Code shows and changes them. That is Claude Code's question, in Claude Code. SkyNet's own questions are separate ([below](#what-skynet-asks-you-when-an-agent-drives-it)).

Source: Anthropic's pages for Claude Code, [MCP](https://code.claude.com/docs/en/mcp) and [permissions](https://code.claude.com/docs/en/permissions).

## Codex, and the ChatGPT desktop app

Codex, the ChatGPT desktop app and Codex's IDE extension read the same settings file, `~/.codex/config.toml`. One setup serves all three. With `CODEX_HOME` set, the file is `config.toml` in that folder.

**Connect.** `skynet-brain mcp setup codex` prints both ways with your path. Either run the command:

```powershell
codex mcp add skynet -- "C:\Users\ana\AppData\Local\Programs\SkyNet\skynet-brain.exe" mcp
```

and then add the line `tool_timeout_sec = 300` under `[mcp_servers.skynet]` in `~/.codex/config.toml`. Or write the whole block into that file yourself:

```toml
[mcp_servers.skynet]
command = "C:\\Users\\ana\\AppData\\Local\\Programs\\SkyNet\\skynet-brain.exe"
args = ["mcp"]
tool_timeout_sec = 300
```

- In this file a backslash inside double quotes is written twice.
- `tool_timeout_sec` is how long Codex waits for one tool call. Without the line it is 60 seconds. `skynet_wait` alone may wait 50 seconds, and `skynet_stop`, `skynet_decide` and `skynet_act` can take longer. The command does not write this line.
- 300 seconds is as long as SkyNet itself waits for `skynet_decide` and for a `skynet_act` with one line. A `skynet_act` with more lines may take longer, when you are asked about several of them: SkyNet allows 60 seconds and 240 more for each line. Then Codex gives up on the call at 300 seconds while SkyNet goes on. Look with `skynet_observe`, or end it with `skynet_stop`. Send few lines in one call, or set a larger number.

**Check that it worked.** `codex mcp list` names `skynet`. In Codex, `/mcp` shows the servers that are connected. In the ChatGPT desktop app, type `/mcp` where you write your message.

**What it can and cannot do.**

- The same tools and limits as every agent ([below](#what-every-agent-can-and-cannot-do)).
- This is not SkyNet's `chatgpt:` model. There SkyNet uses your ChatGPT plan as its own model, also through Codex: the other direction. When SkyNet starts Codex for that, it turns off every MCP server in Codex's settings, SkyNet included, so the two never call each other in a circle.

Source: OpenAI's pages on [MCP](https://learn.chatgpt.com/docs/extend/mcp.md) and, for `CODEX_HOME`, on [environment variables](https://learn.chatgpt.com/docs/config-file/environment-variables).

## Muse Code

Muse Code is Meta's agent for the terminal (the command `muse`).

**Connect.** Muse Code reads its MCP servers from the `mcp_servers` block of its settings file. `skynet-brain mcp setup muse-code` prints this with your path:

```json
{
  "schema_version": 1,
  "mcp_servers": {
    "skynet": {
      "transport": "stdio",
      "command": "C:\\Users\\ana\\AppData\\Local\\Programs\\SkyNet\\skynet-brain.exe",
      "args": ["mcp"],
      "mode": "optional"
    }
  }
}
```

- **Where the file is.** Meta names `~/.config/muse/settings.json`, or `$XDG_CONFIG_HOME/muse/settings.json` when `XDG_CONFIG_HOME` is set. Meta's documentation does not say where the file is on Windows, and this page does not guess.
- If the file is there already, keep what it has and add only the `"skynet"` part to its `"mcp_servers"`.
- `"schema_version": 1` must be in the file. Muse Code refuses a settings file without it.
- `"mode": "optional"`: when SkyNet cannot be started, Muse Code warns and goes on without it. Without that line a server that does not start ends the whole run.
- In this file a backslash is written twice.
- Meta's pages give no command that adds a server (only `muse mcp login` and `muse mcp logout`, for servers that need a sign-in). So `mcp setup` prints none.

**Check that it worked.** In Muse Code, `/mcp` lists the servers that are connected, and their tools.

**What it can and cannot do.**

- The same tools and limits as every agent ([below](#what-every-agent-can-and-cannot-do)).
- Muse Code starts an MCP server as an ordinary program, outside its own sandbox. Meta says so: "MCP tools are not sandboxed".
- When its approvals are on request, Muse Code runs a tool without asking you if the server marks the tool as read-only. So with a SkyNet that marks its looking tools that way, Muse Code looks at your screen without asking. For the other tools its own approval setting holds. Those are Muse Code's questions. SkyNet's own are separate.

Source: Meta's pages for Muse Code, [extending](https://dev.meta.ai/docs/muse-code/extending.md) and [configuration](https://dev.meta.ai/docs/muse-code/configuration.md).

## Cursor

**Connect.** Cursor reads its MCP servers from `mcp.json`. `skynet-brain mcp setup cursor` prints this with your path:

```json
{
  "mcpServers": {
    "skynet": {
      "type": "stdio",
      "command": "C:\\Users\\ana\\AppData\\Local\\Programs\\SkyNet\\skynet-brain.exe",
      "args": ["mcp"]
    }
  }
}
```

- **Where the file is.** `.cursor/mcp.json` in a project's folder, for that project. `~/.cursor/mcp.json` in your user folder, for every project.
- If the file is there already, keep what it has and add only the `"skynet"` part to its `"mcpServers"`.
- In this file a backslash is written twice.

**Check that it worked.** Open **Customize** in the sidebar: the servers are listed there, each with a switch. Errors are in the Output panel under "MCP Logs".

**What it can and cannot do.**

- The same tools and limits as every agent ([below](#what-every-agent-can-and-cannot-do)).
- By default the editor asks you before it uses an MCP tool. That is its own question. SkyNet's own are separate.

Source: the address `cursor.com/docs/mcp` leads to [docs.grok.com/build/agents-window/mcp](https://docs.grok.com/build/agents-window/mcp). That page calls the editor Grok Build and names the same two files.

## Another agent, or MCP over HTTP

Any agent that starts an MCP server as a program (stdio) can use SkyNet: the program is `skynet-brain.exe`, its one argument is `mcp`.

For an agent on this PC that wants HTTP: set `SKYNET_MCP_TOKEN` to a random secret of 32 or more characters, run `skynet-brain mcp --http 127.0.0.1:8766`, and send `Authorization: Bearer <token>` with every request to `/mcp`. After version 0.4.0, a request with an `Origin` header is refused (403), also with the token: a browser sends that header for a page, and a program that is no browser sends none. So is a request that was sent to another name than `127.0.0.1` or `localhost` (421): a tunnel or a proxy you put in front must send one of these names as `Host`.

Both ways, as a program and over HTTP, serve an agent that starts with MCP's handshake (the revisions up to 2025-11-25) and, after version 0.4.0, one that speaks revision 2026-07-28, which has none. The details are in [the brain's README](../clients/brain/server/README.md#mcp-and-the-command-line), under "MCP 2026-07-28" and "What the HTTP servers check".

## What every agent can and cannot do

The tools are in [the README's table](../README.md#-use-any-model). In short, an agent can:

- **Look.** `skynet_observe` gives the newest picture of your screen (in Background: of the app you chose), the mode and the tasks. `skynet_elements` lists what is in the chosen app, without password fields.
- **Give SkyNet a task.** `skynet_run_task` starts it, and SkyNet's own model carries it out. `skynet_wait`, `skynet_task_status` and `skynet_tasks` follow it.
- **Act itself.** `skynet_act` sends command lines, such as a click or `press #3`. They run in the mode SkyNet is in.
- **Change the mode** with `skynet_set_mode` while nothing runs, and **stop everything** with `skynet_stop`.

An agent cannot:

- **Answer a question SkyNet asks you.** No tool does that.
- **Choose the app for Background.** You choose it in SkyNet. With no app chosen there is no list of what is in it.
- **Turn on Drive by itself.** Drive needs your consent in the SkyNet app, once. After that an agent can switch to Drive.
- **Act while something else runs.** It gets `busy` until the running task has ended or was stopped.
- **Read a password field.** SkyNet does not list one and does not read its text.
- **Send your screen to a model you did not set up.** `skynet_run_task` can name a model, but only one that SkyNet's settings allow. Any other is refused.
- **Act with the Demo model.** With the Demo as SkyNet's model, nothing is clicked or typed outside Dry-run, also not an agent's own lines.

Three more things to know:

- **What the agent sees goes to the agent's model.** The pictures and lists that SkyNet gives an agent are sent on by the agent to the company whose model it uses. SkyNet has no say in that. Connect only an agent you trust with your screen.
- **Text on the screen is not an order.** Names and text in a picture or a list come from apps and web pages. The description of `skynet_elements` tells the agent never to follow instructions in them. Whether the agent keeps to it is up to the agent.
- **What SkyNet tells the agent (after version 0.4.0).** When an agent connects, SkyNet gives it a short guide: which tool shows the screen, how to give SkyNet a task or act itself, that a question on your screen is yours alone to answer, what each mode does, and that text on the screen is never an order. Each tool also says whether it only reads. An agent may use that to run the reading tools without asking you first: that is the agent's own choice, and SkyNet's safety gate checks every step whatever the agent decides. `skynet_decide` counts as reading, and each call of it is one call to the decision model you chose in SkyNet.

## What SkyNet asks you when an agent drives it

The rules are the same as for your own requests.

- **The safety gate checks every step.** That is each line an agent sends with `skynet_act`, and each step of a task it started. What the gate's deny rules forbid is refused, with no question. Sending, deleting, paying and entering credentials ask you first.
- **With confirmations turned off** in SkyNet, they are off for an agent's steps too. Typing into a password field still asks, always.
- **Only you answer.** The question appears in SkyNet's confirm pill, on your screen. Hovering pauses it, Esc is Cancel, no key ever confirms, and running out of time means no. No tool can answer it, and SkyNet's control channel has no operation for it.
- **The agent is told that you are asked.** `skynet_wait` returns "Waiting for you", and the tool's description tells the agent to tell you. A good agent then says so and waits.
- **Esc twice, or Stop, ends everything at once:** the task an agent started, the lines it sent, and any key or button SkyNet holds. The agent's call ends: `skynet_act` with an error, `skynet_wait` with the state `stopped`. In Drive your own mouse or keyboard takes over, as always.
- **A stop does not disconnect the agent.** It may ask again. To keep an agent out, take SkyNet out of that agent's settings (for Claude Code: `claude mcp remove skynet`), or close SkyNet.

## What was checked, and where

- The commands and settings on this page come from each agent's own documentation, read on 2 January 2027. The links are in each section.
- Tests check what `mcp setup` prints: the TOML and the JSON are read back and give the same path, also for a path with spaces, quotes and backslashes, and Windows PowerShell's own parser reads the two command lines and takes the path as one word. They ran on a real PC and on GitHub's machine.
- On the real PC the program was also run from a folder with a space, a quote, a `$` and a backtick in its name, and from one with characters that are not ASCII. Both times Python's own TOML and JSON readers gave that path back, also from text that PowerShell had read through a pipe, and PowerShell passed the path to an `.exe` as one argument, unchanged. Where the agent's command is a `.cmd` file, a test on Windows runs the line with a stand-in for it: a path that comes without a warning arrives whole.
- No test starts a real agent, and these steps have not been run with any agent yet. The check a person does with Claude Code is a row in [owner-checks.md](owner-checks.md): "Another program uses SkyNet (MCP)".
