"""Run the build of SkyNet-macOS.dmg with the owner's Apple certificate, if
release.yml was given one. Stdlib and macOS's own `security` only. That job
builds nothing and starts nothing of the app: it gets it from another job.

    python3 scripts/ci/macos_signing.py run -- scripts/build_dmg.sh --finish
    python3 scripts/ci/macos_signing.py cleanup           again, whatever happened

The six secrets of the GitHub environment "release" come in as environment
variables (NAMES). All six: the certificate goes into a keychain that exists
only while the command runs, and the command gets what scripts/build_dmg.sh
reads (SKYNET_SIGN_ID, SKYNET_NOTARY_*). None: an ad-hoc signature, as before
there was a certificate. Some of them: an error that names the missing ones,
because a release that is only half signed looks signed until somebody opens it.
In a run that publishes (PUBLISH=true), who signs must also be who
packaging/macos/team-id says: that team, or nobody while the file names none.

No secret is printed or put on a command line, where every program on the
machine can read it: `security` gets its commands on its input. The certificate
and the notary key are files in a folder only this user can open. The folder and
the keychain are deleted when the command ends, also when it fails or is
stopped; the `cleanup` step does it once more in case this program was killed.

Other programs of the same user could read this one's environment while it runs.
So the command must start nothing that was built or downloaded.
"""

from __future__ import annotations

import base64
import binascii
import os
import re
import secrets
import shutil
import signal
import subprocess
import sys
from pathlib import Path

NAMES = (
    "MACOS_CERT_P12_BASE64",
    "MACOS_CERT_PASSWORD",
    "MACOS_SIGN_ID",
    "MACOS_NOTARY_KEY_P8_BASE64",
    "MACOS_NOTARY_KEY_ID",
    "MACOS_NOTARY_ISSUER_ID",
)
SIGN_ID = re.compile(r"Developer ID Application: [^\"\\\n]+ \(([A-Z0-9]{10})\)")
# What needs no quoting in a command to `security`, however it reads quotes.
PASSWORD = re.compile(r"[A-Za-z0-9._+=@%:,/-]+")
SECURITY = "/usr/bin/security"
ROOT = Path(__file__).resolve().parents[2]
TEAM_FILE = "packaging/macos/team-id"


class Refused(Exception):
    """The build must not go on; the text says why, without any secret."""


def folder() -> Path:
    """Always the same one, so that `cleanup` finds it."""
    return Path(os.environ["RUNNER_TEMP"]).resolve() / "skynet-signing"


def security(*commands: str) -> str:
    """Its exit status says nothing about a command that failed on its input, so
    the callers look at what is there afterwards."""
    done = subprocess.run([SECURITY, "-i"], input="".join(f"{c}\n" for c in commands), capture_output=True, text=True)
    return done.stdout


def keychains() -> list[str]:
    return re.findall(r'"([^"\n]+)"', security("list-keychains -d user"))


def search(paths: list[str]) -> None:
    security("list-keychains -d user -s " + " ".join(f'"{p}"' for p in paths))


def expected_team(root: Path = ROOT) -> str:
    """The Apple team that must sign a release, or "" for none yet."""
    lines = (root / TEAM_FILE).read_text(encoding="utf-8").splitlines()
    teams = [line.strip() for line in lines if line.strip() and not line.startswith("#")]
    if not teams:
        return ""
    if len(teams) != 1 or not re.fullmatch(r"[A-Z0-9]{10}", teams[0]):
        raise Refused(f"{TEAM_FILE} does not have one team id like TEAMID1234")
    return teams[0]


def check_team(team: str) -> None:
    """`team` signs this build; "" when there are no secrets."""
    if os.environ.get("PUBLISH") != "true":
        if team:
            raise Refused("the signing secrets are only for a run that publishes a release")
        return
    if team != (want := expected_team()):
        raise Refused(
            f"this release would be signed by {'the team ' + team if team else 'nobody'}, and {TEAM_FILE} "
            f"says {want or 'nobody'}. Change that file in a pull request, or the secrets."
        )


def given(env: dict[str, str]) -> dict[str, str]:
    """The six values, or nothing when there are none."""
    values = {name: env.get(name, "").strip() for name in NAMES}
    missing = [name for name, value in values.items() if not value]
    if len(missing) == len(NAMES):
        return {}
    if missing:
        raise Refused(f"the macOS signing secrets are incomplete, missing: {', '.join(missing)}. Set all six or none.")
    return values


def decoded(values: dict[str, str], name: str) -> bytes:
    try:
        return base64.b64decode("".join(values[name].split()), validate=True)
    except binascii.Error:
        raise Refused(f"{name} is not base64") from None


