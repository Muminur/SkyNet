"""~/.skynet holds the brain's control socket, so it must stay private (0700)."""

import sys

import pytest

from skynet.server import socket_path
from skynet.tasks import TaskStore


def mode(path):
    return path.stat().st_mode & 0o777


@pytest.fixture
def home(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("USERPROFILE", str(tmp_path))  # the home folder on Windows
    return tmp_path


def test_task_store_creates_a_private_data_dir(home):
    TaskStore(home / ".skynet" / "tasks.sqlite").close()
    assert mode(home / ".skynet") == 0o700


def test_cli_then_brain_works_on_a_fresh_home(home):
    TaskStore(home / ".skynet" / "tasks.sqlite").close()
    # Windows has no unix socket: a file names the port and its token.
    kind = "json" if sys.platform == "win32" else "sock"
    assert socket_path(8765) == home / ".skynet" / f"control-8765.{kind}"


def test_brain_tightens_a_dir_others_could_only_read(home):
    (home / ".skynet").mkdir(mode=0o755)
    (home / ".skynet").chmod(0o755)
    socket_path(8765)
    assert mode(home / ".skynet") == 0o700


@pytest.mark.parametrize("unsafe", [0o775, 0o777, 0o757])
def test_brain_still_refuses_a_dir_others_could_write(home, unsafe):
    (home / ".skynet").mkdir()
    (home / ".skynet").chmod(unsafe)
    with pytest.raises(PermissionError):
        socket_path(8765)
    assert mode(home / ".skynet") == unsafe
