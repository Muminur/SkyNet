"""scripts/ci/release_files.py: exactly the three downloads, SHA256SUMS.txt and
the update manifest reach a release, and release.yml publishes only what it gathered and checked."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import re
import shutil
import subprocess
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


def pins(dist: Path) -> list[str]:
    """What the gather job tells the release job."""
    of = {n: hashlib.sha256((dist / n).read_bytes()).hexdigest() for n in ("SHA256SUMS.txt", MANIFEST)}
    return ["--sums-sha256", of["SHA256SUMS.txt"], "--manifest-sha256", of[MANIFEST]]


def test_the_expected_release_passes(tmp_path, capsys):
    dist = make(tmp_path / "dist", RELEASE)
    assert release_files.problems(dist) == []
    assert release_files.main(["check", str(dist), *pins(dist)]) == 0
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
    assert release_files.main(["check", str(dist), *pins(dist)]) == 1


def test_a_release_that_somebody_swapped_whole_is_refused(tmp_path, capsys):
    """Right in itself, but not what the gather job made: any job of the run could
    write the artifact. The checksums and the manifest inside it prove nothing."""
    ours, theirs = make(tmp_path / "ours", RELEASE), make(tmp_path / "theirs", RELEASE)
    (theirs / "SkyNet-macOS.dmg").write_bytes(b"another, unsigned")
    sums = "".join(f"{hashlib.sha256((theirs / n).read_bytes()).hexdigest()}  {n}\n" for n in RELEASE)
    (theirs / "SHA256SUMS.txt").write_text(sums, newline="\n")
    (theirs / MANIFEST).write_bytes(release_files.update_key.manifest(TAG, PUBLISHED, theirs))
    assert release_files.problems(theirs) == []
    assert release_files.main(["check", str(theirs), *pins(ours)]) == 1
    said = capsys.readouterr().out
    assert "SHA256SUMS.txt is not the one that the gather job made" in said
    assert f"{MANIFEST} is not the one that the gather job made" in said


@pytest.mark.parametrize("name", [*RELEASE, "SHA256SUMS.txt", MANIFEST])
def test_every_file_of_a_release_is_tied_to_the_gather_job(tmp_path, name):
    dist = make(tmp_path / "dist", RELEASE)
    told = pins(dist)
    with (dist / name).open("ab") as f:
        f.write(b" ")
    assert release_files.main(["check", str(dist), *told]) == 1
    (dist / name).unlink()
    assert release_files.main(["check", str(dist), *told]) == 1


@pytest.mark.parametrize("told", ["", "0" * 63, "x" * 64])
@pytest.mark.parametrize("which", [1, 3])
def test_a_checksum_that_the_gather_job_did_not_tell_is_refused(tmp_path, capsys, told, which):
    """An output that is not set is an empty text."""
    dist = make(tmp_path / "dist", RELEASE)
    args = pins(dist)
    args[which] = told
    assert release_files.main(["check", str(dist), *args]) == 1
    assert "the gather job did not say" in capsys.readouterr().out
    del args[which - 1 : which + 1]
    with pytest.raises(SystemExit):
        release_files.main(["check", str(dist), *args])


def test_gather_tells_what_it_made(tmp_path, parts, monkeypatch):
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "output"))
    dist = tmp_path / "dist"
    assert gather(parts, dist) == 0
    _, sums, _, manifest = pins(dist)
    assert (tmp_path / "output").read_text() == f"sums_sha256={sums}\nmanifest_sha256={manifest}\n"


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
    re.findall(r"^  ([a-z-]+):\n(.*?)(?=^  (?:#.*\n  )*[a-z-]+:\n|\Z)", WORKFLOW.split("\njobs:\n", 1)[1], re.M | re.S)
)
PUBLISHES = "github.event_name == 'push' || (github.event_name == 'workflow_dispatch' && !inputs.dry_run)"


def test_release_yml_has_the_jobs_these_tests_read():
    assert list(JOBS) == ["plan", "setup", "macos-app", "macos", "macos-check", "linux", "gather", "release"]
    assert {
        re.search(r"^    name: (.+)$", job, re.M).group(1) for job in JOBS.values()
    } == release_files.update_key.JOBS


def test_the_downloads_have_the_names_the_installer_asks_for():
    script = (ROOT / "docs" / "install.sh").read_text(encoding="utf-8")
    for name in release_files.ALLOWED - {MANIFEST}:
        assert re.search(rf"^[A-Z]+_NAME={re.escape(name)}$", script, re.M), name


def test_release_yml_releases_dist_only_after_the_check():
    job = JOBS["release"]
    assert "          name: release\n          path: dist\n" in job
    # The tag is still the commit that was built; the files are the gather job's;
    # GitHub can take them; only then an attestation, and only then publishing.
    steps = (
        '!= "$BUILT"',
        "python3 scripts/ci/release_files.py check dist --sums-sha256",
        "sha256sum --check --strict SHA256SUMS.txt",
        "python3 scripts/ci/release.py ready dist",
        "subject-path: dist/*",
        "python3 scripts/ci/release.py publish dist",
    )
    places = [job.index(step) for step in steps]
    assert places == sorted(places)
    # No script of the tag's commit runs before that commit is known to be the
    # built one. The files are checked right after the download, by what gather said.
    checkout, tag, download, check, *_ = steps_of("release")
    assert "actions/checkout@" in checkout and "actions/download-artifact@" in download
    assert "git rev-parse HEAD" in tag and "scripts/" not in tag
    for output, option in (("sums_sha256", "--sums-sha256"), ("manifest_sha256", "--manifest-sha256")):
        name = output.upper()
        # For the whole job: release.py looks again before it publishes.
        assert f"\n      {name}: ${{{{ needs.gather.outputs.{output} }}}}\n" in JOBS["release"].split("    steps:")[0]
        assert f'{option} "${name}"' in check
        assert f"      {output}: ${{{{ steps.gather.outputs.{output} }}}}\n" in JOBS["gather"]
    assert "\n        id: gather\n" in JOBS["gather"]


def test_release_yml_runs_from_the_commit_of_the_run():
    """The attestation names the run's commit and ref, so the builds take that
    commit; there is no input that could name another."""
    assert "ref: ${{ github.sha }}\n          fetch-depth: 0\n" in JOBS["plan"]
    assert "run: python3 scripts/ci/release.py plan" in JOBS["plan"]
    inputs = WORKFLOW.split("    inputs:\n", 1)[1].split("  pull_request:\n", 1)[0]
    assert re.findall(r"^      (\w+):", inputs, re.M) == ["dry_run"]


def test_release_yml_publishes_all_builds_or_nothing():
    for build in release_files.BUILDS:
        first = "macos-app" if build == "macos" else build
        assert "\n    needs: plan\n" in "\n" + JOBS[first], build
        assert "ref: ${{ needs.plan.outputs.commit }}" in JOBS[build], build
        assert f"          name: {build}\n          path: parts/{build}\n" in JOBS["gather"], build
    assert "    needs: [plan, setup, macos, macos-check, linux]\n" in JOBS["gather"]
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


SIGNING = importlib.util.spec_from_file_location("macos_signing", ROOT / "scripts" / "ci" / "macos_signing.py")
macos_signing = importlib.util.module_from_spec(SIGNING)
SIGNING.loader.exec_module(macos_signing)


PYTHON = "3.13.17"


def steps_of(job: str) -> list[str]:
    return re.split(r"\n(?=      - )", JOBS[job].split("    steps:\n", 1)[1])


def test_only_a_published_tag_gets_the_signing_secrets():
    """They are the environment's, and only the job that signs a release enters it."""
    job = JOBS["macos"]
    assert f"\n    environment: ${{{{ ({PUBLISHES}) && 'release' || '' }}}}\n" in job
    assert f"\n      PUBLISH: ${{{{ {PUBLISHES} }}}}\n" in job
    named = re.findall(r"^          (\w+): \$\{\{ env\.PUBLISH == 'true' && secrets\.(\w+) \|\| '' \}\}$", job, re.M)
    assert [name for name, _ in named] == [secret for _, secret in named] == list(macos_signing.NAMES)
    assert len([s for s in steps_of("macos") if "secrets." in s]) == 1, "one step of it"
    # Nowhere else in the workflows, and no way to hand all of them on.
    texts = {p: p.read_text(encoding="utf-8") for p in (ROOT / ".github").rglob("*.yml")}
    assert sum(len(re.findall(r"\bsecrets\b\s*[.\[]", t)) for t in texts.values()) == len(named) == 6
    assert "toJSON(secrets" not in str(texts) and "secrets: inherit" not in str(texts)
    assert WORKFLOW.count("\n    environment:") == 1 and "pull_request_target" not in WORKFLOW


