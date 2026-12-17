# The SkyNet installer (MSI)

`skynet.wxs` is a per-user MSI for Windows 10 and 11 (x64). It needs no
admin rights and installs nothing besides SkyNet: no Python, no runtime.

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
command) and the brain's sources (`clients/brain/server`, on the
`rust-brain` branch until it is merged) or a built `skynet-brain.exe`.
WiX is a .NET tool; with the .NET SDK (6 or later):

```
dotnet tool install --global wix --version 5.0.2
```

Then, from the repository root:

```
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -BrainWorkspace <a clients folder with brain\server>
powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -Brain <skynet-brain.exe>
```

The script builds `skynet.exe` and the brain in release with `--locked`,
writes `skynet.ico` (`cargo run -p skynet-app --example icon -- OUT.ico`,
a copy of `assets\brand\skynet.ico`, which `packaging\brand\build-brand.ps1`
renders from the mark's SVG; both programs also carry it as their icon
resource, from their `build.rs`, and `SKYNET_REQUIRE_ICON` makes a missing
resource compiler an error), stages the files in `<target>\msi\stage` and writes
`<target>\msi\SkyNet-<version>-x64.msi` with its SHA-256. `-NoMsi` stops
after staging (no WiX needed); `-Jobs N` limits cargo's parallel jobs.

By default the brain is built with its default features (HTTPS models, no
on-device speech); with the GNU toolchain both programs import only DLLs
that come with Windows. `-Speech` builds the brain with on-device speech
(Parakeet, Whisper: the `onnx` feature, MSVC toolchain, ONNX Runtime
linked in) and ships what it imports beside it: `DirectML.dll` from ort's
ONNX Runtime download and the Visual C++ runtime (`msvcp140.dll`,
`msvcp140_1.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`), copied
app-local from the Visual Studio redistributable folder. The speech models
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
(`MajorUpgrade`) and keeps the user's settings, keys and login item. An
older MSI over a newer install stops with a message. Windows Installer
compares only the first three parts, so every release needs a new
`major.minor.patch`.

## Install, uninstall

Double-click the MSI, or `msiexec /i SkyNet-<version>-x64.msi` (`/qn` for
no window). Uninstall from Settings > Apps, or
`msiexec /x SkyNet-<version>-x64.msi`. Quit SkyNet first (tray icon, right
click, Quit SkyNet); otherwise Windows Installer asks to close it (with `/qn`, the
files in use may wait for a restart).

Uninstalling removes the program folder, the shortcut and the launch at
login value (the MSI runs `skynet.exe --remove-login-item` before the files
go; a failure there never blocks the uninstall). Only a value that starts
the installed `skynet.exe` is removed: one that starts another copy, such as
a development build, stays. It does **not** remove the
user's data, so a reinstall picks up where it left off:

| Kept | Where | To remove it by hand |
|---|---|---|
| Settings and one-time choices | `%APPDATA%\SkyNet` | delete the folder |
| The brain's log | `%LOCALAPPDATA%\SkyNet\Logs` | delete the folder |
| API keys | Windows Credential Manager, `SkyNet/<ENV NAME>` | Control Panel > Credential Manager > Windows Credentials, remove each `SkyNet/...` entry |

## Code signing

The script does not sign anything. An unsigned MSI works, but SmartScreen
warns ("Windows protected your PC") until the file builds a reputation, and
Apps & features shows no verified publisher. To sign a release:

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
3. **Sign the programs, then the MSI.** The executables go into the MSI,
   so they are signed first: run the script with `-NoMsi`, sign the two
   `.exe` files in `<target>\msi\stage`, then run WiX on the staged files
   (the `wix build` line in the script) and sign the MSI:

   ```
   signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a <target>\msi\stage\skynet.exe <target>\msi\stage\skynet-brain.exe
   signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a /d SkyNet <target>\msi\SkyNet-<version>-x64.msi
   signtool verify /pa /v <target>\msi\SkyNet-<version>-x64.msi
   ```

   `/a` picks the best certificate in the user's store (or the token's);
   `/sha1 <thumbprint>` names one. `/d` is the name UAC and SmartScreen
   show.
4. **Timestamp, always.** `/tr` with `/td SHA256` adds an RFC 3161
   timestamp, so the signature stays valid after the certificate expires.
   Use the timestamp server of the certificate's authority
   (`http://timestamp.digicert.com`, `http://timestamp.sectigo.com`,
   `http://timestamp.globalsign.com/tsa/r6advanced1`, ...).
