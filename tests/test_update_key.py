"""scripts/update_key.py: the private key stays private, what it signs is what
the app accepts, and a release that does not add up is not signed.

Every key here is made for one test, in a temporary folder outside the
repository, and deleted after it. `gh` is a stand-in: nothing is published."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import re
import subprocess
import tempfile
from pathlib import Path

import pytest

from skynet import update

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("update_key", ROOT / "scripts" / "update_key.py")
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)

TAG = "v1.2.3"
REPO = update.FEED_REPO


@pytest.fixture
def outside():
    """Not tmp_path: in CI that is inside the repository, where no key may be."""
    with tempfile.TemporaryDirectory(prefix="skynet-update-key-") as tmp:
        yield Path(tmp).resolve()


@pytest.fixture
def keys(tmp_path):
    file = tmp_path / "update_keys.json"
    file.write_text(json.dumps({"schema": 1, "keys": []}))
    return file


def new(folder: Path, keys: Path, key_id: str = "2026-12") -> int:
    return tool.main(["new", "--id", key_id, "--folder", str(folder), "--keys", str(keys)])


@pytest.fixture
def key(outside, keys):
    assert new(outside / "keys", keys) == 0
    return outside / "keys" / "update-key-2026-12.pem"


@pytest.fixture(scope="module")
def made():
    """One key and its keys file, for the tests that only sign with it."""
    with tempfile.TemporaryDirectory(prefix="skynet-update-key-") as tmp:
        keys = Path(tmp).resolve() / "update_keys.json"
        keys.write_text(json.dumps({"schema": 1, "keys": []}))
        assert new(keys.parent / "keys", keys) == 0
        yield keys.parent / "keys" / "update-key-2026-12.pem", keys


# ---------------------------------------------------------------- new
def test_new_never_prints_the_private_key(key, keys, tmp_path, outside, capfd, monkeypatch):
    commands = []
    run = subprocess.run
    monkeypatch.setattr(tool.subprocess, "run", lambda cmd, **kw: commands.append(cmd) or run(cmd, **kw))
    assert new(outside / "keys", keys, "2027-01") == 0
    file = tmp_path / "f"
    file.write_bytes(b"x")
    assert tool.main(["sign", str(file), "--key", str(outside / "keys" / "update-key-2027-01.pem")]) == 0
    said = capfd.readouterr()
    shown = said.out + said.err + json.dumps(commands)
    (pem,) = [p.read_text() for p in (outside / "keys").glob("*2027-01.pem")]
    body = [line for line in pem.splitlines() if line and "-----" not in line]
    assert "PRIVATE KEY" in pem and body
    assert "PRIVATE KEY" not in shown
    assert not [line for line in body if line in shown]
    assert "update-key-2027-01.pem" in said.out
    assert json.loads(keys.read_text())["keys"][1]["ed25519"] in said.out


def test_new_writes_the_format_the_app_reads(key, keys):
    data = json.loads(keys.read_text())
    assert data["schema"] == 1 and [set(k) for k in data["keys"]] == [{"id", "ed25519"}]
    assert data["keys"][0]["id"] == "2026-12"
    assert update.load_keys(keys) == [tool.public_key(key)]
    assert key.read_text().startswith("-----BEGIN PRIVATE KEY-----")  # PKCS#8


def test_new_refuses_to_overwrite_and_to_write_inside_a_repository(key, keys, outside, tmp_path, capsys):
    before, listed = key.read_bytes(), keys.read_bytes()
    assert new(key.parent, keys) == 1
    said = capsys.readouterr().err
    assert "never overwritten. To sign, use it as it is" in said and "--id, like 2026-12-2" in said
    assert new(outside / "other", keys) == 1
    assert "has a key 2026-12 already" in capsys.readouterr().err
    assert not (outside / "other").exists()

    (outside / "clone" / ".git").mkdir(parents=True)
    (outside / "worktree").mkdir()
    (outside / "worktree" / ".git").write_text("gitdir: elsewhere")
    subprocess.run(["git", "init", "-q", "--bare", str(outside / "bare")], check=True)
    (outside / "clone" / "sub").mkdir()
    link(outside / "link", outside / "clone" / "sub")  # nothing in this path says that it is in one
    inside = (outside / "clone" / "a" / "b", outside / "worktree", outside / "bare", outside / "link" / "keys")
    for folder in (*inside, ROOT / "never-made"):
        assert new(folder, keys, "2027-01") == 1
        assert "inside the git repository" in capsys.readouterr().err
        assert not list(folder.glob("*.pem"))
    assert not (ROOT / "never-made").exists()
    assert (key.read_bytes(), keys.read_bytes()) == (before, listed)


def link(at: Path, to: Path) -> None:
    if os.name == "nt":  # a junction needs no special right, a symbolic link does
        import _winapi

        _winapi.CreateJunction(str(to), str(at))
    else:
        at.symlink_to(to, target_is_directory=True)


def test_a_key_that_appears_meanwhile_is_not_overwritten(outside, keys, monkeypatch):
    """Another `new` made it after this one looked."""
    file = outside / "keys" / "update-key-2026-12.pem"
    only_mine = tool.only_mine

    def slow(path):
        file.write_bytes(b"the other key")
        return only_mine(path)

    monkeypatch.setattr(tool, "only_mine", slow)
    assert new(outside / "keys", keys) == 1
    assert file.read_bytes() == b"the other key"
    assert update.load_keys(keys) == []


@pytest.mark.parametrize("when", ["before", "after"])
def test_an_interrupted_new_leaves_no_half(outside, keys, monkeypatch, when):
    """Ctrl+C right before or right after the public key is listed."""
    before = keys.read_bytes()
    before = json.loads(before)
    replace, calls = os.replace, []

    def stopped(src, dst):
        calls.append(dst)
        if len(calls) > 1 or when == "after":
            replace(src, dst)
        if len(calls) == 1:
            raise KeyboardInterrupt

    monkeypatch.setattr(tool.os, "replace", stopped)
    with pytest.raises(KeyboardInterrupt):
        new(outside / "keys", keys)
    assert calls and json.loads(keys.read_text()) == before
    assert list((outside / "keys").iterdir()) == []
    assert [p.name for p in keys.parent.iterdir()] == [keys.name]


@pytest.mark.parametrize("fails", [False, True])
def test_two_runs_at_once_do_not_drop_a_key(outside, keys, monkeypatch, fails):
    """The other one lists its key while this one still makes its own."""
    other = OTHER
    sign, replace = tool.sign, os.replace

    def slow(data, key):
        keys.write_text(json.dumps({"schema": 1, "keys": [other]}))
        return sign(data, key)

    def broken(src, dst):
        raise OSError("no room")

    monkeypatch.setattr(tool, "sign", slow)
    monkeypatch.setattr(tool.os, "replace", broken if fails else replace)
    assert new(outside / "keys", keys) == int(fails)
    listed = json.loads(keys.read_text())["keys"]
    assert listed[0] == other and [k["id"] for k in listed[1:]] == ([] if fails else ["2026-12"])


@pytest.mark.parametrize(
    "meanwhile, why",
    [
        ("<<<<<<< HEAD", "is not readable"),
        (
            json.dumps({"schema": 1, "keys": [{"id": "2026-12", "ed25519": "A" * 43 + "="}]}),
            "has a key 2026-12 already",
        ),
    ],
)
def test_a_list_that_changed_meanwhile_leaves_no_key(outside, keys, monkeypatch, capsys, meanwhile, why):
    sign = tool.sign

    def slow(data, key):
        keys.write_text(meanwhile)
        return sign(data, key)

    monkeypatch.setattr(tool, "sign", slow)
    assert new(outside / "keys", keys) == 1
    assert why in capsys.readouterr().err
    assert keys.read_text() == meanwhile
    assert list((outside / "keys").iterdir()) == []


OTHER = {"id": "2026-11", "ed25519": "A" * 43 + "="}


def test_the_undo_keeps_a_key_that_was_listed_before(outside, keys, monkeypatch):
    keys.write_text(json.dumps({"schema": 1, "keys": [OTHER]}))
    replace, calls = os.replace, []

    def stopped(src, dst):
        replace(src, dst)
        calls.append(json.loads(keys.read_text())["keys"])
        if len(calls) == 1:
            raise KeyboardInterrupt

    monkeypatch.setattr(tool.os, "replace", stopped)
    with pytest.raises(KeyboardInterrupt):
        new(outside / "keys", keys)
    assert [k["id"] for k in calls[0]] == ["2026-11", "2026-12"] and calls[1] == [OTHER]
    assert json.loads(keys.read_text())["keys"] == [OTHER]
    assert list((outside / "keys").iterdir()) == []


@pytest.mark.parametrize("trouble", ["a second Ctrl+C", "the list is locked", "the list is damaged"])
def test_an_undo_that_fails_keeps_the_private_key(outside, keys, monkeypatch, capsys, trouble):
    """Its public half is listed, or nobody can tell: never delete the only private half."""
    replace, calls = os.replace, []

    def stopped(src, dst):
        calls.append(dst)
        if len(calls) == 1:
            replace(src, dst)
            if trouble == "the list is damaged":
                keys.write_text("<<<<<<< HEAD")
            raise KeyboardInterrupt
        raise KeyboardInterrupt if "Ctrl" in trouble else PermissionError("in use")

    monkeypatch.setattr(tool.os, "replace", stopped)
    assert new(outside / "keys", keys) == 1
    (kept,) = (outside / "keys").iterdir()
    said = capsys.readouterr().err
    assert kept.read_text().startswith("-----BEGIN PRIVATE KEY-----")
    assert f"{kept} is kept" in said and str(keys) in said
    if trouble != "the list is damaged":
        assert update.load_keys(keys) == [tool.public_key(kept)]


def test_a_key_that_is_not_listed_says_what_to_do(key, keys, capsys):
    """Left by a `new` that was killed."""
    keys.write_text('{"schema": 1, "keys": []}')
    assert new(key.parent, keys) == 1
    said = capsys.readouterr().err
    assert "has no key 2026-12" in said and "delete the file and run this again" in said
    assert key.exists()


@pytest.mark.parametrize("key_id", ["", "2026", "2026-13", "../2026-12", "2026-12/x", "2026-12\n"])
def test_new_takes_only_a_month_as_id(outside, keys, key_id):
    assert new(outside / "keys", keys, key_id) == 1
    assert not (outside / "keys").exists()


def test_a_second_key_joins_the_first(key, keys):
    first = update.load_keys(keys)
    assert new(key.parent, keys, "2026-12-2") == 0
    assert update.load_keys(keys)[:1] == first and len(update.load_keys(keys)) == 2


def open_to_everybody(path: Path) -> None:
    if os.name == "nt":
        icacls = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
        # Everyone, by its SID: the name depends on the language of Windows.
        subprocess.run([str(icacls), str(path), "/grant", "*S-1-1-0:(OI)(CI)R"], check=True, capture_output=True)
    else:
        path.chmod(0o755)


def test_only_the_owner_can_open_the_folder_and_the_key(key):
    """Asked of the system: on Windows its access list, elsewhere the mode."""
    assert tool.only_mine(key.parent) and tool.only_mine(key)
    if os.name == "nt":
        me, _, owner, *let_in = tool.powershell(tool.LIST, key)
        assert owner in (me, "S-1-5-32-544")
        assert let_in == [me] and me.startswith("S-1-5-21-")
    open_to_everybody(key.parent)
    assert not tool.only_mine(key.parent)


ME, ADMINS, SOMEBODY = "S-1-5-21-1", "S-1-5-32-544", "S-1-5-21-2"


@pytest.mark.parametrize(
    "default, owner, let_in, mine",
    [
        (ME, ME, [ME], True),
        (ADMINS, ADMINS, [ME], True),  # an elevated account
        (ME, ADMINS, [ME], False),
        (ME, SOMEBODY, [ME], False),
        (SOMEBODY, SOMEBODY, [ME], False),
        (ME, ME, [ME, SOMEBODY], False),
        (ME, ME, [], False),
    ],
)
def test_the_owner_of_a_folder_on_windows_counts_too(monkeypatch, tmp_path, default, owner, let_in, mine):
    """The owner can change who is let in at any time."""
    monkeypatch.setattr(tool, "WINDOWS", True)
    monkeypatch.setattr(tool, "powershell", lambda script, path: [ME, default, owner, *let_in])
    assert tool.only_mine(tmp_path) is mine


def test_an_empty_folder_that_others_can_open_is_limited(outside, keys):
    folder = outside / "keys"
    folder.mkdir()
    open_to_everybody(folder)
    assert not tool.only_mine(folder)
    assert new(folder, keys) == 0
    assert tool.only_mine(folder) and tool.only_mine(folder / "update-key-2026-12.pem")


def test_a_used_folder_that_others_can_open_is_refused_and_left_alone(outside, keys, capsys):
    folder = outside / "used"
    folder.mkdir()
    (folder / "notes.txt").write_text("mine")
    open_to_everybody(folder)
    assert new(folder, keys) == 1
    assert "other users can open or own" in capsys.readouterr().err
    assert [p.name for p in folder.iterdir()] == ["notes.txt"]
    assert not tool.only_mine(folder), "its access was changed"
    assert update.load_keys(keys) == []


@pytest.mark.parametrize("broken", ["the limit", "openssl"])
def test_a_key_that_is_not_safe_or_not_finished_is_removed(outside, keys, monkeypatch, broken):
    if broken == "the limit":  # a drive without access limits
        monkeypatch.setattr(tool, "only_mine", lambda path: path.is_dir())
    else:

        def fail(*args, **kw):
            raise tool.Refused("openssl failed")

        monkeypatch.setattr(tool, "openssl", fail)
    assert new(outside / "keys", keys) == 1
    assert list((outside / "keys").iterdir()) == []
    assert update.load_keys(keys) == []


def test_programs_are_never_taken_from_the_current_folder(tmp_path, monkeypatch):
    """One there could read the key."""
    name = "openssl.exe" if os.name == "nt" else "openssl"
    (tmp_path / name).write_bytes(b"planted")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", os.pathsep.join(["", ".", "bin"]))
    assert all(Path(p).is_absolute() and Path(p).parent != tmp_path for p in tool.programs("openssl"))


def test_on_windows_git_s_own_openssl_comes_before_path(tmp_path, monkeypatch):
    git_s, other = tmp_path / "Git" / "usr" / "bin", tmp_path / "other"
    for folder in (git_s, other):
        folder.mkdir(parents=True)
        (folder / "openssl.exe").write_bytes(b"")
    monkeypatch.setattr(tool, "WINDOWS", True)
    monkeypatch.setenv("ProgramFiles", str(tmp_path))
    monkeypatch.setenv("PATH", str(other))
    assert tool.programs("openssl") == [str(git_s / "openssl.exe"), str(other / "openssl.exe")]


@pytest.fixture
def fresh_openssl():
    tool.find_openssl.cache_clear()
    yield
    tool.find_openssl.cache_clear()


def test_only_openssl_3_or_later_is_used_and_its_path_is_shown(fresh_openssl, monkeypatch, capsys):
    versions = {"a": b"LibreSSL 3.3.6\n", "b": b"OpenSSL 1.1.1w  11 Sep 2023\n", "c": b"OpenSSL 3.0.2 15 Mar 2022\n"}
    monkeypatch.setattr(tool, "run_openssl", lambda exe, *_: subprocess.CompletedProcess(exe, 0, versions[exe], b""))
    monkeypatch.setattr(tool, "programs", lambda name: ["a", "b", "c"])
    assert tool.find_openssl() == "c"
    assert capsys.readouterr().out == "openssl: c\n"
    tool.find_openssl.cache_clear()
    monkeypatch.setattr(tool, "programs", lambda name: ["a", "b"])
    with pytest.raises(tool.Refused, match="OpenSSL 3 or later was not found"):
        tool.find_openssl()


def test_openssl_gets_no_settings_from_the_environment(made, monkeypatch):
    """They can name code that OpenSSL loads, and that code could read the key."""
    names = ("OPENSSL_CONF", "OPENSSL_MODULES", "OPENSSL_ENGINES")
    for name in names:
        monkeypatch.setenv(name, "planted")
    seen = []
    run = subprocess.run
    monkeypatch.setattr(tool.subprocess, "run", lambda cmd, **kw: seen.append(kw["env"]) or run(cmd, **kw))
    tool.sign(b"x", made[0])
    assert seen and not [n for env in seen for n in names if n in env]


def test_this_repository_ignores_key_files():
    assert "*.pem" in (ROOT / ".gitignore").read_text().splitlines()


# ---------------------------------------------------------------- sign and verify
def test_a_file_signed_by_the_tool_verifies_in_the_python_brain(made, tmp_path):
    key, keys = made
    file = tmp_path / "skynet-update.json"
    file.write_bytes(b'{"any": "bytes \xc3\xa9"}\r\n')
    assert tool.main(["sign", str(file), "--key", str(key)]) == 0
    sig = tmp_path / "skynet-update.json.sig"
    update.verify_signature(file.read_bytes(), sig.read_bytes(), update.load_keys(keys))
    assert tool.main(["verify", str(file), "--sig", str(sig), "--keys", str(keys)]) == 0
    before = sig.read_bytes()
    assert tool.main(["sign", str(file), "--key", str(key)]) == 1, "a signature is not overwritten"
    assert sig.read_bytes() == before


def test_a_changed_manifest_does_not_verify(made, outside, tmp_path):
    key, keys = made
    data = b'{"size": 1}\n'
    sig = tool.sign(data, key)
    file, sig_file = tmp_path / "m", tmp_path / "m.sig"
    sig_file.write_bytes(sig)
    verify = ["verify", str(file), "--sig", str(sig_file), "--keys"]
    file.write_bytes(data)
    assert tool.main([*verify, str(keys)]) == 0
    file.write_bytes(b'{"size": 2}\n')
    assert tool.main([*verify, str(keys)]) == 1
    with pytest.raises(update.UpdateError):
        update.verify_signature(file.read_bytes(), sig, update.load_keys(keys))
    # The right file, and another key, no key, or no signature.
    file.write_bytes(data)
    others = tmp_path / "others.json"
    others.write_text('{"schema": 1, "keys": []}')
    assert tool.main([*verify, str(others)]) == 1
    assert new(outside / "others", others) == 0
    assert tool.main([*verify, str(others)]) == 1
    sig_file.write_bytes(b"")
    assert tool.main([*verify, str(keys)]) == 1


# ---------------------------------------------------------------- manifest
@pytest.fixture
def dist(tmp_path):
    folder = tmp_path / "dist"
    folder.mkdir()
    for name in tool.FILES.values():
        (folder / name).write_bytes(name.encode())
    sums = [f"{hashlib.sha256(n.encode()).hexdigest()}  {n}\n" for n in tool.FILES.values()]
    (folder / tool.SUMS).write_text("".join(sums), newline="\n")
    args = ["manifest", "--tag", TAG, "--dist", str(folder), "--published", "2026-12-20T10:00:00Z"]
    assert tool.main(args) == 0
    return folder


def test_a_manifest_needs_a_real_tag_a_time_and_matching_checksums(dist):
    good = "2026-12-20T10:00:00Z"
    assert tool.manifest(TAG, good, dist) == (dist / tool.MANIFEST).read_bytes()
    for tag, published in (("1.2.3", good), ("v1.2", good), (TAG, ""), (TAG, "yesterday")):
        with pytest.raises((tool.Refused, update.UpdateError)):
            tool.manifest(tag, published, dist)
    (dist / "SkyNet-Setup.exe").write_bytes(b"changed")
    with pytest.raises(tool.Refused, match="another SHA-256 for SkyNet-Setup.exe"):
        tool.manifest(TAG, good, dist)


# ---------------------------------------------------------------- sign-release
def job(name: str, runner_id: int | None, **change) -> dict:
    """As GitHub's API shows one that ran on GitHub's own machine."""
    return {
        "name": name,
        "run_attempt": 1,
        "status": "completed",
        "conclusion": "success",
        "started_at": "2026-12-25T15:42:06Z",
        "completed_at": "2026-12-25T16:02:23Z",
        "steps": [{"name": "Set up job"}],
        "runner_id": runner_id,
        "runner_name": f"GitHub Actions {runner_id}",
        "runner_group_id": 0,
        "runner_group_name": "GitHub Actions",
        "labels": ["ubuntu-24.04"],
    } | change


class FakeGh:
    """The published release in `dist`, and every call that was made."""

    def __init__(self, dist: Path):
        self.files = {p.name: p.read_bytes() for p in dist.iterdir()}
        self.release: dict = {"draft": False}
        self.calls: list[tuple[str, ...]] = []
        self.attested = True
        self.commit = ""  # what GitHub Actions built
        self.runs = [f"https://github.com/{REPO}/actions/runs/77/attempts/1"]  # by the attestation
        self.jobs = [job(name, 1000 + i) for i, name in enumerate(sorted(tool.JOBS))]
        self.total: int | None = None
        self.other_jobs: dict[str, list[dict]] = {}  # of more runs, by their number
        self.digests: dict[str, str] = {}

    def __call__(self, *args: str) -> str:
        self.calls.append(args)
        if args[0] == "api" and "--paginate" in args:
            assert args[1:3] == ("--paginate", "--slurp")
            run = args[3].removeprefix(f"repos/{REPO}/actions/runs/").removesuffix("/jobs?filter=all&per_page=100")
            jobs = {"77": self.jobs, **self.other_jobs}[run]
            total = len(jobs) if self.total is None else self.total
            return json.dumps([{"total_count": total, "jobs": part} for part in (jobs[:4], jobs[4:])])
        if args[0] == "api":
            assert args[1:] == (f"repos/{REPO}/releases/tags/{TAG}",)
            assets = [
                {
                    "name": n,
                    "size": len(b),
                    "digest": self.digests.get(n, "sha256:" + hashlib.sha256(b).hexdigest()),
                }
                for n, b in self.files.items()
            ]
            return json.dumps({"assets": assets, **self.release})
        if args[:2] == ("release", "download"):
            for i, a in enumerate(args):
                if a == "--pattern":
                    folder = Path(args[args.index("--dir") + 1])
                    (folder / args[i + 1]).write_bytes(self.files[args[i + 1]])
            return ""
        if args[:2] == ("attestation", "verify"):
            if not self.attested:
                raise tool.Refused("gh attestation verify failed: no attestations found")
            if args[args.index("--source-digest") + 1] != self.commit:
                raise tool.Refused("gh attestation verify failed: another commit")
            assert Path(args[2]).read_bytes() == self.files[tool.MANIFEST]
            assert args[-2:] == ("--format", "json")
            certificates = [{"runInvocationURI": uri} for uri in self.runs]
            return json.dumps([{"verificationResult": {"signature": {"certificate": c}}} for c in certificates])
        assert args[:3] == ("release", "upload", TAG) and "--clobber" not in args
        assert args[4:] == ("--repo", REPO)
        self.files[Path(args[3]).name] = Path(args[3]).read_bytes()
        return ""

    def did(self, what: str) -> bool:
        return any(what in call for call in self.calls)


@pytest.fixture
def clone(tmp_path, monkeypatch):
    """The owner's clone. TAG is its first commit; its branch moved on."""
    root = tmp_path / "clone"
    root.mkdir()
    git(root, "init", "-q")
    git(root, "commit", "-qm", "the release", "--allow-empty", "--no-verify")
    git(root, "tag", "-a", TAG, "-m", TAG)
    git(root, "commit", "-qm", "later", "--allow-empty", "--no-verify")
    monkeypatch.setattr(tool, "ROOT", root)
    return root


