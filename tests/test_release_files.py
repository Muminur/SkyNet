"""scripts/ci/release_files.py: exactly the three downloads and SHA256SUMS.txt
reach a release, and release.yml publishes only what it gathered and checked."""

from __future__ import annotations

import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("release_files", ROOT / "scripts" / "ci" / "release_files.py")
release_files = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release_files)


def make(dist: Path, names: list[str], sums: dict[str, str] | None = None) -> Path:
    dist.mkdir(parents=True)
    for name in names:
        (dist / name).write_bytes(name.encode())
    if sums is None:
        sums = {n: hashlib.sha256(n.encode()).hexdigest() for n in names}
    (dist / "SHA256SUMS.txt").write_text("".join(f"{d}  {n}\n" for n, d in sums.items()), newline="\n")
    return dist


RELEASE = ["SkyNet-Setup.exe", "SkyNet-macOS.dmg", "SkyNet-linux-x86_64.AppImage"]


def test_the_expected_release_passes(tmp_path, capsys):
    dist = make(tmp_path / "dist", RELEASE)
    assert release_files.problems(dist) == []
    assert release_files.main(["check", str(dist)]) == 0
    assert "release files: ok" in capsys.readouterr().out


@pytest.mark.parametrize(
    "extra",
    [
        "skynet-logo-light.png",
        "build.log",
        "SkyNet-0.2.0-x64.msi",  # inside the setup, never beside it
        "SkyNet-Setup-Offline.exe",  # the owner publishes one installer
        "SkyNet.dmg",  # the build's name, not the release's
        "SHA256SUMS",
    ],
)
def test_any_other_file_fails(tmp_path, extra):
    dist = make(tmp_path / "dist", RELEASE + [extra])
    assert f"not a release file: {extra}" in release_files.problems(dist)
    assert release_files.main(["check", str(dist)]) == 1


def test_a_subfolder_fails(tmp_path):
    dist = make(tmp_path / "dist", RELEASE)
    (dist / "assets").mkdir()
    assert "not a release file: assets" in release_files.problems(dist)


@pytest.mark.parametrize("gone", RELEASE)
def test_a_release_with_a_platform_missing_fails(tmp_path, gone):
    dist = make(tmp_path / "dist", [n for n in RELEASE if n != gone])
    assert release_files.problems(dist) == [f"{gone} is missing"]


def test_sha256sums_must_match_the_files_exactly(tmp_path):
    good = {n: hashlib.sha256(n.encode()).hexdigest() for n in RELEASE}
    assert "SHA256SUMS.txt does not list SkyNet-Setup.exe" in release_files.problems(make(tmp_path / "a", RELEASE, {}))
    wrong = dict(good, **{"SkyNet-macOS.dmg": "0" * 64})
    assert release_files.problems(make(tmp_path / "b", RELEASE, wrong)) == [
        "SHA256SUMS.txt has the wrong SHA-256 for SkyNet-macOS.dmg"
    ]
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


@pytest.fixture
def parts(tmp_path):
    for build, name in release_files.BUILDS.items():
        make(tmp_path / "parts" / build, [name])
    return tmp_path / "parts"


def test_gather_writes_one_checksum_file_for_all_three(tmp_path, parts):
    dist = tmp_path / "dist"
    assert release_files.main(["gather", str(parts), str(dist)]) == 0
    assert {p.name for p in dist.iterdir()} == release_files.ALLOWED
    lines = (dist / "SHA256SUMS.txt").read_bytes().decode().split("\n")
    assert lines == [f"{hashlib.sha256(n.encode()).hexdigest()}  {n}" for n in RELEASE] + [""]


@pytest.mark.parametrize("build", list(release_files.BUILDS))
def test_gather_is_all_or_nothing(tmp_path, parts, build):
    """A build that is missing, damaged on the way, or brings an extra file
    leaves no release folder at all."""
    name, dist = release_files.BUILDS[build], tmp_path / "dist"
    (parts / build / name).write_bytes(b"changed after its checksum")
    assert release_files.gather(parts, dist) == [f"{build}: SHA256SUMS.txt has the wrong SHA-256 for {name}"]
    (parts / build / name).write_bytes(name.encode())
    (parts / build / "extra.txt").write_text("x")
    assert f"{build}: not a release file: extra.txt" in release_files.gather(parts, dist)
    shutil.rmtree(parts / build)
    assert release_files.main(["gather", str(parts), str(dist)]) == 1
    assert not dist.exists()


