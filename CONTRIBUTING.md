# Contributing

Thanks for helping. A few rules keep this project safe to run on people's machines.

## Setup

```bash
uv venv --python 3.12 .venv
uv pip install --python .venv/bin/python -e ".[dev]"
.venv/bin/python -m pytest
```

### Windows development

From the checkout in PowerShell:

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -e ".[dev]"
.\.venv\Scripts\python.exe -m pytest
```

Keep Win32 calls behind platform checks. Test event encoding with a fake dispatcher, use synthetic frames, and bind local test servers to loopback only. The Swift app builds on macOS only.

## The merge gate: `make ci`

Nothing merges unless `make ci` passes. On every pull request and push to
`main`, `.github/workflows/ci.yml` runs its Python, types and security parts
on Linux. On Windows it runs clippy and the tests of the Windows app, client
and Rust brain, with the end-to-end tests on the runner's desktop, and the
Python tests again. The macOS job runs the Swift lint and tests and three
Python test files, then builds and checks the DMG; the Linux job runs `make check-linux`,
`make lint-linux` (clippy, with the Wayland capture), `make test-linux`,
`make e2e-linux` (on a virtual X11 screen) and `make e2e-wayland` (on a virtual
Wayland desktop), then builds and checks the AppImage.
`cargo fmt --check` runs only in `make ci` on your machine. It stops at the
first problem:

| Part | Target | What it checks |
| --- | --- | --- |
| Lint | `make ci-lint` | `ruff check`, `ruff format --check`, `cargo fmt --check`; mypy finds no more errors than the ceiling in the Makefile |
| Schema | `make ci-schema` | the protocol schema is valid, its examples validate, the brain's frames match it |
| Generated files | `make ci-generated` | the Rust brain's prompt texts and parity fixture are what the Python code gives now; if not, run `clients/brain/server/tests/fixtures/gen_fixtures.py` and commit what it writes |
| Python | `make ci-python` | every test, with line coverage at or above the floor in the Makefile |
| Rust | `make ci-rust` | `cargo clippy -D warnings` (also for the Windows backends), every client test |
| Swift | `make ci-swift` | `swift build` and `swift test` (macOS only) |
| Security | `make ci-security` | gitleaks on the full history; pip-audit on every pin and lock (the Makefile names each ignored advisory and why); cargo-deny (advisories, licenses, crates.io only); actionlint, zizmor and the workflow policy; the leak scan |

`make fmt` formats Python and Rust and applies the safe lint fixes. The tools
are pinned and checksum-verified into `.tools/` by `scripts/ci/tools.sh`
(`make tools`); Rust is the pinned toolchain from rustup (`rustup toolchain
install 1.98.1 --component clippy,rustfmt` and `rustup target add
x86_64-pc-windows-msvc --toolchain 1.98.1`).

Run `make tools` to install the full set. Individual CI targets install only
their required binaries and share the same pinned Python tools environment
when needed. The standalone `make ci-leaks` and `make ci-conflicts` scans
use an existing project interpreter or Python 3.11+ on the path.
`make ci-workflows` checks the tool selection. To run just that check
offline, use `sh scripts/ci/test_tools.sh`.

A Python test, or a Rust test on Windows, cannot pass CI by not running. With
`SKYNET_REQUIRE_TESTS=1` (every CI step that runs Python tests) a skip fails
unless `tests/ci_skips.py` lists that test for that OS, and an entry that is
not needed any more fails too. An `xfail` counts as a skip, and only the tests
in `WINDOWS_KNOWN_FAILURES` there may have one. On Windows,
`SKYNET_REQUIRE_E2E=1` makes a gated Rust test fail instead of skipping, and
`scripts/ci/rust_skips.py` lists every `#[ignore]`d test the same way.
One kind of test still skips there: the test of a password field in a browser
(`clients/windows/tests/real_apps`) on a machine that does not have that
browser prints "skipped: ... is not installed" and passes, because no PC has
to have all four. `rust_skips.py` fails CI for every such line but the ones
it lists with their reason (`SKIPPED`: GitHub's runner has no Brave), and for
a listed one that did not skip.

`clients/scripts/desktop-checks.ps1` runs the gated Rust tests on your own
Windows desktop. It moves the real mouse and presses real keys, and asks before
it starts; CI only checks that it parses. Its table names the browsers whose
tests did not run because the PC does not have them.

No CI job covers these; run them by hand when you change what they test:

- the Swift tests behind `SKYNET_KEYCHAIN_TESTS=1` (the login Keychain),
  `SKYNET_E2E_GUIDE=1`, `SKYNET_E2E_KEYS=1` (a real provider key) and
  `SKYNET_E2E_TRANSIENT=1` (the Accessibility permission);
- the Rust tests that need a microphone, a speaker, a speech model, Notepad or
  this PC's own Codex or programs: the last group in
  `scripts/ci/rust_skips.py` (`cargo test ... -- --ignored`);
- the Rust test of a password field in Brave
  (`a_password_input_in_brave_is_never_read_and_keys_ask_first`), which
  GitHub's runner does not have: it runs with the other real-desktop tests on
  a PC that has Brave (`clients/scripts/desktop-checks.ps1`);
- the Python tests of files this repository does not have:
  `test_the_real_cask_can_be_filled`,
  `test_unrendered_template_refuses_to_guess_a_repo`,
  `test_translated_quick_starts_match_the_product` and the two in
  `test_migrate_monorepo.py`.

The Rust line parser and safety gate are compared with Python on recorded
inputs (`lines_cases.json`, `gate_cases.json`). After a change to
`commands.py`, `draw.py`, `act/keys.py` or `safety/gate.py`, run
`scripts/replay_parity.py` with Python 3.13: it answers every recorded input
again and writes the two files. New inputs go into its `LINES`.

Workflow policy (checked by `make ci-workflows`): no `pull_request_target`,
every action pinned by full commit SHA, a read-only token by default, a
timeout on every job, no `continue-on-error`. A test that cannot pass on
Windows yet is marked as a known failure by name in `tests/ci_skips.py` with
its reason and issue, never the whole job.

A release: write `docs/release-notes/vX.Y.Z.md`, set the version in every file
that `python3 scripts/ci/versions.py` lists (it fails while one is behind;
`cargo update --workspace --offline --manifest-path clients/Cargo.toml`
updates the lock), merge, wait until CI is green on `main`, try the release
once by hand, and push the tag `vX.Y.Z`. To try it: Actions > release > Run
workflow, branch `main`, "dry run" on (the default). It publishes nothing. Do
not leave this out: a pull request tries the Windows build only with the test
certificate (`-Signing test`), and a release is built without one. If only its
macOS job was cancelled before its first step, because no Mac was free, run the
failed jobs again. The tag must name a commit of `main` itself (a merge commit, not a
commit of the merged branch) whose own CI run succeeded:
while one of its jobs still runs, or if one failed or was cancelled, the
release stops before it builds anything. Once CI is green, run the failed job
again.
`.github/workflows/release.yml` then builds three files:

- `SkyNet-Setup.exe`, installed, used for a dry run and removed on a clean
  Windows runner, then installed over the previous release, once with a
  failure on purpose (the previous release must be back) and once for real.
  WiX comes from packages with a pinned SHA-256
  (`scripts/ci/install-wix.ps1`);
- `SkyNet-macOS.dmg` for Apple silicon, mounted and its app's self-test run.
  It is unsigned while the owner has no Apple certificate
  ([below](#signing-the-macos-app)): an ad-hoc signature, no Apple developer
  identity, not notarized. macOS blocks a copy downloaded with a browser until the user
  allows it. `docs/install.sh` says that the app is unsigned and removes the
  quarantine flag itself, after the checksum matched, so its copy opens;
- `SkyNet-linux-x86_64.AppImage`, started and used for two dry runs, one of
  them on an empty virtual screen. Its Python packages come from the hash lock
  `scripts/brain-lock-linux.txt` (`python3 scripts/dmg_brain.py lock`).

The macOS and Linux files are previews, checked on GitHub's machines only and
not on a real desktop. The three are published together with one
`SHA256SUMS.txt`, the update manifest `skynet-update.json` and a build provenance attestation, or not at all: a failed
build or check of any of them stops the release. If the last job fails, run
the failed jobs again, not all of them: the release stays a hidden draft until
every file is up. That run replaces the files of the failed one. It refuses,
and changes nothing, if the draft has a file that is not the release's or that
the workflow did not upload, if a file was downloaded, or if GitHub still shows
that the draft was public with files. GitHub may not show that once the release
is hidden again, so a draft that was public but never downloaded from can be
missed. After a refusal, look at the draft: publish it by hand as it is if its
files are complete and right, or delete it if nobody can have its files and run
the failed jobs again.

A run by hand publishes only when the tag itself is chosen under "Use workflow
from" and "dry run" is off. To try it all before there is a tag, run the
workflow by hand from the Actions tab with "dry run" on (the default): it
publishes nothing and leaves the files on the run as the artifact `release`.

The manifest is published unsigned: the key that signs it is not on GitHub.
The owner signs it afterwards, on their own PC, with
`scripts/update_key.py sign-release vX.Y.Z --key <file>`
([the update key](clients/app/installer/README.md#the-update-key)). That one
later file, `skynet-update.json.sig`, does not stop a second run of the
workflow; any other file that the workflow did not upload does.

### Signing the macOS app

This is ready but has never run with a real certificate, because there is none
yet: the first signed release is its first real test. `release.yml` makes the
macOS download in three jobs, each on a machine of its own, with or without a
certificate:

1. **Build the macOS app**: the compiler and the brain's packages run here. No
   secrets.
2. **Sign and pack the macOS DMG**: takes the app as data, checked by its
   SHA-256 and unpacked by `scripts/ci/macos_app.py`, which refuses anything that
   could land outside its folder. It builds nothing and starts nothing of the
   app. Only this job enters the environment `release`, and only in a run that
   publishes a tag.
3. **Check the macOS DMG**: mounts it, checks every signature in it and runs the
   app's self-test. No secrets. What is released is the file of job 2.

The owner sets it up once, in this order:

1. Join the Apple Developer Program. Make a "Developer ID Application"
   certificate and export it with its key as a `.p12`, with a password of
   letters and digits. Make an App Store Connect API key (`.p8`).
2. The repository must stay public: on GitHub's free plans a private one has no
   required reviewers. **Before any secret is there:** Settings > Environments > `release` (make it,
   or open it if a release has made it already):
   - Required reviewers: the owner. "Prevent self-review" off, or nobody can
     approve.
   - "Allow administrators to bypass configured protection rules" off.
   - Deployment branches and tags: "Selected", with one **tag** rule `v*` and no
     branch.
3. Settings > Rules > Rulesets. The repository has the ruleset "release tags: no
   delete, no move" for `v*`: it restricts updates and deletions, with nobody on
   its bypass list. Leave it like that. Add a second one for `v*` that restricts
   **creations**, with only the owner on its bypass list. (Not in the first one:
   whoever may bypass a ruleset may bypass all of it.)
4. Add these six as secrets **of that environment** only. Never as repository
   secrets: every workflow on every branch could read those.

   | Secret | What it is |
   |---|---|
   | `MACOS_CERT_P12_BASE64` | the `.p12`: `base64 -i certificate.p12` |
   | `MACOS_CERT_PASSWORD` | its password |
   | `MACOS_SIGN_ID` | `Developer ID Application: Name (TEAMID1234)`, as `security find-identity` shows it |
   | `MACOS_NOTARY_KEY_P8_BASE64` | the `.p8`: `base64 -i AuthKey_XXXX.p8` |
   | `MACOS_NOTARY_KEY_ID` | its key id |
   | `MACOS_NOTARY_ISSUER_ID` | its issuer id |

5. Put the team id into `packaging/macos/team-id` in a pull request. A test then
   names the texts for users that still say "unsigned"; `docs/install.sh` must
   also stop removing the quarantine flag.

**At each release** GitHub asks the owner to approve job 2. The request comes
only after job 1 has built the app, so some time after the tag. Look first at the
tag, at the commit it names, and at what changed under `.github`, `scripts`,
`app/Resources` (what the app may do) and `packaging/macos` since the last
release. Approve only what you released yourself.

All six secrets: signed and notarized, and the check fails unless every program
and library in the app is signed by that team. None: unsigned. Some: the job
fails and names the missing ones. In a release the signature must also be what
`packaging/macos/team-id` says. So once a team is in that file, a release cannot
go back to unsigned because a secret is gone: that takes a pull request. It
would also leave people behind, because a signed app installs only updates that
the same team signed.

`scripts/ci/macos_signing.py` puts the certificate into a keychain that exists
only while the DMG is signed and packed. The secrets are never printed and never
on a command line, with one exception: Apple's `notarytool` takes the key id and
the issuer id as arguments. They only name the key and are of no use without it.

**What this does not prevent.** The signature says who signed the app, not that
the app is good: code that went bad in this repository or in one of the brain's
packages is signed like the rest. Whoever can change the scripts of job 2 in a
commit that the owner then tags and approves gets the certificate; so can one of
the GitHub actions that job uses, which are pinned by commit, the Python it
runs (Python 3.13.17 from GitHub's builds, by its exact version but without a
checksum), and GitHub itself. The check does not look for programs inside
archives; it lists the archives that the app has.
If the account is taken over, or the certificate may have been taken: revoke the
certificate and the notary key at Apple, not only on GitHub.

## What only the owner can set up

Three things need the owner's own accounts and keys. No private key,
certificate or password goes into the repository, an issue or a chat.

- **The update key,** so that SkyNet can install updates by itself. It is set
  up since 2027-01-02: its public half is in `src/skynet/update_keys.json`, and
  0.4.0 is the first release built with it. The private half stays with the
  owner: it is not in the repository and not on GitHub. What stays to do:
  leave GitHub's immutable releases off (it was off on 2027-01-02), keep a
  copy of the key file in an offline place, and run one command after each
  release (`scripts/update_key.py sign-release`). Every step:
  [the update key](clients/app/installer/README.md#the-update-key).
- **A certificate for the Windows files.** The build has the places where it
  signs, tried with a test certificate. What a real one needs, and the job that
  has to be split off first: [code signing](clients/app/installer/README.md#code-signing).
- **An Apple certificate and its secrets** for the macOS app. Prepared, never
  run with a real certificate. The order matters, the protection first and the
  secrets last: [signing the macOS app](#signing-the-macos-app).

Checks that need a person, but none of these keys, are in
[`docs/owner-checks.md`](docs/owner-checks.md).

## Rules

1. **Tests stay offline.** No network, no real screen injection. Use `providers/fake.py`, `decide/fake.py`, `httpx.MockTransport` and synthetic frames.
2. **Dry-run stays the default.** Anything that injects input must go through `act/executor.py`, the safety gate and the kill switch.
3. **No vendor SDKs.** Provider adapters use httpx directly and follow `providers/base.py` (`create(model, config)`, set `self.timing`, never put keys in errors).
4. **No remote telemetry or analytics,** ever. Local JSONL only.
5. **Pin exact versions** for any new dependency and explain why it is needed.
6. **No secrets in code, tests, fixtures or git history.**

## Adding a provider

1. Add `src/skynet/providers/<vendor>.py` with `create(model, config) -> Provider`.
2. Register the vendor alias in `providers/__init__.py` (`VENDORS`).
3. Add a key env var default in `config.py` (`DEFAULT_KEY_ENVS`) and a base URL if needed.
4. Add a mocked streaming test in `tests/test_providers.py`.

## Adding a decider

Implement `decide/base.py`'s `Decider` protocol in `decide/<name>.py` with `create(spec_rest, config)`, register it in `decide/__init__.py`, and test it with a mocked transport.

## Windows and Linux clients

The Windows and Linux clients are Rust, in `clients/` (shared core plus one
crate per OS); every test runs on any OS with fake backends:
`make test-clients`. The wire protocol is `protocol/skynet-protocol.v1.json`;
change it first, then the brain and the clients (`make test-protocol`). Layout,
technology choice and the first tasks per OS: `clients/MONOREPO.md`.

## Style

Python 3.11+, type hints, small modules, plain docstrings that say why. Run `make ci` before sending a change.
