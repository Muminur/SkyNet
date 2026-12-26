"""CI may not go green because a test skipped (tests/conftest.py, ci.yml)."""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
CI = ROOT / ".github" / "workflows" / "ci.yml"

SAMPLE = """\
import pytest

def test_runs():
    pass

def test_expected():
    pytest.skip("pseudo-terminals are POSIX")

@pytest.mark.skip(reason="nobody expected this")
def test_marked():
    pass

def test_unexpected():
    pytest.skip("the tool is not installed")

@pytest.mark.xfail(reason="known")
def test_known_bug():
    assert False
"""


def run(folder, require):
    # The hooks alone, without the brain fixtures of the real conftest.
    (folder / "conftest.py").write_text(
        "import importlib.util\n"
        f"spec = importlib.util.spec_from_file_location('real', {str(ROOT / 'tests' / 'conftest.py')!r})\n"
        "real = importlib.util.module_from_spec(spec)\n"
        "spec.loader.exec_module(real)\n"
        "pytest_runtest_makereport = real.pytest_runtest_makereport\n"
        "pytest_make_collect_report = real.pytest_make_collect_report\n",
        encoding="utf-8",
    )
    env = {**os.environ, "SKYNET_REQUIRE_TESTS": require, "PYTEST_DISABLE_PLUGIN_AUTOLOAD": "1"}
    return subprocess.run(
        [sys.executable, "-m", "pytest", "-p", "no:cacheprovider", "--rootdir", str(folder), str(folder)],
        capture_output=True,
        text=True,
        cwd=folder,
        env=env,
        timeout=120,
    )


def test_an_unexpected_skip_fails_where_tests_are_required(tmp_path):
    (tmp_path / "test_sample.py").write_text(SAMPLE, encoding="utf-8")
    result = run(tmp_path, "1")
    assert result.returncode == 1, result.stdout
    assert "1 failed, 1 passed, 1 skipped, 1 xfailed, 1 error" in result.stdout, result.stdout
    assert "this may not skip here: nobody expected this" in result.stdout, result.stdout
    assert "this may not skip here: the tool is not installed" in result.stdout, result.stdout
    # Anywhere else a skip is a skip.
    result = run(tmp_path, "0")
    assert result.returncode == 0 and "1 passed, 3 skipped, 1 xfailed" in result.stdout, result.stdout


def test_a_file_that_skips_whole_fails_too(tmp_path):
    (tmp_path / "test_sample.py").write_text(
        'import pytest\npytest.skip("no sh here", allow_module_level=True)\n', encoding="utf-8"
    )
    result = run(tmp_path, "1")
    assert result.returncode not in (0, 5) and "this may not skip here: no sh here" in result.stdout, result.stdout


def job(name):
    text = CI.read_text(encoding="utf-8")
    return re.search(rf"^  {name}:\n(.*?)(?=^  \S|\Z)", text, re.M | re.S).group(1)


@pytest.mark.parametrize(
    "name, needed",
    [
        ("python", ["run: make ci-generated"]),
        (
            "rust-windows",
            [
                'SKYNET_WINDOWS_E2E: "1"',
                'SKYNET_REQUIRE_E2E: "1"',
                'SKYNET_REQUIRE_TESTS: "1"',
                "SKYNET_PYTHON=",
                "SKYNET_BRAIN_EXE=",
                "-m pytest",
                "cargo test --locked --release -p skynet-gate --test backtracking",
            ],
        ),
        ("linux", ["run: make lint-linux"]),
    ],
)
def test_the_workflow_runs_what_used_to_be_skipped(name, needed):
    text = job(name)
    assert [n for n in needed if n not in text] == []
