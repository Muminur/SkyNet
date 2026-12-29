"""scripts/update_key.py: the private key stays private, what it signs is what
the app accepts, and a release that does not add up is not signed.

Every key here is made for one test, in a temporary folder outside the
repository, and deleted after it. `gh` is a stand-in: nothing is published."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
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
    assert "never overwritten" in capsys.readouterr().err
    assert new(outside / "other", keys) == 1
    assert "has a key 2026-12 already" in capsys.readouterr().err
    assert not (outside / "other").exists()

    (outside / "clone" / ".git").mkdir(parents=True)
    (outside / "worktree").mkdir()
    (outside / "worktree" / ".git").write_text("gitdir: elsewhere")
    for folder in (outside / "clone" / "a" / "b", outside / "worktree", ROOT / "never-made"):
        assert new(folder, keys, "2027-01") == 1
        assert "inside the git repository" in capsys.readouterr().err
        assert not list(folder.glob("*.pem"))
    assert not (ROOT / "never-made").exists()
    assert (key.read_bytes(), keys.read_bytes()) == (before, listed)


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
        me, *let_in = tool.powershell(tool.LIST, key)
        assert let_in == [me] and me.startswith("S-1-5-21-")
    open_to_everybody(key.parent)
    assert not tool.only_mine(key.parent)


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
    assert "other users can open" in capsys.readouterr().err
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
class FakeGh:
    """The published release in `dist`, and every call that was made."""

    def __init__(self, dist: Path):
        self.files = {p.name: p.read_bytes() for p in dist.iterdir()}
        self.release: dict = {"draft": False}
        self.calls: list[tuple[str, ...]] = []
        self.attested = True
        self.commit = ""  # what GitHub Actions built
        self.digests: dict[str, str] = {}

    def __call__(self, *args: str) -> str:
        self.calls.append(args)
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
            return ""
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
def sign_release(hub, made):
    key, keys = made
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
