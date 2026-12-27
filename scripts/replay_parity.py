"""Bring the line and gate parity fixtures up to date with this Python code.

    python scripts/replay_parity.py [--check]

clients/brain/lines/tests/fixtures/lines_cases.json and
clients/brain/gate/tests/fixtures/gate_cases.json hold what the Python parser
and gate answer for some 50,000 inputs. Their generator is not in this
repository: it records the inputs. This script keeps those inputs, runs each
one through src/skynet again and writes the answers, so after a change to the
grammar, the key names or the gate's rules nobody edits a fixture by hand. The
Rust crates then show where they differ (`cargo test -p skynet-lines -p
skynet-gate`). With --check it writes nothing and exits with 1 when a fixture
is not what the Python code gives now.

LINES are inputs added here: write a new one there and run the script.

It needs the brain's dependencies and the Python the fixtures were made with
(3.13): the code point sweeps follow its Unicode tables, and the sweeps over
links are left alone by a Python before 3.13.15.
"""

from __future__ import annotations

import json
import sys
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "src"), str(ROOT / "tests")]

import test_gate_parity_fixture as gate_test  # noqa: E402
import test_lines_parity_fixture as lines_test  # noqa: E402

from skynet import commands  # noqa: E402
from skynet.act import events, keys  # noqa: E402
from skynet.act.mapping import Mapping  # noqa: E402
from skynet.server.dispatch import _reported_name  # noqa: E402

# Lines that start with a command verb and do not parse, beside sentences that
# start with one, and key names that meant different keys once.
LINES = [
    "click Save",
    "Click Save",
    'Click "Save as"',
    "click the Save button",
    "Click the Save button to go on.",
    "click",
    "click: Save",
    "click -Save",
    "right_click Save",
    "double the icon",
    "Double-check the total before sending",
    "double-check the total before sending",
    "move there",
    "Move the mouse to the button",
    "Move there",
    "hover menu",
    "focus Search",
    "Focus Search",
    "Focus on the search field",
    "focus-group results",
    "Press Ctrl + Foo",
    "Press Ctrl+Foo",
    "press Ctrl + Foo",
    "Hotkey ctrl + nope",
    "Press Cmd+S to save the file.",
    "Press the + button to zoom in",
    "Press Ctrl+Shift+Foo now",
    "Press Page Down",
    "press ctrl + page up",
    "press foo+page up",
    "Press Page Down twice",
    "Press Page Down twice.",
    "Press Foo",
    "Press:",
    "1. Open Chrome",
    "2) Click Save",
    "- Click OK",
    "* Press Foo",
    "1. Press Ctrl+Foo",
    "1. click Save",
    "1. Click 99999 1",
    '1. Click "Save"',
    '1. Type "half',
    '1. Open "javascript:alert(1)"',
    "Click OK",
    "Open 3 tabs",
    "Click Save.",
    "Click.",
    "Open Chrome!",
    'Click "Save" to finish',
    'click "Save" to finish',
    'Type "hello" into the box',
    '1. Type "hello" into the box',
    'Open "Safari" first.',
    "Click (10, 20)",
    "Double-click (10, 20)",
    "scroll (10, 20, 0, 120)",
    "type (555)",
    "Click: 10 20",
    "Click at 100, 200.",
    "Move on to 10 20",
    "hold page down",
    "Release Page Up",
    "hold ctrl + page up",
    "Press the Enter key",
    "Hold the Shift key.",
    "Hold mouse sideways.",
    "Press Ctrl+?",
    "Press Cmd+T.",
    "Press Foo.",
    "press :",
    "Press :",
    "hold :",
    "Hold Foo!",
    'Click "Save',
    "Click:",
    "press:",
    "Scroll down to the prices.",
    "Wait for the page.",
    "Drag the file there!",
    "Move on",
    "move on to the next step",
    "Double check",
    "double check the total",
    "double-click 10 20",
    "Double-click 10 20",
    "Double click 10 20",
    "Double-click the icon to open it.",
    "Double-click Save",
    "right-click 10 20",
    "right click Save",
    "press comma",
    "Press the Save button",
    "Open Safari",
    "Open the settings",
    "Open-source software",
    "Type hello",
    "Type the query into the box",
    "Type-safe code",
    "Done.",
    "Say hello",
    "click's handler",
    "press delete",
    "press del",
    "press backspace",
    "press bksp",
    "press forwarddelete",
    "press shift+delete",
    "press ctrl+backspace",
    "hold delete",
    "release delete",
    "press fn",
    "press fn+f5",
    "hold fn",
    "press pgdn",
    "press arrowdown",
    "press spacebar",
    "press super",
]

