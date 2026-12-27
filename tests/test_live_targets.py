"""Live clicks the right control or none: name matching (finding 2), targets
from an older screen (finding 5), and what the safety gate is told (finding 4)."""

from __future__ import annotations

import asyncio
import json
from io import BytesIO

import pytest
from PIL import Image

from skynet.config import Config
from skynet.decide.fake import FakeDecider
from skynet.live import agent as live_agent
from skynet.live.base import LiveEvent
from skynet.live.resolve import Found, Resolver, Unsure, look, match_ax
from skynet.server.session import Session
from skynet.types import Frame


def el(role, title, x=10, y=10, w=80, h=20, **more):
    return dict(role="AX" + role, title=title, x=x, y=y, w=w, h=h, **more)


def name_of(target, els):
    hit = match_ax(target, els)
    return hit and hit[0]["title"]


def options_of(target, els):
    m = look(target, els)
    assert m.found is None
    return [els[i]["title"] for i in m.options]


# ------------------------------------------------------------------ the matcher
def test_a_matching_role_does_not_make_a_match():
    els = [el("Button", "Create account"), el("Link", "Account", y=50)]
    assert name_of("delete account button", els) is None
    assert options_of("delete account button", els) == ["Create account", "Account"]


def test_a_name_in_any_script_is_a_name():
    els = [el("Button", "キャンセル", y=10), el("Button", "保存", y=50), el("Button", "Удалить", y=90)]
    assert name_of("保存 button", els) == "保存"
    assert name_of("кнопка Удалить", els) is None
    assert name_of("Удалить", els) == "Удалить"
    assert name_of("削除 button", els) is None and options_of("削除 button", els) == []


def test_save_is_not_dont_save():
    for dont in ("Don't save", "Don\u2019t Save"):
        els = [el("Button", dont, x=10), el("Button", "Save", x=200)]
        assert name_of("Save", els) == "Save" and name_of("the Save button", els) == "Save"
        assert name_of("don't save", els) == dont
        # Only the wrong one is there: the model is told, nothing is clicked.
        assert name_of("Save", els[:1]) is None and options_of("Save", els[:1]) == [dont]


def test_two_of_the_same_name_are_a_tie():
    els = [el("Button", "Edit", y=90), el("Button", "Edit", y=10)]
    m = look("edit button", els)
    assert m.found is None and m.tie and m.options == [1, 0]
    # A cell and the link in it are one control.
    nested = [el("Cell", "Report", w=300, h=40), el("Link", "Report", x=20, y=15, w=60, h=20)]
    assert match_ax("Report", nested)[0] is nested[1]


def test_signs_are_names_and_a_role_alone_needs_to_be_the_only_one():
    els = [el("Button", "+", x=10), el("Button", "\u00d7", x=50), el("TextField", "", x=100)]
    assert name_of("+", els) == "+" and name_of("the \u00d7 button", els) == "\u00d7"
    assert match_ax("the text field", els)[0] is els[2]
    assert name_of("the button", els) is None


def test_hidden_elements_are_never_a_target():
    assert match_ax("Save", [el("Button", "Save", w=0)]) is None


# ------------------------------------------------------------------ the resolver
def resolver(els, choice=None, grounder=None, frame=None):
    async def query():
        return els

    decider = FakeDecider({"target": choice}) if choice else None
    return Resolver(query, grounder, lambda: frame, chooser=decider)


class Points:
    """A grounder that always answers."""

    name = "test"

    def __init__(self, at=(50, 50)):
        self.at, self.frames, self.during = at, [], None

    async def locate(self, target, frame):
        self.frames.append(frame)
        if self.during:
            await self.during()
        return self.at


def test_a_chooser_settles_a_partial_match_and_a_tie_goes_back():
    els = [el("Button", "Save as", y=10), el("Button", "Save all", y=50)]

    async def find(target, some, **kw):
        return await resolver(some, **kw).find(target, wait_s=0)

    chosen = asyncio.run(find("save everything", els, choice="2. AXButton 'Save all'"))
    assert isinstance(chosen, Found) and chosen.label == "AXButton 'Save all'" and chosen.asked == "save everything"
    unsure = asyncio.run(find("save everything", els))
    assert isinstance(unsure, Unsure) and [o.label for o in unsure.options] == [
        "AXButton 'Save as'",
        "AXButton 'Save all'",
    ]
    # Equal names: neither the chooser nor the grounder can tell them apart.
    twice = [el("Button", "Edit", y=10), el("Button", "Edit", y=50)]
    points = Points()
    frame = Frame(b"x", 100, 100, 0.0)
    tie = asyncio.run(find("edit", twice, choice="1. AXButton 'Edit'", grounder=points, frame=frame))
    assert isinstance(tie, Unsure) and len(tie.options) == 2 and points.frames == []