def git(root: Path, *args: str) -> str:
    who = (
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "tag.gpgsign=false",
    )
    return subprocess.run(["git", "-C", str(root), *who, *args], check=True, capture_output=True, text=True).stdout


@pytest.fixture
def hub(dist, clone, monkeypatch):
    fake = FakeGh(dist)
    fake.commit = git(clone, "rev-parse", f"{TAG}^{{commit}}").strip()
    monkeypatch.setattr(tool, "gh", fake)
    return fake


@pytest.fixture
def sign_release(hub, made, monkeypatch):
    key, keys = made
    monkeypatch.setattr("builtins.input", lambda prompt: "1.2.3")
    return lambda: tool.main(["sign-release", TAG, "--key", str(key), "--keys", str(keys)])


def test_sign_release_checks_signs_and_uploads_only_the_signature(hub, sign_release, made, capsys):
    before = dict(hub.files)
    assert sign_release() == 0
    assert set(hub.files) - set(before) == {"skynet-update.json.sig"}
    assert all(hub.files[n] == b for n, b in before.items())
    update.verify_signature(before[tool.MANIFEST], hub.files[tool.SIGNATURE], update.load_keys(made[1]))
    (proof,) = [c for c in hub.calls if c[0] == "attestation"]
    assert "--deny-self-hosted-runners" in proof
    for option, value in (
        ("--repo", REPO),
        ("--signer-workflow", f"{REPO}/.github/workflows/release.yml"),
        ("--source-ref", f"refs/tags/{TAG}"),
        ("--source-digest", hub.commit),
    ):
        assert proof[proof.index(option) + 1] == value

    # Again: nothing to do, and nothing is uploaded a second time.
    hub.calls.clear()
    assert sign_release() == 0
    assert "signed already" in capsys.readouterr().out and not hub.did("upload")


