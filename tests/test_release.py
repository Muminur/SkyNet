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
    stops in the middle of the file after that many, once."""

    def __init__(self) -> None:
        self.releases: list[dict] = []
        self.tags = {TAG}
        self.fail_after: int | None = None
        self.seen_public: list[list[str]] = []
        self.damage = False
        self.no_digest = False

    def add(self, *, draft: bool = False, body: str | None = "Mine.", files: list[str] = ()) -> dict:
        new = {"id": len(self.releases) + 1, "tag_name": TAG, "draft": draft, "body": body, "assets": []}
        new["published_at"] = None if draft else self.now()
        for name in files:
            self.attach(new, name, b"x")
        self.releases.append(new)
        return new

    def now(self) -> str:
        self.clock = getattr(self, "clock", 0) + 1
        return f"2026-01-01T00:00:{self.clock:02}Z"

    def attach(self, to: dict, name: str, data: bytes, state: str = "uploaded") -> None:
        digest = "sha256:" + files.hashlib.sha256(data).hexdigest() if state == "uploaded" else None
        self.ids = getattr(self, "ids", 100) + 1
        to["assets"].append(
            {"id": self.ids, "name": name, "size": len(data), "digest": digest, "state": state, "download_count": 0}
            | {"uploader": {"login": "github-actions[bot]"}}  # as on v0.2.0, uploaded with the workflow's token
        )

    def by_hand(self, draft: bool) -> None:
        """A maintainer hides or publishes the one release on the website."""
        (it,) = self.releases
        self.set(it, {"draft": draft})
        self.look()

    def set(self, it: dict, change: dict) -> None:
        if it["draft"] and change.get("draft") is False:
            it["published_at"] = self.now()
        it.update(change)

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
            self.releases.append({"id": 9, "assets": [], "published_at": None, **data})
            return self.releases[-1]
        if path.startswith("releases/assets/"):
            assert method == "DELETE"
            for r in self.releases:
                (gone,) = [a for a in r["assets"] if str(a["id"]) == path.rsplit("/", 1)[1]]
                assert r["draft"], "a public file was deleted"
                r["assets"].remove(gone)
            return None
        found = next(r for r in self.releases if path == f"releases/{r['id']}")
        if method == "PATCH":
            assert data["tag_name"] == TAG, "without it the API drops the tag"
            self.latest = data.pop("make_latest", "true") if data.get("draft") is False else None
            self.set(found, data)
        return found

    def upload(self, paths: list[str]) -> None:
        (target,) = self.releases
        for i, path in enumerate(map(Path, paths)):
            assert path.name not in {a["name"] for a in target["assets"]}, "a file was replaced"
            if self.fail_after == i:
                self.fail_after = None
                self.attach(target, path.name, b"", state="starter")
                raise release.Refused("gh release upload failed: HTTP 500")
            self.attach(target, path.name, b"?" * path.stat().st_size if self.damage else path.read_bytes())
            if self.no_digest:
                target["assets"][-1]["digest"] = None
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


def test_an_older_version_does_not_become_the_latest(hub, run):
    """ "legacy" lets GitHub choose by date and version; its default is this one."""
    assert run() == 0
    assert hub.latest == "legacy"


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
def test_files_that_are_there_are_never_replaced(hub, run, dist, draft, capsys):
    before = json.dumps(hub.add(draft=draft, files=["SkyNet-Setup.exe"]))
    assert release.main(["ready", str(dist)]) == 1  # what release.yml asks before the attestation
    assert run() == 1
    assert "already has files: SkyNet-Setup.exe" in capsys.readouterr().out
    assert json.dumps(hub.releases[0]) == before


@pytest.fixture
def half(hub, run):
    """A run failed after two files: a hidden draft of the workflow's own."""
    hub.fail_after = 2
    assert run() == 1
    (it,) = hub.releases
    assert it["draft"] and [a["state"] for a in it["assets"]] == ["uploaded", "uploaded", "starter"]
    return it


@pytest.fixture
def refused(hub, run, dist, capsys):
    """Refused before the attestation and when publishing, with nothing changed."""

    def check(why: str) -> None:
        before = json.dumps(hub.releases)
        capsys.readouterr()
        for command in (lambda: release.main(["ready", str(dist)]), run):
            assert command() == 1
            assert why in capsys.readouterr().out
        assert json.dumps(hub.releases) == before

    return check


def test_a_draft_that_was_public_is_left_alone(hub, half, refused):
    """A maintainer published the half-finished draft, then hid it again."""
    hub.by_hand(draft=False)
    hub.by_hand(draft=True)
    refused("was public")