def test_the_job_that_signs_builds_nothing_and_starts_nothing_of_the_app():
    build, sign, check = (JOBS[name] for name in ("macos-app", "macos", "macos-check"))
    # Each on a machine of its own, from a fresh checkout of the commit.
    for job in (build, sign, check):
        assert "\n    runs-on: macos-26" in job and "ref: ${{ needs.plan.outputs.commit }}" in job
        assert "actions/cache" not in job
    runs = re.findall(r"^        run: (.*(?:\n          .*)*)", sign, re.M)
    assert [run.splitlines()[0] for run in runs] == [
        "|",
        'python3 scripts/ci/macos_app.py unpack app-from-build/SkyNet.app.tar build/dmg/stage --sha256 "$SHA256"',
        "python3 scripts/ci/macos_signing.py run -- scripts/build_dmg.sh --finish",
        "python3 scripts/ci/macos_signing.py cleanup",
        "|",
    ]
    # The exact Python: another build of it would be downloaded code beside the certificate.
    assert re.findall(r'python-version: "(.+)"', sign) == [PYTHON]
    assert f"Python {PYTHON}" in (ROOT / "CONTRIBUTING.md").read_text(encoding="utf-8")
    assert "check_dmg" not in sign and "make " not in sign and "pip" not in sign and "./.github/actions" not in sign
    used = re.findall(r"uses: ([\w/-]+)@", sign)
    assert used == ["actions/checkout", "actions/setup-python", "actions/download-artifact", "actions/upload-artifact"]
    # Said while there is time to change the version: on a dry run too.
    assert '"$RUNNER_TOOL_CACHE/Python/$VERSION"' in sign and f'VERSION: "{PYTHON}"' in sign and "::warning::" in sign
    # Before the secrets come: the app the build job made, by its checksum.
    assert "SHA256: ${{ needs.macos-app.outputs.sha256 }}" in sign
    assert "sha256: ${{ steps.pack.outputs.sha256 }}" in build
    assert "scripts/build_dmg.sh --stage\n" in build
    unpack, signing, clean = (
        next(i for i, s in enumerate(steps_of("macos")) if x in s) for x in (" unpack ", " run -- ", "cleanup")
    )
    assert unpack < signing and clean == signing + 1 and "\n        if: always()\n" in steps_of("macos")[clean]