def refused(hub: FakeGh, sign_release, capsys, why: str) -> None:
    before = dict(hub.files)
    assert sign_release() == 1
    assert why in capsys.readouterr().err
    assert not hub.did("upload") and hub.files == before


def test_sign_release_shows_the_release_and_asks_for_its_version(hub, clone, sign_release, monkeypatch, capsys):
    asked = []

    def answer(text):
        def ask(prompt):
            asked.append(capsys.readouterr().out)
            if text is None:
                raise EOFError
            return text

        monkeypatch.setattr("builtins.input", ask)

    for wrong in ("", "y", "yes", "v1.2.3", "1.2.4", None):  # None: nobody is there to answer
        answer(wrong)
        refused(hub, sign_release, capsys, "not signed: that is not the version")
    date = git(clone, "show", "-s", "--format=%cI", hub.commit).strip()
    hashes = [hashlib.sha256(n.encode()).hexdigest() + "  " + n for n in tool.FILES.values()]
    for what in (f"{TAG}, annotated, not signed", hub.commit, "the release", date, "version:   1.2.3", *hashes):
        assert what in asked[-1]
    answer(" 1.2.3 ")
    assert sign_release() == 0
    assert "uploaded" in capsys.readouterr().out and hub.did("upload")


def test_the_commit_is_read_whatever_git_is_set_to_show(clone, monkeypatch):
    """With log.showSignature git first prints what it says about a signature."""
    git(clone, "config", "log.showSignature", "true")
    git(clone, "config", "gpg.program", "no-such-program")
    raw = git(clone, "cat-file", "commit", "HEAD").replace(
        "\n\n", "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----\n\n", 1
    )
    commit = (
        subprocess.run(
            ["git", "-C", str(clone), "hash-object", "-t", "commit", "-w", "--stdin"],
            input=raw.encode(),
            capture_output=True,
            check=True,
        )
        .stdout.decode()
        .strip()
    )
    git(clone, "tag", "v1.2.9", commit)
    assert tool.tagged("v1.2.9")[0] == commit
    # Whatever else git may print first is no commit.
    odd = subprocess.CompletedProcess([], 0, "gpg: Signature made\n2026\nx\n", "")
    monkeypatch.setattr(tool, "git", lambda *a: odd)
    with pytest.raises(tool.Refused, match="cannot read the commit"):
        tool.tagged("v1.2.9")


