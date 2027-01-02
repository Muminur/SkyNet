# Security

SkyNet can see your screen and, in `--live` mode, control your mouse and keyboard. Treat it like any tool with those powers.

## Reporting a vulnerability

Please report privately to the maintainers (open a private security advisory on the repository once it is public). Do not open a public issue for vulnerabilities. We aim to reply within 7 days.

## What the project guarantees

- **Disclosure first.** The app streams the whole screen to the model you pick by default and says so on one screen, accepted once, before any frame is sent; the menu bar shows what is sent and to whom while it runs. Private mode sends one app only. The command line injects nothing unless you pass `--live` and confirm at the prompt.
- **Kill switch.** Esc twice within 1 s stops the run and releases held keys. Real mouse or keyboard input pauses the agent. `--live` refuses to start if the listen-only input tap cannot be installed.
- **Confirmation for irreversible actions.** Sending a message or email, deleting, purchases and payments, and entering credentials ask first (the user can turn confirmations off). See the Safety section of the README.
- **Passwords stay out.** SkyNet does not request the value of a field that the system reports as a password or secure text field. On Windows this is checked live right before a field's value is read, also for a password field inside that field (an editable combo box holds one), and a check that fails counts as a password field. It is checked again after the read, and the text is dropped when the field is a password field then. A text field that has no size is not read, and in a window that holds a password field neither is one that UI Automation calls off-screen or that lies outside the window: some login windows keep the password in such a second box. In such a window a text (a label) that cannot be seen is left out too, and everything inside such a field. The gaps that remain there: a hidden copy that is the text of a button, a link, a list row or a table cell (they keep their names, because the safety check judges a press by the name), a second box that is transparent, lies behind something, is a pixel in size, is cut off by a part of its window, or is in another window than the password field, one in a web page whose only password field shows its text at the moment, a field that is masked and unmasked again in that instant (it is still read; its text is on the screen then), a password field that the app does not report to Windows as one, a password field inside another field that does not answer (Windows may skip it without saying so), and a secret that an app puts in the name or help text of a control. The list of a combo box with many choices is not searched live: a password field inside that list is missed when it appears or is masked after the window's elements were read, when only UI Automation's raw view shows it, or when Windows left it out of the elements of a window made of more than some 500 child windows. Any other field that holds too much to check quickly, or that comes up too late in a slow read, is listed as "text not read" and its value is not requested. Screenshots show what the screen shows, so a password displayed as plain text is in them.
- **No remote telemetry.** Timing logs are local JSONL files under `runs/`. Nothing is sent anywhere except the model and decision providers you configure.
- **No keys on disk.** Keys are read from environment variables at call time. Config files only name the variable. Logs record variable names, never values. Provider error messages are reduced to the error text.
- **Pinned dependencies.** Exact versions in `pyproject.toml`.

## What you should know

- Screenshots of your screen are sent to the model provider you choose, and to the decision provider for risk and verification checks. Use a local server (`ollama:`, `lmstudio:`) if that is not acceptable.
- `runs/*.jsonl` contains the prompts, typed text and model output. Keep it private.
- Exclude apps from capture with `--exclude-app <bundle id>` (for example a password manager).
- Grant Screen Recording, Accessibility and Input Monitoring only to the terminal you run it from.
