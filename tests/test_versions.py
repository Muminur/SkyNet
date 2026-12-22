"""scripts/ci/versions.py: no download can carry another version than its tag."""

from __future__ import annotations

import importlib.util
import shutil
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
pytestmark = pytest.mark.skipif(sys.version_info < (3, 11), reason="versions.py needs tomllib")


@pytest.fixture(scope="module")
def versions():
    spec = importlib.util.spec_from_file_location("ci_versions", ROOT / "scripts" / "ci" / "versions.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def edit(path: Path, old: str, new: str) -> None:
    text = path.read_text(encoding="utf-8")
    assert old in text
    path.write_text(text.replace(old, new, 1), encoding="utf-8")


@pytest.fixture
def tree(versions, tmp_path):
    """A copy of only the files that carry the version."""
    for rel in [place[0] for place in versions.PLACES] + [versions.LOCK]:
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / rel, tmp_path / rel)
    return tmp_path


def test_this_checkout_has_one_version(versions, capsys):
    found = versions.found()
    assert versions.problems(found) == []
    want = found["clients/Cargo.toml"]
    for crate in ("skynet-app", "skynet-linux", "skynet-client-core"):
        assert found[f"clients/Cargo.lock ({crate})"] == want
    assert versions.main(["--tag", f"v{want}"]) == 0
    capsys.readouterr()
    assert versions.main(["--print"]) == 0
    assert capsys.readouterr().out == f"{want}\n"


def test_another_tag_fails_for_every_place(versions, capsys):
    assert versions.main(["--tag", "v99.0.0"]) == 1
    err = capsys.readouterr().err
    for place in versions.found():
        assert f"::error::{place} says " in err
    assert "the tag is v99.0.0" in err


def test_a_forgotten_file_fails(versions, tree):
    """Each place alone left behind by a bump is named."""
    for rel, _, _ in versions.PLACES:
        found = versions.found(tree)
        old = found[rel]
        bumped = dict.fromkeys(found, "99.0.0") | {rel: old}
        assert versions.problems(bumped, "v99.0.0") == [f"{rel} says {old}, the tag is v99.0.0"]


def test_each_file_is_really_read(versions, tree):
    old = versions.found(tree)["pyproject.toml"]
    for rel, _, _ in versions.PLACES:
        edit(tree / rel, old, "99.0.0")
        assert versions.found(tree)[rel] == "99.0.0", rel
    assert versions.problems(versions.found(tree)), "Cargo.lock still has the old version"


def test_a_crate_with_its_own_version_fails(versions, tree):
    old = versions.found(tree)["clients/Cargo.toml"]
    edit(tree / versions.LOCK, f'name = "skynet-linux"\nversion = "{old}"', 'name = "skynet-linux"\nversion = "9.9.9"')
    assert versions.problems(versions.found(tree)) == [
        f"clients/Cargo.lock (skynet-linux) says 9.9.9, clients/Cargo.toml says {old}"
    ]


def test_a_missing_version_fails(versions, tree):
    edit(tree / "src/skynet/__init__.py", "__version__", "_version")
    assert "src/skynet/__init__.py: no single version found" in versions.problems(versions.found(tree))


@pytest.mark.parametrize("tag", ["", "0.2.0", "main", "v0.2", "v0.2.0-rc1", "v0.2.0\n", "v0.2.0 v0.3.0", "V0.2.0"])
def test_a_tag_of_another_shape_fails(versions, tag):
    assert any("is not a tag like v1.2.3" in p for p in versions.problems({"a": "0.2.0"}, tag))