@pytest.mark.parametrize(
    "subject, shown",
    [
        ("evil\x1b[2A\x1b[2Kcommit: good\rx\u202e", "evil?[2A?[2Kcommit: good?x?"),
        ("Déjà vu 東京", "Déjà vu 東京"),
        ("", "(no subject)"),
    ],
)
def test_a_commit_subject_cannot_repaint_the_lines(clone, subject, shown):
    git(clone, "commit", "-q", "--allow-empty", "--allow-empty-message", "--no-verify", "-m", subject)
    git(clone, "tag", "v1.3.0")
    commit, about = tool.tagged("v1.3.0")
    assert commit == git(clone, "rev-parse", "HEAD").strip()
    assert f"\n           {shown}\ndate: " in about


def test_the_kind_of_tag_is_shown(clone):
    assert "annotated, not signed" in tool.tagged(TAG)[1]
    git(clone, "tag", "v1.2.4")
    assert "not annotated and not signed" in tool.tagged("v1.2.4")[1]
    # Git keeps a signature as the end of the tag's text; it is not checked here.
    text = "v1.2.5\n-----BEGIN SSH SIGNATURE-----\nx\n-----END SSH SIGNATURE-----"
    git(clone, "tag", "-a", "v1.2.5", "-m", text)
    assert "annotated and signed (check it with `git verify-tag v1.2.5`)" in tool.tagged("v1.2.5")[1]


