"""The CI gate's own checks (scripts/ci/gate.py) and the Windows skip list (tests/conftest.py)."""

from __future__ import annotations

import ast
import importlib.util
import re
import sys
import time
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
GATE_PATH = ROOT / "scripts" / "ci" / "gate.py"

pytestmark = pytest.mark.skipif(sys.version_info < (3, 11), reason="gate.py needs tomllib")


@pytest.fixture(scope="module")
def gate():
    spec = importlib.util.spec_from_file_location("ci_gate", GATE_PATH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


GOOD = """\
name: x
on:
  pull_request:
permissions:
  contents: read
jobs:
  a:
    runs-on: ubuntu-latest
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1  # v7.0.1
      - run: echo ok
"""


def problems_of(gate, tmp_path, text):
    wf = tmp_path / ".github" / "workflows"
    wf.mkdir(parents=True, exist_ok=True)
    path = wf / "w.yml"
    path.write_text(text)
    gate.ROOT = tmp_path
    try:
        return gate.workflow_problems(path)
    finally:
        gate.ROOT = ROOT


def test_a_clean_workflow_passes(gate, tmp_path):
    assert problems_of(gate, tmp_path, GOOD) == []


@pytest.mark.parametrize(
    "change, expected",
    [
        (("  pull_request:", "  pull_request_target:"), "pull_request_target"),
        (("@3d3c42e5aac5ba805825da76410c181273ba90b1", "@v7"), "not pinned by full commit SHA"),
        (("    timeout-minutes: 5\n", ""), "has no timeout-minutes"),
        (("  contents: read", "  contents: write"), "top-level permissions must be read-only"),
        (("permissions:\n  contents: read\n", ""), "no top-level permissions"),
        (("    timeout-minutes: 5\n", "    timeout-minutes: 5\n    continue-on-error: true\n"), "continue-on-error"),
    ],
)
def test_each_policy_rule_is_enforced(gate, tmp_path, change, expected):
    problems = problems_of(gate, tmp_path, GOOD.replace(*change))
    assert any(expected in p for p in problems), problems


def test_local_actions_need_no_pin(gate, tmp_path):
    assert (
        problems_of(
            gate,
            tmp_path,
            GOOD.replace("actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1", "./.github/actions/local"),
        )
        == []
    )


@pytest.mark.parametrize(
    "step, expected",
    [
        ("- uses: actions/checkout@v7", "not pinned by full commit SHA"),
        ("- continue-on-error: true", "continue-on-error"),
        ("- uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1", None),
    ],
)
def test_a_local_action_follows_the_same_rules(gate, tmp_path, step, expected):
    """A step moved into a local action must not escape the pin."""
    assert problems_of(gate, tmp_path, GOOD) == []
    action = tmp_path / ".github" / "actions" / "x" / "action.yml"
    action.parent.mkdir(parents=True)
    action.write_text(f"name: x\nruns:\n  using: composite\n  steps:\n    {step}\n")
    gate.ROOT = tmp_path
    try:
        problems = gate.workflows()
    finally:
        gate.ROOT = ROOT
    assert len(problems) == (1 if expected else 0)
    assert all(expected in p for p in problems)


def test_the_repo_workflows_pass_the_policy(gate):
    assert gate.workflows() == []


def test_the_workflows_build_with_the_makefiles_rust():
    pinned = re.search(r"^RUST_TOOLCHAIN := (\S+)$", (ROOT / "Makefile").read_text(encoding="utf-8"), re.M).group(1)
    for name in ("ci.yml", "release.yml"):
        text = (ROOT / ".github" / "workflows" / name).read_text(encoding="utf-8")
        used = re.findall(r"(?:RUST(?:UP)?_TOOLCHAIN: |rustup toolchain install )(\d+\.\d+\.\d+)", text)
        assert used and set(used) == {pinned}, name


def test_ci_gates_every_pull_request_and_main():
    text = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    assert "  pull_request:\n  push:\n    branches: [main]\n" in text
    for command in ("ruff check .", "make ci-types", "make ci-python", "make ci-security", "-- -D warnings"):
        assert command in text, command
    crates = ("app", "windows", "client-core", "protocol", "gate", "lines", "brain")
    for crate in crates:
        assert re.search(rf"-p skynet-{crate}\b", text), crate


def test_ci_builds_and_checks_the_macos_and_linux_downloads():
    text = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    macos, linux = text.split("\n  macos:\n", 1)[1].split("\n  linux:\n", 1)
    linux = linux.split("\n  security:\n", 1)[0]
    # `make venv` first: without it the Swift tests against the brain skip.
    assert macos.index("run: make venv") < macos.index("run: make ci-swift")
    assert "uses: ./.github/actions/macos-dmg" in macos
    assert "-m pytest -v -p no:cacheprovider tests/test_install_script.py tests/test_dmg_scripts.py" in macos
    for command in ("run: make check-linux", "run: make test-linux", "run: make e2e-linux", "run: make e2e-wayland"):
        assert command in linux, command
    assert "uses: ./.github/actions/linux-appimage" in linux
    assert "write" not in text.split("\npermissions:\n", 1)[1] and "secrets." not in text


def test_every_python_dependency_is_pinned_exactly(gate, tmp_path):
    out = tmp_path / "pins.txt"
    assert gate.pins(out) == []
    lines = out.read_text().splitlines()
    assert lines and all("==" in line and ";" not in line for line in lines)


def test_leak_patterns(gate):
    home = "/" + "Users/" + "someone/project"
    assert gate.MACHINE_PATH.search(home)
    assert gate.MACHINE_PATH.search("/" + "home/" + "someone")
    assert not gate.MACHINE_PATH.search("/" + "Users/" + "Shared/x")
    assert gate.MACHINE_PATH.search("C:\\" + "Users\\" + "someone")
    for made_up in ("u", "me", "ana"):
        assert not gate.MACHINE_PATH.search("C:\\" + f"Users\\{made_up}\\x")
    mail = "someone" + "@" + "mail.test"
    assert gate.EMAIL.search(mail) and not gate.EMAIL_OK.search(mail)
    for ok in ("a" + "@" + "example.com", "1+a" + "@" + "users.noreply.github.com"):
        assert gate.EMAIL_OK.search(gate.EMAIL.search(ok).group(0))
    assert not gate.EMAIL.search("cargo-deny" + "@" + "0.22.1")  # a version, not an address
    # A second address right after a harmless one is still seen, and a long line is quick.
    two = "a" + "@" + "example.com+" + mail
    assert any(not gate.EMAIL_OK.search(m.group(0)) for m in gate.EMAIL.finditer(two))
    start = time.monotonic()
    assert not gate.EMAIL.search("x" * 1_000_000)
    assert time.monotonic() - start < 5


def test_conflict_markers_are_found(gate, tmp_path):
    ours, base, mid, theirs = "<" * 7, "|" * 7, "=" * 7, ">" * 7
    text = f"intro\n{ours} HEAD\nmine\n{base} base\nold\n{mid}\nyours\n{theirs} origin/main\nend\n"
    found = gate.conflict_problems(text, "docs/safety.md")
    assert [p.split(": ", 1)[0] for p in found] == ["docs/safety.md:2", "docs/safety.md:4", "docs/safety.md:8"]
    # A bare marker line with nothing after it counts too.
    assert gate.conflict_problems(f"{ours}\nx\n{theirs}\n", "a.py") != []
    # Markdown headings, diff hunks in prose and arrows are not markers.
    clean = f"Title\n{mid}\n\n    {ours} indented in a code block\nx <<<<<<<< y\n{'>' * 8} eight\n-> and >> stay\n"
    assert gate.conflict_problems(clean, "README.md") == []


def test_the_repo_has_no_conflict_markers(gate):
    assert gate.conflicts() == []


def load_script(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "ci" / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def test_release_fills_the_cask_version_and_sha256():
    fill = load_script("fill_cask").fill
    cask = 'cask "skynet" do\n  version "0.0.0"\n  sha256 "' + "0" * 64 + '"\nend\n'
    out = fill(cask, "1.2.3", "ab" * 32)
    assert '  version "1.2.3"' in out and '  sha256 "' + "ab" * 32 + '"' in out
    for bad in (("v1.2.3", "ab" * 32), ("1.2.3", "xyz"), ("1.2.3", "AB" * 32)):
        with pytest.raises(SystemExit):
            fill(cask, *bad)
    with pytest.raises(SystemExit):
        fill(cask.replace('  version "0.0.0"\n', ""), "1.2.3", "ab" * 32)


def test_the_real_cask_can_be_filled():
    cask = ROOT / "packaging" / "homebrew" / "skynet.rb"
    if not cask.is_file():
        pytest.skip("no cask in this tree (the public export has none)")
    out = load_script("fill_cask").fill(cask.read_text(), "1.2.3", "cd" * 32)
    assert 'version "1.2.3"' in out and "0" * 64 not in out


def test_windows_skip_list_names_only_tests_that_exist():
    """A stale entry would silently skip nothing; a typo would never skip. Both fail here."""
    conftest = ROOT / "tests" / "conftest.py"
    spec = importlib.util.spec_from_file_location("tests_conftest", conftest)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    missing = []
    for node_id, (reason, _error) in mod.WINDOWS_KNOWN_FAILURES.items():
        assert reason.strip(), node_id
        rel, name = node_id.split("::")
        tree = ast.parse((ROOT / rel).read_text())
        names = {n.name for n in ast.walk(tree) if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))}
        if name not in names:
            missing.append(node_id)
    assert missing == []


@pytest.mark.parametrize("key", ["  a:  # the only job\n", "  a :\n"])
def test_a_job_key_written_plainly_still_needs_a_timeout(gate, tmp_path, key):
    """YAML lets a job key carry a comment or a space before the colon. The gate
    must still see the job, or a missing timeout hides behind that spelling."""
    text = GOOD.replace("  a:\n", key).replace("    timeout-minutes: 5\n", "")
    problems = problems_of(gate, tmp_path, text)
    assert any("job a has no timeout-minutes" in p for p in problems), problems
