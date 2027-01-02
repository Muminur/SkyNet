"""The files gen_fixtures.py writes for the Rust brain match the Python code.

A prompt edited in src/skynet reaches the Windows app only through those
files, so a forgotten run of the generator must fail here.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
BRAIN = Path("clients/brain/server")
GENERATOR = BRAIN / "tests" / "fixtures" / "gen_fixtures.py"
WRITTEN = [
    BRAIN / "src" / "prompt_text.rs",
    BRAIN / "src" / "decide_text.rs",
    BRAIN / "src" / "live_text.rs",
    BRAIN / "tests" / "fixtures" / "python.json",
]


def generate(root, *args):
    return subprocess.run(
        [sys.executable, str(root / GENERATOR), *args], capture_output=True, text=True, encoding="utf-8", timeout=120
    )


@pytest.fixture
def tree(tmp_path):
    """A copy of what the generator reads and writes."""
    shutil.copytree(ROOT / "src", tmp_path / "src", ignore=shutil.ignore_patterns("__pycache__", "*.egg-info"))
    (tmp_path / "tests").mkdir()
    for test in [*ROOT.glob("tests/test_instant*.py"), ROOT / "tests" / "test_gate_fast_path.py"]:
        shutil.copy(test, tmp_path / "tests")
    for rel in [GENERATOR, *WRITTEN]:
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / rel, tmp_path / rel)
    return tmp_path


def change(path, old, new):
    text = path.read_text(encoding="utf-8")
    assert old in text, path
    path.write_text(text.replace(old, new, 1), encoding="utf-8", newline="\n")


def test_the_generated_files_are_up_to_date():
    result = generate(ROOT, "--check")
    assert result.returncode == 0, result.stderr


@pytest.mark.parametrize(
    "source, old, new, stale",
    [
        ("brain/prompt.py", "You are SkyNet", "You are Skynet", {"prompt_text.rs", "python.json"}),
        ("live/agent.py", "You are SkyNet", "You are Skynet", {"live_text.rs"}),
        ("decide/structured.py", '_PROMPT = """', '_PROMPT = """Now. ', {"decide_text.rs"}),
    ],
)
def test_a_changed_prompt_fails_the_check_and_writes_nothing(tree, source, old, new, stale):
    change(tree / "src" / "skynet" / source, old, new)
    before = {rel: (tree / rel).read_bytes() for rel in WRITTEN}
    result = generate(tree, "--check")
    assert result.returncode == 1
    assert {rel.name for rel in WRITTEN if f"{rel.as_posix()}: not what" in result.stderr} == stale, result.stderr
    # Both lines are shown.
    (was, now) = ("You are SkyNet", "You are Skynet") if "SkyNet" in old else ("Evaluate each", "Now. Evaluate each")
    assert re.search(rf"file: .*{was}.*\n  Python: .*{now}", result.stderr), result.stderr
    assert {rel: (tree / rel).read_bytes() for rel in WRITTEN} == before
    # What the message says to do puts it right.
    assert generate(tree).returncode == 0
    assert generate(tree, "--check").returncode == 0


@pytest.mark.parametrize(
    "old, new",
    [
        ("PAUSE_FRAMES = 8 ", "PAUSE_FRAMES = 9 "),
        ("PROOF_DBFS = -45.0", "PROOF_DBFS = -46.0"),
        ("PROOF_DBFS = -45.0", "PROOF_DBFS = -44.0"),
        ("return PROOF_DBFS if", "return PROOF_DBFS - 1 if"),
        ("DIGITAL_SILENCE_DBFS = -90.0", "DIGITAL_SILENCE_DBFS = -80.0"),
        ("DIGITAL_SILENCE_DBFS = -90.0", "DIGITAL_SILENCE_DBFS = -95.0"),
        ("len(levels) * 2 // 100", "len(levels) * 3 // 100"),
        ("len(levels) * 2 // 100", "len(levels) * 1 // 100"),
        ("runs < 3", "runs < 2"),
        ("runs < 3", "runs < 4"),
    ],
)
def test_a_changed_cut_of_long_speech_fails_the_check(tree, old, new):
    # The Rust brain cuts it with its own copy of the rules.
    change(tree / "src" / "skynet" / "audio" / "local_speech.py", old, new)
    result = generate(tree, "--check")
    assert result.returncode == 1 and "python.json: not what" in result.stderr, result.stderr


@pytest.mark.parametrize(
    "old, new",
    [
        ("7. skynet_stop ends everything at once.", "7. skynet_stop ends it all."),
        ('title="Look at the screen"', 'title="See the screen"'),
        ("READS = ToolAnnotations(readOnlyHint=True", "READS = ToolAnnotations(readOnlyHint=False"),
        ('title="Stop everything", annotations=SETS', 'title="Stop everything", annotations=READS'),
    ],
)
def test_a_changed_guide_title_or_hint_of_the_mcp_tools_fails_the_check(tree, old, new):
    # The Rust brain says them in its own copy, which a test of its compares with python.json.
    change(tree / "src" / "skynet" / "mcp" / "__init__.py", old, new)
    result = generate(tree, "--check")
    assert result.returncode == 1 and "python.json: not what" in result.stderr, result.stderr


def test_a_section_that_cannot_be_made_fails_the_check(tree):
    (tree / "src" / "skynet" / "server" / "dispatch.py").write_text("import no_such_module\n", encoding="utf-8")
    result = generate(tree, "--check")
    assert result.returncode == 1 and "the section 'draw' could not be made" in result.stderr, result.stderr


def test_an_unknown_argument_writes_nothing(tree):
    (tree / WRITTEN[0]).write_text("mine", encoding="utf-8")
    assert generate(tree, "--chekc").returncode != 0
    assert (tree / WRITTEN[0]).read_text(encoding="utf-8") == "mine"
