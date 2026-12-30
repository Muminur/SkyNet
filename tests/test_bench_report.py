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


def test_the_windows_runs_are_complete_and_shown(report):
    assert sorted(p.name for p in (report.RUNS / "windows").iterdir()) == ["local-overhead.json", "step-wait.json"]
    both = [report.load(f"windows/{name}", report.RUNS) for name in ("local-overhead", "step-wait")]
    for side in (data[k] for data in both for k in ("before", "after")):
        assert side["cases"].keys() == report.WINDOWS_CASES.keys()
        for i, mean in enumerate(side["mean"]):  # each run's number is the mean of its cases
            assert mean == pytest.approx(sum(c[i] for c in side["cases"].values()) / len(side["cases"]), abs=0.1)
        assert all(len(c) == len(side["mean"]) for c in side["cases"].values())


def test_a_run_file_change_shows_on_the_page(report, tmp_path):
    shutil.copytree(report.RUNS, tmp_path, dirs_exist_ok=True)
    data = json.loads((tmp_path / "speed-baseline.json").read_text(encoding="utf-8"))
    data["date"] = "1999-01-01"
    for r in data["results"]["search"]:
        r["action_ms"] = 1234
    (tmp_path / "speed-baseline.json").write_text(json.dumps(data), encoding="utf-8")
    page = report.render(tmp_path)
    assert "1999-01-01" in page and "| search | " in page and "1234 / 1234" in page
