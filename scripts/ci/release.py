"""What release.yml decides and publishes. Stdlib and `gh` only.

    python3 scripts/ci/release.py plan             before any build: may this commit be released?
    python3 scripts/ci/release.py previous         the published setup that the upgrade test starts from
    python3 scripts/ci/release.py ready <dist>     before the attestation: can the release take these files?
    python3 scripts/ci/release.py publish <dist>   upload the checked files and make the release public

Settings come from the environment GitHub gives every step, plus PUBLISH
("true" for a release, anything else for a dry run), GH_TOKEN for `gh`, and for
ready and publish SUMS_SHA256 and MANIFEST_SHA256 from the gather job.

A published file is never replaced: people have checked its SHA-256. The files
go up one by one, so the release is a hidden draft until all of them are there.
A draft that this script made carries mark() in its text: a run that failed
half way can be run again, and it finishes the job instead of leaving it
hidden. It replaces the files of the failed run unless GitHub shows a sign that
somebody has them or put them there (check_leftovers).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import macos_signing
import release_files
import versions

ROOT = Path(__file__).resolve().parent.parent.parent
MARK = re.compile(r"<!-- Hidden by release\.yml until every file is up\.(?: Public without files since (\S+)\.)? -->")
# Who GitHub says uploaded a file, when it was this workflow with its own token.
UPLOADER = "github-actions[bot]"
CI = ".github/workflows/ci.yml"
SETUP = "SkyNet-Setup.exe"
# In a setup that packaging/windows/sign.ps1 signed for a dry run. (Not to be
# seen here for the files packed inside it: the Windows job checks those.)
TEST_SIGNER = b"SkyNet CI test certificate"
SIGNATURE = release_files.MANIFEST + ".sig"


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
    # Everything on main went through a pull request.
    main = commit_of(root, "refs/remotes/origin/main")
    on_main = git(root, "merge-base", "--is-ancestor", head, main)
    if on_main.returncode == 1:
        raise Refused(f"{tag} is {head}, which is not on main: merge it first")
    if on_main.returncode != 0:
        raise Refused(f"cannot tell whether {tag} is on main: {on_main.stderr.strip()}")
    # A pull request's checks try its commits merged with main, never alone.
    line = git(root, "rev-list", "--first-parent", main)
    if line.returncode != 0 or head not in line.stdout.split():
        raise Refused(f"{tag} is {head}, a commit of a merged branch, not of main itself: tag the merge commit")


def ci_jobs(text: str) -> list[str]:
    """The names of a workflow's jobs, as GitHub names their checks. A job line
    this cannot read stops the release: a job left out would not be required. A
    name it cannot read (a matrix) matches no check, so its job did not run."""
    _, _, jobs = text.partition("\njobs:\n")
    names: list[str] = []
    for line in jobs.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not line.startswith(" "):
            break  # the next key of the workflow
        if key := re.fullmatch(r"  ([\w-]+):[ ]*(?:#.*)?", line):
            names.append(key.group(1))  # GitHub shows it when the job has no name
        elif not names or not line.startswith("    "):
            raise Refused(f"cannot read the job {line.strip()!r} in {CI}")
        elif name := re.match(r"    name:[ ]+(.+?)(?:[ ]+#.*)?$", line):
            names[-1] = name.group(1).strip("\"'")
    return names


def check_ci(root: Path, repo: str, commit: str) -> None:
    """Every job of the commit's own ci.yml ran for it and succeeded. Being on
    main does not say so: its CI may have failed there, or still run."""
    jobs = ci_jobs((root / CI).read_text(encoding="utf-8"))
    if not jobs:
        raise Refused(f"no jobs found in {CI}")
    pages = json.loads(gh("api", "--paginate", "--slurp", f"repos/{repo}/commits/{commit}/check-runs?per_page=100"))
    runs = [r for page in pages for r in page["check_runs"] if (r.get("app") or {}).get("slug") == "github-actions"]
    bad = []
    for job in jobs:
        got = {r["conclusion"] or r["status"] for r in runs if r["name"] == job} or {"did not run"}
        if got != {"success"}:
            bad.append(f"{job}: {', '.join(sorted(got - {'success'}))}")
    if bad:
        why = f"the CI of {commit} is not green; nothing was published. Once it is, run this again."
        raise Refused("\n".join([why, *bad]))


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
    commit = commit_of(root, "HEAD")
    if publishing:
        check_ci(root, repo, commit)
        ready(repo, tag)
    return {"version": version, "commit": commit}


def releases(repo: str) -> list[dict]:
    """All of them. (Drafts are only listed for a token that can write.)"""
    pages = json.loads(gh("api", "--paginate", "--slurp", f"repos/{repo}/releases?per_page=100"))
    return [r for page in pages for r in page]


def number(version: str) -> tuple[int, ...]:
    return tuple(map(int, version.split(".")))


def previous(repo: str, version: str) -> dict[str, str]:
    """The newest public release before `version` with a Windows setup, for
    smoke-setup.ps1 to upgrade from, and the SHA-256 GitHub shows for it."""
    older = {}
    for r in releases(repo):
        setup = next((a for a in r["assets"] if a["name"] == SETUP), None)
        if setup is None or r["draft"] or r["prerelease"] or not versions.TAG.fullmatch(r["tag_name"]):
            continue
        if number(r["tag_name"][1:]) < number(version):
            older[r["tag_name"][1:]] = setup["digest"] or ""
    if not older:
        raise Refused(f"no release before {version} has a {SETUP} to test the upgrade with")
    newest = max(older, key=number)
    kind, _, sha256 = older[newest].partition(":")
    if kind != "sha256" or not sha256:
        raise Refused(f"GitHub shows no SHA-256 for the {SETUP} of v{newest}")
    return {"previous": newest, "previous_sha256": sha256}


# ---------------------------------------------------------------- the hidden draft
def mark(public_since: str | None = None) -> str:
    since = f" Public without files since {public_since}." if public_since else ""
    return f"<!-- Hidden by release.yml until every file is up.{since} -->"


def unmarked(body: str | None) -> str:
    """The text without any marker, wherever it is: a published release must
    never look like a draft of ours."""
    body = body or ""
    return MARK.sub("", body).lstrip("\r\n") if MARK.search(body) else body


def ours(release: dict) -> bool:
    """A draft that this script made or hid."""
    return release["draft"] and MARK.match(release["body"] or "") is not None


def check_leftovers(release: dict) -> None:
    """A draft of ours that already has files: may this run replace them? Not if
    GitHub shows a sign that somebody has them or put them there."""
    tag, left = release["tag_name"], release["assets"]
    advice = (
        "Nothing was changed. Look at the draft: publish it by hand as it is if its files are complete and right, "
        "or delete it if nobody can have its files and run this again."
    )
    if extra := sorted({a["name"] for a in left} - release_files.ALLOWED):
        raise Refused(f"the draft of {tag} has files that are not the release's: {', '.join(extra)}. {advice}")
    by = {a["name"]: (a.get("uploader") or {}).get("login") or "unknown" for a in left}
    if others := ", ".join(f"{name} (by {who})" for name, who in sorted(by.items()) if who != UPLOADER):
        raise Refused(f"the draft of {tag} has files that were not uploaded by {UPLOADER}: {others}. {advice}")
    if taken := sorted(a["name"] for a in left if a["download_count"]):
        raise Refused(f"the draft of {tag} was downloaded from: {', '.join(taken)}. {advice}")
    # Only if GitHub still shows that the draft was public: it may clear the date
    # when a release is hidden again, and then the downloads above are the only
    # sign. The date in the marker is fine: that release had no files yet.
    public = release.get("published_at")
    if public and public != MARK.match(release["body"]).group(1):
        raise Refused(f"the draft of {tag} was public since {public}, with files. {advice}")


# ---------------------------------------------------------------- publish
def owners_signature(asset: dict) -> bool:
    """The signature of the update manifest, which the owner makes and uploads
    after the release is public (scripts/update_key.py). This workflow has no
    key and never uploads one."""
    return asset["name"] == SIGNATURE and (asset.get("uploader") or {}).get("login") not in (None, UPLOADER)


def complete(release: dict, dist: Path) -> bool:
    """Public with exactly the files in dist, and perhaps the owner's signature:
    an earlier run did it all, even if it never got GitHub's last answer."""
    assets = [a for a in release["assets"] if not owners_signature(a)]
    up = sorted((a["name"], a["digest"]) for a in assets if a["digest"])
    mine = sorted((f.name, f"sha256:{release_files.sha256(f)}") for f in dist.iterdir())
    return not release["draft"] and len(up) == len(assets) and up == mine