@pytest.mark.parametrize("tag", ["", "1.2.3", "v1.2", "v1.2.3-rc1", "v1.2.3\n", "../v1.2.3", "main"])
def test_sign_release_takes_only_a_release_tag(hub, made, tag, capsys):
    assert tool.main(["sign-release", tag, "--key", str(made[0]), "--keys", str(made[1])]) == 1
    assert "is not a tag like v1.2.3" in capsys.readouterr().err
    assert hub.calls == []


def test_a_signature_that_does_not_verify_is_never_uploaded(hub, sign_release, capsys, monkeypatch):
    openssl = tool.openssl
    monkeypatch.setattr(tool, "openssl", lambda *a, **kw: b"x" * 64 if "-sign" in a else openssl(*a, **kw))
    refused(hub, sign_release, capsys, "error: ")


# ---------------------------------------------------------------- on whose machines it was built
def test_the_jobs_are_those_of_the_release_workflow():
    text = (ROOT / tool.WORKFLOW).read_text(encoding="utf-8")
    assert set(re.findall(r"^    name: (.+)$", text, re.M)) == tool.JOBS


# What the API gave for a self-hosted runner without a group of its own.
SELF_HOSTED = {"runner_id": 21, "runner_name": "box", "runner_group_id": 1, "runner_group_name": "Default"}