# Whole replies: what one line does to the lines after it.
REPLIES = [
    '1. Click Save\n2. Type "hello"\n3. Press Enter\n',
    '1. Open Chrome\nclick 10 10\ntype "x"\n',
    "- Open Chrome\n- Click 10 10\n- release all\n",
    "1) Focus on the field\n2) Press Ctrl + S\n",
    "- Double-check the total\n- click 10 10\n",
    "1. First, look at the page\n2. click 10 10\n",
    '1. click 10 10\n2. type "x"\n3. Click OK\n4. press enter\n',
]


class Host:
    """Stands in for pytest's monkeypatch: the brain's own OS for a while."""

    def setattr(self, target, name, value) -> None:
        setattr(target, name, value)


def host(windows: bool) -> None:
    lines_test.host(Host(), windows)


def shapes() -> list[str]:
    """The lines of the table that says command, rejected or prose for each."""
    path = lines_test.FIXTURE.with_name("line_shapes.json")
    return [line for line, _ in json.loads(path.read_text(encoding="utf-8"))]


def answer(case: dict, tables: list) -> object:
    host(case["k"])
    e = None if case["e"] is None else tables[case["e"]]
    p = commands.parse_line(
        case["l"], width=case["w"], height=case["h"], index=case["i"], elements=lines_test.elements_of(e)
    )
    return lines_test.out(p, e)


def replay_lines(f: dict) -> None:
    tables = f["tables"]
    have = {(c["l"], c["k"]) for c in f["lines"] if (c["w"], c["h"], c["i"], c["e"]) == (1280, 800, 0, None)}
    for line in LINES + shapes():
        for windows in (False, True):
            if (line, windows) not in have:
                f["lines"].append({"l": line, "w": 1280, "h": 800, "i": 0, "k": windows, "o": None, "e": None})
    for c in f["lines"]:
        c["o"] = answer(c, tables)
    known = [s["ops"] for s in f["sessions"]]
    for reply in REPLIES:
        ops = [["feed", reply], ["flush"]]
        for space in ("pixels", "norm1000"):
            if known.count(ops) < 2:
                s = {"w": 1280, "h": 800, "space": space, "e": None, "k": False, "ops": ops}
                f["sessions"].append({**s, "results": [], "prose": [], "count": 0})
    for s in f["sessions"]:
        host(s["k"])
        e = None if s["e"] is None else tables[s["e"]]
        p = commands.LineParser(width=s["w"], height=s["h"], space=s["space"], elements=lines_test.elements_of(e))
        s["results"] = [
            [lines_test.out(x, e) for x in (p.feed(op[1]) if op[0] == "feed" else p.flush())] for op in s["ops"]
        ]
        s["prose"], s["count"] = p.prose, p.count

    for k in f["keys"]:
        for i, windows in ((2, False), (3, True)):
            host(windows)
            k[i] = keys.normalize_key(k[1]) if k[0] == "key" else keys.parse_combo(k[1])
    host(False)
    single = ((cp, keys.normalize_key(chr(cp))) for cp in range(0x110000) if not 0xD800 <= cp <= 0xDFFF)
    f["single_keys"] = {str(cp): k for cp, k in single if k is not None}
    sweep(f)
    act = f["act"]
    for case in act["plans"]:
        plan(case)
    act["keys"] = {"codes": dict(keys.KEY_CODES), "flags": dict(keys.MODIFIER_FLAGS)}