def check_team(dist: Path) -> None:
    """The Mac app is signed by the team in packaging/macos/team-id, or that
    file names none: no release goes back to unsigned without anybody saying so."""
    want = macos_signing.expected_team(ROOT)
    said = release_files.update_key.update.parse_manifest((dist / release_files.MANIFEST).read_bytes())
    if (got := said.assets["macos-arm64"].team_id or "") != want:
        raise Refused(
            f"the macOS app is signed by {got or 'nobody'}, and {macos_signing.TEAM_FILE} says {want or 'nobody'}"
        )


def ready(repo: str, tag: str, dist: Path | None = None) -> dict | None:
    """The tag's release if there is one, or Refused when it can neither take
    the files in dist nor has them already. `plan` has no files yet."""
    if dist and TEST_SIGNER in (dist / SETUP).read_bytes():
        raise Refused(f"{SETUP} is signed with the certificate of a dry run: it may never be published")
    if dist:
        check_team(dist)
    found = [r for r in releases(repo) if r["tag_name"] == tag]
    if len(found) > 1:
        raise Refused(f"{tag} has {len(found)} releases or drafts: delete the wrong ones by hand first")
    if not found:
        return None
    release = found[0]
    names = ", ".join(a["name"] for a in release["assets"])
    if dist and complete(release, dist):
        return release
    if names and not ours(release):
        raise Refused(
            f"{tag} already has files: {names}. Release a new version, or delete them first if nobody can have them."
        )
    if names:
        check_leftovers(release)
    return release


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
    release = ready(repo, tag, dist)
    if release and complete(release, dist):
        return True
    tag_exists(repo, tag)
    if release is None:
        new = {"tag_name": tag, "name": f"SkyNet {tag}", "body": f"{mark()}\n{unmarked(notes)}", "draft": True}
        release = json.loads(gh("api", "-X", "POST", f"repos/{repo}/releases", "--input", "-", stdin=json.dumps(new)))
    elif not release["draft"]:
        body = f"{mark(release['published_at'])}\n{unmarked(release['body'])}"
        release = edit(repo, release, draft=True, body=body)
    elif ours(release):
        for asset in release["assets"]:  # left by a run that failed, see check_leftovers
            gh("api", "-X", "DELETE", f"repos/{repo}/releases/assets/{asset['id']}")

    files = sorted(dist.iterdir())
    gh("release", "upload", tag, *map(str, files), "--repo", repo)
    release = json.loads(gh("api", f"repos/{repo}/releases/{release['id']}"))
    up = {a["name"]: a for a in release["assets"]}
    if set(up) != {f.name for f in files}:
        raise Refused(f"{tag} has {', '.join(sorted(up)) or 'no files'} after the upload; it stays hidden")
    for f in files:
        if up[f.name].get("digest") != f"sha256:{release_files.sha256(f)}":
            raise Refused(f"{f.name} on GitHub is not shown to be the file that was uploaded; {tag} stays hidden")

    if not ours(release):
        return False
    tag_exists(repo, tag)
    # "legacy": GitHub picks the latest release by date and version, so an older
    # version does not become the one that the download links lead to.
    release = edit(repo, release, draft=False, body=unmarked(release["body"]), make_latest="legacy")
    if release["draft"]:
        raise Refused(f"{tag} is still a draft after publishing it")
    return True