def test_a_draft_that_people_downloaded_from_is_left_alone(half, refused):
    """Even if GitHub does not say when a hidden release was public."""
    half["assets"][0]["download_count"] = 1
    refused("was downloaded")


def test_a_file_a_maintainer_added_is_left_alone(hub, half, refused):
    hub.attach(half, "SkyNet-extra.zip", b"mine")
    refused("SkyNet-extra.zip")


@pytest.mark.parametrize(
    "uploader, who",
    [
        ({"uploader": {"login": "a-maintainer"}}, "a-maintainer"),
        ({"uploader": {"login": "other-app[bot]"}}, "other-app[bot]"),
        ({"uploader": None}, "unknown"),
        ({}, "unknown"),
    ],
)
def test_a_maintainers_own_build_under_a_release_name_is_left_alone(hub, half, refused, uploader, who):
    """They removed the partial files and put up, say, a signed DMG."""
    half["assets"].clear()
    hub.attach(half, "SkyNet-macOS.dmg", b"signed")
    del half["assets"][0]["uploader"]
    half["assets"][0].update(uploader)
    refused(f"not uploaded by github-actions[bot]: SkyNet-macOS.dmg (by {who})")


def test_a_full_rebuild_replaces_what_the_failed_run_left(hub, half, dist, run):
    (dist / "SkyNet-Setup.exe").write_bytes(b"built again")
    sums = "".join(f"{files.sha256(dist / n)}  {n}\n" for n in files.INSTALLERS)
    (dist / files.SUMS).write_text(sums, newline="\n")
    assert run() == 0
    assert_public(hub, NOTES)


def test_a_public_release_that_was_hidden_twice_ends_public(hub, run):
    """It was public before, without files: that is no reason to refuse."""
    hub.add(body="Mine.")
    for _ in range(2):
        hub.fail_after = 0
        assert run() == 1
    assert run() == 0
    assert_public(hub, "Mine.")


def test_a_half_finished_draft_published_by_hand_is_refused(hub, half, refused):
    hub.by_hand(draft=False)
    refused("already has files")


@pytest.mark.parametrize("text", ["{0}\nNew.\n", "{0}\n{0}\r\n\nNew.\n", "New.\n{0}", "{1}\nNew.\n"])
def test_the_marker_never_reaches_a_public_release(hub, run, text):
    """Notes that carry it would make the published release look like ours."""
    dated = release.mark("2026-01-01T00:00:00Z")
    notes = release.ROOT / "docs" / "release-notes" / f"{TAG}.md"
    notes.write_text(text.format(release.mark(), dated), newline="")
    assert run() == 0
    assert "Hidden by release.yml" not in hub.releases[0]["body"]
    assert hub.releases[0]["body"].strip() == "New."


def test_a_file_without_a_digest_is_not_published(hub, run, capsys):
    """Its size alone does not prove that it is the file that was checked."""
    hub.no_digest = True
    assert run() == 1
    assert "stays hidden" in capsys.readouterr().out
    assert hub.releases[0]["draft"] and not hub.seen_public
    hub.no_digest = False
    assert run() == 0
    assert_public(hub, NOTES)


@pytest.fixture
def lost(hub, run):
    """The release went public, but the answer to the last call was lost."""
    answer = hub.answer

    def lose(args, data):
        out = answer(args, data)
        if data and data.get("draft") is False:
            raise release.Refused("gh api failed: connection reset")
        return out

    hub.answer = lose
    assert run() == 1
    hub.answer = answer
    assert_public(hub, NOTES)
    return hub.releases[0]


def test_a_release_that_is_already_complete_is_green(hub, lost, dist, run):
    before = json.dumps(lost)
    assert release.main(["ready", str(dist)]) == 0
    assert run() == 0
    assert json.dumps(lost) == before


def test_a_public_file_that_differs_by_one_byte_is_red(lost, dist, refused):
    with (dist / "SkyNet-Setup.exe").open("r+b") as f:
        f.write(b"s")  # the same size
    sums = "".join(f"{files.sha256(dist / n)}  {n}\n" for n in files.INSTALLERS)
    (dist / files.SUMS).write_text(sums, newline="\n")
    refused("already has files")


@pytest.mark.parametrize("change", ["missing", "extra", "no digest", "draft"])
def test_only_an_exact_public_match_counts_as_complete(hub, lost, refused, change):
    if change == "missing":
        lost["assets"].pop()
    elif change == "extra":
        hub.attach(lost, "SkyNet-extra.zip", b"mine")
    elif change == "no digest":
        lost["assets"][0]["digest"] = None
    else:
        hub.by_hand(draft=True)
    refused("already has files")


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