def write(path: Path, data: bytes) -> None:
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as f:
        f.write(data)


def prepare(values: dict[str, str], work: Path) -> dict[str, str]:
    """The keychain and the notary key in `work`, and what the build reads."""
    if not PASSWORD.fullmatch(values["MACOS_CERT_PASSWORD"]):
        raise Refused("MACOS_CERT_PASSWORD may have letters, digits and ._+=@%:,/- only: export the .p12 with another")
    certificate, notary = decoded(values, "MACOS_CERT_P12_BASE64"), decoded(values, "MACOS_NOTARY_KEY_P8_BASE64")
    if not notary.startswith(b"-----BEGIN PRIVATE KEY-----"):
        raise Refused("MACOS_NOTARY_KEY_P8_BASE64 is not the base64 of a .p8 key file")

    work.mkdir(mode=0o700)  # fails if it is there: never into a folder somebody else made
    p12, p8, keychain = work / "certificate.p12", work / "notary.p8", work / "signing.keychain-db"
    write(p12, certificate)
    write(p8, notary)
    own = secrets.token_hex(24)  # the keychain's password: nobody needs it after this
    security(
        f'create-keychain -p {own} "{keychain}"',
        f'set-keychain-settings -lut 10800 "{keychain}"',
        f'unlock-keychain -p {own} "{keychain}"',
        f'import "{p12}" -k "{keychain}" -f pkcs12 -P {values["MACOS_CERT_PASSWORD"]} -T /usr/bin/codesign',
        # Without this codesign waits for somebody to click a dialog.
        f'set-key-partition-list -S apple-tool:,apple: -s -k {own} "{keychain}"',
    )
    p12.unlink()
    if f'"{values["MACOS_SIGN_ID"]}"' not in security(f'find-identity -p codesigning "{keychain}"'):
        raise Refused(
            "the certificate did not get into the keychain: MACOS_CERT_PASSWORD is wrong, or "
            "MACOS_CERT_P12_BASE64 does not hold MACOS_SIGN_ID with its private key"
        )
    search([str(keychain), *keychains()])  # where codesign looks
    return {
        "SKYNET_SIGN_ID": values["MACOS_SIGN_ID"],
        "SKYNET_NOTARY_PROFILE": "",
        "SKYNET_NOTARY_KEY": str(p8),
        "SKYNET_NOTARY_KEY_ID": values["MACOS_NOTARY_KEY_ID"],
        "SKYNET_NOTARY_ISSUER": values["MACOS_NOTARY_ISSUER_ID"],
    }


def cleanup(work: Path) -> None:
    keychain = str(work / "signing.keychain-db")
    try:
        if keychain in (found := keychains()):
            search([k for k in found if k != keychain])
        if Path(keychain).exists():
            security(f'delete-keychain "{keychain}"')
    finally:
        if work.exists():
            shutil.rmtree(work)


def output(**values: str) -> None:
    """For the steps after this one (action.yml)."""
    if path := os.environ.get("GITHUB_OUTPUT"):
        with open(path, "a", encoding="utf-8") as f:
            f.writelines(f"{name}={value}\n" for name, value in values.items())


def run(command: list[str]) -> int:
    values = given(dict(os.environ))
    env = {k: v for k, v in os.environ.items() if k not in NAMES}
    match = SIGN_ID.fullmatch(values.get("MACOS_SIGN_ID", ""))
    team = match.group(1) if match else ""
    if values and not team:
        raise Refused("MACOS_SIGN_ID is not like 'Developer ID Application: Name (TEAMID1234)'")
    check_team(team)
    if not values:
        print("No macOS signing secrets: an ad-hoc signature, not notarized.", flush=True)
        empty = ("SIGN_ID", "NOTARY_PROFILE", "NOTARY_KEY", "NOTARY_KEY_ID", "NOTARY_ISSUER")
        output(signature="adhoc", team_id="")
        return subprocess.run(command, env=env | {f"SKYNET_{name}": "" for name in empty}).returncode
    work = folder()
    if work.exists():
        raise Refused(f"{work} is there already")
    try:
        env |= prepare(values, work)
        output(signature="developer-id", team_id=team)
        print("All six macOS signing secrets are set: signing and notarizing.", flush=True)
        return subprocess.run(command, env=env).returncode
    finally:
        cleanup(work)


def main(argv: list[str]) -> int:
    # GitHub ends a cancelled step with a signal: that must reach the `finally`.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        if argv == ["cleanup"]:
            cleanup(folder())
            return 0
        if argv[:2] == ["run", "--"] and len(argv) > 2:
            return run(argv[2:])
    except Refused as why:
        print(f"::error::{why}")
        return 1
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
