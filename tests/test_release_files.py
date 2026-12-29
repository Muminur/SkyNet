"""scripts/ci/release_files.py: exactly the three downloads, SHA256SUMS.txt and
the update manifest reach a release, and release.yml publishes only what it gathered and checked."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import re
import shutil
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("release_files", ROOT / "scripts" / "ci" / "release_files.py")
release_files = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release_files)
sys.path.insert(0, str(Path(__file__).parent))
import fake_github  # noqa: E402

from skynet import update  # noqa: E402


TAG, PUBLISHED = "v1.2.3", "2026-12-20T10:00:00Z"
MANIFEST = "skynet-update.json"


def make(dist: Path, names: list[str], sums: dict[str, str] | None = None) -> Path:
    """A folder with these files and their checksums; the update manifest too,
    if it can be written for them."""
    dist.mkdir(parents=True)
    for name in names:
        (dist / name).write_bytes(name.encode())
    if sums is None:
        sums = {n: hashlib.sha256(n.encode()).hexdigest() for n in names}
    (dist / "SHA256SUMS.txt").write_text("".join(f"{d}  {n}\n" for n, d in sums.items()), newline="\n")
    try:
        (dist / MANIFEST).write_bytes(release_files.update_key.manifest(TAG, PUBLISHED, dist))
    except (OSError, release_files.update_key.Refused):
        (dist / MANIFEST).write_bytes(b"{}")
    return dist


def make_part(part: Path, name: str) -> None:
    (make(part, [name]) / MANIFEST).unlink()  # a build writes none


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
        make_part(tmp_path / "parts" / build, name)
    return tmp_path / "parts"


def gather(parts: Path, dist: Path) -> int:
    return release_files.main(["gather", str(parts), str(dist), "--tag", TAG, "--published", PUBLISHED])


def test_gather_writes_one_checksum_file_for_all_three(tmp_path, parts):
    dist = tmp_path / "dist"
    assert gather(parts, dist) == 0
    assert {p.name for p in dist.iterdir()} == release_files.ALLOWED
    lines = (dist / "SHA256SUMS.txt").read_bytes().decode().split("\n")
    assert lines == [f"{hashlib.sha256(n.encode()).hexdigest()}  {n}" for n in RELEASE] + [""]


def test_gather_writes_a_manifest_whose_hashes_equal_dist(tmp_path, parts):
    dist = tmp_path / "dist"
    assert gather(parts, dist) == 0
    raw = (dist / MANIFEST).read_bytes()
    said = update.parse_manifest(raw)  # as the brain and the app read it
    assert (said.version, said.tag, said.published) == ("1.2.3", TAG, PUBLISHED)
    assert said.notes_url == "https://github.com/Muminur/SkyNet/releases/tag/v1.2.3"
    got = {a.name: (a.sha256, a.size) for a in said.assets.values()}
    assert got == {n: (hashlib.sha256((dist / n).read_bytes()).hexdigest(), len(n)) for n in RELEASE}
    assert {p: a.name for p, a in said.assets.items()} == fake_github.NAMES
    # Exactly the fields of the reference that the app's tests use.
    want = fake_github.manifest_for("1.2.3", {p: n.encode() for p, n in fake_github.NAMES.items()})
    assert json.loads(raw) == want | {"published": PUBLISHED}


def test_two_gathers_of_one_tag_give_the_same_manifest(tmp_path, parts):
    assert gather(parts, tmp_path / "a") == gather(parts, tmp_path / "b") == 0
    assert (tmp_path / "a" / MANIFEST).read_bytes() == (tmp_path / "b" / MANIFEST).read_bytes()


@pytest.mark.parametrize(
    "old, new, why",
    [
        ('"size": 16', '"size": 17', "does not say the same as the files"),
        ('"publisher": null', '"publisher": "Somebody"', "does not say the same as the files"),
        ("releases/tag/v1.2.3", "releases/tag/v1.2.4", "does not say the same as the files"),
        ('"schema": 1', '"schema": 2', "schema 2"),
    ],
)
def test_a_manifest_that_does_not_fit_the_files_fails(tmp_path, old, new, why):
    dist = make(tmp_path / "dist", RELEASE)
    text = (dist / MANIFEST).read_text()
    assert old in text
    (dist / MANIFEST).write_text(text.replace(old, new, 1), newline="\n")
    (problem,) = release_files.problems(dist)
    assert MANIFEST in problem and why in problem


def test_a_release_without_its_manifest_or_with_a_signature_fails(tmp_path):
    """No signature comes from GitHub Actions: there is no key there."""
    dist = make(tmp_path / "dist", RELEASE)
    (dist / f"{MANIFEST}.sig").write_text("x")
    assert f"not a release file: {MANIFEST}.sig" in release_files.problems(dist)
    (dist / f"{MANIFEST}.sig").unlink()
    (dist / MANIFEST).unlink()
    assert release_files.problems(dist) == [f"{MANIFEST} is missing"]


@pytest.mark.parametrize("build", list(release_files.BUILDS))
def test_gather_is_all_or_nothing(tmp_path, parts, build):
    """A build that is missing, damaged on the way, or brings an extra file
    leaves no release folder at all."""
    name, dist = release_files.BUILDS[build], tmp_path / "dist"
    (parts / build / name).write_bytes(b"changed after its checksum")
    assert release_files.gather(parts, dist, TAG, PUBLISHED) == [
        f"{build}: SHA256SUMS.txt has the wrong SHA-256 for {name}"
    ]
    (parts / build / name).write_bytes(name.encode())
    (parts / build / "extra.txt").write_text("x")
    assert f"{build}: not a release file: extra.txt" in release_files.gather(parts, dist, TAG, PUBLISHED)
    shutil.rmtree(parts / build)
    assert gather(parts, dist) == 1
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
    for name in release_files.ALLOWED - {MANIFEST}:
        assert re.search(rf"^[A-Z]+_NAME={re.escape(name)}$", script, re.M), name


def test_release_yml_releases_dist_only_after_the_check():
    job = JOBS["release"]
    assert "          name: release\n          path: dist\n" in job
    # The tag is still the commit that was built; the files are the release's;
    # GitHub can take them; only then an attestation, and only then publishing.
    steps = (
        '!= "$BUILT"',
        "python3 scripts/ci/release_files.py check dist",
        "sha256sum --check --strict SHA256SUMS.txt",
        "python3 scripts/ci/release.py ready dist",
        "subject-path: dist/*",
        "python3 scripts/ci/release.py publish dist",
    )
    places = [job.index(step) for step in steps]
    assert places == sorted(places)


def test_release_yml_runs_from_the_commit_of_the_run():
    """The attestation names the run's commit and ref, so the builds take that
    commit; there is no input that could name another."""
    assert "ref: ${{ github.sha }}\n          fetch-depth: 0\n" in JOBS["plan"]
    assert "run: python3 scripts/ci/release.py plan" in JOBS["plan"]
    inputs = WORKFLOW.split("    inputs:\n", 1)[1].split("  pull_request:\n", 1)[0]
    assert re.findall(r"^      (\w+):", inputs, re.M) == ["dry_run"]


def test_release_yml_publishes_all_builds_or_nothing():
    for build in release_files.BUILDS:
        assert "\n    needs: plan\n" in "\n" + JOBS[build], build
        assert "ref: ${{ needs.plan.outputs.commit }}" in JOBS[build], build
        assert f"          name: {build}\n          path: parts/{build}\n" in JOBS["gather"], build
    assert "    needs: [plan, setup, macos, linux]\n" in JOBS["gather"]
    assert 'python3 scripts/ci/release_files.py gather parts dist --tag "v$VERSION"' in JOBS["gather"]
    assert "    needs: [plan, gather]\n" in JOBS["release"]
    # A status function would run a job although one it needs failed.
    for name in ("gather", "release"):
        assert not re.search(r"always\(\)|failure\(\)|cancelled\(\)", JOBS[name]), name


def test_release_yml_never_publishes_a_dry_run_or_a_pull_request():
    assert f"\n    if: {PUBLISHES}\n" in "\n" + JOBS["release"]
    assert f"PUBLISH: ${{{{ {PUBLISHES} }}}}" in JOBS["plan"]
    assert re.search(r"\n      dry_run:\n(?:        .*\n)*?        default: true\n", WORKFLOW)
    for name, job in JOBS.items():
        if name != "release":
            assert "release.py publish" not in job and "attest" not in job, name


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
    assert 'SKYNET_SIGN_ID: ""' in action
    # The step that runs the check asks for it, and the release uses that step.
    (step,) = [s for s in action.split("\n    - ") if "make dmg-check" in s]
    assert "\n        SKYNET_EXPECT_SIGNATURE: adhoc\n" in step and "\n      if:" not in step
    assert "      - uses: ./.github/actions/macos-dmg" in JOBS["macos"]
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
