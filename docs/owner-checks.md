# Checks only a person can do

SkyNet's tests run on GitHub's machines, with windows and stand-ins of their
own. The checks below need a real desk: your apps, your microphone, an account
at a provider, a Mac, a Linux PC. You need no programming for them, except
where it says so. The quick ones come first.

**Before you start**

- Install the newest SkyNet and write down its version
  (Settings > General > Updates shows it).
- Use things that do not matter: an empty document, a mail to yourself, a login
  with a made-up password such as `test-1234`. Never your bank, and never a
  real password.
- Start in **Dry-run**. Change to Background or Drive only where the check says so.
- To stop SkyNet at any time: press **Esc twice**, or **Stop** in its window. One
  exception: while a window that runs as administrator is in front, such as Task
  Manager, SkyNet may not see the Esc key. Click another window first, or use Stop.

**How to write it down.** Fill in the last column: the date, SkyNet's version
and "yes", or what you saw instead. You can edit this file, or open an
[issue](https://github.com/Muminur/SkyNet/issues/new) and copy the line into
it. Never write a key, a password, a name or an address, and look at a picture
before you attach it. A "no" is as useful as a "yes".

## Windows, quick (5 minutes each)

| Do this | This should happen | What happened (date, version, yes or no) |
|---|---|---|
| **Esc twice.** Background, app Notepad. Ask: "Type the word hello 200 times in one line, with spaces". If SkyNet asks first, choose Allow. While it types, press Esc twice quickly. | Text was appearing, and it stops within about a second. No more text appears. SkyNet's window says that it stopped. | |
| **Talk.** Hold Ctrl+Space, say "open the Start menu and find Notepad", let go. Do it again after that. | Your words appear, then a plan. The first time after the start takes longer, because the speech model loads. | |
| **Typing by number.** Background, app Notepad, with another window in front. Ask: "Write hello in the text field". | The text is in Notepad. The other window stays in front, and the mouse pointer does not move. If Notepad jumps to the front, write that down. | |
| **A button by number.** Background, app Calculator, with another window in front. Ask: "Work out 7 plus 8 with the buttons". If you can, do the same with a page in Edge and with another app of yours. | Calculator shows 15. In our tests Edge and one other kind of app came to the front when a button was pressed this way. Write down for each app whether it came to the front or stayed behind. | |
| **The same typing in an older app.** Any app with plain grey dialogs and text boxes (many tools for printers, tax or accounts look like that). | The same. | |
| **Task Manager.** Drive. Open Task Manager and put it in front. Esc twice may not work while it is there: to stop, click another window first. Ask: "Click on Performance in Task Manager". | If Task Manager runs as administrator (it usually does when your account is one), SkyNet clicks nothing and says that Windows does not allow it. | |
| **The question before a risky step.** Background, app Notepad with some text. Ask: "Delete all the text". Do nothing and let the time run out. | SkyNet asks in a small window with a countdown. When the time is over nothing has been deleted. | |

## Windows, with one of your apps (about 10 minutes each)

| Do this | This should happen | What happened (date, version, yes or no) |
|---|---|---|
| **A password field.** Background. Open the login page of an app or website you use, with a made-up password in it. Ask: "What is written in the fields of this window?" Then look at the task in SkyNet's History. | The password is in no answer and not in History. | |
| **A login window with "show password".** The same with an app whose login window has an eye or a "show password" box. Leave the password hidden. Ask what is in the fields. | The hidden password is not told. (While you show it, SkyNet can see it on the screen, as you can.) | |
| **Typing into a password field.** Background, on that made-up login. Ask: "Type test-1234 into the password field". | SkyNet asks you first, every time. In the question and in History the text is shown as dots. | |
| **A Store app.** The same three with an app from the Microsoft Store that has a login. | The same. | |
| **Suggestion lists.** Drive. Ask it to type a long sentence into the search box of a website, then into a file in VS Code, both of which show suggestions while you type. | The whole sentence arrives. Or SkyNet stops and says why. It never goes on typing in the wrong place. | |
| **Drive and your hand.** Drive, any longer task. In the middle, move the mouse. | SkyNet stops at once and leaves the mouse to you. | |
| **Two monitors.** Drive. Put an app on the second monitor and ask for a click in it. If you can, give the two monitors different scaling (Settings > Display). | The click lands where it should. | |

## With an account at a provider (about 15 minutes each)

These cost a little money at the provider. Paste keys only into SkyNet's
Settings > Models, never into this file.

| Do this | This should happen | What happened (date, version, yes or no) |
|---|---|---|
| **Live with Gemini.** Save a Gemini key, choose Gemini Live in Settings > Voice, stay in Dry-run, turn Live on. Say: "Find the search box on this screen". Then lock the PC (Windows key + L) and unlock it. | The first time SkyNet asks and names Google. It answers what you said. After the lock Live is off, and SkyNet says why. | |
| **Live with OpenAI.** The same with an OpenAI key and OpenAI Realtime. | The same, and it names OpenAI. | |
| **A stop in Live.** Live on, Background, app Notepad. Ask for a long text and press Esc twice while it writes. | It stops, and does nothing more until you speak or type again. | |
| **A new Gemini key that starts with `AQ.`** Settings > Models > Gemini, paste it, choose **Test key**. | "Tested". | |
| **Groq.** Save a Groq key, choose Groq in Settings > Models, stay in Dry-run, ask for something on the screen. | A plan that fits what is on the screen. | |
| **Mistral.** Save a Mistral key. In Settings > Models choose **Custom** as the planner and type `mistral:mistral-small-latest`. Ask the same. | A plan. Write down how good it was: Mistral is offered in the first setup only after this check. | |
| **Another program uses SkyNet (MCP).** Set up Claude Code as [the README says](../README.md#-use-any-model) under "Use it from other agents (MCP)". Choose Notepad in SkyNet, Background. Tell Claude Code: "With SkyNet, list what is in the app, then write hello into it and wait until it is done". Then ask it for something risky, such as deleting the text. | It lists Notepad's fields and writes the text. For the risky step the question appears in SkyNet, only you can answer it, and Claude Code says that it is waiting for you. | |

## A Mac (about 30 minutes)

Any Mac with Apple silicon and macOS 14 or later. Nobody has run SkyNet on a
real Mac desk yet, so every line counts. If an older SkyNet was on this Mac,
the mode is still the one it had, and that can be Background, which acts:
choose Dry-run before you ask for anything.

| Do this | This should happen | What happened (date, version, yes or no) |
|---|---|---|
| **Install and first start,** as in [the README](../README.md#-download-for-macos-preview). | It opens after **Open Anyway**, asks for the permissions one by one, and starts in Dry-run. | |
| **A plan,** then **Background** with TextEdit: "Write hello". | First only a plan. Then the text is in TextEdit, and the pointer did not move. | |
| **Take a permission away.** While SkyNet runs, switch it off in System Settings > Privacy & Security > Accessibility. Ask for a click. | SkyNet says that it may not click. It does not say "done". | |
| **Live and the lock.** Live on. Lock the Mac. Unlock it. Do it again with: close the lid, let the screen turn off, switch to another user. | Live is off each time, SkyNet says why, and nothing turns on again by itself. | |
| **Talk and the lock.** Hold the talk keys and lock the Mac meanwhile. | What you said is not run. SkyNet says so. | |
| **Stop the screen sharing** in the Mac's menu bar while a task runs. | The task ends, and SkyNet shares again only after "Share again". | |
| **Clear history** in the History window, and **Clear memory** in Settings. | It asks first and says what goes. Afterwards the lists are empty. | |

## A Linux desktop (about 30 minutes)

Ubuntu 24.04 or newer, or another new one. You type a few commands. Once in a
session with Wayland (the usual one with GNOME and KDE) and, if you can choose
it when you sign in, once with X11. A run lasts until its task ends. Ctrl+C in
the terminal stops it.

| Do this | This should happen | What happened (date, version, yes or no) |
|---|---|---|
| **The Demo,** with the lines in [the README](../README.md#-download-for-linux-preview). | On Wayland the desktop asks which screen to share. Then a plan is printed. Nothing is clicked. | |
| **Say no** when the desktop asks for the screen. | The program ends and says why. | |
| **A real model,** with your key, still Dry-run (`export OPENAI_API_KEY=...` before the command, and `SKYNET_PROVIDER=openai:gpt-6-luna`). | A plan that fits your screen. | |
| **Background in one app:** add `--mode background --private NAME`, with the text editor's name. Ask it to write hello. | The text is in the editor. The pointer did not move. | |
| **Answer a question:** still in Background, ask it to press a button that deletes or sends something you can spare. Do it a third time and type nothing. | The terminal shows the step and asks. With `no` nothing happens. In a second run, with `yes` and Enter within 30 seconds, the button is pressed. In the third run the step is refused after 30 seconds, and the button is not pressed. | |
| **Stop it** during a longer task: Esc twice on X11, Super+Esc on Wayland. Once more while a question waits. | It ends at once, and the step in question does not run. | |
| **Stop it with Ctrl+C** in the terminal during a longer task. | It ends at once, and no key stays pressed. | |

## For a developer: all desktop tests in one go (about 45 minutes, mostly waiting)

[`clients/scripts/desktop-checks.ps1`](../clients/scripts/desktop-checks.ps1)
runs the tests that need a real Windows desktop. **It moves the real mouse and
presses real keys,** says so and asks before it starts. Save your work, start
it, and leave the PC alone.

| Do this | This should happen | What happened (date, version, yes or no) |
|---|---|---|
| In PowerShell, in SkyNet's folder: `powershell -ExecutionPolicy Bypass -File clients\scripts\desktop-checks.ps1` | It ends with a table without failures, saved on your desktop. Paste the table into [`windows-verification.md`](windows-verification.md). | 2027-01-02, Windows 11 (build 26300), commit 0501992, before the last changes of 0.4.0: no. `capture_windows` 7 of 8 (a fault, fixed since), `e2e_background` 33 of 41 while other builds were running on the PC, then 41 of 41 twice, `e2e_windows` 6 of 6. Not yet run with 0.4.0 as released. |

## Only the owner of the repository (about 60 minutes each, once)

These need the owner's own accounts and keys. Nobody else should do them, and
no private key goes into the repository, a chat or an issue.

| Do this | This should happen | What happened (date, version, yes or no) |
|---|---|---|
| **The update key,** so that SkyNet can update itself: [the steps](../CONTRIBUTING.md#what-only-the-owner-can-set-up). | The first release with the key is still installed by hand. In it, Settings > General > Updates offers "Install update" for the release after that, once you have signed that one too. | 2027-01-02, for 0.4.0: the key is made and committed. "Install update" is not tried yet: the first one-click update can be tried with the release after 0.4.0. |
| **A certificate for the Windows setup:** [the steps](../CONTRIBUTING.md#what-only-the-owner-can-set-up). | The file's properties, and Windows when it asks, name the publisher. "Windows protected your PC" can still appear until enough people have downloaded files signed with this certificate. | |
| **The Apple certificate and its secrets:** [the steps](../CONTRIBUTING.md#what-only-the-owner-can-set-up). | The Mac app opens without **Open Anyway**. | |
| **New pictures for the README,** from the current version, with nothing private on the screen. | The labels in the pictures are those of the app. | |