WORKFLOW = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
JOBS = dict(
    re.findall(r"^  ([a-z]+):\n(.*?)(?=^  (?:#.*\n  )*[a-z]+:\n|\Z)", WORKFLOW.split("\njobs:\n", 1)[1], re.M | re.S)
)
PUBLISHES = "github.event_name == 'push' || (github.event_name == 'workflow_dispatch' && !inputs.dry_run)"


def test_release_yml_has_the_jobs_these_tests_read():
    assert list(JOBS) == ["plan", "setup", "macos", "linux", "gather", "release"]


def test_the_downloads_have_the_names_the_installer_asks_for():
    script = (ROOT / "docs" / "install.sh").read_text(encoding="utf-8")
    for name in release_files.ALLOWED:
        assert re.search(rf"^[A-Z]+_NAME={re.escape(name)}$", script, re.M), name


def test_release_yml_releases_dist_only_after_the_check():
    job = JOBS["release"]
    assert not re.search(r"(?<![\w/.-])assets/", job), "the release job must not use assets/"
    check = job.index("python3 scripts/ci/release_files.py check dist")
    sums = job.index("sha256sum --check --strict SHA256SUMS.txt")
    for use in ("subject-path: dist/*", 'gh release upload "$TAG" dist/*', 'gh release create "$TAG" dist/*'):
        assert check < sums < job.index(use), use
    assert "path: dist" in job
    # Published files are never replaced: it stops when the release has any.
    assert "--clobber" not in job
    look, refuse = job.index("gh release view"), job.index("$TAG already has files")
    assert look < refuse < job.index('gh release upload "$TAG" dist/*')
    # Never makes a tag: it releases one that is there, with its own notes.
    assert "--verify-tag" in job and '--notes-file "docs/release-notes/$TAG.md"' in job
    # The tag must still be the commit the builds took.
    assert job.index('!= "$BUILT"') < job.index("actions/attest-build-provenance@")


def test_release_yml_publishes_all_builds_or_nothing():
    for build in release_files.BUILDS:
        assert "\n    needs: plan\n" in "\n" + JOBS[build], build
        assert "ref: ${{ needs.plan.outputs.commit }}" in JOBS[build], build
        assert f"          name: {build}\n          path: parts/{build}\n" in JOBS["gather"], build
    assert "    needs: [plan, setup, macos, linux]\n" in JOBS["gather"]
    assert "python3 scripts/ci/release_files.py gather parts dist" in JOBS["gather"]
    assert "    needs: [plan, gather]\n" in JOBS["release"]
    assert "          name: release\n          path: dist\n" in JOBS["release"]
    # A status function would run a job although one it needs failed.
    for name in ("gather", "release"):
        assert not re.search(r"always\(\)|failure\(\)|cancelled\(\)", JOBS[name]), name


def test_release_yml_never_publishes_a_dry_run_or_a_pull_request():
    assert f"\n    if: {PUBLISHES}\n" in "\n" + JOBS["release"]
    assert f"PUBLISH: ${{{{ {PUBLISHES} }}}}" in JOBS["plan"]
    assert re.search(r"\n      dry_run:\n(?:        .*\n)*?        default: true\n", WORKFLOW)
    assert 'versions.py --tag "$TAG"' in JOBS["plan"]
    for name, job in JOBS.items():
        if name != "release":
            assert "gh release" not in job and "attest" not in job, name


def test_release_yml_uploads_only_what_the_smoke_test_ran():
    setup = JOBS["setup"]
    build = setup.index("build-setup.ps1")
    smoke = setup.index("smoke-setup.ps1")
    assert "-OnlineOnly" in setup and build < smoke < setup.index("actions/upload-artifact@")
    uploaded = setup[setup.index("actions/upload-artifact@") :]
    assert "SkyNet-Setup.exe" in uploaded and "SHA256SUMS.txt" in uploaded
    # Only the release job may write, and it runs no build.
    assert ": write" not in WORKFLOW.split("\njobs:\n", 1)[0]
    for name, job in JOBS.items():
        assert (": write" in job) == (name == "release"), name
    assert not re.search(r"cargo|make |\./\.github/actions", JOBS["release"])
    assert "secrets." not in WORKFLOW


def test_run_scripts_take_no_text_from_expressions():
    """`${{ }}` inside a script is pasted in before the shell reads it; a tag or
    branch name could then be code. Values go through `env:`."""
    files = sorted((ROOT / ".github").rglob("*.yml"))
    assert len(files) >= 4
    for path in files:
        indent = None
        for i, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
            depth = len(line) - len(line.lstrip())
            if indent is not None and line.strip() and depth <= indent:
                indent = None
            run = re.match(r"^(\s*(?:- )?)run:", line)
            if run:
                indent = len(run.group(1))
            assert indent is None or "${{" not in line, f"{path.name}:{i}"


