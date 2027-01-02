"""CI may not go green because a test skipped (tests/ci_skips.py, scripts/ci/rust_skips.py, ci.yml)."""

from __future__ import annotations

import ast
import importlib.util
import os
import re
import subprocess
import sys
from pathlib import Path

import ci_skips
import pytest

ROOT = Path(__file__).resolve().parent.parent
CI = ROOT / ".github" / "workflows" / "ci.yml"

SAMPLE = """\
import pytest

def test_runs():
    pass

@pytest.mark.parametrize("n", [1, 2])
def test_listed(n):
    pytest.skip("no such thing here, and more words")

def test_listed_reason_elsewhere():
    pytest.skip("no such thing here")

@pytest.mark.skip(reason="nobody expected this")
def test_marked():
    pass

@pytest.mark.xfail(reason="known", run=False)
def test_marked_as_failing():
    pass

def test_says_it_fails():
    pytest.xfail("some day")
"""


def run(folder, require, listed, *args):
    # The hooks alone, without the brain fixtures of the real conftest.
    (folder / "conftest.py").write_text(
        f"import sys\nsys.path.insert(0, {str(ROOT / 'tests')!r})\n"
        "import ci_skips\n"
        f"ci_skips.SKIPS = {{sys.platform: {listed!r}}}\n"
        "from ci_skips import *\n",
        encoding="utf-8",
    )
    env = {**os.environ, "SKYNET_REQUIRE_TESTS": require, "PYTEST_DISABLE_PLUGIN_AUTOLOAD": "1"}
    return subprocess.run(
        [sys.executable, "-m", "pytest", "-p", "no:cacheprovider", "--rootdir", str(folder), str(folder), *args],
        capture_output=True,
        text=True,
        cwd=folder,
        env=env,
        timeout=120,
    )


def test_a_skip_that_is_not_listed_fails_where_tests_are_required(tmp_path):
    (tmp_path / "test_sample.py").write_text(SAMPLE, encoding="utf-8")
    listed = {"no such thing here": ["test_sample.py::test_listed"]}
    result = run(tmp_path, "1", listed)
    assert result.returncode == 1, result.stdout
    assert "2 failed, 1 passed, 2 skipped, 2 errors" in result.stdout, result.stdout
    # A listed reason does not cover another test, nor a listed test another reason.
    assert "ERROR test_sample.py::test_marked" in result.stdout, result.stdout
    assert "FAILED test_sample.py::test_listed_reason_elsewhere" in result.stdout, result.stdout
    for name in ("test_marked_as_failing", "test_says_it_fails"):
        assert re.search(rf"(FAILED|ERROR) test_sample.py::{name}", result.stdout), result.stdout
    # The message says what to do.
    assert f"to SKIPS[{sys.platform!r}] in tests/ci_skips.py" in " ".join(result.stdout.split()), result.stdout
    assert "name it in WINDOWS_KNOWN_FAILURES in tests/ci_skips.py" in result.stdout, result.stdout
    result = run(
        tmp_path, "1", {"another reason": ["test_sample.py::test_listed"]}, "-k", "test_listed and not elsewhere"
    )
    assert result.returncode == 1 and "2 failed" in result.stdout, result.stdout
    # Anywhere else a skip is a skip.
    result = run(tmp_path, "0", {})
    assert result.returncode == 0 and "1 passed, 4 skipped, 2 xfailed" in result.stdout, result.stdout


def test_an_entry_that_is_not_needed_any_more_fails(tmp_path):
    (tmp_path / "test_sample.py").write_text("def test_runs():\n    pass\n", encoding="utf-8")
    for entry in ("test_sample.py::test_runs", "test_sample.py"):
        result = run(tmp_path, "1", {"no such thing here": [entry]})
        assert result.returncode == 1 and f"{entry} did not skip" in result.stdout, result.stdout
    # An entry for a file that is not part of the run says nothing.
    result = run(tmp_path, "1", {"no such thing here": ["test_other.py"]})
    assert result.returncode == 0, result.stdout


def test_a_file_that_skips_whole_fails_unless_it_is_listed(tmp_path):
    (tmp_path / "test_sample.py").write_text(
        'import pytest\npytest.skip("no sh here", allow_module_level=True)\n', encoding="utf-8"
    )
    (tmp_path / "test_runs.py").write_text("def test_runs():\n    pass\n", encoding="utf-8")
    result = run(tmp_path, "1", {})
    assert result.returncode not in (0, 5) and "this may not skip here" in result.stdout, result.stdout
    result = run(tmp_path, "1", {"no sh here": ["test_sample.py"]})
    assert result.returncode == 0, result.stdout


@pytest.mark.parametrize("platform", ci_skips.SKIPS)
def test_the_list_names_only_tests_that_exist(platform):
    entries = [test for tests in ci_skips.SKIPS[platform].values() for test in tests]
    assert len(entries) == len(set(entries))
    for entry in entries:
        file, _, name = entry.partition("::")
        tree = ast.parse((ROOT / "tests" / file).read_text(encoding="utf-8"))
        names = {n.name for n in ast.walk(tree) if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))}
        assert not name or name in names, entry