# ---------------------------------------------------------------- main
def write_outputs(out: dict[str, str]) -> None:
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
        f.writelines(f"{k}={v}\n" for k, v in out.items())


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("plan")
    sub.add_parser("previous")
    for name in ("ready", "publish"):
        sub.add_parser(name).add_argument("dist", type=Path)
    args = ap.parse_args(argv)
    ref, tag, repo = (os.environ[k] for k in ("GITHUB_REF", "GITHUB_REF_NAME", "GITHUB_REPOSITORY"))
    try:
        if args.cmd in ("ready", "publish"):
            # Also right before publishing: the attestation's own code ran since the first look.
            told = {release_files.SUMS: "SUMS_SHA256", release_files.MANIFEST: "MANIFEST_SHA256"}
            if bad := [
                p for f, env in told.items() for p in release_files.pinned(args.dist, f, os.environ.get(env, ""))
            ]:
                raise Refused("\n".join(bad))
        if args.cmd == "plan":
            publishing = os.environ.get("PUBLISH") == "true"
            out = plan(ROOT, ref, tag, repo, publishing)
            what = f"release {tag}" if publishing else f"dry run of {ref}, nothing will be published"
            print(f"{what}: version {out['version']}, commit {out['commit']}")
            write_outputs(out)
        elif args.cmd == "previous":
            out = previous(repo, versions.found(ROOT)[versions.PLACES[0][0]] or "")
            print(f"the upgrade test starts from {out['previous']} (SHA-256 {out['previous_sha256']})")
            write_outputs(out)
        elif args.cmd == "ready":
            ready(repo, tag, args.dist)
            print(f"{tag} can take the files, or has them already")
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
