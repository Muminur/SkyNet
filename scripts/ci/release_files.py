"""Collect and check the files of a release before anything is attested or
uploaded. Stdlib only.

    python3 scripts/ci/release_files.py gather <parts-dir> <dist-dir>
    python3 scripts/ci/release_files.py check <dist-dir>

A release carries exactly the files below: the Windows setup, the macOS DMG,
the Linux AppImage, and one checksum file for the three.

gather: each build left its file and its own SHA256SUMS.txt in
<parts-dir>/<build>. Check each against its checksum, copy the three into the
new folder <dist-dir>, and write the one SHA256SUMS.txt.

check: fails when the folder misses one of the three, holds any other file or
a subfolder, or SHA256SUMS.txt does not list exactly the three with their
SHA-256. So nothing else (README images, logs, build leftovers) can reach a
release, and neither can a release with a platform missing.
"""

from __future__ import annotations

import argparse
import hashlib
import shutil
import sys
from collections.abc import Collection
from pathlib import Path

# The build (its artifact in release.yml) and the file it makes. docs/install.sh
# downloads these names.
BUILDS = {
    "setup": "SkyNet-Setup.exe",
    "macos": "SkyNet-macOS.dmg",
    "linux": "SkyNet-linux-x86_64.AppImage",
}
INSTALLERS = tuple(BUILDS.values())
SUMS = "SHA256SUMS.txt"
ALLOWED = frozenset((*INSTALLERS, SUMS))


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def problems(dist: Path, installers: Collection[str] = INSTALLERS) -> list[str]:
    if not dist.is_dir():
        return [f"{dist} is not a folder"]
    found = sorted(dist.iterdir())
    allowed = {*installers, SUMS}
    out = [f"not a release file: {p.name}" for p in found if p.name not in allowed or not p.is_file()]
    names = {p.name for p in found if p.is_file()}
    out += [f"{name} is missing" for name in (*installers, SUMS) if name not in names]
    if SUMS not in names:
        return out
    listed: dict[str, str] = {}
    for line in (dist / SUMS).read_text(encoding="utf-8").splitlines():
        digest, _, name = line.strip().partition(" ")
        listed[name.strip().lstrip("*")] = digest
    for name in sorted((names - {SUMS}) | set(listed)):
        if name not in listed:
            out.append(f"{SUMS} does not list {name}")
        elif name not in names:
            out.append(f"{SUMS} lists {name}, which is not in the release")
        elif listed[name] != sha256(dist / name):
            out.append(f"{SUMS} has the wrong SHA-256 for {name}")
    return out


def gather(parts: Path, dist: Path) -> list[str]:
    out = [f"{build}: {p}" for build, name in BUILDS.items() for p in problems(parts / build, (name,))]
    if out:
        return out
    dist.mkdir(parents=True)  # a new folder: nothing left over from before
    for build, name in BUILDS.items():
        shutil.copyfile(parts / build / name, dist / name)
    lines = [f"{sha256(dist / name)}  {name}\n" for name in INSTALLERS]
    (dist / SUMS).write_text("".join(lines), encoding="utf-8", newline="\n")
    return problems(dist)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Collect and check the files of a release")
    sub = ap.add_subparsers(dest="cmd", required=True)
    g = sub.add_parser("gather")
    g.add_argument("parts", type=Path)
    g.add_argument("dist", type=Path)
    c = sub.add_parser("check")
    c.add_argument("dist", type=Path)
    args = ap.parse_args(argv)
    found = gather(args.parts, args.dist) if args.cmd == "gather" else problems(args.dist)
    for p in found:
        print(f"::error::{p}")
    if found:
        print(f"release files: exactly {', '.join(sorted(ALLOWED))} may be released", file=sys.stderr)
        return 1
    for name in INSTALLERS:
        print(f"{(args.dist / name).stat().st_size:>12} bytes  {name}")
    print("release files: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
