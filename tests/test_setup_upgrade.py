"""The Windows setup's upgrade and how release.yml builds and tries it, as far as
the files say: only a Windows runner can install it (scripts/ci/smoke-setup.ps1)."""

from __future__ import annotations

import re
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
W = "{http://wixtoolset.org/schemas/v4/wxs}"
WORKFLOW = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
INSTALL_WIX = (ROOT / "scripts" / "ci" / "install-wix.ps1").read_text(encoding="utf-8")
# Without its help text and comments, which name the same commands.
INSTALL_WIX = re.sub(r"(?s)<#.*?#>|^[ ]*#[^\n]*", "", INSTALL_WIX, flags=re.M)


def package(path: str) -> ET.Element:
    found = ET.parse(ROOT / path).getroot().find(f"{W}Package")
    assert found is not None
    return found


def schedule(pkg: ET.Element) -> str | None:
    upgrade = pkg.find(f"{W}MajorUpgrade")
    assert upgrade is not None
    return upgrade.get("Schedule")


def test_a_failed_upgrade_gives_the_old_version_back():
    """WiX's default removes the old version before the transaction starts, so a
    cancelled upgrade left no SkyNet at all."""
    assert schedule(package("clients/app/installer/skynet.wxs")) == "afterInstallInitialize"


def test_the_next_speech_model_rolls_back_too():
    """The model's MSI cannot change while its ProductCode stays: the package code
    is made from its source, and Windows Installer refuses to repair a product
    from another package. A new ProductCode is when the schedule must be added."""
    model = package("packaging/windows/speech-model.wxs")
    first = "64B2CF00-73F6-4728-80B8-DA6151A8A525"
    assert model.get("ProductCode") == first or schedule(model) == "afterInstallInitialize"


def test_cancelling_the_speech_model_keeps_the_new_skynet():
    """Without a boundary the setup would undo the finished app upgrade too: it
    can only uninstall the new version then, not bring the old one back."""
    chain = ET.parse(ROOT / "packaging/windows/bundle.wxs").getroot().find(f"{W}Bundle/{W}Chain")
    assert chain is not None
    parts = [(part.tag.removeprefix(W), part.get("Id"), part.get("Vital")) for part in chain]
    assert parts == [
        ("MsiPackage", "SkyNet", "yes"),
        ("RollbackBoundary", "BeforeSpeechModel", "no"),
        ("MsiPackage", "SpeechModel", "no"),
    ]


def test_wix_is_installed_only_from_checked_packages():
    pins = re.findall(r"^    '([\w.]+)'\s+= '([0-9a-f]{64})'$", INSTALL_WIX, re.M)
    assert [name for name, _ in pins] == ["wix", "WixToolset.Bal.wixext", "WixToolset.Util.wixext"]
    # Each package is checked before anything is installed, and from nowhere else.
    steps = (
        "foreach ($id in $packages.Keys) {\n",
        "    $hash = (Get-FileHash -Algorithm SHA256 $file).Hash.ToLowerInvariant()\n"
        "    if ($hash -cne $packages[$id]) { throw ",
        "\n    <clear />\n",
        "    & dotnet tool install --global wix --version $WixVersion --configfile $config\n",
        "        & wix extension add -g ",
    )
    places = [INSTALL_WIX.find(step) for step in steps]
    assert -1 not in places and places == sorted(places), places
    assert "scripts\\ci\\install-wix.ps1" in WORKFLOW
    assert not re.search(r"dotnet tool install|wix extension add", WORKFLOW)
    version = re.compile(r"^\$WixVersion = '([\d.]+)'$", re.M)
    build = (ROOT / "packaging" / "windows" / "build-setup.ps1").read_text(encoding="utf-8")
    assert version.findall(INSTALL_WIX) == version.findall(build) != []


def test_a_pull_request_that_touches_the_setup_tries_it():
    paths = WORKFLOW.split("    paths:\n", 1)[1].split("\npermissions:", 1)[0]
    for path in (
        "clients/app/installer/**",
        "packaging/windows/**",
        "scripts/ci/install-wix.ps1",
        "scripts/ci/msi.ps1",
        "scripts/ci/smoke-setup.ps1",
    ):
        assert f'      - "{path}"\n' in paths, path


def test_the_setup_is_tried_over_the_previous_release():
    smoke = " ".join(WORKFLOW[WORKFLOW.index("-File scripts\\ci\\smoke-setup.ps1") :].split("\n\n", 1)[0].split())
    for argument in (
        "-Setup ",
        "-Version ",
        "-Msi ",
        "-ModelMsi ",
        "-Signing ",
        "-PreviousSetup ",
        "-PreviousVersion ",
    ):
        assert argument in smoke, argument
    download = WORKFLOW.index('gh release download "v$env:PREVIOUS"')
    assert download < WORKFLOW.index("-ne $env:PREVIOUS_SHA256") < WORKFLOW.index("-File scripts\\ci\\smoke-setup.ps1")
