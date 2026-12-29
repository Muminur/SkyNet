"""Hand SkyNet.app from the job that builds it to the job that signs it, as data.
Stdlib only.

    python3 scripts/ci/macos_app.py pack <SkyNet.app> <file.tar>
    python3 scripts/ci/macos_app.py unpack <file.tar> <new folder> --sha256 <hex>

The job that signs has the owner's certificate, and the job that builds ran
compilers and downloaded packages. So nothing in the archive is trusted: its
checksum must be the one the build job gave, and an entry that is not a plain
file, folder or link inside SkyNet.app stops the release before anything is
written. Nothing from it is ever started there.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import sys
import tarfile
import unicodedata
from pathlib import Path

APP = "SkyNet.app"


class Refused(Exception):
    """The archive is not what it should be; the text says why."""


def sha256(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def pack(app: Path, archive: Path) -> str:
    if app.name != APP or not app.is_dir():
        raise Refused(f"no {APP} at {app}")
    with tarfile.open(archive, "w", format=tarfile.PAX_FORMAT) as tar:
        tar.add(app, arcname=APP)
    return sha256(archive)


def same_file(name: str) -> str:
    """Names that macOS takes for one file: case and accents do not count."""
    return unicodedata.normalize("NFD", unicodedata.normalize("NFD", name).casefold())


def problem(entry: tarfile.TarInfo, seen: dict[str, tarfile.TarInfo]) -> str | None:
    """Why this entry may not be unpacked after the ones in `seen`."""
    parts = entry.name.split("/")
    if parts[0] != APP or "" in parts or "." in parts or ".." in parts or "\\" in entry.name:
        return "its path leads out of the app"
    if not entry.name.isprintable():
        return "its name has control characters"
    if not (entry.isreg() or entry.isdir() or entry.issym()):
        return "it is not a file, a folder or a symbolic link"
    if same_file(entry.name) in seen:
        return "it is there twice"
    for n in range(1, len(parts)):
        parent = seen.get(same_file("/".join(parts[:n])))
        if parent is None or not parent.isdir():
            return "it is not inside a folder of the archive"
    if entry.issym() and target(entry) is None:
        return "its link leads out of the app"
    return None


def target(link: tarfile.TarInfo) -> list[str] | None:
    """Where the link points, as a path in the archive. Only `..` at its start,
    so that the text says what the system will do; None for anything else."""
    parts, at = link.linkname.split("/"), link.name.split("/")[:-1]
    while parts and parts[0] == "..":
        parts, at = parts[1:], at[:-1]
        if not at:
            return None  # above the app
    if "\\" in link.linkname or not link.linkname.isprintable() or {"", ".", ".."} & set(parts):
        return None
    return at + parts


def through_a_link(link: tarfile.TarInfo, seen: dict[str, tarfile.TarInfo]) -> bool:
    """Whether another link lies on the way to its target: then the text does
    not say where it ends."""
    to = target(link) or []
    on_the_way = (seen.get(same_file("/".join(to[:n]))) for n in range(1, len(to)))
    return any(entry is not None and entry.issym() for entry in on_the_way)


def unpack(archive: Path, folder: Path, want: str) -> None:
    if len(want) != 64 or sha256(archive) != want:
        raise Refused(f"{archive.name} is not the file that the build job made")
    if folder.exists():
        raise Refused(f"{folder} is there already")
    with tarfile.open(archive, "r:") as tar:
        seen: dict[str, tarfile.TarInfo] = {}
        for entry in tar:
            if why := problem(entry, seen):
                raise Refused(f"{entry.name!r} in {archive.name}: {why}")
            seen[same_file(entry.name)] = entry
        for entry in seen.values():
            if entry.issym() and through_a_link(entry, seen):
                raise Refused(f"{entry.name!r} in {archive.name}: its link leads through another link")
        if same_file(APP) not in seen:
            raise Refused(f"{archive.name} has no {APP}")
        folder.mkdir(parents=True)
        # Python's own checks once more, and no owner, device or special mode bits.
        tar.extractall(folder, filter="data")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("pack")
    p.add_argument("app", type=Path)
    p.add_argument("archive", type=Path)
    u = sub.add_parser("unpack")
    u.add_argument("archive", type=Path)
    u.add_argument("folder", type=Path)
    u.add_argument("--sha256", required=True)
    args = ap.parse_args(argv)
    try:
        if args.cmd == "pack":
            digest = pack(args.app, args.archive)
            print(f"{digest}  {args.archive}")
            if out := os.environ.get("GITHUB_OUTPUT"):
                with open(out, "a", encoding="utf-8") as f:
                    f.write(f"sha256={digest}\n")
        else:
            unpack(args.archive, args.folder, args.sha256)
            print(f"unpacked {args.folder / APP}")
    except (Refused, tarfile.TarError) as why:
        print(f"::error::{why}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
