"""Each download's brain installs from a hash lock that matches pyproject.toml.

A wheel that was replaced on PyPI must stop the build: the release's own
checksum and attestation would vouch for it otherwise."""

from __future__ import annotations

import re
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
BUILD = (ROOT / "clients/linux/packaging/build-appimage.sh").read_text(encoding="utf-8")


@pytest.fixture
def dmg():
    sys.path.insert(0, str(ROOT / "scripts"))
    try:
        import dmg_brain

        yield dmg_brain
    finally:
        sys.path.remove(str(ROOT / "scripts"))


@pytest.mark.parametrize("target", ["macos", "windows", "linux"])
def test_each_lock_holds_exactly_the_pins_with_hashes(dmg, target):
    assert set(dmg.TARGETS) == {"macos", "windows", "linux"}
    pins = dmg.check_target_lock(target)  # raises on any difference or missing hash
    lock = dmg.parse_lock(dmg.TARGETS[target][0].read_text(encoding="utf-8"))
    assert {name: version for name, (version, _) in lock.items()} == pins
    assert "setuptools" in lock, "the brain is built without build isolation"


def test_a_lock_that_is_behind_is_refused(dmg):
    pins = dmg.target_pins("linux")
    lock = dmg.parse_lock(dmg.LINUX_LOCK.read_text(encoding="utf-8"))
    for wrong in (
        lock | {"httpx": ("0.0.1", ["0" * 64])},
        lock | {"extra": ("1.0", ["0" * 64])},
        lock | {"httpx": (pins["httpx"], [])},
        {n: v for n, v in lock.items() if n != "httpx"},
    ):
        with pytest.raises(SystemExit, match="does not match pyproject.toml"):
            dmg.check_lock(wrong, pins, "x")


def test_the_linux_lock_is_for_linux_and_the_bundled_python(dmg):
    lock = dmg.parse_lock(dmg.LINUX_LOCK.read_text(encoding="utf-8"))
    assert not any(n.startswith(("pyobjc", "pywin32")) for n in lock) and "onnxruntime" not in lock
    assert re.search(r'^PYTHON="cpython-(\d+\.\d+)\.', BUILD, re.M).group(1) == dmg.LINUX_PY_MINOR


def test_the_appimage_installs_only_from_the_lock():
    steps = (
        "check-lock --target linux",
        "--require-hashes --only-binary ':all:' --index-url https://pypi.org/simple",
        "check-report --target linux",
        "--no-index --no-build-isolation",
        "-m pip check",
    )
    places = [BUILD.index(step) for step in steps]
    assert places == sorted(places)
    assert 'LOCK="$ROOT/scripts/brain-lock-linux.txt"' in BUILD and '-r "$LOCK"' in BUILD
    common = re.search(r"^PIP_INSTALL=\((.*)\)$", BUILD, re.M).group(1)
    assert "--no-deps" in common and "--isolated" in common
    assert len(re.findall(r'^"\$\{PIP_INSTALL\[@\]\}"', BUILD, re.M)) == 2
    assert BUILD.count(" install --") == 1, "every pip install goes through PIP_INSTALL"


def test_the_locks_that_ship_are_audited():
    makefile = (ROOT / "Makefile").read_text(encoding="utf-8")
    for lock in ("brain-lock.txt", "brain-lock-linux.txt"):
        assert re.search(rf"^\t\$\(TPY\)/pip-audit --strict .*--require-hashes .*-r scripts/{lock}$", makefile, re.M), (
            lock
        )