def test_signing_is_all_or_nothing():
    """The signing job says what it made, and the check wants exactly that."""
    sign, check, gather = (JOBS[name] for name in ("macos", "macos-check", "gather"))
    for name in ("signature", "team_id"):
        assert f"      {name}: ${{{{ steps.sign.outputs.{name} }}}}\n" in sign
    assert "SKYNET_EXPECT_SIGNATURE: ${{ needs.macos.outputs.signature }}\n" in check
    assert "SKYNET_EXPECT_TEAM: ${{ needs.macos.outputs.team_id }}\n" in check
    assert "scripts/check_dmg.sh dist/macos/SkyNet-macOS.dmg\n" in check
    # The check runs the app. So what is released is what was signed, not what the check has.
    assert "sha256: ${{ steps.name.outputs.sha256 }}" in sign and "SHA256: ${{ needs.macos.outputs.sha256 }}" in check
    assert "DMG_SHA256: ${{ needs.macos.outputs.sha256 }}" in gather
    assert re.findall(r"name: (macos[\w-]*)\n          path", check) == ["macos", "macos-logs"]


def test_each_download_is_the_file_that_its_own_job_made():
    """Any job of a run can write an artifact, also one that starts downloaded code."""
    gather = JOBS["gather"]
    for build, name in release_files.BUILDS.items():
        given = rf"^          (\w+): \$\{{\{{ needs\.{build}\.outputs\.sha256 \}}\}}$"
        (variable,) = re.findall(given, gather, re.M)
        assert f"\n          ${variable}  parts/{build}/{name}\n" in gather
        assert "      sha256: ${{ steps." in JOBS[build], build
    assert gather.index("sha256sum --check --strict") < gather.index("release_files.py gather")
    action = (ROOT / ".github/actions/linux-appimage/action.yml").read_text(encoding="utf-8")
    assert "value: ${{ steps.name.outputs.sha256 }}" in action and "\n      id: name\n" in action


