"""BENCHMARKS.md is rendered from the raw runs in benchmarks/ by
scripts/bench_report.py, so every number in it comes from a run file.
Exported with the public tree."""

from __future__ import annotations

import importlib.util
import json
import re
import shutil
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "bench_report.py"
pytestmark = pytest.mark.skipif(not SCRIPT.exists(), reason="needs scripts/bench_report.py")


@pytest.fixture(scope="module")
def report():
    sys.path.insert(0, str(SCRIPT.parent))
    spec = importlib.util.spec_from_file_location("bench_report", SCRIPT)
    mod = importlib.util.module_from_spec(spec)
    sys.modules["bench_report"] = mod
    spec.loader.exec_module(mod)
    yield mod
    sys.modules.pop("bench_report", None)
    sys.modules.pop("bench_speed", None)
    sys.path.remove(str(SCRIPT.parent))


def test_the_committed_page_is_what_the_raw_runs_render(report):
    assert (ROOT / "BENCHMARKS.md").read_text(encoding="utf-8") == report.render(), (
        "BENCHMARKS.md is stale: run make bench-report"
    )


def test_every_step_has_its_raw_run_and_every_run_is_shown(report):
    shown = {s.run for sec in report.SECTIONS for s in sec.steps}
    on_disk = {p.stem for p in report.RUNS.glob("*.json")}
    assert shown == on_disk
    for sec in report.SECTIONS:
        for step in sec.steps:
            assert step.vs is None or step.vs in shown


def test_the_prose_carries_no_number_of_its_own(report):
    """Numbers come from the run files only: the hand-written text (titles,
    what changed, section intros) has no digits."""
    for sec in report.SECTIONS:
        assert not re.search(r"\d", sec.title + sec.intro), sec.title
        for step in sec.steps:
            assert not re.search(r"\d", step.title + step.what), step.title


WINDOWS_RUNS = ("local-overhead", "since-0.3.1", "step-wait")


def test_the_windows_runs_are_complete_and_shown(report):
    assert sorted(p.name for p in (report.RUNS / "windows").iterdir()) == [f"{name}.json" for name in WINDOWS_RUNS]
    runs = [report.load(f"windows/{name}", report.RUNS) for name in WINDOWS_RUNS]
    for side in (data[k] for data in runs for k in ("before", "after")):
        assert side["cases"].keys() == report.WINDOWS_CASES.keys()
        for i, mean in enumerate(side["mean"]):  # each run's number is the mean of its cases
            assert mean == pytest.approx(sum(c[i] for c in side["cases"].values()) / len(side["cases"]), abs=0.1)
        assert all(len(c) == len(side["mean"]) for c in side["cases"].values())
    page = report.render()
    for name in WINDOWS_RUNS:
        assert f"(benchmarks/windows/{name}.json)" in page, name


def test_what_a_step_costs_since_a_release_comes_from_its_run_file(report, tmp_path):
    shutil.copytree(report.RUNS, tmp_path, dirs_exist_ok=True)
    path = tmp_path / "windows" / "since-0.3.1.json"
    data = json.loads(path.read_text(encoding="utf-8"))
    data["before"]["version"], data["after"]["version"] = "1.2.3", "1.2.4"
    runs = len(data["before"]["mean"])
    data["before"]["cases"]["drive-notepad-3turns"] = [100.0] * runs
    data["after"]["cases"]["drive-notepad-3turns"] = [700.0] * runs
    path.write_text(json.dumps(data), encoding="utf-8")
    page = report.render(tmp_path)
    assert "### From 1.2.3 to 1.2.4" in page and "| case | 1.2.3 (ms) | 1.2.4 (ms) | change (ms) |" in page
    assert "| `drive-notepad-3turns` | 100 | 700 | +600 |" in page
    assert "about 300 ms more in Drive" in page  # the task acts twice


def test_a_row_since_a_release_never_contradicts_itself(report):
    """Rounded to whole ms, 19.56 and 19.46 read "20 | 19 | +0": the change is that of the times shown."""
    assert report._row("`a`", 19.56, 19.46) == "| `a` | 19.6 | 19.5 | -0.1 |"
    assert report._row("`a`", 19.56, 19.54) == "| `a` | 19.6 | 19.5 | -0.1 |"
    assert report._row("`a`", 26.0, 26.04) == "| `a` | 26.0 | 26.0 | +0.0 |"
    assert report._row("`a`", 99.4, 100.4) == "| `a` | 99 | 100 | +1 |"
    assert report._row("`a`", 293.4, 540.6) == "| `a` | 293 | 541 | +248 |"
    section = report.render().split("### From ")[1].split("\n\n")[3]
    rows = [[cell.strip() for cell in line.split("|")[2:5]] for line in section.splitlines()[2:]]
    assert len(rows) == len(report.WINDOWS_CASES) + 1
    for before, after, change in rows:
        digits = len(before.partition(".")[2])
        assert len(after.partition(".")[2]) == len(change.partition(".")[2]) == digits, (before, after, change)
        assert round(float(after) - float(before), digits) == float(change), (before, after, change)


def test_a_run_file_change_shows_on_the_page(report, tmp_path):
    shutil.copytree(report.RUNS, tmp_path, dirs_exist_ok=True)
    data = json.loads((tmp_path / "speed-baseline.json").read_text(encoding="utf-8"))
    data["date"] = "1999-01-01"
    for r in data["results"]["search"]:
        r["action_ms"] = 1234
    (tmp_path / "speed-baseline.json").write_text(json.dumps(data), encoding="utf-8")
    page = report.render(tmp_path)
    assert "1999-01-01" in page and "| search | " in page and "1234 / 1234" in page
