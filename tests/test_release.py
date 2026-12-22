"""scripts/ci/release.py: which run may release, and that a release ends public
with every file or fails, also when it is run again after a failure."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
if sys.version_info < (3, 11):
    pytest.skip("versions.py needs tomllib", allow_module_level=True)
spec = importlib.util.spec_from_file_location("ci_release", ROOT / "scripts" / "ci" / "release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)
files = release.release_files

REPO, TAG, NOTES = "o/r", "v1.2.3", "What is new.\n"


# ---------------------------------------------------------------- which run may release
def git(repo: Path, *args: str) -> str:
    who = ("-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false")
    return subprocess.run(["git", "-C", str(repo), *who, *args], check=True, capture_output=True, text=True).stdout


@pytest.fixture
def repo(tmp_path, monkeypatch):
    """main has two commits and the tag names the first: main moved on."""
    root = tmp_path / "repo"
    notes = root / "docs" / "release-notes" / f"{TAG}.md"
    notes.parent.mkdir(parents=True)
    notes.write_text(NOTES)
    git(root, "init", "-q", "-b", "main")
    git(root, "config", "core.hooksPath", "none")
    git(root, "add", ".")
    git(root, "commit", "-qm", "one")
    git(root, "tag", "-a", TAG, "-m", TAG)
    git(root, "commit", "-qm", "two", "--allow-empty")
    git(root, "update-ref", "refs/remotes/origin/main", "main")
    git(root, "checkout", "-q", "--detach", TAG)
    monkeypatch.setattr(release.versions, "found", lambda root: {"clients/Cargo.toml": "1.2.3"})
    monkeypatch.setattr(release, "gh", FakeGitHub())
    return root


def plan(root: Path, ref: str = f"refs/tags/{TAG}", tag: str = TAG, publishing: bool = True) -> dict[str, str]:
    return release.plan(root, ref, tag, REPO, publishing)


def test_a_tag_on_main_may_be_released(repo):
    tagged = git(repo, "rev-parse", f"{TAG}^{{commit}}").strip()
    assert plan(repo) == {"version": "1.2.3", "commit": tagged}


@pytest.mark.parametrize("ref", ["refs/heads/main", f"refs/heads/{TAG}", "refs/tags/v9.9.9", "refs/pull/1/merge"])
def test_a_release_runs_from_its_own_tag(repo, ref):
    """From a branch, the attestation would name the branch and its commit."""
    with pytest.raises(release.Refused, match="a release runs from its tag"):
        plan(repo, ref=ref)


def test_a_tag_that_moved_is_refused(repo):
    git(repo, "tag", "-f", TAG, "main")
    with pytest.raises(release.Refused, match="no longer names"):
        plan(repo)


def test_a_tag_that_is_not_on_main_is_refused(repo):
    git(repo, "commit", "-qm", "never reviewed", "--allow-empty")
    git(repo, "tag", "-f", TAG)
    with pytest.raises(release.Refused, match="not on main"):
        plan(repo)


def test_without_main_nothing_is_released(repo):
    """A shallow checkout must not read as "on main"."""
    git(repo, "update-ref", "-d", "refs/remotes/origin/main")
    with pytest.raises(release.Refused, match="no commit for refs/remotes/origin/main"):
        plan(repo)


def test_a_dry_run_takes_a_branch_and_asks_github_nothing(repo, monkeypatch):
    git(repo, "commit", "-qm", "work", "--allow-empty")
    monkeypatch.setattr(release, "gh", None)
    assert plan(repo, "refs/heads/work", "work", False)["commit"] == git(repo, "rev-parse", "HEAD").strip()


def test_the_version_and_the_notes_must_fit(repo, monkeypatch):
    monkeypatch.setattr(release.versions, "found", lambda root: {"clients/Cargo.toml": "1.2.4"})
    with pytest.raises(release.Refused, match="says 1.2.4, the tag is v1.2.3"):
        plan(repo)
    with pytest.raises(release.Refused, match="no docs/release-notes/v1.2.4.md"):
        plan(repo, publishing=False)


def test_a_published_tag_stops_before_the_builds(repo):
    release.gh.add(files=["SkyNet-Setup.exe"])
    with pytest.raises(release.Refused, match="already has files: SkyNet-Setup.exe"):
        plan(repo)


# ---------------------------------------------------------------- publishing
class FakeGitHub:
    """Keeps releases as GitHub does, across runs. `fail_after`: the upload
    stops after that many files, once."""

    def __init__(self) -> None:
        self.releases: list[dict] = []
        self.tags = {TAG}
        self.fail_after: int | None = None
        self.seen_public: list[list[str]] = []
        self.damage = False

    def add(self, *, draft: bool = False, body: str | None = "Mine.", files: list[str] = ()) -> dict:
        new = {"id": len(self.releases) + 1, "tag_name": TAG, "draft": draft, "body": body, "assets": []}
        new["assets"] = [{"id": 100 + i, "name": n, "size": 1, "digest": None} for i, n in enumerate(files)]
        self.releases.append(new)
        return new

    def look(self) -> None:
        self.seen_public += [[a["name"] for a in r["assets"]] for r in self.releases if not r["draft"]]

    def __call__(self, *args: str, stdin: str | None = None) -> str:
        out = self.answer(list(args), json.loads(stdin) if stdin else None)
        self.look()
        return json.dumps(out)

    def answer(self, args: list[str], data: dict | None):
        path = next((a for a in args if a.startswith("repos/")), "").removeprefix(f"repos/{REPO}/")
        method = args[args.index("-X") + 1] if "-X" in args else "GET"
        if args[:2] == ["release", "upload"]:
            return self.upload(args[3 : args.index("--repo")])
        if path.startswith("git/ref/tags/"):
            if path.removeprefix("git/ref/tags/") not in self.tags:
                raise release.Refused("gh api failed: HTTP 404")
            return {}
        if path.startswith("releases?"):
            assert "--paginate" in args and "--slurp" in args
            return [[{"tag_name": "v0.0.1", "draft": False, "body": "", "assets": []}], self.releases]
        if method == "POST":
            self.releases.append({"id": 9, "assets": [], **data})
            return self.releases[-1]
        if path.startswith("releases/assets/"):
            assert method == "DELETE"
            for r in self.releases:
                assert r["draft"], "a public file was deleted"
                r["assets"] = [a for a in r["assets"] if str(a["id"]) != path.rsplit("/", 1)[1]]
            return None
        found = next(r for r in self.releases if path == f"releases/{r['id']}")
        if method == "PATCH":
            assert data["tag_name"] == TAG, "without it the API drops the tag"
            found.update(data)
        return found

    def upload(self, paths: list[str]) -> None:
        (target,) = self.releases
        for i, path in enumerate(map(Path, paths)):
            if self.fail_after == i:
                self.fail_after = None
                raise release.Refused("gh release upload failed: HTTP 500")
            assert path.name not in {a["name"] for a in target["assets"]}, "a file was replaced"
            digest = "sha256:" + ("0" * 64 if self.damage else files.sha256(path))
            asset = {"id": 200 + i, "name": path.name, "size": path.stat().st_size, "digest": digest}
            target["assets"].append(asset)
            self.look()


@pytest.fixture
def hub(monkeypatch):
    fake = FakeGitHub()
    monkeypatch.setattr(release, "gh", fake)
    return fake


@pytest.fixture
def dist(tmp_path):
    folder = tmp_path / "dist"
    folder.mkdir()
    for name in files.INSTALLERS:
        (folder / name).write_bytes(name.encode())
    sums = "".join(f"{files.sha256(folder / n)}  {n}\n" for n in files.INSTALLERS)
    (folder / files.SUMS).write_text(sums, newline="\n")
    return folder


@pytest.fixture
def run(monkeypatch, dist, tmp_path):
    """The command as release.yml runs it, for TAG."""
    root = tmp_path / "root"
    (root / "docs" / "release-notes").mkdir(parents=True)
    (root / "docs" / "release-notes" / f"{TAG}.md").write_text(NOTES)
    monkeypatch.setattr(release, "ROOT", root)
    monkeypatch.setenv("GITHUB_REF", f"refs/tags/{TAG}")
    monkeypatch.setenv("GITHUB_REF_NAME", TAG)
    monkeypatch.setenv("GITHUB_REPOSITORY", REPO)
    return lambda: release.main(["publish", str(dist)])


def assert_public(hub: FakeGitHub, body: str) -> None:
    (got,) = hub.releases
    assert not got["draft"] and got["body"] == body
    assert {a["name"] for a in got["assets"]} == files.ALLOWED
    # Nobody ever saw a public release with only some of the files.
    assert all(len(seen) in (0, len(files.ALLOWED)) for seen in hub.seen_public)


def test_a_new_release_is_public_only_when_complete(hub, run):
    assert run() == 0
    assert_public(hub, NOTES)
    assert [] not in hub.seen_public


def test_a_public_release_without_files_gets_them(hub, run):
    hub.add(body="Mine.")
    assert run() == 0
    assert_public(hub, "Mine.")


@pytest.mark.parametrize("fail_after", [0, 1, 3])
@pytest.mark.parametrize("made", ["by a maintainer", "by a maintainer, without text", "by this workflow"])
def test_running_again_after_a_failed_upload_ends_public(hub, run, made, fail_after):
    """It once ended green with the release still hidden."""
    if made != "by this workflow":
        hub.add(body=None if "without" in made else "Mine.")
    hub.fail_after = fail_after
    assert run() == 1
    assert hub.releases[0]["draft"], "half an upload must stay hidden"
    assert run() == 0
    assert_public(hub, {"by a maintainer": "Mine.", "by this workflow": NOTES}.get(made, ""))


def test_a_maintainers_draft_stays_one_and_the_run_says_so(hub, run, capsys):
    hub.add(draft=True, body="Mine.")
    assert run() == 0
    assert hub.releases[0]["draft"] and hub.releases[0]["body"] == "Mine."
    assert f"::warning::{TAG} has every file but is still a draft, publish it by hand" in capsys.readouterr().out


@pytest.mark.parametrize("draft", [False, True])
def test_files_that_are_there_are_never_replaced(hub, run, draft, capsys):
    before = json.dumps(hub.add(draft=draft, files=["SkyNet-Setup.exe"]))
    assert release.main(["ready"]) == 1  # what release.yml asks before the attestation
    assert run() == 1
    assert "already has files: SkyNet-Setup.exe" in capsys.readouterr().out
    assert json.dumps(hub.releases[0]) == before


def test_two_releases_for_one_tag_are_refused(hub, run):
    hub.add(draft=True)
    hub.add()
    assert run() == 1


def test_a_file_that_arrives_damaged_is_not_published(hub, run):
    hub.damage = True
    assert run() == 1
    assert hub.releases[0]["draft"]


def test_a_tag_that_is_gone_is_not_made_again(hub, run):
    hub.tags.clear()
    assert run() == 1
    assert hub.releases == []


def test_an_api_error_is_not_read_as_no_release(monkeypatch, run, capsys):
    calls = []

    def broken(command, **_):
        calls.append(command)
        return subprocess.CompletedProcess(command, 1, "", "HTTP 502: bad gateway")

    monkeypatch.setattr(release.subprocess, "run", broken)
    assert run() == 1
    assert len(calls) == 1, "nothing may be created after a failed lookup"
    assert "HTTP 502" in capsys.readouterr().out