UNSIGNED = {"docs/install.sh": "is an unsigned preview", "README.md": "The app is unsigned"}


def outdated(team: str) -> list[str]:
    """The texts for users that are wrong once a team signs the Mac app."""
    return [f for f, text in UNSIGNED.items() if text in (ROOT / f).read_text(encoding="utf-8")] if team else []


def test_the_texts_for_users_say_whether_the_mac_app_is_signed():
    """Red with the pull request that fills in packaging/macos/team-id: change them
    there, and let docs/install.sh leave the quarantine flag alone."""
    assert outdated(macos_signing.expected_team()) == []
    if not macos_signing.expected_team():
        assert outdated("TESTTEAM01") == list(UNSIGNED), "this test would find them"
        assert "xattr -dr com.apple.quarantine" in (ROOT / "docs/install.sh").read_text(encoding="utf-8")


def test_the_manifest_names_the_team_that_signed_the_mac_app(tmp_path, parts):
    """A signed Mac app installs no update that names another team, or none."""
    args = ["gather", str(parts), "--tag", TAG, "--published", PUBLISHED]
    for team, want in (("TESTTEAM01", "TESTTEAM01"), ("", None)):
        dist = tmp_path / f"dist{team}"
        assert release_files.main([*args[:2], str(dist), *args[2:], "--team-id", team]) == 0
        assert update.parse_manifest((dist / MANIFEST).read_bytes()).assets["macos-arm64"].team_id == want
        assert release_files.main(["check", str(dist), *pins(dist)]) == 0
    assert "TEAM_ID: ${{ needs.macos.outputs.team_id }}" in JOBS["gather"] and '--team-id "$TEAM_ID"' in JOBS["gather"]
    assert "      team_id: ${{ steps.sign.outputs.team_id }}\n" in JOBS["macos"]


# ---------------------------------------------------------------- code signing on Windows
WINDOWS = ROOT / "packaging" / "windows"
SIGN = (WINDOWS / "sign.ps1").read_text(encoding="utf-8")


def in_order(text: str, *steps: str) -> bool:
    places = [text.index(step) for step in steps]
    return places == sorted(places)


def test_signing_order_is_exes_msi_engine_bundle():
    """Each goes into the next one, and a signature covers what is inside."""
    msi = (ROOT / "clients" / "scripts" / "build-msi.ps1").read_text(encoding="utf-8")
    assert in_order(
        msi,
        "Copy-Item $brainExe (Join-Path $stage 'skynet-brain.exe')",
        "& $sign -Mode $Signing -Files $appExe, (Join-Path $stage 'skynet-brain.exe')",
        "if ($NoMsi) {\n    Write-Host",
        "Invoke-Checked 'wix build' 'wix' $wixArgs",
        "& $sign -Mode $Signing -Files $msi",
        "$hash = (Get-FileHash -Algorithm SHA256 $msi).Hash",
    )
    setup = (WINDOWS / "build-setup.ps1").read_text(encoding="utf-8")
    assert in_order(
        setup,
        "'-Speech', '-Signing', $Signing)",
        "$code = Set-PackageCode $modelMsi",  # it writes to the file
        "& $sign -Mode $Signing -Files $modelMsi",
        'Invoke-Checked "wix build ($($variant.Name))"',
        "& $sign -Mode $Signing -Bundle $exe",
        "Copy-Item $exe (Join-Path $dist $variant.Name)",
        "$all = @('skynet.exe', 'skynet-brain.exe'",
        "& $sign -Mode $Signing -Check -Files $all",
        "$sums = $built",
    )
    assert "+ @($appMsi, $modelMsi) + @($built | ForEach-Object { $_.FullName })" in setup
    bundle = SIGN.split("function Add-BundleSignature {", 1)[1].split("\n}\n", 1)[0]
    assert in_order(bundle, "wix burn detach", "Add-Signature $engine", "wix burn reattach", "Add-Signature $whole")
    for script in (msi, setup):
        assert "[ValidateSet('none', 'test')][string]$Signing = 'none'" in script


