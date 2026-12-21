"""The app's MSI build hands cargo its arguments one by one, pinned toolchain or not."""

import os
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "clients/scripts/build-msi.ps1"
PINNED = "1.98.1-x86_64-pc-windows-msvc"


@pytest.mark.skipif(sys.platform != "win32", reason="the script builds Windows paths")
@pytest.mark.parametrize("toolchain", [PINNED, ""])
@pytest.mark.parametrize("jobs", [0, 4])
def test_the_speech_brain_build_gets_separate_arguments(tmp_path, toolchain, jobs):
    # A cargo that only answers `metadata` and stops at the speech brain,
    # writing down the arguments it was given.
    command = r"""
    $ErrorActionPreference = 'Stop'
    function cargo {
        $global:LASTEXITCODE = 0
        if ($args[0] -eq 'metadata') {
            $packages = @(@{ name = 'skynet-app'; version = '0.2.0' }, @{ name = 'skynet-brain'; version = '0.2.0' })
            return @{ packages = $packages; target_directory = $env:FAKE_TARGET } | ConvertTo-Json -Depth 4
        }
        if ("$args" -like '*skynet-brain*') {
            [IO.File]::WriteAllLines($env:FAKE_ARGS, [string[]]$args)
            $global:LASTEXITCODE = 1
        }
    }
    $more = @{ Jobs = [int]$env:FAKE_JOBS }
    if ($env:FAKE_TOOLCHAIN) { $more.Toolchain = $env:FAKE_TOOLCHAIN }
    try { & $env:FAKE_SCRIPT -Speech -NoMsi @more } catch { Write-Host $_ }
    """
    seen = tmp_path / "args.txt"
    env = dict(
        os.environ,
        FAKE_TARGET=str(tmp_path / "target"),
        FAKE_ARGS=str(seen),
        FAKE_JOBS=str(jobs),
        FAKE_TOOLCHAIN=toolchain,
        FAKE_SCRIPT=str(SCRIPT),
    )
    ran = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", command],
        env=env,
        timeout=60,
        capture_output=True,
        text=True,
    )
    assert seen.exists(), ran.stdout + ran.stderr
    args = seen.read_text(encoding="utf-8").splitlines()
    assert args[:4] == [f"+{toolchain or 'stable-x86_64-pc-windows-msvc'}", "build", "--release", "--locked"]
    assert args[args.index("--features") + 1] == "onnx"
    assert Path(args[args.index("--target-dir") + 1]) == tmp_path / "target" / "speech"
    assert args[-2:] == ["-j", "4"] if jobs else "-j" not in args
