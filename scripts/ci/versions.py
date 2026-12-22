"""Every place that carries SkyNet's version says the same one. Stdlib only.

    python3 scripts/ci/versions.py                 check, and list the places
    python3 scripts/ci/versions.py --tag vX.Y.Z    also: it is this tag's version
    python3 scripts/ci/versions.py --print         check, and print only the version

The Windows setup, the macOS app and the Linux AppImage each read their
version from other files, so one forgotten file would put another version in
one download. release.yml runs this with --tag before it builds anything. A
version bump changes every file in PLACES and clients/Cargo.lock.
"""

from __future__ import annotations

import argparse
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
LOCK = "clients/Cargo.lock"
TAG = re.compile(r"v\d+\.\d+\.\d+")

# file, what reads it, and a pattern whose one group is the version
PLACES = (
    (
        "clients/Cargo.toml",
        "the Windows app and the Linux client",
        r'^\[workspace\.package\]\nversion = "([^"\n]+)"$',
    ),
    ("pyproject.toml", "the Python brain's package", r'^\[project\]\n(?:(?!\[).*\n)*?version = "([^"\n]+)"$'),
    ("src/skynet/__init__.py", "the Python brain's --version", r'^__version__ = "([^"\n]+)"$'),
    (
        "app/Resources/SkyNet-Info.plist",
        "SkyNet.app",
        r"<key>CFBundleShortVersionString</key>\s*<string>([^<\n]+)</string>",
    ),
    (
        "app/Sources/SkyNetCore/Protocol.swift",
        "the macOS client's code",
        r'^    public static let version = "([^"\n]+)"$',
    ),
)


def found(root: Path = ROOT) -> dict[str, str | None]:
    """Place -> its version, or None when there is not exactly one."""
    out: dict[str, str | None] = {}
    for rel, _, pattern in PLACES:
        hits = re.findall(pattern, (root / rel).read_text(encoding="utf-8"), re.M)
        out[rel] = hits[0] if len(hits) == 1 else None
    # Each crate as cargo resolved it: `cargo --locked` builds exactly these,
    # so a crate that stops using the workspace's version shows up here.
    lock = tomllib.loads((root / LOCK).read_text(encoding="utf-8"))
    for package in lock["package"]:
        if "source" not in package:  # ours, not from crates.io
            out[f"{LOCK} ({package['name']})"] = package["version"]
    return out


def problems(versions: dict[str, str | None], tag: str | None = None) -> list[str]:
    out = [f"{place}: no single version found" for place, v in versions.items() if v is None]
    if tag is not None:
        if not TAG.fullmatch(tag):
            return [*out, f"{tag!r} is not a tag like v1.2.3"]
        want, said = tag[1:], f"the tag is {tag}"
    else:
        first, want = next(((place, v) for place, v in versions.items() if v), ("", ""))
        said = f"{first} says {want}"
    return out + [f"{place} says {v}, {said}" for place, v in versions.items() if v is not None and v != want]


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--tag", help="the release's tag, such as v1.2.3")
    ap.add_argument("--print", action="store_true", dest="only", help="print only the version")
    args = ap.parse_args(argv)
    versions = found()
    bad = problems(versions, args.tag)
    for line in bad:
        print(f"::error::{line}", file=sys.stderr)
    if args.only:
        if not bad:
            print(versions[PLACES[0][0]])
        return 1 if bad else 0
    readers = {rel: f" ({reader})" for rel, reader, _ in PLACES}
    for place, version in versions.items():
        print(f"{version}  {place}{readers.get(place, '')}")
    print("versions: " + ("ok" if not bad else f"{len(bad)} problem(s)"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
