# The SkyNet installer (MSI)

`skynet.wxs` is a per-user MSI for Windows 10 and 11 (x64). It needs no
admin rights and installs nothing besides SkyNet: no Python, no runtime.

Most people get it inside **`SkyNet-Setup.exe`**, the single-file setup
(next section). The MSI on its own still works the same way.

## The single-file setup (SkyNet-Setup.exe)

[`packaging/windows`](../../../packaging/windows) builds two WiX 5 Burn
bundles from one source (`bundle.wxs`), per user like the MSI (no admin
prompt, no UAC). A release has the first one only; the offline setup is for
building yourself:

| File | Size | What it does |
|---|---|---|
| `SkyNet-Setup.exe` | about 25 MB | Installs SkyNet, then downloads the on-device speech model (Parakeet v3, about 670 MB) from its pinned Hugging Face revision. Burn checks every file's size and hash before the model's MSI may use it. |
| `SkyNet-Setup-Offline.exe` | about 471 MB | The same, with the model inside: nothing is downloaded. For PCs without internet. |

What a setup installs:

1. **SkyNet**: the MSI above, built with on-device speech (`build-msi.ps1
   -Speech`: the brain with ONNX Runtime linked in, `DirectML.dll` and the
   Visual C++ runtime DLLs app-local, so no Visual C++ redistributable
   package is needed).
2. **The speech model** (`speech-model.wxs`, a second per-user MSI): the
   four Parakeet v3 files in
   `%USERPROFILE%\.skynet\models\parakeet-tdt-0.6b-v3-int8`, where the
   app and the brain look for them, with the names, sizes and SHA-256s of
   `parakeet:v3` in `clients/brain/server/src/local_speech.rs`. It is
   optional (about 670 MB): **Options > On-device speech**, ticked by
   default (`InstallSpeechModel=0` on the command line leaves it out). It is
   not vital: if the download fails, SkyNet is still installed and
   **Settings > Voice > Download** gets the model later.

<p>
  <img src="../../../assets/windows/real/setup-exe-welcome.png" alt="SkyNet Setup: Install SkyNet for you, with on-device speech, the MIT license link, Options, Install and Cancel." width="49%">
  <img src="../../../assets/windows/real/setup-exe-options.png" alt="SkyNet Setup Options: the On-device speech checkbox, ticked." width="49%">
</p>

Apps & features shows one entry, **SkyNet** (the bundle); both MSIs are
hidden. The setup's last page has **Launch SkyNet**, which starts
`skynet.exe` and its first-run setup.

```
SkyNet-Setup.exe                       the window: Install, Options, Launch SkyNet
SkyNet-Setup.exe /quiet                no window, everything by default
SkyNet-Setup.exe /quiet InstallSpeechModel=0   without the speech model
SkyNet-Setup.exe /uninstall /quiet     remove it (or Settings > Apps > SkyNet > Uninstall)
SkyNet-Setup.exe /log setup.log        a log where you want it (default: %TEMP%\SkyNet_*.log)
```