def test_both_actions_build_check_then_upload():
    for name, build, check, upload in (
        ("macos-dmg", "run: make dmg\n", "make dmg-check\n", "SkyNet-macOS.dmg"),
        ("linux-appimage", "run: make appimage-linux\n", "check-appimage.sh\n", "SkyNet-linux-x86_64.AppImage"),
    ):
        text = (ROOT / ".github" / "actions" / name / "action.yml").read_text(encoding="utf-8")
        assert text.index(build) < text.index(check) < text.rindex("actions/upload-artifact@"), name
        assert f"/{upload}\n" in text[text.rindex("actions/upload-artifact@") :], name
        assert "secrets" not in text and "|| true" not in text, name


def test_the_macos_build_says_it_is_unsigned():
    action = (ROOT / ".github" / "actions" / "macos-dmg" / "action.yml").read_text(encoding="utf-8")
    assert 'SKYNET_SIGN_ID: ""' in action and "SKYNET_EXPECT_SIGNATURE: adhoc" in action
    check = (ROOT / "scripts" / "check_dmg.sh").read_text(encoding="utf-8")
    assert "UNSIGNED BUILD" in check and "SKYNET_EXPECT_SIGNATURE" in check
    sys.path.insert(0, str(ROOT / "scripts"))
    try:
        import dmg_brain
    finally:
        sys.path.pop(0)
    empty = dict.fromkeys(re.findall(r'^        (SKYNET_\w+): ""$', action, re.M), "")
    assert len(empty) == 5
    for env in ({}, empty):
        plan = dmg_brain.plan(env)
        assert (plan["mode"], plan["identity"], plan["notary"]) == ("adhoc", "", [])
        assert "ad-hoc" in plan["why"] and "notarization skipped" in plan["why"]


# A stand-in for gh: logs each call, answers `release view` from the test.
FAKE_GH = """\
#!/bin/sh
echo "$*" >> "$LOG"
case "$*" in
  *"--json assets"*) [ "$HAVE" != none ] || exit 1; printf '%s\\n' "$HAVE" ;;
  *"--json isDraft"*) echo "$DRAFT" ;;
  "release upload"*) exit "$UPLOAD" ;;
esac
"""


@pytest.mark.skipif(os.name == "nt", reason="runs the workflow's bash script")
@pytest.mark.parametrize(
    "have, draft, upload, ok, calls",
    [
        ("none", "", 0, True, ["view", "create"]),
        ("", "false", 0, True, ["view", "view", "edit --draft", "upload", "edit --draft=false"]),
        ("", "true", 0, True, ["view", "view", "edit --draft", "upload"]),
        # Half an upload stays hidden.
        ("", "false", 1, False, ["view", "view", "edit --draft", "upload"]),
        ("SkyNet-Setup.exe", "false", 0, False, ["view"]),
    ],
)
def test_the_publish_step(tmp_path, have, draft, upload, ok, calls):
    script = textwrap.dedent(JOBS["release"].split("      - name: Publish\n", 1)[1].split("        run: |\n", 1)[1])
    gh = tmp_path / "bin" / "gh"
    gh.parent.mkdir()
    gh.write_text(FAKE_GH)
    gh.chmod(0o755)
    make(tmp_path / "dist", RELEASE)
    env = dict(
        os.environ,
        PATH=f"{gh.parent}{os.pathsep}{os.environ['PATH']}",
        TAG="v1.2.3",
        LOG=str(tmp_path / "log"),
        HAVE=have,
        DRAFT=draft,
        UPLOAD=str(upload),
    )
    # GitHub runs `run:` steps with bash -e.
    done = subprocess.run(["bash", "-e", "-c", script], cwd=tmp_path, env=env, capture_output=True, text=True)
    assert (done.returncode == 0) == ok, done.stdout + done.stderr
    log = (tmp_path / "log").read_text().splitlines()
    short = [re.sub(r"^release (\w+) v1\.2\.3", r"\1", line) for line in log]
    assert [s if s.startswith("edit") else s.split()[0] for s in short] == calls
    for line in log:
        if line.startswith(("release create", "release upload")):
            assert all(f"dist/{name}" in line for name in release_files.ALLOWED)