def test_a_test_that_no_job_runs_is_written_down():
    """Skipped on Windows and Linux, a test runs only if the macOS job names its file."""
    lists = {system: {t for tests in entries.values() for t in tests} for system, entries in ci_skips.SKIPS.items()}
    nowhere = {
        test
        for test in lists["win32"] & lists["linux"]
        if test in lists["darwin"] or f"tests/{test.partition('::')[0]}" not in job("macos")
    }
    assert nowhere == {test for tests in ci_skips.NOT_IN_THIS_REPO.values() for test in tests}
    guide = (ROOT / "CONTRIBUTING.md").read_text(encoding="utf-8")
    assert [test for test in nowhere if test.rpartition("::")[2] not in guide] == []


@pytest.fixture(scope="module")
def rust():
    spec = importlib.util.spec_from_file_location("rust_skips", ROOT / "scripts" / "ci" / "rust_skips.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def rust_log(rust, without=(), extra=()):
    lines = [f"test {name} ... ignored" for name in rust.IGNORED if name not in without]
    lines += [line for line in rust.SKIPPED if line not in without]
    return "\n".join(["test a ... ok", "skipped: gone", *lines, *extra, "test result: ok. 1 passed"]) + "\n"


def test_a_rust_test_that_did_not_run_is_named(rust):
    assert rust.problems(rust_log(rust)) == []
    cases = {
        "skipped: set SKYNET_PYTHON": "a test skipped",
        "test new_one ... ignored": "not listed in scripts/ci/rust_skips.py: new_one",
        "test new_one ... ignored, slow": "not listed in scripts/ci/rust_skips.py: new_one",
        # A second test with a listed name, in another file.
        "test transcribes_a_recording ... ignored": "not listed in scripts/ci/rust_skips.py: transcribes_a_recording",
    }
    for line, expected in cases.items():
        found = rust.problems(rust_log(rust, extra=[line]))
        assert len(found) == 1 and expected in found[0], (line, found)
    found = rust.problems(rust_log(rust, without=["transcribes_a_recording"]))
    assert len(found) == 1 and "not ignored any more: transcribes_a_recording" in found[0]
    assert rust.problems("")


def test_a_rust_test_skips_itself_only_where_its_line_is_listed_with_the_reason(rust):
    brave = "skipped: Brave is not installed"
    assert rust.SKIPPED[brave] == "Brave is not installed on GitHub's runner; run on a real PC"
    for line, reason in rust.SKIPPED.items():
        assert line.startswith("skipped: ") and line != rust.EXPECTED_LINE and reason
        # The runner has it now, so the test ran: the entry is to go.
        found = rust.problems(rust_log(rust, without=[line]))
        assert len(found) == 1 and f"did not skip any more: {line}" in found[0], found
        # One entry is one test: a second one does not hide behind it.
        found = rust.problems(rust_log(rust, extra=[line]))
        assert len(found) == 1 and f"a test skipped: {line}" in found[0], found
    # A browser the runner must have is not listed: without it the job fails.
    for browser in ("Microsoft Edge", "Google Chrome", "Mozilla Firefox"):
        found = rust.problems(rust_log(rust, extra=[f"skipped: {browser} is not installed"]))
        assert len(found) == 1 and f"a test skipped: skipped: {browser} is not installed" in found[0], found


def job(name):
    text = CI.read_text(encoding="utf-8")
    return re.search(rf"^  {name}:\n(.*?)(?=^  \S|\Z)", text, re.M | re.S).group(1)


@pytest.mark.parametrize(
    "name, needed",
    [
        ("python", ["run: make ci-generated", 'SKYNET_REQUIRE_TESTS: "1"']),
        (
            "rust-windows",
            [
                'SKYNET_WINDOWS_E2E: "1"',
                'SKYNET_REQUIRE_E2E: "1"',
                'SKYNET_REQUIRE_TESTS: "1"',
                "SKYNET_PYTHON=",
                "SKYNET_BRAIN_EXE=",
                "-m pytest",
                "scripts/ci/rust_skips.py",
                "-p skynet-windows --test capture_check -- --ignored",
                "cargo test --locked --release -p skynet-gate --test backtracking",
            ],
        ),
        (
            "macos",
            [
                'SKYNET_REQUIRE_TESTS: "1"',
                "tests/test_voice_local.py",
                "tests/test_update_key.py",
                "tests/test_macos_signing.py",
                "tests/test_macos_app.py",
            ],
        ),
        ("linux", ["run: make lint-linux"]),
    ],
)
def test_the_workflow_runs_what_used_to_be_skipped(name, needed):
    text = job(name)
    assert [n for n in needed if n not in text] == []