@pytest.mark.parametrize("name", sorted(tool.JOBS))
def test_a_job_on_a_self_hosted_runner_stops_it(hub, sign_release, capsys, name):
    (it,) = [j for j in hub.jobs if j["name"] == name]
    it.update(SELF_HOSTED)
    refused(hub, sign_release, capsys, f"{name!r} did not run on GitHub's own machines")


@pytest.mark.parametrize(
    "change",
    [
        # Everything that the owner of a runner or an organization can choose.
        {"runner_group_id": 7, "runner_id": 21},
        {"runner_group_id": None},
        {"runner_group_id": None, "run_attempt": 2},
        {"runner_group_id": False},
        {"runner_group_id": "0"},
        {"runner_id": None},
        {"runner_id": 0},
        {"runner_group_name": None},
        {"runner_group_name": "Default"},
        {"conclusion": "skipped", **SELF_HOSTED},
        {"conclusion": "cancelled", **SELF_HOSTED},
        {"conclusion": "failure", **SELF_HOSTED},
        {"conclusion": "failure", "runner_id": 0, "runner_name": ""},  # it did something
        {"conclusion": "success", "runner_id": 0, "runner_name": "", "steps": []},
        {"status": "in_progress", "conclusion": None},
    ],
)
def test_a_runner_that_is_not_proven_to_be_githubs_stops_it(hub, sign_release, capsys, change):
    hub.jobs[2].update(change)
    refused(hub, sign_release, capsys, "run 77, attempt")