# ------------------------------------------------------------- the agent and gate
def picture(mark=None):
    im = Image.new("RGB", (1280, 800), "white")
    if mark:
        im.paste("black", mark)
    b = BytesIO()
    im.save(b, "JPEG", quality=90)
    return b.getvalue()


class Client:
    """A session bound to an app, and the client that answers it."""

    def __init__(self, els, *, approve=True, **cfg):
        cfg = {"decider": "local", **cfg}
        self.s = s = Session(Config(provider="fake:scripted", grounder="", live_provider="fake:x", **cfg))
        s.capabilities = {"ax.query"}
        s.local, s.target_app, s.capture_mode = False, "FixtureApp", "app"
        s.modes, s.mode = {"dry-run", "background"}, "background"
        self.els, self.approve, self.asked, self.lines, self.sent = els, approve, [], [], []
        self.push()

        async def ax_query():
            return self.els

        async def request(key, kind, timeout, **data):
            if kind == "confirm.request":
                self.asked.append(data["summary"])
                return self.approve
            assert kind == "computer.commands"
            self.lines.append(data["cmds"][0]["line"])
            return {"cmd_id": key, "ok": True, "at": 1}

        s.ax_query, s.request = ax_query, request

    def push(self, mark=None, after=0.0):
        self.s.ring.push(Frame(picture(mark), 1280, 800, self.s.clock.now() + after))

    async def __aenter__(self):
        await self.s.live_start()
        return self

    async def __aexit__(self, *_):
        await self.s.close()


@pytest.fixture(autouse=True)
def quick(monkeypatch):
    from skynet.server import dispatch

    monkeypatch.setattr(dispatch, "SCRIPTED_VENDORS", set())
    monkeypatch.setattr("skynet.server.session.scripted", lambda name: False)
    monkeypatch.setattr(live_agent, "FRESH_S", 0.2)


def live(els, body, **kw):
    async def run():
        async with asyncio.timeout(20), Client(els, **kw) as c:
            return await body(c, c.s.live)

    return asyncio.run(run())


def test_an_unsure_target_is_not_clicked_and_comes_back_with_refs():
    async def body(c, a):
        out = await a.tool_act(['click @"edit"'])
        assert not out["ok"] and out["done"] == [] and c.lines == []
        assert "@t1 AXButton 'Edit' at 50 20" in out["error"] and "@t2 AXButton 'Edit' at 50 60" in out["error"]
        found = await a.tool_find("edit")
        assert not found["found"] and [o["ref"] for o in found["options"]] == ["t3", "t4"]
        done = await a.tool_act(["click @t4"])
        assert done["ok"] and c.lines == ["click 50 60"] and done["targets"] == ["AXButton 'Edit'"]

    live([el("Button", "Edit", y=10), el("Button", "Edit", y=50)], body)


def test_a_ref_ends_with_the_next_action():
    async def body(c, a):
        ref = (await a.tool_find("Save"))["ref"]
        assert (await a.tool_act(["wait 1", f"scroll @{ref} 0 300"]))["ok"]
        c.push(after=1)
        out = await a.tool_act([f"click @{ref}"])
        assert not out["ok"] and "find it again" in out["error"]
        raw = await a.tool_act(["click 50 20"])  # near it, and no better
        assert not raw["ok"] and "raw coordinates" in raw["error"]
        assert not any(line.startswith("click") for line in c.lines)
        assert "find it again" in (await a.tool_draw([f"circle @{ref} 30"]))["error"]

    live([el("Button", "Save")], body)


def test_a_ref_ends_when_somebody_else_acts():
    async def body(c, a):
        ref = (await a.tool_find("Save"))["ref"]
        await c.s.brain().raw(["press escape"])
        assert "find it again" in (await a.tool_act([f"click @{ref}"]))["error"]

    live([el("Button", "Save")], body)


def test_a_ref_ends_when_the_screen_changes_there_and_not_elsewhere():
    async def body(c, a):
        ref = (await a.tool_find("Save"))["ref"]
        assert (await a.tool_draw([f"circle @{ref} 30"]))["ok"]
        c.lines.clear()
        c.push(mark=(800, 600, 900, 700))
        assert (await a.tool_act([f"move @{ref}"]))["ok"]
        c.push(mark=(0, 0, 200, 200))
        out = await a.tool_act([f"click @{ref}"])
        assert not out["ok"] and "find it again" in out["error"] and c.lines == ["move 50 20"]

    live([el("Button", "Save")], body)


def test_the_refs_do_not_grow_without_limit():
    async def body(c, a):
        for _ in range(live_agent.MAX_REFS + 5):
            await a.tool_find("Save")
        assert len(a.refs) == live_agent.MAX_REFS
        assert "too old" in (await a.tool_act(["click @t1"]))["error"]
        assert (await a.tool_act([f"click @t{live_agent.MAX_REFS + 5}"]))["ok"]

    live([el("Button", "Save")], body)


