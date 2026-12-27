"""One list of key names for the brain and every client.

protocol/key-names.v1.json says which names a key line may use and the key
each one presses on every system. Here the Python brain's tables are checked
against it; the Rust brain, the Rust clients (Windows, Linux) and the Mac app
have the same test of their own table (clients/brain/lines/src/keys.rs,
clients/core/src/lines.rs, clients/windows/src/keys.rs,
clients/linux/src/keysyms.rs, app/Tests/SkyNetCoreTests/ParserTests.swift).
"""

from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

from brain_host import as_brain_host
from skynet.act import keys
from skynet.act.windows import VK_NAMES
from skynet.commands import Command, Rejected, parse_line

ROOT = Path(__file__).resolve().parents[1]
LIST = json.loads((ROOT / "protocol/key-names.v1.json").read_text(encoding="utf-8"))
KEYS = LIST["keys"]
ALIASES = {alias: key for key, entry in KEYS.items() for alias in entry["aliases"]}


def test_the_python_tables_are_the_shared_list():
    assert keys.KEY_CODES == {k: v["macos"] for k, v in KEYS.items()}
    assert keys.ALIASES == ALIASES
    assert keys.MODIFIERS == set(LIST["modifiers"])
    assert not set(ALIASES) & set(KEYS), "a name is a key or another name for one, not both"
    named = {k: v["windows"] for k, v in KEYS.items() if v["windows"] != "layout"}
    assert {k: VK_NAMES.get(k) for k in named} == named
    for system, name in (("windows", "win32"), ("linux", "linux")):
        assert keys.ABSENT[name] == {k for k, v in KEYS.items() if v[system] is None}


@pytest.mark.parametrize("system", ["macos", "windows", "linux"])
def test_every_name_is_the_same_key_on_every_system(monkeypatch, system):
    as_brain_host(monkeypatch, system)
    for name, key in {**ALIASES, **{k: k for k in KEYS}}.items():
        want = key if KEYS[key][system] is not None else None
        assert keys.normalize_key(name) == keys.normalize_key(name.upper()) == want, name
        if name not in "+,`":  # alone these are written plus, comma and backtick
            line = parse_line(f"press {name}")
            assert isinstance(line, Command if want else Rejected), name
    assert keys.normalize_key("delete") == "forwarddelete" and keys.normalize_key("backspace") == "backspace"


def test_the_mac_app_has_the_same_table():
    """The Swift tests read the list themselves; this fails sooner, on any system."""
    source = (ROOT / "app/Sources/SkyNetCore/Keys.swift").read_text(encoding="utf-8")

    def table(name: str) -> list[tuple[str, str]]:
        body = re.search(rf"let {name}: \[[^\]]*\] = \[\n(.*?)\n    \]", source, re.S)
        assert body, name
        text = re.sub(r"^\s*//.*$", "", body[1], flags=re.M)
        return [(json.loads(k), v) for k, v in re.findall(r'("(?:\\.|[^"\\])+"): ("(?:\\.|[^"\\])+"|\d+)', text)]

    assert {k: int(v) for k, v in table("codes")} == {k: v["macos"] for k, v in KEYS.items()}
    assert {k: json.loads(v) for k, v in table("aliases")} == ALIASES