@pytest.mark.parametrize(
    "field", ["runner_id", "runner_group_id", "runner_group_name", "steps", "status", "run_attempt"]
)
def test_a_field_that_github_does_not_send_stops_it(hub, sign_release, capsys, field):
    del hub.jobs[5][field]
    refused(hub, sign_release, capsys, "GitHub does not say on which machines")


def test_an_earlier_attempt_on_a_self_hosted_runner_stops_it(hub, sign_release, capsys):
    """The files of a job that is not run again come from the earlier attempt."""
    old = [j | SELF_HOSTED for j in hub.jobs[:1]]
    copy = [j | {"run_attempt": 2, "runner_group_id": None} for j in old]
    hub.jobs = old + copy + [j | {"run_attempt": 2} for j in hub.jobs[1:]]
    refused(hub, sign_release, capsys, "attempt 1")


@pytest.mark.parametrize("ended", ["cancelled", "failure"])
def test_a_release_whose_failed_jobs_were_run_again_is_signed(hub, sign_release, ended):
    """As v0.3.1 was: no Mac was free at first. GitHub lists the jobs that
    were not run again a second time, without the number of the group."""
    good = [
        j for j in hub.jobs if "macOS" not in j["name"] and "Gather" not in j["name"] and "Publish" not in j["name"]
    ]
    rest = [j for j in hub.jobs if j not in good]
    nobody = {"runner_id": None, "runner_name": None, "runner_group_id": None, "runner_group_name": None, "steps": []}
    never = [j | nobody | {"conclusion": "skipped"} for j in rest]
    never[0] |= {"conclusion": ended, "runner_id": 0, "runner_name": "", "runner_group_id": 0}
    again = [j | {"run_attempt": 2, "runner_group_id": None} for j in good]
    hub.jobs = [j | {"run_attempt": 2} for j in rest] + again + never + good  # in any order
    assert sign_release() == 0


def test_every_run_that_attested_the_manifest_is_checked(hub, sign_release, capsys):
    """Two runs can make the same manifest; the installers may come from either."""
    hub.runs.append(f"https://github.com/{REPO}/actions/runs/78/attempts/1")
    hub.other_jobs["78"] = [dict(j) for j in hub.jobs]
    hub.other_jobs["78"][3].update(SELF_HOSTED)
    refused(hub, sign_release, capsys, "run 78, attempt 1")
    hub.other_jobs["78"] = hub.jobs
    assert sign_release() == 0


