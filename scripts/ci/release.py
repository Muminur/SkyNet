"""What release.yml decides and publishes. Stdlib and `gh` only.

    python3 scripts/ci/release.py plan             before any build: may this commit be released?
    python3 scripts/ci/release.py ready            before the attestation: can the release take files?
    python3 scripts/ci/release.py publish <dist>   upload the checked files and make the release public

Settings come from the environment GitHub gives every step, plus PUBLISH
("true" for a release, anything else for a dry run), and GH_TOKEN for `gh`.

A published file is never replaced: people have checked its SHA-256. The files
go up one by one, so the release is a hidden draft until all of them are there.
A draft that this script made carries MARK in its text: a run that failed half
way can be run again, and it finishes the job instead of leaving it hidden.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_files
import versions

ROOT = Path(__file__).resolve().parent.parent.parent
MARK = "<!-- Hidden by release.yml until every file is up. -->"


class Refused(Exception):
    """The release must not go on; the text says why."""


def gh(*args: str, stdin: str | None = None) -> str:
    """Any failure stops the run: an API error is never read as "no release"."""
    done = subprocess.run(["gh", *args], input=stdin, capture_output=True, text=True, encoding="utf-8")
    if done.returncode != 0:
        raise Refused(f"gh {' '.join(args[:2])} failed: {done.stderr.strip()}")
    return done.stdout


# ---------------------------------------------------------------- plan
def git(root: Path, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-C", str(root), *args], capture_output=True, text=True, encoding="utf-8")


def commit_of(root: Path, name: str) -> str:
    done = git(root, "rev-parse", "--verify", "--end-of-options", f"{name}^{{commit}}")
    if done.returncode != 0:
        raise Refused(f"no commit for {name}: {done.stderr.strip()}")
    return done.stdout.strip()


def check_tag(root: Path, ref: str, tag: str) -> None:
    """The run is for the tag itself, and the tag is on main."""
    # The attestation names the commit and the ref of the run, so a run
    # started from a branch would vouch for a commit that was not built.
    if ref != f"refs/tags/{tag}":
        raise Refused(f"a release runs from its tag, not from {ref}: choose the tag under 'Use workflow from'")
    head = commit_of(root, "HEAD")
    if commit_of(root, ref) != head:
        raise Refused(f"{tag} no longer names {head}, the commit of this run")
    # Everything on main went through a pull request and its checks.
    main = commit_of(root, "refs/remotes/origin/main")
    on_main = git(root, "merge-base", "--is-ancestor", head, main)
    if on_main.returncode == 1:
        raise Refused(f"{tag} is {head}, which is not on main: merge it first")
    if on_main.returncode != 0:
        raise Refused(f"cannot tell whether {tag} is on main: {on_main.stderr.strip()}")


def plan(root: Path, ref: str, tag: str, repo: str, publishing: bool) -> dict[str, str]:
    """The version and the commit that every build takes."""
    if publishing:
        check_tag(root, ref, tag)
    found = versions.found(root)
    if bad := versions.problems(found, tag if publishing else None):
        raise Refused("\n".join(bad))
    version = found[versions.PLACES[0][0]] or ""
    notes = f"docs/release-notes/v{version}.md"
    if not (root / notes).is_file():
        raise Refused(f"no {notes}")
    if publishing:
        ready(repo, tag)
    return {"version": version, "commit": commit_of(root, "HEAD")}


# ---------------------------------------------------------------- publish
def ready(repo: str, tag: str) -> dict | None:
    """The tag's release if there is one, or Refused when it cannot take files.
    (Drafts are only listed for a token that can write.)"""
    pages = json.loads(gh("api", "--paginate", "--slurp", f"repos/{repo}/releases?per_page=100"))
    found = [r for page in pages for r in page if r["tag_name"] == tag]
    if len(found) > 1:
        raise Refused(f"{tag} has {len(found)} releases or drafts: delete the wrong ones by hand first")
    if not found:
        return None
    release = found[0]
    names = ", ".join(a["name"] for a in release["assets"])
    if names and not ours(release):
        raise Refused(
            f"{tag} already has files: {names}. Release a new version, or delete them first if nobody can have them."
        )
    return release


def ours(release: dict) -> bool:
    """Hidden by this script, so its files were never public."""
    return release["draft"] and (release["body"] or "").startswith(MARK)


def edit(repo: str, release: dict, **change: object) -> dict:
    # Without tag_name the API takes the tag off the release.
    change["tag_name"] = release["tag_name"]
    path = f"repos/{repo}/releases/{release['id']}"
    return json.loads(gh("api", "-X", "PATCH", path, "--input", "-", stdin=json.dumps(change)))


def tag_exists(repo: str, tag: str) -> None:
    """Publishing a release whose tag is gone would make a new tag on main."""
    gh("api", f"repos/{repo}/git/ref/tags/{tag}")


def publish(repo: str, tag: str, dist: Path, notes: str) -> bool:
    """Whether the release is public at the end. False only for a draft that a
    maintainer made: that one is theirs to publish."""
    if bad := release_files.problems(dist):
        raise Refused("\n".join(bad))
    release = ready(repo, tag)
    tag_exists(repo, tag)
    if release is None:
        new = {"tag_name": tag, "name": f"SkyNet {tag}", "body": f"{MARK}\n{notes}", "draft": True}
        release = json.loads(gh("api", "-X", "POST", f"repos/{repo}/releases", "--input", "-", stdin=json.dumps(new)))
    elif not release["draft"]:
        release = edit(repo, release, draft=True, body=f"{MARK}\n{release['body'] or ''}")
    elif ours(release):
        for asset in release["assets"]:  # left by a run that failed; never public
            gh("api", "-X", "DELETE", f"repos/{repo}/releases/assets/{asset['id']}")

    files = sorted(dist.iterdir())
    gh("release", "upload", tag, *map(str, files), "--repo", repo)
    release = json.loads(gh("api", f"repos/{repo}/releases/{release['id']}"))
    up = {a["name"]: a for a in release["assets"]}
    if set(up) != {f.name for f in files}:
        raise Refused(f"{tag} has {', '.join(sorted(up)) or 'no files'} after the upload; it stays hidden")
    for f in files:
        digest = up[f.name].get("digest")
        if up[f.name]["size"] != f.stat().st_size or digest not in (None, f"sha256:{release_files.sha256(f)}"):
            raise Refused(f"{f.name} on GitHub is not the file that was uploaded; {tag} stays hidden")

    if not ours(release):
        return False
    tag_exists(repo, tag)
    release = edit(repo, release, draft=False, body=release["body"].removeprefix(MARK).lstrip("\r\n"))
    if release["draft"]:
        raise Refused(f"{tag} is still a draft after publishing it")
    return True


# ---------------------------------------------------------------- main
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("plan")
    sub.add_parser("ready")
    sub.add_parser("publish").add_argument("dist", type=Path)
    args = ap.parse_args(argv)
    ref, tag, repo = (os.environ[k] for k in ("GITHUB_REF", "GITHUB_REF_NAME", "GITHUB_REPOSITORY"))
    try:
        if args.cmd == "plan":
            publishing = os.environ.get("PUBLISH") == "true"
            out = plan(ROOT, ref, tag, repo, publishing)
            what = f"release {tag}" if publishing else f"dry run of {ref}, nothing will be published"
            print(f"{what}: version {out['version']}, commit {out['commit']}")
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
                f.writelines(f"{k}={v}\n" for k, v in out.items())
        elif args.cmd == "ready":
            ready(repo, tag)
            print(f"{tag} can take the files")
        else:
            notes = (ROOT / "docs" / "release-notes" / f"{tag}.md").read_text(encoding="utf-8")
            if publish(repo, tag, args.dist, notes):
                print(f"{tag} is public with every file")
            else:
                print(f"::warning::{tag} has every file but is still a draft, publish it by hand")
    except Refused as why:
        for line in str(why).splitlines():
            print(f"::error::{line}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