def test_the_trial_checks_what_is_installed_and_what_windows_keeps():
    smoke = (ROOT / "scripts" / "ci" / "smoke-setup.ps1").read_text(encoding="utf-8")
    files = "$Setup, $Msi, $ModelMsi, $app, $brain, $kept, $keptMsi[0].FullName"
    assert f"& $sign -Mode $Signing -Check -Files {files}" in smoke
    assert smoke.count("Assert-Installed $Version\nAssert-SignedAlike\n") == 2  # a first install, and an upgrade


def test_a_published_release_is_never_built_in_test_mode():
    """Three locks: the workflow asks for it on a pull request only, sign.ps1
    refuses every other run, and release.py refuses such a setup."""
    assert WORKFLOW.count("&& 'test' ||") == 1
    assert "      SIGNING: ${{ github.event_name == 'pull_request' && 'test' || 'none' }}\n" in JOBS["setup"]
    assert "pull_request" not in PUBLISHES
    assert JOBS["setup"].count("-Signing $env:SIGNING") == 2
    tried = JOBS["setup"].split("-Mode test -SelfTest", 1)[0].rsplit("      - name:", 1)[1]
    assert "        if: github.event_name == 'pull_request'\n" in tried and WORKFLOW.count("-Mode test") == 1
    # Before a certificate is made, and no other line makes one.
    assert SIGN.count("New-SelfSignedCertificate") == 1
    assert in_order(SIGN, "    if ($Mode -eq 'test') {\n        Assert-DryRun\n", "New-SelfSignedCertificate")
    release = (ROOT / "scripts" / "ci" / "release.py").read_text(encoding="utf-8")
    name = re.search(r"^\$TestSigner = '(.+)'$", SIGN, re.M).group(1)
    assert f'TEST_SIGNER = b"{name}"' in release
    # The trial looks for the same name in a setup that was really signed.
    smoke = (ROOT / "scripts" / "ci" / "smoke-setup.ps1").read_text(encoding="utf-8")
    assert "'(?m)^TEST_SIGNER = b\"(.+)\"'" in smoke and "Assert-NameInSetup\n" in smoke


def test_no_certificate_is_ever_trusted_or_left():
    scripts = [*WINDOWS.glob("*.ps1"), *(ROOT / "scripts" / "ci").glob("*.ps1"), ROOT / "clients/scripts/build-msi.ps1"]
    for path in scripts:
        text = path.read_text(encoding="utf-8")
        assert not re.search(
            r"Import-(Pfx)?Certificate|certutil|X509Store|(Trusted)?Root\b.*Cert|Cert:.*Root", text, re.I
        )
        assert not re.search(r"\bTrustedPublisher\b|AuthRoot|Export-PfxCertificate", text, re.I), path.name
    assert re.findall(r"CertStoreLocation = '(.+)'", SIGN) == [r"Cert:\CurrentUser\My"]
    after = SIGN[SIGN.index("$certificate = New-SelfSignedCertificate") :]
    steps = ("try {", "} finally {", "try {", "-DeleteKey", "} finally {", "Get-TestCertificate | Remove-Item")
    at = 0
    for step in (*steps, "is still in a store"):
        at = after.index(step, at) + len(step)
    # Its private key cannot be taken off the machine while it exists.
    assert re.findall(r"KeyExportPolicy = '(.+)'", SIGN) == ["NonExportable"] and "$env:RUNNER_ENVIRONMENT" in SIGN


on_windows = pytest.mark.skipif(sys.platform != "win32", reason="Windows PowerShell checks the signatures")


# So that a broken guard can never make a certificate on somebody's PC.
on_githubs_windows = pytest.mark.skipif(
    sys.platform == "win32" and os.environ.get("GITHUB_ACTIONS") != "true",
    reason="starts sign.ps1 in test mode: only on GitHub's machines",
)


def sign_ps1(arguments: str, **env: str) -> subprocess.CompletedProcess:
    return powershell(f"& '{WINDOWS / 'sign.ps1'}' {arguments}", **env)


def powershell(command: str, **env: str) -> subprocess.CompletedProcess:
    # Not this run's own: on GitHub Actions this test may itself run for a pull request.
    clean = {k: v for k, v in os.environ.items() if not k.startswith("GITHUB_")}
    start = ["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", command]
    return subprocess.run(start, env=clean | env, capture_output=True, text=True, timeout=120)