@pytest.mark.parametrize("name", sorted(tool.JOBS))
def test_a_job_that_failed_does_not_count_as_finished(hub, sign_release, capsys, name):
    (it,) = [j for j in hub.jobs if j["name"] == name]
    it["conclusion"] = "failure"
    refused(hub, sign_release, capsys, f"has no finished job {name}")


def test_every_page_and_every_job_must_be_there(hub, sign_release, capsys):
    hub.total = 7
    refused(hub, sign_release, capsys, "does not show every job of run 77")
    hub.total = None
    gone = hub.jobs.pop()["name"]
    refused(hub, sign_release, capsys, f"has no finished job {gone}")


@pytest.mark.parametrize(
    "runs", [[], ["https://github.com/somebody/else/actions/runs/77/attempts/1"], [None], ["nonsense"]]
)
def test_an_attestation_without_its_run_stops_it(hub, sign_release, capsys, runs):
    hub.runs = runs
    refused(hub, sign_release, capsys, "GitHub does not say" if runs == [None] else "does not name the workflow run")


def test_sign_release_stops_when_a_hash_differs_from_the_checksums(hub, sign_release, capsys):
    text = hub.files[tool.SUMS].decode()
    hub.files[tool.SUMS] = text.replace(text[:64], "0" * 64, 1).encode()
    refused(hub, sign_release, capsys, "another SHA-256 for SkyNet-Setup.exe than the manifest")


def test_sign_release_stops_when_a_file_was_replaced(hub, sign_release, capsys):
    hub.files["SkyNet-Setup.exe"] = b"something else"
    refused(hub, sign_release, capsys, "the SkyNet-Setup.exe on GitHub is not the file in the manifest")


def test_sign_release_stops_when_github_shows_no_hash(hub, sign_release, capsys):
    hub.digests["SkyNet-macOS.dmg"] = ""
    refused(hub, sign_release, capsys, "the SkyNet-macOS.dmg on GitHub is not the file in the manifest")


def test_sign_release_stops_without_an_attestation(hub, sign_release, capsys):
    hub.attested = False
    refused(hub, sign_release, capsys, "no attestations found")


def test_sign_release_stops_when_github_built_another_commit_than_the_tag_here(hub, clone, sign_release, capsys):
    """Whoever took over the account can move the tag there, not in this clone."""
    hub.commit = git(clone, "rev-parse", "HEAD").strip()
    refused(hub, sign_release, capsys, "another commit")
    git(clone, "tag", "-d", TAG)
    hub.calls.clear()
    refused(hub, sign_release, capsys, f"this clone has no tag {TAG}")
    assert hub.calls == []


@pytest.mark.parametrize(
    "old, new, why",
    [
        ("1.2.3", "1.2.4", "the manifest is for v1.2.4"),  # a real manifest, of another release
        ("github.com/Muminur", "example.com/Muminur", "the manifest is for"),
        ("SkyNet-Setup.exe", "SkyNet-Setup2.exe", "does not name exactly"),
        ('"schema": 1', '"schema": 2', "schema 2"),
    ],
)
def test_sign_release_stops_at_a_manifest_that_is_not_this_releases(hub, sign_release, capsys, old, new, why):
    hub.files[tool.MANIFEST] = hub.files[tool.MANIFEST].replace(old.encode(), new.encode())
    refused(hub, sign_release, capsys, why)


@pytest.mark.parametrize(
    "change, why", [({"draft": True}, "still a draft"), ({"immutable": True}, "GitHub takes no more files")]
)
def test_sign_release_stops_at_a_release_that_cannot_take_it(hub, sign_release, capsys, change, why):
    hub.release.update(change)
    refused(hub, sign_release, capsys, why)


@pytest.mark.parametrize("gone", [tool.MANIFEST, tool.SUMS, "SkyNet-macOS.dmg"])
def test_sign_release_stops_when_a_file_is_missing(hub, sign_release, capsys, gone):
    del hub.files[gone]
    refused(hub, sign_release, capsys, f"has no {gone}")


def test_sign_release_stops_at_a_signature_that_is_not_ours(hub, sign_release, capsys, outside, tmp_path):
    others = tmp_path / "others.json"
    others.write_text('{"schema": 1, "keys": []}')
    assert new(outside / "others", others) == 0
    other = outside / "others" / "update-key-2026-12.pem"
    hub.files[tool.SIGNATURE] = tool.sign(hub.files[tool.MANIFEST], other)
    refused(hub, sign_release, capsys, "not signed by a key in")


def test_sign_release_asks_nothing_with_a_key_that_no_build_has(hub, made, tmp_path, capsys):
    none = tmp_path / "none.json"
    none.write_text('{"schema": 1, "keys": []}')
    assert tool.main(["sign-release", TAG, "--key", str(made[0]), "--keys", str(none)]) == 1
    assert "no SkyNet would accept" in capsys.readouterr().err
    assert hub.calls == []
