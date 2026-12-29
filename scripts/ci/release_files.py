"""Collect and check the files of a release before anything is attested or
uploaded. Stdlib only.

    python3 scripts/ci/release_files.py gather <parts-dir> <dist-dir> --tag vX.Y.Z --published <time>
    python3 scripts/ci/release_files.py check <dist-dir> --sums-sha256 <hex> --manifest-sha256 <hex>

A release carries exactly the files below: the Windows setup, the macOS DMG,
the Linux AppImage, one checksum file for the three, and skynet-update.json,
the manifest that the built-in updates read. The manifest is not signed here:
the owner signs it on their own PC afterwards (scripts/update_key.py).

gather: each build left its file and its own SHA256SUMS.txt in
<parts-dir>/<build>. Check each against its checksum, copy the three into the
new folder <dist-dir>, and write the one SHA256SUMS.txt and the manifest.

check: fails when the folder misses one of these files, holds any other file or
a subfolder, SHA256SUMS.txt does not list exactly the three with their
SHA-256, or the manifest does not say the same as the files. So nothing else (README images, logs, build leftovers) can reach a
release, and neither can a release with a platform missing. The two checksums
come from the job that ran gather, not from the folder: the folder travels as an
artifact, which any job of the run could replace, with checksums that fit.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import sys
from collections.abc import Collection
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import update_key

# The build (its artifact in release.yml) and the file it makes. docs/install.sh
# downloads these names.
BUILDS = {
    "setup": "SkyNet-Setup.exe",
    "macos": "SkyNet-macOS.dmg",
    "linux": "SkyNet-linux-x86_64.AppImage",
}
INSTALLERS = tuple(BUILDS.values())
SUMS = update_key.SUMS
MANIFEST = update_key.MANIFEST
ALLOWED = frozenset((*INSTALLERS, SUMS, MANIFEST))


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def problems(dist: Path) -> list[str]:
    """What is wrong with the files of a release."""
    out = unlisted(dist, INSTALLERS, (SUMS, MANIFEST))
    if out:
        return out
    raw = (dist / MANIFEST).read_bytes()
    try:
        said = update_key.update.parse_manifest(raw)
        same = raw == update_key.manifest(said.tag, said.published, dist, said.assets["macos-arm64"].team_id)
    except (update_key.Refused, update_key.update.UpdateError) as why:
        return [f"{MANIFEST}: {why}"]
    return [] if same else [f"{MANIFEST} does not say the same as the files"]


def unlisted(dist: Path, installers: Collection[str], others: Collection[str] = (SUMS,)) -> list[str]:
    """Files too many or too few, and every file that SHA256SUMS.txt has wrong."""
    if not dist.is_dir():
        return [f"{dist} is not a folder"]
    found = sorted(dist.iterdir())
    allowed = {*installers, *others}
    out = [f"not a release file: {p.name}" for p in found if p.name not in allowed or not p.is_file()]
    names = {p.name for p in found if p.is_file()}
    out += [f"{name} is missing" for name in (*installers, *others) if name not in names]
    if SUMS not in names:
        return out
    listed = update_key.read_sums(dist / SUMS)
    for name in sorted((names - {*others}) | set(listed)):
        if name not in listed:
            out.append(f"{SUMS} does not list {name}")
        elif name not in names:
            out.append(f"{SUMS} lists {name}, which is not in the release")
        elif listed[name] != sha256(dist / name):
            out.append(f"{SUMS} has the wrong SHA-256 for {name}")
    return out


def pinned(dist: Path, name: str, want: str) -> list[str]:
    """`name` is the file that the gather job made, by the checksum it told."""
    if not re.fullmatch(r"[0-9a-f]{64}", want):
        return [f"the gather job did not say which {name} it made"]
    if not (dist / name).is_file() or sha256(dist / name) != want:
        return [f"{name} is not the one that the gather job made"]
    return []


def tell(dist: Path) -> None:
    """For the release job: every other file is listed in SHA256SUMS.txt."""
    if out := os.environ.get("GITHUB_OUTPUT"):
        with open(out, "a", encoding="utf-8") as f:
            f.write(f"sums_sha256={sha256(dist / SUMS)}\nmanifest_sha256={sha256(dist / MANIFEST)}\n")


def gather(parts: Path, dist: Path, tag: str, published: str, team_id: str | None = None) -> list[str]:
    out = [f"{build}: {p}" for build, name in BUILDS.items() for p in unlisted(parts / build, (name,))]
    if out:
        return out
    dist.mkdir(parents=True)  # a new folder: nothing left over from before
    for build, name in BUILDS.items():
        shutil.copyfile(parts / build / name, dist / name)
    lines = [f"{sha256(dist / name)}  {name}\n" for name in INSTALLERS]
    (dist / SUMS).write_text("".join(lines), encoding="utf-8", newline="\n")
    (dist / MANIFEST).write_bytes(update_key.manifest(tag, published, dist, team_id))
    return problems(dist)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Collect and check the files of a release")
    sub = ap.add_subparsers(dest="cmd", required=True)
    g = sub.add_parser("gather")
    g.add_argument("parts", type=Path)
    g.add_argument("dist", type=Path)
    g.add_argument("--tag", required=True)
    g.add_argument("--published", required=True, help="the time of the tag's commit, like 2026-12-20T10:00:00Z")
    g.add_argument("--team-id", help="the Apple team that signed the DMG; empty if none did")
    c = sub.add_parser("check")
    c.add_argument("dist", type=Path)
    c.add_argument("--sums-sha256", required=True, help="of SHA256SUMS.txt, from the job that ran gather")
    c.add_argument("--manifest-sha256", required=True, help="of the manifest, from the job that ran gather")
    args = ap.parse_args(argv)
    if args.cmd == "gather":
        found = gather(args.parts, args.dist, args.tag, args.published, args.team_id)
    else:
        found = pinned(args.dist, SUMS, args.sums_sha256) + pinned(args.dist, MANIFEST, args.manifest_sha256)
        found = found or problems(args.dist)
    for p in found:
        print(f"::error::{p}")
    if found:
        print(f"release files: exactly {', '.join(sorted(ALLOWED))} may be released", file=sys.stderr)
        return 1
    if args.cmd == "gather":
        tell(args.dist)
    for name in INSTALLERS:
        print(f"{(args.dist / name).stat().st_size:>12} bytes  {name}")
    print("release files: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
