"""Make the update-signing key and sign a release's update manifest with it.

    python scripts/update_key.py new                              once: the key pair
    python scripts/update_key.py sign-release vX.Y.Z --key PATH   for each release
    python scripts/update_key.py sign FILE --key PATH             writes FILE.sig
    python scripts/update_key.py verify FILE --sig FILE.sig
    python scripts/update_key.py manifest --tag vX.Y.Z --dist DIR --published TIME

SkyNet installs an update only if the release's skynet-update.json is signed
with a key that is not on GitHub (src/skynet/update.py), so the owner signs on
their own PC. The private key stays in one file in a folder only its owner can
open. This script never prints it, never reads it itself and never puts it on a
command line: OpenSSL writes the file and later reads it.

Python's standard library, OpenSSL 3 or later (Git for Windows brings one) and,
for sign-release, `gh`. Steps for the owner: clients/app/installer/README.md,
"The update key".
"""

from __future__ import annotations

import argparse
import base64
import functools
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
from skynet import update  # the formats, exactly as the app and the brain read them

ROOT = Path(__file__).resolve().parents[1]
# The files of a release (scripts/ci/release_files.py) by the platform they are for.
FILES = {
    "windows-x64": "SkyNet-Setup.exe",
    "macos-arm64": "SkyNet-macOS.dmg",
    "linux-x86_64": "SkyNet-linux-x86_64.AppImage",
}
SUMS = "SHA256SUMS.txt"
MANIFEST = update.MANIFEST_NAME
SIGNATURE = update.SIGNATURE_NAME
WORKFLOW = ".github/workflows/release.yml"
# Every job of that workflow, as GitHub names it.
JOBS = {
    "Check the tag, the versions and the notes",
    "Build and try the setup",
    "Build the macOS app",
    "Sign and pack the macOS DMG",
    "Check the macOS DMG",
    "Build and check the Linux AppImage",
    "Gather all three files and their checksums",
    "Publish the release",
}
KEY_ID = re.compile(r"\d{4}-(0[1-9]|1[0-2])(-[1-9]\d?)?")
PUBLISHED = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z")
# An Ed25519 public key in DER is this and then its 32 raw bytes (RFC 8410).
PUBLIC_DER = bytes.fromhex("302a300506032b6570032100")
WINDOWS = os.name == "nt"


class Refused(Exception):
    """Nothing (more) was done; the text says why."""


# ---------------------------------------------------------------- programs
def programs(name: str) -> list[str]:
    """Where `name` may be, full paths only. Windows would also look in the
    current folder, and a program there could then read the key."""
    folders = [Path(p) for p in os.environ.get("PATH", "").split(os.pathsep) if p and Path(p).is_absolute()]
    if WINDOWS:
        # First where only an administrator can put a program. Any program of
        # the user can add a folder to PATH.
        base = Path(os.environ.get("ProgramFiles", r"C:\Program Files"))
        folders = [base / "Git" / "usr" / "bin", base / "Git" / "cmd", base / "GitHub CLI", *folders]
        name += ".exe"
    else:
        folders += [Path("/opt/homebrew/opt/openssl@3/bin"), Path("/usr/local/opt/openssl@3/bin")]
    return [str(f / name) for f in folders if (f / name).is_file()]


def run_openssl(exe: str, *args: str, stdout: int = subprocess.PIPE) -> subprocess.CompletedProcess:
    # These name files with settings and code that OpenSSL would load.
    drop = ("OPENSSL_CONF", "OPENSSL_MODULES", "OPENSSL_ENGINES")
    env = {k: v for k, v in os.environ.items() if k.upper() not in drop}
    return subprocess.run([exe, *args], stdin=subprocess.DEVNULL, stdout=stdout, stderr=subprocess.PIPE, env=env)


@functools.cache
def find_openssl() -> str:
    """The first OpenSSL 3 or later. (macOS has LibreSSL under the same name,
    which cannot sign with Ed25519 this way.)"""
    for exe in programs("openssl"):
        version = re.match(rb"OpenSSL (\d+)\.", run_openssl(exe, "version").stdout)
        if version and int(version.group(1)) >= 3:
            print(f"openssl: {exe}")
            return exe
    raise Refused("OpenSSL 3 or later was not found. Git for Windows brings one; elsewhere install openssl.")


