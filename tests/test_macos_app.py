"""scripts/ci/macos_app.py: the app reaches the job that signs it as data. What
the build job hands over is not trusted: nothing lands outside the new folder."""

from __future__ import annotations

import importlib.util
import io
import os
import tarfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("macos_app", ROOT / "scripts" / "ci" / "macos_app.py")
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)

DIR, FILE, LINK = tarfile.DIRTYPE, tarfile.REGTYPE, tarfile.SYMTYPE


def archive(path: Path, *entries: tuple) -> str:
    """A .tar with these (name, type, link target) entries, in this order."""
    with tarfile.open(path, "w") as tar:
        for name, kind, *link in entries:
            entry = tarfile.TarInfo(name)
            entry.type, entry.mode, entry.linkname = kind, 0o755, link[0] if link else ""
            data = name.encode() if kind == FILE else b""
            entry.size = len(data)
            tar.addfile(entry, io.BytesIO(data))
    return tool.sha256(path)


GOOD = [("SkyNet.app", DIR), ("SkyNet.app/Contents", DIR), ("SkyNet.app/Contents/program", FILE)]


def unpack(tmp_path: Path, *entries: tuple) -> int:
    digest = archive(tmp_path / "x.tar", *entries)
    return tool.main(["unpack", str(tmp_path / "x.tar"), str(tmp_path / "stage"), "--sha256", digest])


def test_an_app_comes_out_as_it_went_in(tmp_path, monkeypatch):
    app = tmp_path / "SkyNet.app"
    (app / "Contents" / "lib").mkdir(parents=True)
    (app / "Contents" / "program").write_bytes(b"\xcf\xfa\xed\xfe")
    (app / "Contents" / "program").chmod(0o755)
    (app / "Contents" / "lib" / ("long" * 12)).write_text("a long name")
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "output"))
    assert tool.main(["pack", str(app), str(tmp_path / "a.tar")]) == 0
    digest = (tmp_path / "output").read_text().removeprefix("sha256=").strip()
    assert tool.main(["unpack", str(tmp_path / "a.tar"), str(tmp_path / "stage"), "--sha256", digest]) == 0
    got = tmp_path / "stage" / "SkyNet.app"
    names = sorted(p.relative_to(app) for p in app.rglob("*"))
    assert sorted(p.relative_to(got) for p in got.rglob("*")) == names and len(names) == 4
    assert (got / "Contents" / "program").read_bytes() == b"\xcf\xfa\xed\xfe"
    if os.name != "nt":
        assert os.access(got / "Contents" / "program", os.X_OK)


@pytest.mark.parametrize(
    "bad, why",
    [
        (("../evil", FILE), "leads out"),
        (("SkyNet.app/../evil", FILE), "leads out"),
        (("SkyNet.app/./x", FILE), "leads out"),
        (("/etc/evil", FILE), "leads out"),
        (("evil", FILE), "leads out"),
        ((".github/workflows/x.yml", FILE), "leads out"),
        (("SkyNet.app\\..\\evil", FILE), "leads out"),
        (("SkyNet.app/Contents/x\x1b[2J", FILE), "control characters"),
        (("SkyNet.app/Contents/l", LINK, "/bin/sh"), "link leads out"),
        (("SkyNet.app/Contents/l", LINK, "../../evil"), "link leads out"),
        (("SkyNet.app/Contents/l", LINK, "../../../SkyNet.app/x/../../y"), "link leads out"),
        (("SkyNet.app/Contents/hard", tarfile.LNKTYPE, "SkyNet.app/Contents/program"), "not a file"),
        (("SkyNet.app/Contents/dev", tarfile.CHRTYPE), "not a file"),
        (("SkyNet.app/Contents/pipe", tarfile.FIFOTYPE), "not a file"),
        (("SkyNet.app/Contents/program", FILE), "there twice"),
        (("SkyNet.app/contents/PROGRAM", FILE), "there twice"),
        (("SkyNet.app/Contents/none/x", FILE), "not inside a folder"),
        (("SkyNet.app/Contents/program/x", FILE), "not inside a folder"),
    ],
)
def test_an_entry_that_could_land_elsewhere_stops_it(tmp_path, capsys, bad, why):
    assert unpack(tmp_path, *GOOD, bad) == 1
    said = capsys.readouterr().out
    assert why in said and "\x1b" not in said
    assert not (tmp_path / "stage").exists(), "nothing is written before everything is looked at"
    assert sorted(p.name for p in tmp_path.iterdir()) == ["x.tar"]


def test_a_link_that_leads_through_another_one_is_refused(tmp_path, capsys):
    """As text M ends in the app. On disk L is the app, so M is two folders above it."""
    folders = [("SkyNet.app", DIR), ("SkyNet.app/x", DIR), ("SkyNet.app/x/y", DIR), ("SkyNet.app/x/y/z", DIR)]
    inner = ("SkyNet.app/x/y/z/L", LINK, "../../..")
    for outer, why in (("x/y/z/L/../..", "link leads out"), ("x/y/z/L/x", "through another link")):
        assert unpack(tmp_path, *folders, ("SkyNet.app/M", LINK, outer), inner) == 1
        assert why in capsys.readouterr().out and not (tmp_path / "stage").exists()


def test_two_names_that_are_one_file_on_a_mac_are_refused(tmp_path, capsys):
    one, two = "SkyNet.app/\u00e9", "SkyNet.app/e\u0301"
    assert unpack(tmp_path, *GOOD, (one, LINK, "Contents"), (two, DIR)) == 1
    assert "there twice" in capsys.readouterr().out
    assert unpack(tmp_path, *GOOD, (one, LINK, "Contents"), (f"{two}/x", FILE)) == 1
    assert "not inside a folder" in capsys.readouterr().out and not (tmp_path / "stage").exists()


def test_nothing_is_written_through_a_link(tmp_path, capsys):
    """Harmless on its own, but the next entry would land where it points."""
    link = ("SkyNet.app/Contents/l", LINK, "../Contents")
    assert unpack(tmp_path, *GOOD, link, ("SkyNet.app/Contents/l/x", FILE)) == 1
    assert "not inside a folder" in capsys.readouterr().out and not (tmp_path / "stage").exists()


UP = ("SkyNet.app/Contents/up", LINK, "../Contents/program")


@pytest.mark.skipif(os.name == "nt", reason="POSIX permission bits")
def test_links_inside_the_app_stay(tmp_path):
    """The bundled Python has them."""
    assert unpack(tmp_path, *GOOD, ("SkyNet.app/Contents/python3", LINK, "program"), UP) == 0
    assert os.readlink(tmp_path / "stage" / "SkyNet.app" / "Contents" / "python3") == "program"


def test_another_archive_than_the_build_made_is_refused(tmp_path, capsys):
    archive(tmp_path / "x.tar", *GOOD)
    for digest in ("0" * 64, "", "x"):
        assert tool.main(["unpack", str(tmp_path / "x.tar"), str(tmp_path / "stage"), "--sha256", digest]) == 1
        assert "not the file that the build job made" in capsys.readouterr().out
    assert not (tmp_path / "stage").exists()


def test_it_never_unpacks_over_something(tmp_path, capsys):
    (tmp_path / "stage").mkdir()
    assert unpack(tmp_path, *GOOD) == 1
    assert "there already" in capsys.readouterr().out
    assert list((tmp_path / "stage").iterdir()) == []