A newer `SkyNet-Setup.exe` replaces the installed one (the bundle's
UpgradeCode, and the MSI's `MajorUpgrade`), so there is still one entry.
The model MSI keeps its ProductCode while the model's files stay the same,
so an upgrade does not download the model again; `build-setup.ps1` also gives
every build of it the same package code, which Windows Installer asks for
when a newer setup repairs it. Leaving the model out is remembered: an
upgrade or a repair of a SkyNet without the setup's model
(`HKCU\Software\SkyNet\Installer` there, `...\SpeechModel` not) leaves it out
too, unless you tick the option or pass `InstallSpeechModel=1`.

An upgrade that fails or is cancelled while SkyNet itself is installed puts
the installed version back (see "Version and upgrades" below). Cancelled
later, while the speech model is installed, it leaves out only the model: the
new SkyNet stays. The older setup's own entry in Apps & features probably
stays beside the new one then, because cancelling also stops its removal
(read from the WiX 5.0.2 source, not tested).

**Errors in the log of an upgrade that worked.** Every upgrade writes these
four lines to its log, although nothing is wrong:

```
e000: Error 0x80070003: CreateProcessW failed with return code: 3
e000: Error 0x80070003: Failed to create embedded process at path: ...\Package Cache\{...}\SkyNet-Setup.exe
e000: Error 0x80070003: Failed to run bundle as embedded from path: ...\Package Cache\{...}\SkyNet-Setup.exe
e000: Error 0x80070003: Failed to configure per-user related bundle.
```

WiX's engine finds the older per-user setup twice (in the 32-bit and the
64-bit view of the registry, which are one place for a user's own keys),
removes it, and then cannot start it a second time because it is gone:
[WiX issue 7675](https://github.com/wixtoolset/issues/issues/7675), not
something `bundle.wxs` can switch off. The line that says how the upgrade
ended comes after them:

```
i399: Apply complete, result: 0x0, restart: None, ba requested restart:  No
```

`0x0` is success. Any other result, or another `e...` line, is a real problem.

**Uninstall** (Settings > Apps > SkyNet > Uninstall, or `/uninstall`)
removes SkyNet, the shortcut, the launch-at-login value and the speech
model the setup installed. From Apps & features the setup window opens on
its uninstall page, with **Remove my data too** (off by default): ticked,
`skynet.exe --remove-user-data` also removes `%APPDATA%\SkyNet`,
`%LOCALAPPDATA%\SkyNet` (history, memory, logs), every `SkyNet/...` key in
Credential Manager and the brain's own files in `%USERPROFILE%\.skynet`
(not `models`). It goes file by file, so a file another program holds costs
only that file, and it never follows a link out of these folders. What it
removed, and what stays and why, is in
`%LOCALAPPDATA%\Temp\SkyNet-data-removal.txt`, with the date and time; the
last page names that file, because the setup cannot learn the result itself.
Where the folders are is asked of Windows, not read from environment
variables; without an answer, or with one that cannot be a user's own folder,
nothing is removed. A SkyNet folder that only a changed variable leads to is
named in the list and stays. Without a window: `/uninstall /quiet RemoveUserData=1`.
It never runs on an upgrade. Otherwise your data stays, so a reinstall
picks up where you left off (the table under "Install, uninstall" below
says how to remove it by hand). If you had downloaded the model in
Settings before installing with speech, the setup takes it over and
removes it on uninstall too.

The download goes through `%LOCALAPPDATA%\Package Cache` (Burn's cache)
and is deleted there once the model is installed: about 1.3 GB on the
system drive while it installs, 670 MB after. Burn keeps only the setup's
engine (about 1.4 MB, also for the offline setup) and the SkyNet MSI
(about 21.5 MB) in that cache, for the uninstall.

The setup's icon and the 64 px logo on its pages come from
`assets/brand/skynet.ico` and `assets/brand/setup-logo-64.png`
(`build-setup.ps1 -IconIco ... -LogoPng ...` to use others); without them
the script uses the app's own `skynet.ico` and says so.

### Build the setup

Needs what the MSI needs (Rust with the GNU and MSVC toolchains, WiX 5)
plus WiX's bootstrapper and util extensions:

```
dotnet tool install --global wix --version 5.0.2
wix extension add -g WixToolset.Bal.wixext/5.0.2
wix extension add -g WixToolset.Util.wixext/5.0.2
powershell -ExecutionPolicy Bypass -File packaging\windows\build-setup.ps1 -Jobs 3
```

`scripts\ci\install-wix.ps1` does the first three lines for a release: it
checks each package's SHA-256 and installs from those files only.

`build-setup.ps1` runs `build-msi.ps1 -Speech`, checks with `dumpbin
/dependents` (when Visual Studio's C++ tools are there; with `CI` set they
must be) that every DLL the programs import comes with Windows or ships
beside them (the Visual C++ runtime must ship, even if this PC has it), checks the four
model files in your models folder (or `-ModelDir`) against
`local_speech.rs`, downloading and checking any that are missing, builds
`SkyNet-SpeechModel.msi`, then both bundles, and writes
`<target>\dist\SkyNet-Setup.exe`, `SkyNet-Setup-Offline.exe` and
`SHA256SUMS.txt`, printing sizes and SHA-256s. `-NoAppBuild` reuses the
last MSI, `-OnlineOnly` builds `SkyNet-Setup.exe` alone and `-Toolchain`
names the rustup toolchain. `.github/workflows/release.yml` runs it with the
last two for each `v*` tag, tries the result on a clean runner
(`scripts/ci/smoke-setup.ps1`) and publishes `SkyNet-Setup.exe` and
`SHA256SUMS.txt`. The trial installs the setup, gives the installed app a dry
run with the Demo model, and removes it. Then it installs the previous
release, makes an upgrade of it fail and checks that it is back unchanged, and
upgrades it while it runs. Last, it removes the data too: once with one of
SkyNet's files held open (the rest goes, the list names that file), once with
nothing in the way (no folder is left).

The setups are not signed. The places where they would be are ready: see "Code
signing".

| What | Where |
|---|---|
| `skynet.exe` (the tray app) | `%LOCALAPPDATA%\Programs\SkyNet` |
| `skynet-brain.exe` (the brain) | the same folder: the app looks for the brain next to itself (`supervisor::brain_exe`) |
| `LICENSE.txt`, `skynet.ico` | the same folder |
| Start menu shortcut | `SkyNet`, in this user's Start menu |
| Installer bookkeeping | `HKCU\Software\SkyNet\Installer` (one value per file, the key paths Windows Installer needs for files in a user profile) |

Launch at login is not installed: the app adds and removes the `SkyNet`
value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` when the
setting changes.

## Build

You need Rust (the GNU or MSVC toolchain), WiX v4 or later (the `wix`
command) and the brain's sources (`clients/brain/server`) or a built
`skynet-brain.exe`. WiX is a .NET tool; with the .NET SDK (6 or later):

```
dotnet tool install --global wix --version 5.0.2
```

Then, from the repository root:

```
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -BrainWorkspace <a clients folder with brain\server>
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -Brain <skynet-brain.exe>
```

The script builds `skynet.exe` and the brain (this workspace's, when neither
`-Brain` nor `-BrainWorkspace` is given) in release with `--locked`,
writes `skynet.ico` (`cargo run -p skynet-app --example icon -- OUT.ico`,
a copy of `assets\brand\skynet.ico`, which `packaging\brand\build-brand.ps1`
renders from the mark's SVG; both programs also carry it as their icon
resource, from their `build.rs`, and `SKYNET_REQUIRE_ICON` makes a missing
resource compiler an error), stages the files in `<target>\msi\stage` and writes
`<target>\msi\SkyNet-<version>-x64.msi` with its SHA-256. `-NoMsi` stops
after staging (no WiX needed); `-Jobs N` limits cargo's parallel jobs.

By default the brain is built with its default features (HTTPS models, no
on-device speech); with the GNU toolchain both programs import only DLLs
that come with Windows. A program built with the MSVC toolchain imports the
Visual C++ runtime, so the script then ships it beside them (`msvcp140.dll`,
`msvcp140_1.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`), copied
app-local from the Visual Studio redistributable folder. `-Speech` builds
the brain with on-device speech (Parakeet, Whisper: the `onnx` feature, MSVC
toolchain, ONNX Runtime linked in) and also ships `DirectML.dll` from ort's
ONNX Runtime download. The speech models
themselves are downloaded by the brain on first use, not shipped.

`wix build` does not run the Windows Installer checks (ICEs); to run them
too: `wix msi validate <target>\msi\SkyNet-<version>-x64.msi`.

`cargo test -p skynet-app --locked` checks `skynet.wxs` against the app
(`tests/installer.rs`): both programs in one folder, per user, the
UpgradeCode, the login item's removal and every `-d` value the script
passes.

## Version and upgrades

The MSI version is the workspace version in `clients/Cargo.toml`
(`major.minor.patch`; a pre-release suffix is refused, an MSI cannot carry
one). The UpgradeCode never changes: a newer MSI removes the older version
(`MajorUpgrade`) and keeps the user's settings, keys and login item. It does
so inside its own transaction (`Schedule="afterInstallInitialize"`): when the
upgrade fails or is cancelled, Windows Installer puts the older version back.
(The MSIs up to 0.3.1 removed it first, and a failed upgrade left no SkyNet;
what counts is the newer MSI, so upgrading from those is safe too.) An
older MSI over a newer install stops with a message. Windows Installer
compares only the first three parts, so every release needs a new
`major.minor.patch`.

## Install, uninstall

Double-click the MSI, or `msiexec /i SkyNet-<version>-x64.msi` (`/qn` for
no window). Uninstall from Settings > Apps, or
`msiexec /x SkyNet-<version>-x64.msi`. A running SkyNet closes when the
installer asks it to (`endsession.rs`). A `skynet-brain.exe mcp` that another
agent started is not part of the app: close that agent first, or the file in
use may wait for a restart.

Uninstalling removes the program folder, the shortcut and the launch at
login value (the MSI runs `skynet.exe --remove-login-item` before the files
go; a failure there never blocks the uninstall). Only a value that starts
the installed `skynet.exe` is removed: one that starts another copy, such as
a development build, stays. It does **not** remove the
user's data, so a reinstall picks up where it left off, unless asked to
(the setup's **Remove my data too**, or `msiexec /x ... REMOVEUSERDATA=1`:
`skynet.exe --remove-user-data` before the files go). By hand:

| Kept | Where | To remove it by hand |
|---|---|---|
| Settings and one-time choices | `%APPDATA%\SkyNet` | delete the folder |
| The brain's log, history and memory | `%LOCALAPPDATA%\SkyNet` (`Logs`, `history.json`, `memory.json`, and copies of these two that could not be used, `*.json.unreadable-<time>`) | delete the folder |
| A speech model downloaded in Settings (not by the setup) | `%USERPROFILE%\.skynet\models` | delete the folder |
| API keys | Windows Credential Manager, `SkyNet/<ENV NAME>` | Control Panel > Credential Manager > Windows Credentials, remove each `SkyNet/...` entry |

## Code signing

No release is signed yet. An unsigned MSI works, but SmartScreen
warns ("Windows protected your PC") until the file builds a reputation, and
Apps & features shows no verified publisher.

**What is ready.** [`packaging/windows/sign.ps1`](../../../packaging/windows/sign.ps1)
is the one place that signs. `build-msi.ps1` and `build-setup.ps1` call it with
their `-Signing` value, in the order that signatures need, because each file
goes into the next one:

1. `skynet.exe` and `skynet-brain.exe`, before WiX puts them into the MSI;
2. the SkyNet MSI, and the speech model's MSI after its package code is written;
3. the setup's engine, taken out with `wix burn detach` and put back with
   `wix burn reattach`: Windows keeps that part for the uninstall;
4. the whole setup.

Then all of them are checked together, and the release workflow's trial checks
them again with what it installed and what Windows kept. The modes:

| `-Signing` | What it does |
|---|---|
| `none` (default, every release today) | Signs nothing. A file that is signed after all is an error, so no release goes out half signed. |
| `test` | A self-signed certificate that no machine trusts, made on GitHub's throwaway machine and removed after each step. It only shows that the way through the build works. |

`test` is for the workflow's dry run on a pull request. A published release
cannot be built with it: the workflow asks for it on pull requests only,
`sign.ps1` refuses it in every other run and on every PC, and
`scripts/ci/release.py` refuses to publish a setup with that signature. (The
last one sees the setup's own signature only. The files inside it are checked
by the build and by the trial.) Never
add a self-signed certificate to a list of trusted ones.

**What a real signature needs:**

1. **A certificate.** An Authenticode code signing certificate from a
   certificate authority (DigiCert, Sectigo, GlobalSign, SSL.com and
   others). Since June 2023 the private key must live on a hardware token
   or in a cloud HSM, so it cannot be a `.pfx` in the repository or in CI
   secrets. SmartScreen reputation builds with downloads of files signed
   with the same certificate. Microsoft's Trusted Signing (Azure) is a
   cheaper hosted alternative for individuals and small organizations.
   Never commit a certificate, a key or its password.
2. **signtool.** It comes with the Windows SDK
   (`C:\Program Files (x86)\Windows Kits\10\bin\<version>\x64\signtool.exe`).
3. **One more mode in `sign.ps1`.** Add its name to the three `ValidateSet`
   lists of the build and the one of `smoke-setup.ps1`; sign in `Add-Signature`
   with the provider's own tool, or with

   ```
   signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a /d SkyNet <file>
   ```

   and let `Assert-Signing` accept only the status `Valid`, the certificate's
   own subject and a timestamp. Then the workflow's `SIGNING` names the mode for
   a release. `/a` picks the best certificate in the user's store (or the token's);
   `/sha1 <thumbprint>` names one. `/d` is the name UAC and SmartScreen
   show.
4. **Timestamp, always.** `/tr` with `/td SHA256` adds an RFC 3161
   timestamp, so the signature stays valid after the certificate expires.
   Use the timestamp server of the certificate's authority
   (`http://timestamp.digicert.com`, `http://timestamp.sectigo.com`,
   `http://timestamp.globalsign.com/tsa/r6advanced1`, ...).
5. **A job of its own, before any real certificate.** Today one job runs cargo,
   and with it the build scripts of every dependency, and also packs the setup.
   With signing rights in that job, any of that code could sign a file as
   SkyNet. So split it first. The first job builds the two programs and hands
   them on with the DLLs they ship with, and has no rights. The second takes
   these files, runs no cargo, holds the right to sign (a protected environment
   that a maintainer approves, with a short-lived login to the provider instead
   of a stored secret), and does the four steps above. `build-msi.ps1` needs a
   switch for that which packs a staged folder without building. The macOS app
   is already made this way ([Signing the macOS app](../../../CONTRIBUTING.md#signing-the-macos-app)):
   the second job takes the files as data, by their SHA-256, and a third job
   without rights tries the result. For Windows this is not built yet. A new job must also be named in `JOBS` in
   `scripts/update_key.py`, which checks on whose machines a release was built.
6. **The update manifest.** `scripts/update_key.py` writes `"publisher": null`
   for the setup, which means unsigned. A signed release names its publisher.

## The update key

SkyNet installs an update from Settings only when the release's
`skynet-update.json` is signed with a key that is **not on GitHub**: somebody
who takes over the GitHub account can publish files, but no SkyNet offers them
as an update. This is not the Windows code signature above; it needs no
certificate and costs nothing. `src/skynet/update_keys.json` holds the public
keys that a build trusts. Since 2027-01-02 it holds one, with the id `2027-01`,
and 0.4.0 is the first release built with it. Versions up to 0.3.1 have no key
and cannot update themselves. No update has been installed with the real key
yet: the first can be the one from 0.4.0 to the release after it.

[`scripts/update_key.py`](../../../scripts/update_key.py) makes the key and
signs with it. It needs Python 3.11 or later and OpenSSL 3 or later (it finds
the one in Git for Windows), and `gh`, signed in, to sign a release.

**Once.** Steps 2 and 4 were done on 2027-01-02 for the key `2027-01`, and
immutable releases (step 1) was off that day: leave it off. Step 3 leaves no
trace in the repository, so it is the owner's to check, at once (with the key
file lost, a new key is needed, and people install the first release built
with that one by hand again). All four are needed again only for a new key.

1. In the repository's settings on GitHub, check that **immutable releases**
   is off. The signature is uploaded after the release is public, and an
   immutable release takes no more files.
2. `python scripts\update_key.py new` writes the private key to
   `%USERPROFILE%\.skynet-release\update-key-<year-month>.pem`, in a folder
   that only your Windows account can open, and adds the public key to
   `src/skynet/update_keys.json`. It prints the path and the public key only.
   If it is stopped half way it takes both back; if it was killed, the next run
   says what to do. On Windows it uses the OpenSSL of Git for Windows first and
   shows which one it took.
3. Copy the `.pem` file to an offline place, such as a USB stick in a drawer.
   The file has no password: whoever has it can sign updates. Never commit it,
   send it or put it in a GitHub secret.
4. Open a pull request with the changed `src/skynet/update_keys.json`, and add
   the key's id to the test of the shipped list in `tests/test_update.py`. The key
   works from the first release built with it. Older versions have no key, so
   people install that release by hand.

**For each release,** once `release.yml` has published it:

```
python scripts\update_key.py sign-release vX.Y.Z --key %USERPROFILE%\.skynet-release\update-key-<year-month>.pem
```

(In PowerShell write `$env:USERPROFILE`.) Run it in the clone where you made
the tag: it shows the commit the tag names there, and signs only what was built
from that commit, so a tag that somebody moved on GitHub does not pass. It
downloads the manifest and `SHA256SUMS.txt`, checks with `gh attestation
verify` that this repository's release workflow built the manifest for that tag
and commit, checks that every job of that workflow run used a machine of
GitHub's, and compares the manifest
with `SHA256SUMS.txt` and with the hashes GitHub shows for the three
downloads. Then it shows the tag, the commit, its date, the version and the
three hashes, and asks you to type the version. Only then does it sign, check the signature against
`update_keys.json`, and upload `skynet-update.json.sig`. If anything differs
it says what, and uploads nothing. Until the signature is there, SkyNet names
the new release with its link and does not offer to install it.

**What this protects against, and what not.** Somebody who takes over the
GitHub account cannot get a signature for files they upload, for a tag they
move, or for files built on a computer of their own that they registered as a
runner. For the last one the script reads every job of the run, in every
attempt, and goes by the number GitHub gives the runner's group: 0 is GitHub's
own machines. A runner's name and labels are chosen by its owner and prove
nothing. GitHub's documentation lists that number but does not explain it; 0
for its own machines and 1 or more for all others is what its API returned for
real runs, and anything else, or nothing, is refused. It does not protect
against bad code in the commit you tagged or in something the build downloads,
against a stolen key or a broken-into PC, or against GitHub itself.

The signature proves who made an update, not that it is the newest one. A
taken-over account can hide newer releases and so hold updates back, but it
cannot make an app install something unsigned or older than what it has.

**A new key:** run `new` again (`--id 2027-01-2` for a second one in a month).
A build trusts every key in the list, so ship the new public key in a release
signed with the old key first, and sign with the new one after that. **A lost
key:** make a new one; everybody then installs the next release by hand. **A
stolen key:** remove its public key in the next release and tell people to
install that one by hand: builds that are already out keep trusting it.

`sign FILE --key PATH` and `verify FILE --sig FILE.sig` do single steps, for a
look by hand.