def sweep(f: dict) -> None:
    host(False)
    cps = [cp for a, b in f["domain"] for cp in range(a, b + 1)]
    table = lines_test.elements_of(lines_test.SAMPLE)
    for s in f["sweeps"]:
        if lines_test._link_template(s["template"]) and sys.version_info < (3, 13, 15):
            continue
        outs: dict[str, int] = {}
        codes = []
        for cp in cps:
            ch = chr(cp)
            p = commands.parse_line(s["template"].replace("{}", ch), width=1280, height=800, elements=table)
            got = lines_test._normalize(lines_test.out(p, lines_test.SAMPLE), ch)
            text = json.dumps(got, ensure_ascii=False, sort_keys=True)
            codes.append(outs.setdefault(text, len(outs)))
        width = 1 if len(outs) <= 64 else 2
        digits = lines_test.ALPHABET
        s["outs"], s["width"] = list(outs), width
        s["code"] = "".join((digits[n // 64] if width == 2 else "") + digits[n % 64] for n in codes)


def plan(case: dict) -> None:
    """As test_event_plans_and_mappings_are_the_same reads it."""
    fields = ("kind", "x", "y", "button", "click_state", "keycode", "key", "flags", "text", "dx", "dy", "ms")
    i = case["in"]
    held = events.HeldState(list(i["held"][0]), i["held"][1])
    m = None if i["m"] is None else Mapping(*i["m"])
    try:
        if i["verb"] == "<release_all>":
            evs = events.release_all(held)
        else:
            evs = events.plan_events(commands.Command(i["verb"], dict(i["args"]), raw=""), m, held)
        got = {"events": [[getattr(e, n) for n in fields] for e in evs], "desc": [e.describe() for e in evs]}
    except ValueError as e:
        got = {"error": "ValueError", "message": str(e)}
    except (KeyError, TypeError, AttributeError):
        got = {"error": "invalid"}
    got["held"] = [held.keys, held.button, held.flags, held.describe()]
    case["out"] = got


def replay_gate(f: dict) -> None:
    def verdicts(text: str) -> list:
        n = gate_test.g.normalize_for_deny(text)
        flags = int(bool(gate_test.g.DENY_TEXT.search(n))) | int(gate_test.g.windows_deny(text)) << 1
        return [text, flags] if n == text else [text, flags, n]

    f["texts"] = [verdicts(t[0]) for t in f["texts"]]
    f["probes"] = [verdicts(t[0]) for t in f["probes"]]
    f["fuzz"]["cases"] = [verdicts(t[0]) for t in f["fuzz"]["cases"]]
    for c in f["cases"]:
        p, gate_held, cmd, held = c["p"], c.get("g", []), c["c"], c.get("h", [])
        gate_test.as_brain_host(Host(), p)
        v = gate_test._gate(p, gate_held, "mutating").rule_check(gate_test._command(cmd), list(held))
        c["v"] = None if v is None else [v.action, v.reason]
        for name, mode in (("r", "mutating"), ("o", "off")):
            c[name] = int(gate_test._gate(p, gate_held, mode).needs_risk_check(gate_test._command(cmd), list(held)))
        off = gate_test._confirmations_off(p, gate_held, cmd, held)
        c.pop("x", None)
        if off is not None:
            c["x"] = off

    def name(n: str, windows: bool) -> str:
        host(windows)
        return _reported_name(n)

    names = f["reported"]["names"]
    for n in names:
        mac, win = name(n[0], False), name(n[0], True)
        n[1:] = [mac] if mac == win else [mac, win]


def main() -> int:
    if sys.argv[1:] not in ([], ["--check"]):
        sys.exit(f"usage: {sys.argv[0]} [--check]")
    check = bool(sys.argv[1:])
    stale = False
    for path, replay in ((lines_test.FIXTURE, replay_lines), (gate_test.FIXTURE, replay_gate)):
        was = path.read_text(encoding="utf-8")
        f = json.loads(was)
        if f["unidata"] != unicodedata.unidata_version:
            sys.exit(
                f"{path.name} was made with Unicode {f['unidata']}, not {unicodedata.unidata_version}: use Python 3.13"
            )
        replay(f)
        now = json.dumps(f, ensure_ascii=False, separators=(",", ":")) + "\n"
        if now != was:
            stale = True
            print(f"{path.relative_to(ROOT).as_posix()}: {'not what Python gives now' if check else 'written'}")
            if not check:
                path.write_text(now, encoding="utf-8", newline="\n")
    return int(stale and check)


if __name__ == "__main__":
    sys.exit(main())