def openssl(*args: str, stdout: int = subprocess.PIPE) -> bytes:
    done = run_openssl(find_openssl(), *args, stdout=stdout)
    if done.returncode != 0:
        raise Refused(f"openssl {args[0]} failed: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout or b""


def gh(*args: str) -> str:
    found = programs("gh")
    if not found:
        raise Refused("the GitHub CLI (gh) was not found: https://cli.github.com")
    done = subprocess.run([found[0], *args], capture_output=True, text=True, encoding="utf-8")
    if done.returncode != 0:
        raise Refused(f"gh {' '.join(args[:2])} failed: {done.stderr.strip()}")
    return done.stdout


def git(*args: str) -> subprocess.CompletedProcess:
    found = programs("git")
    if not found:
        raise Refused("git was not found")
    return subprocess.run([found[0], "-C", str(ROOT), *args], capture_output=True, text=True, encoding="utf-8")


def tagged(tag: str) -> tuple[str, str]:
    """The commit that `tag` names in this clone, and what to show of it. Not
    asked of GitHub: whoever took over the account could have moved the tag there."""
    done = git("show", "--no-patch", "--no-show-signature", "--format=%H%n%cI%n%s", f"refs/tags/{tag}^{{commit}}")
    if done.returncode != 0:
        raise Refused(
            f"this clone has no tag {tag}. Run `git fetch origin tag {tag}`, look at the commit "
            f"(`git show {tag}`), and sign only if it is the one you released."
        )
    commit, date, subject = [*done.stdout.split("\n", 2), "", ""][:3]
    # Anybody can write a subject: no control codes, which could repaint these lines.
    subject = "".join(c if c.isprintable() else "?" for c in subject.strip()) or "(no subject)"
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", commit):
        raise Refused(f"cannot read the commit of {tag}")
    kind = "not annotated and not signed"
    if git("cat-file", "-t", f"refs/tags/{tag}").stdout.strip() == "tag":
        has = re.search(r"^-----BEGIN .*SIGN", git("cat-file", "tag", f"refs/tags/{tag}").stdout, re.M)
        kind = f"annotated and signed (check it with `git verify-tag {tag}`)" if has else "annotated, not signed"
    return commit, f"tag:       {tag}, {kind}\ncommit:    {commit}\n           {subject}\ndate:      {date}"


# ---------------------------------------------------------------- only the owner can read it
ME = "$me=[Security.Principal.WindowsIdentity]::GetCurrent().User;$p=$env:SKYNET_KEY_PATH;"
# Replaces the folder's whole access list: nothing inherited, one entry, which
# the files made in it later inherit.
LIMIT = (
    ME + "$a=[Security.AccessControl.DirectorySecurity]::new();$a.SetAccessRuleProtection($true,$false);"
    "$a.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new("
    "$me,'FullControl','ContainerInherit,ObjectInherit','None','Allow'));"
    "[IO.Directory]::SetAccessControl($p,$a)"
)
# My SID, then each SID that is let in. SIDs, because names change with the
# language of Windows.
# Before them who owns it, and whom Windows makes the owner of what I create
# (Administrators for an elevated account): an owner can change the list.
LIST = (
    ME
    + "$me.Value;[Security.Principal.WindowsIdentity]::GetCurrent().Owner.Value;$a=if([IO.Directory]::Exists($p)){[IO.Directory]::GetAccessControl($p)}"
    "else{[IO.File]::GetAccessControl($p)};"
    "$a.GetOwner([Security.Principal.SecurityIdentifier]).Value;"
    "foreach($r in $a.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]))"
    "{if($r.AccessControlType -eq 'Allow'){$r.IdentityReference.Value}}"
)


def powershell(script: str, path: Path) -> list[str]:
    exe = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    env = {k: v for k, v in os.environ.items() if k.upper() != "PSMODULEPATH"} | {"SKYNET_KEY_PATH": str(path)}
    command = [str(exe), "-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop';" + script]
    done = subprocess.run(command, capture_output=True, text=True, stdin=subprocess.DEVNULL, env=env)
    if done.returncode != 0 or done.stderr.strip():
        raise Refused(f"Windows did not limit or show who can open {path}: {done.stderr.strip()}")
    return done.stdout.split()


def limit(folder: Path) -> None:
    if WINDOWS:
        powershell(LIMIT, folder)
    else:
        folder.chmod(0o700)


def only_mine(path: Path) -> bool:
    """Read back from the system, not assumed: a FAT drive has no limits at all."""
    if WINDOWS:
        me, default, owner, *let_in = powershell(LIST, path)
        mine = {me} | ({default} & {"S-1-5-32-544", "S-1-5-18"})  # Administrators, SYSTEM
        return owner in mine and set(let_in) == {me}
    st = path.stat()
    return st.st_uid == os.geteuid() and st.st_mode & 0o077 == 0


def check_folder(folder: Path) -> None:
    for up in (folder, *folder.parents):
        if (up / ".git").exists() or all((up / n).exists() for n in ("HEAD", "objects", "refs")):  # or a bare one
            raise Refused(f"{folder} is inside the git repository {up}: a private key must never be in one")


# ---------------------------------------------------------------- keys and signatures
def public_key(key: Path) -> bytes:
    if not key.is_file():
        raise Refused(f"no key file {key}")
    der = openssl("pkey", "-in", str(key), "-pubout", "-outform", "DER")
    if len(der) != len(PUBLIC_DER) + 32 or not der.startswith(PUBLIC_DER):
        raise Refused(f"{key} is not an Ed25519 key")
    return der[len(PUBLIC_DER) :]


def verifies(data: bytes, signature: bytes, public: bytes) -> bool:
    with tempfile.TemporaryDirectory() as tmp:
        names = ("data", "sig", "pub")
        data_file, sig_file, pub_file = (Path(tmp) / n for n in names)
        data_file.write_bytes(data)
        sig_file.write_bytes(signature)
        pub_file.write_bytes(PUBLIC_DER + public)
        args = ["pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER", "-inkey", str(pub_file)]
        args += ["-sigfile", str(sig_file), "-in", str(data_file)]
        return run_openssl(find_openssl(), *args).returncode == 0


def sign(data: bytes, key: Path) -> bytes:
    """The text of the .sig file. Checked with the key's own public half."""
    public = public_key(key)
    with tempfile.TemporaryDirectory() as tmp:
        file = Path(tmp) / "data"
        file.write_bytes(data)
        raw = openssl("pkeyutl", "-sign", "-rawin", "-inkey", str(key), "-in", str(file))
    if len(raw) != 64 or not verifies(data, raw, public):
        raise Refused("OpenSSL made a signature that does not verify")
    return base64.b64encode(raw) + b"\n"


def check_signature(data: bytes, signature: bytes, keys_file: Path) -> None:
    """As the app does: one of the shipped keys must have signed exactly these bytes."""
    keys = update.load_keys(keys_file)
    if not keys:
        raise Refused(f"{keys_file} has no key")
    try:
        raw = base64.b64decode(b"".join(signature.split()), validate=True)
    except ValueError:
        raw = b""
    if len(raw) != 64:
        raise Refused("the signature is not the base64 of 64 bytes")
    if not any(verifies(data, raw, k) for k in keys):
        raise Refused(f"not signed by a key in {keys_file}")


def read_list(path: Path) -> dict:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except ValueError:
        raise Refused(f"{path} is not readable: is it being changed right now?") from None


def replace(path: Path, data: dict) -> None:
    """All of it or nothing, also when this is interrupted."""
    part = path.with_name(path.name + ".new")
    try:
        part.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8", newline="\n")
        os.replace(part, path)
    finally:
        part.unlink(missing_ok=True)


def new(key_id: str, folder: Path, keys_file: Path) -> Path:
    # Everything that can be refused comes before the key is made.
    if not KEY_ID.fullmatch(key_id):
        raise Refused(f"{key_id!r} is not an id like 2026-12 or 2026-12-2")
    folder = folder.expanduser().resolve()
    check_folder(folder)
    key = folder / f"update-key-{key_id}.pem"
    update.load_keys(keys_file)  # refuses a damaged file
    listed = key_id in [k.get("id") for k in read_list(keys_file)["keys"]]
    if key.exists():
        todo = (
            f"To sign, use it as it is. For another key choose another --id, like {key_id[:7]}-2."
            if listed
            else f"{keys_file} has no key {key_id}, so `new` was interrupted or its change was dropped. If no "
            "release was built with that key, delete the file and run this again."
        )
        raise Refused(f"{key} exists already and is never overwritten. {todo}")
    if listed:
        raise Refused(f"{keys_file} has a key {key_id} already: choose another with --id")

    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    if not any(folder.iterdir()):  # never change who can open a folder somebody uses
        limit(folder)
    if not only_mine(folder):
        raise Refused(f"other users can open or own {folder}: choose a new folder on a drive with access limits (NTFS)")
    entry = None
    fd = os.open(key, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o600)
    try:
        try:
            if not only_mine(key):  # while it is still empty
                raise Refused(f"other users could read {key}")
            openssl("genpkey", "-algorithm", "ed25519", stdout=fd)
        finally:
            os.close(fd)
        public = public_key(key)
        sign(b"SkyNet", key)  # it works before anybody relies on it
        now = read_list(keys_file)  # again: another `new` may have added its key
        if key_id in [k.get("id") for k in now["keys"]]:
            raise Refused(f"{keys_file} has a key {key_id} already: choose another with --id")
        entry = {"id": key_id, "ed25519": base64.b64encode(public).decode()}  # from here on it may be listed
        replace(keys_file, now | {"keys": [*now["keys"], entry]})
    except BaseException:
        # Never a listed key whose private half is gone: the file goes only once
        # the list is known not to have it.
        if entry:
            try:
                now = read_list(keys_file)
                if entry in now["keys"]:
                    replace(keys_file, now | {"keys": [k for k in now["keys"] if k != entry]})
            except BaseException as why:
                raise Refused(
                    f"stopped, and {keys_file} may have the new key ({why!r}). So {key} is kept. Look for "
                    f"{key_id} in the list: keep both, or remove it there first and then delete the file."
                ) from why
        key.unlink()
        raise
    return key


# ---------------------------------------------------------------- the manifest
def read_sums(path: Path) -> dict[str, str]:
    """File name -> SHA-256, from a SHA256SUMS.txt."""
    out: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        digest, _, name = line.strip().partition(" ")
        out[name.strip().lstrip("*")] = digest
    return out


def notes_url(tag: str) -> str:
    return f"https://github.com/{update.FEED_REPO}/releases/tag/{tag}"


def manifest(tag: str, published: str, dist: Path, team_id: str | None = None) -> bytes:
    """skynet-update.json for the files in `dist`: the same bytes for the same input."""
    if not PUBLISHED.fullmatch(published):
        raise Refused(f"{published!r} is not a time like 2026-12-20T10:00:00Z")
    sums = read_sums(dist / SUMS)
    assets: dict[str, dict] = {}
    for platform, name in FILES.items():
        with (dist / name).open("rb") as f:
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        if sums.get(name) != digest:
            raise Refused(f"{SUMS} has another SHA-256 for {name}")
        assets[platform] = {"name": name, "sha256": digest, "size": (dist / name).stat().st_size}
    # null is "unsigned". A signed Mac app installs only an update of its own team.
    assets["windows-x64"]["publisher"] = None
    assets["macos-arm64"]["team_id"] = team_id or None
    data = {
        "schema": 1,
        "version": tag.removeprefix("v"),
        "tag": tag,
        "published": published,
        "notes_url": notes_url(tag),
        "assets": assets,
    }
    raw = (json.dumps(data, indent=2) + "\n").encode()
    update.parse_manifest(raw)  # the app would accept it
    return raw


# ---------------------------------------------------------------- a release
def check_runners(repo: str, attestations: str) -> None:
    """Every job of the run that attested the manifest ran on GitHub's own
    machines. The attestation says so only for the last job, and that one takes
    the files from the others: a self-hosted runner could hand it any file."""
    try:
        # From the certificate, which GitHub fills in, not the workflow.
        found = [a["verificationResult"]["signature"]["certificate"] for a in json.loads(attestations)]
        urls = {c["runInvocationURI"] for c in found}
        ids = [re.fullmatch(rf"https://github\.com/{re.escape(repo)}/actions/runs/(\d+)/attempts/\d+", u) for u in urls]
        if not ids or None in ids:
            raise Refused("the attestation does not name the workflow run that made it")
        for run in sorted({m.group(1) for m in ids if m}):
            path = f"repos/{repo}/actions/runs/{run}/jobs?filter=all&per_page=100"
            pages = json.loads(gh("api", "--paginate", "--slurp", path))
            jobs = [j for page in pages for j in page["jobs"]]
            if {page["total_count"] for page in pages} != {len(jobs)}:
                raise Refused(f"GitHub does not show every job of run {run}")
            check_jobs(run, jobs)
    except (KeyError, TypeError, ValueError, AttributeError) as why:
        raise Refused(f"GitHub does not say on which machines the release was built ({why!r})") from None


def check_jobs(run: str, jobs: list[dict]) -> None:
    hosted, worked = set(), set()
    for j in sorted(jobs, key=lambda j: j["run_attempt"]):
        what = f"run {run}, attempt {j['run_attempt']}, {j['name']!r}"
        if j["status"] != "completed":
            raise Refused(f"{what} is not finished")
        runner = (j["runner_id"], j["runner_name"], j["steps"])
        if j["conclusion"] in ("skipped", "cancelled", "failure") and not any(runner):
            continue  # it never got a machine
        # A self-hosted runner's owner chooses its name and its labels, and an
        # organization the name of its group. The number of the group is
        # GitHub's: 0 is its own machines, groups of others count from 1.
        group = j["runner_group_id"]
        this = (j["name"], j["runner_id"], j["started_at"], j["completed_at"])
        # "Re-run failed jobs" lists the good ones again, without the number.
        again = group is None and this in hosted
        if not again and (type(group) is not int or group != 0 or not j["runner_id"]):
            raise Refused(f"{what} did not run on GitHub's own machines, or GitHub does not say so")
        if j["runner_group_name"] != "GitHub Actions":
            raise Refused(f"{what} ran in the runner group {j['runner_group_name']!r}")
        hosted.add(this)
        if j["conclusion"] == "success":
            worked.add(j["name"])
    if missing := sorted(JOBS - worked):
        raise Refused(f"run {run} has no finished job {', '.join(missing)}")


def sign_release(tag: str, key: Path, keys_file: Path) -> str:
    """Sign what GitHub Actions built for `tag`, after checking that it did."""
    if update.tag_version(tag) is None:
        raise Refused(f"{tag!r} is not a tag like v1.2.3")
    if public_key(key) not in update.load_keys(keys_file):
        raise Refused(f"the public half of {key} is not in {keys_file}, so no SkyNet would accept its signature")
    commit, about = tagged(tag)
    print(about)
    repo = update.FEED_REPO
    release = json.loads(gh("api", f"repos/{repo}/releases/tags/{tag}"))
    if release["draft"]:
        raise Refused(f"{tag} is still a draft")
    up = {a["name"]: a for a in release["assets"]}
    if missing := sorted({MANIFEST, SUMS, *FILES.values()} - set(up)):
        raise Refused(f"{tag} has no {', '.join(missing)}")

    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        wanted = [MANIFEST, SUMS] + ([SIGNATURE] if SIGNATURE in up else [])
        patterns = [arg for name in wanted for arg in ("--pattern", name)]
        gh("release", "download", tag, "--repo", repo, "--dir", str(folder), *patterns)
        # From this repository's release workflow, for this tag and this very
        # commit, on GitHub's own machine.
        proof = ["--signer-workflow", f"{repo}/{WORKFLOW}", "--source-ref", f"refs/tags/{tag}"]
        proof += ["--source-digest", commit, "--format", "json"]
        manifest_file = str(folder / MANIFEST)
        made = gh("attestation", "verify", manifest_file, "--repo", repo, "--deny-self-hosted-runners", *proof)
        check_runners(repo, made)

        raw = (folder / MANIFEST).read_bytes()
        said = update.parse_manifest(raw)
        if said.tag != tag or said.notes_url != notes_url(tag):
            raise Refused(f"the manifest is for {said.tag} ({said.notes_url}), not for {tag}")
        if {p: a.name for p, a in said.assets.items()} != FILES:
            raise Refused(f"the manifest does not name exactly {', '.join(FILES.values())}")
        sums = read_sums(folder / SUMS)
        for a in said.assets.values():
            if sums.get(a.name) != a.sha256:
                raise Refused(f"{SUMS} has another SHA-256 for {a.name} than the manifest")
            if up[a.name].get("digest") != f"sha256:{a.sha256}" or up[a.name].get("size") != a.size:
                raise Refused(f"the {a.name} on GitHub is not the file in the manifest")

        if SIGNATURE in up:
            check_signature(raw, (folder / SIGNATURE).read_bytes(), keys_file)
            return f"{tag} is signed already, and the signature is right"
        if release.get("immutable"):
            raise Refused(
                f"{tag} is immutable: GitHub takes no more files. Turn off immutable releases for the next one."
            )
        print(f"version:   {said.version}")
        print(
            f"Mac app:   {'signed by the Apple team ' + team if (team := said.assets['macos-arm64'].team_id) else 'not signed'}"
        )
        for a in said.assets.values():
            print(f"{a.sha256}  {a.name}")
        try:
            typed = input("Is this the release you made? Type its version to sign it: ")
        except EOFError:
            typed = ""
        if typed.strip() != said.version:
            raise Refused("not signed: that is not the version")
        signature = sign(raw, key)
        check_signature(raw, signature, keys_file)
        (folder / SIGNATURE).write_bytes(signature)
        gh("release", "upload", tag, str(folder / SIGNATURE), "--repo", repo)
    return f"{tag} is signed: {SIGNATURE} is uploaded"


# ---------------------------------------------------------------- main
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    n = sub.add_parser("new", help="make a key pair")
    n.add_argument("--id", default=datetime.now(timezone.utc).strftime("%Y-%m"), help="default: this month, YYYY-MM")
    n.add_argument("--folder", type=Path, default=Path.home() / ".skynet-release", help="default: %(default)s")
    m = sub.add_parser("manifest", help="write skynet-update.json for a folder with a release's files")
    m.add_argument("--tag", required=True)
    m.add_argument("--dist", type=Path, required=True)
    m.add_argument("--published", required=True, help="like 2026-12-20T10:00:00Z")
    m.add_argument("--team-id", help="the Apple team that signed the DMG; leave out if none did")
    s = sub.add_parser("sign", help="write FILE.sig")
    s.add_argument("file", type=Path)
    v = sub.add_parser("verify", help="check a signature as the app does")
    v.add_argument("file", type=Path)
    v.add_argument("--sig", type=Path, required=True)
    r = sub.add_parser("sign-release", help="check a published release, sign its manifest, upload the signature")
    r.add_argument("tag")
    for p in (s, r):
        p.add_argument("--key", type=Path, required=True, help="the .pem file that `new` made")
    for p in (n, v, r):
        p.add_argument("--keys", type=Path, default=update.KEYS_FILE, help="default: src/skynet/update_keys.json")
    args = ap.parse_args(argv)
    try:
        if args.cmd == "new":
            key = new(args.id, args.folder, args.keys)
            print(f"private key: {key}")
            print("  Copy it to an offline place now. Never send it to anybody, never put it on GitHub.")
            print(f"public key:  {base64.b64encode(public_key(key)).decode()} (added to {args.keys})")
        elif args.cmd == "manifest":
            (args.dist / MANIFEST).write_bytes(manifest(args.tag, args.published, args.dist, args.team_id))
            print(f"wrote {args.dist / MANIFEST}")
        elif args.cmd == "sign":
            out = args.file.with_name(args.file.name + ".sig")
            signature = sign(args.file.read_bytes(), args.key)
            with out.open("xb") as f:
                f.write(signature)
            print(f"wrote {out}")
        elif args.cmd == "verify":
            check_signature(args.file.read_bytes(), args.sig.read_bytes(), args.keys)
            print("the signature is right")
        else:
            print(sign_release(args.tag, args.key, args.keys))
    except (Refused, update.UpdateError, OSError) as why:
        print(f"error: {why}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