@pytest.fixture
def two_files(tmp_path):
    """A program that nobody signed, and a DLL that Microsoft did."""
    unsigned = tmp_path / "unsigned.exe"
    code = "class P { static void Main() {} }"
    made = powershell(f"Add-Type -OutputAssembly '{unsigned}' -OutputType ConsoleApplication -TypeDefinition '{code}'")
    assert unsigned.exists(), made.stderr
    signed = tmp_path / "signed.dll"
    shutil.copy(Path(sys.base_prefix) / "vcruntime140.dll", signed)
    return unsigned, signed


def check_signed(mode: str, *files: Path) -> tuple[bool, str]:
    done = sign_ps1(f"-Mode {mode} -Check -Files " + ", ".join(f"'{f}'" for f in files))
    return done.returncode == 0, "".join((done.stdout + done.stderr).split())


@on_windows
def test_signing_off_and_a_signed_file_fails(two_files, tmp_path):
    """A release is signed whole or not at all."""
    unsigned, signed = two_files
    ok, said = check_signed("none", unsigned)
    assert ok, said
    for files, wrong in (((unsigned, signed), "signed.dll"), ((unsigned, tmp_path / "gone.exe"), "gone.exe")):
        ok, said = check_signed("none", *files)
        assert not ok and wrong in said, said


@on_windows
@on_githubs_windows
def test_signing_on_and_an_unsigned_file_fails(two_files):
    for file in two_files:  # the second one: not by the certificate of this mode
        ok, said = check_signed("test", file)
        assert not ok and file.name in said, said


@on_windows
@on_githubs_windows
@pytest.mark.parametrize(
    "event, ref, actions, machine",
    [
        ("push", "refs/tags/v1.2.3", "true", "github-hosted"),
        ("push", "refs/heads/main", "true", "github-hosted"),
        ("workflow_dispatch", "refs/tags/v1.2.3", "true", "github-hosted"),
        ("workflow_dispatch", "refs/heads/work", "true", "github-hosted"),
        ("pull_request", "refs/tags/v1.2.3", "true", "github-hosted"),
        ("pull_request_target", "refs/pull/1/merge", "true", "github-hosted"),
        ("pull_request", "refs/pull/1/merge", "", "github-hosted"),
        ("pull_request", "refs/pull/1/merge", "true", "self-hosted"),
        ("pull_request", "refs/pull/1/merge", "true", ""),
        ("", "", "", ""),  # somebody's own PC
    ],
)
def test_the_test_certificate_is_refused_outside_a_pull_request(tmp_path, event, ref, actions, machine):
    file = tmp_path / "a.exe"
    file.write_bytes(b"MZ, nothing more")
    env = {"GITHUB_EVENT_NAME": event, "GITHUB_REF": ref, "GITHUB_ACTIONS": actions, "RUNNER_ENVIRONMENT": machine}
    for arguments in (f"-Mode test -Files '{file}'", "-Mode test -SelfTest"):
        done = sign_ps1(arguments, **env)
        assert done.returncode != 0
        assert "only for the dry run of a pull request" in " ".join(done.stderr.split())
    assert file.read_bytes() == b"MZ, nothing more"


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
        assert "secrets." not in text and "|| true" not in text, name


def test_a_macos_build_without_secrets_says_it_is_unsigned():
    """ci.yml's build, on one machine: it has no secrets and takes none."""
    action = (ROOT / ".github" / "actions" / "macos-dmg" / "action.yml").read_text(encoding="utf-8")
    assert "inputs" not in action and "\n        SKYNET_EXPECT_SIGNATURE: adhoc\n" in action
    assert len(re.findall(r'^        SKYNET_\w+: ""$', action, re.M)) == 5
    check = (ROOT / "scripts" / "check_dmg.sh").read_text(encoding="utf-8")
    assert "UNSIGNED BUILD" in check and "SKYNET_EXPECT_SIGNATURE" in check
    sys.path.insert(0, str(ROOT / "scripts"))
    try:
        import dmg_brain
    finally:
        sys.path.pop(0)
    plan = dmg_brain.plan({})
    assert (plan["mode"], plan["identity"], plan["notary"]) == ("adhoc", "", [])
    assert "ad-hoc" in plan["why"] and "notarization skipped" in plan["why"]