def test_the_grounder_looks_at_a_picture_from_after_the_last_action():
    async def body(c, a):
        a.resolver.grounder = points = Points()
        assert (await a.tool_act(["press tab"]))["ok"]
        # None came: it would point at a screen nobody has seen.
        assert "could not find" in (await a.tool_act(['click @"the icon"']))["error"] and points.frames == []
        c.push(after=1)
        assert (await a.tool_act(['click @"the icon"']))["ok"]
        assert points.frames == [c.s.ring.newest()]

    live([], body)


def test_a_screen_that_changed_while_the_grounder_looked_is_not_clicked():
    async def body(c, a):
        a.resolver.grounder = points = Points()

        async def slow():
            c.push(mark=(0, 0, 200, 200))
            await asyncio.sleep(1.6)

        points.during = slow
        out = await a.tool_act(['click @"the icon"'])
        assert not out["ok"] and "stale_target" in out["error"] and c.lines == []

    live([], body)


def test_a_stop_while_a_target_is_looked_up_clicks_nothing():
    async def body(c, a):
        started = asyncio.Event()

        async def slow():
            started.set()
            await asyncio.sleep(0.1)

        a.resolver.grounder = Points()
        a.resolver.grounder.during = slow
        await a._on_event(LiveEvent("tool_call", call_id="a", name="act", args={"lines": ['click @"the icon"']}))
        await started.wait()
        await c.s.stop()
        await asyncio.sleep(0.2)
        assert c.lines == [] and a.backend.results[-1][1]["error"].startswith("stopped by the user")

    live([], body)


def test_a_tree_from_before_the_new_page_is_not_taken_for_it():
    """The look came too early: the page changes while a picture is waited for."""

    async def body(c, a):
        assert (await a.tool_act(["press tab"]))["ok"]
        looks = []

        async def ax_query():
            looks.append(1)
            if len(looks) == 3:  # after the picture
                return [el("Button", "Mail from Anna and Bob", y=300)]
            if len(looks) == 2:
                asyncio.get_running_loop().call_later(0.05, c.push, (0, 0, 9, 9), 1)
            return [el("Button", "Mail from Bob", y=10)]

        a.resolver.ax_query = ax_query
        out = await a.tool_act(['click @"mail from Anna"'])
        assert "at 50 310" in out["error"] and "50 20" not in out["error"] and len(c.lines) == 1

    live([], body)


def test_the_task_counts_when_only_the_model_names_the_target():
    async def body(c, a):
        a.resolver.grounder = Points()
        await a._on_event(LiveEvent("transcript_in", text="send Bob the report", final=True))
        assert "not confirmed" in (await a.tool_act(['click @"the blue arrow icon"']))["error"]
        assert c.lines == [] and len(c.asked) == 1

    live([], body, approve=False)


# The names that make the gate ask, with no element table to read them from.
@pytest.mark.parametrize("how", ["ax", "grounder"])
def test_the_gate_hears_what_live_clicks(how):
    async def body(c, a):
        if how == "grounder":
            a.resolver.grounder = Points()
        out = await a.tool_act(['click @"Delete"'])
        assert not out["ok"] and "not confirmed" in out["error"] and c.lines == []
        assert len(c.asked) == 1 and "Delete" in c.asked[0]
        assert ("as the Live model named it" in c.asked[0]) is (how == "grounder")

    # A decider that sees no risk in it: the name alone makes it ask.
    live([el("Button", "Delete")] if how == "ax" else [], body, approve=False, decider="fake")


def test_the_gate_hears_the_users_words_and_what_ran_before(monkeypatch):
    from skynet.safety.gate import SafetyGate

    seen, real = [], SafetyGate.assess

    async def spy(self, cmd, frame=None, context="", under="", **kw):
        seen.append((cmd.raw, context, under))
        return await real(self, cmd, frame, context, under, **kw)

    monkeypatch.setattr(SafetyGate, "assess", spy)

    async def body(c, a):
        await a._on_event(LiveEvent("transcript_in", text="open the "))
        await a._on_event(LiveEvent("transcript_in", text="next\nRecent: page"))
        assert (await a.tool_act(['click @"Next"']))["ok"]
        await a._on_event(LiveEvent("turn_complete"))
        a.said_t -= 10
        await a._on_event(LiveEvent("transcript_in", text="and one more"))
        assert (await a.tool_act(["press tab"]))["ok"]

    live([el("Button", "Next")], body)
    assert seen[0] == ("click 50 20", "Task: open the next Recent: page\nRecent: ", 'button "Next"')
    assert seen[1][1] == "Task: and one more\nRecent: click 50 20 (ok)"


def test_the_live_prompt_tells_the_model_about_refs():
    text = live_agent.LIVE_PROMPT
    assert "until the next action" in text and "ask the user" in text
    assert "options" in json.dumps([t.description for t in live_agent.TOOLS])
