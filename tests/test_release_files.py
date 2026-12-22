"""scripts/ci/release_files.py: only the Windows setup and SHA256SUMS.txt
reach a release, and release.yml checks dist/ before uploading it."""

from __future__ import annotations

import hashlib
import importlib.util
import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("release_files", ROOT / "scripts" / "ci" / "release_files.py")
release_files = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release_files)


def make(dist: Path, names: list[str], sums: dict[str, str] | None = None) -> Path:
    dist.mkdir()
    for name in names:
        (dist / name).write_bytes(name.encode())
    if sums is None:
        sums = {n: hashlib.sha256(n.encode()).hexdigest() for n in names}
    (dist / "SHA256SUMS.txt").write_text("".join(f"{d}  {n}\n" for n, d in sums.items()), newline="\n")
    return dist


RELEASE = ["SkyNet-Setup.exe"]


def test_the_expected_release_passes(tmp_path, capsys):
    dist = make(tmp_path / "dist", RELEASE)
    assert release_files.problems(dist) == []
    assert release_files.main(["x", str(dist)]) == 0
    assert "release files: ok" in capsys.readouterr().out


@pytest.mark.parametrize(
    "extra",
    [
        "skynet-logo-light.png",
        "build.log",
        "SkyNet-0.2.0-x64.msi",  # inside the setup, never beside it
        "SkyNet-Setup-Offline.exe",  # the owner publishes one installer
        "SkyNet-macOS.dmg",
        "SHA256SUMS",
    ],
)
def test_any_other_file_fails(tmp_path, extra):
    dist = make(tmp_path / "dist", RELEASE + [extra])
    assert f"not a release file: {extra}" in release_files.problems(dist)
    assert release_files.main(["x", str(dist)]) == 1


def test_a_subfolder_fails(tmp_path):
    dist = make(tmp_path / "dist", RELEASE)
    (dist / "assets").mkdir()
    assert "not a release file: assets" in release_files.problems(dist)


def test_no_installer_fails(tmp_path):
    assert "no installer in the release" in release_files.problems(make(tmp_path / "dist", []))


def test_sha256sums_must_match_the_files_exactly(tmp_path):
    good = {n: hashlib.sha256(n.encode()).hexdigest() for n in RELEASE}
    assert "SHA256SUMS.txt does not list SkyNet-Setup.exe" in release_files.problems(make(tmp_path / "a", RELEASE, {}))
    wrong = {"SkyNet-Setup.exe": "0" * 64}
    assert "SHA256SUMS.txt has the wrong SHA-256 for SkyNet-Setup.exe" in release_files.problems(
        make(tmp_path / "b", RELEASE, wrong)
    )
    ghost = dict(good, **{"SkyNet-Setup-Offline.exe": "0" * 64})
    assert "SHA256SUMS.txt lists SkyNet-Setup-Offline.exe, which is not in the release" in release_files.problems(
        make(tmp_path / "c", RELEASE, ghost)
    )
    dist = make(tmp_path / "d", RELEASE)
    (dist / "SHA256SUMS.txt").unlink()
    assert "SHA256SUMS.txt is missing" in release_files.problems(dist)


def test_binary_mode_lines_are_read(tmp_path):
    dist = make(tmp_path / "dist", RELEASE)
    text = (dist / "SHA256SUMS.txt").read_text().replace("  ", " *")
    (dist / "SHA256SUMS.txt").write_text(text)
    assert release_files.problems(dist) == []


WORKFLOW = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")


def test_release_yml_releases_dist_only_after_the_check():
    job = WORKFLOW.split("\n  release:\n", 1)[1]
    assert not re.search(r"(?<![\w/.-])assets/", job), "the release job must not use assets/"
    check = job.index("python3 scripts/ci/release_files.py dist")
    sums = job.index("sha256sum --check --strict SHA256SUMS.txt")
    for use in ("subject-path: dist/*", 'gh release upload "$TAG" dist/*', 'gh release create "$TAG" dist/*'):
        assert check < sums < job.index(use), use
    assert "path: dist" in job
    # Published files are never replaced: it stops when the release has any.
    assert "--clobber" not in job
    look, refuse = job.index("gh release view"), job.index("exit 1")
    assert look < refuse < job.index('gh release upload "$TAG" dist/*')
    # Never makes a tag: it releases one that is there, with its own notes.
    assert "--verify-tag" in job and '--notes-file "docs/release-notes/$TAG.md"' in job


def test_release_yml_uploads_only_what_the_smoke_test_ran():
    setup, release = WORKFLOW.split("\n  setup:\n", 1)[1].split("\n  release:\n", 1)
    build = setup.index("build-setup.ps1")
    smoke = setup.index("smoke-setup.ps1")
    assert "-OnlineOnly" in setup and build < smoke < setup.index("actions/upload-artifact@")
    uploaded = setup[setup.index("actions/upload-artifact@") :]
    for name in release_files.ALLOWED:
        assert name in uploaded
    assert "needs: setup" in release
    # Only the release job may write, and it runs no build.
    assert "write" not in WORKFLOW.split("\njobs:\n", 1)[0] and ": write" not in setup
    assert "cargo" not in release and "secrets." not in WORKFLOW
