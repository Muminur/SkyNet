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
from skynet.live.resolve import Found, Resolver, Unsure, look, match_ax, smallest_at
from skynet.server.session import Session
from skynet.types import Frame


# What the Windows and Linux clients call these roles.
OTHER = dict(
    Button="button",
    TextField="field",
    Link="link",
    StaticText="text",
    Tab="tab",
    RadioButton="radio",
    Image="image",
    Cell="cell",
    Row="row",
    MenuItem="menuitem",
)
AX = [True]


def el(role, title, x=10, y=10, w=80, h=20, **more):
    return dict(role="AX" + role if AX[0] else OTHER[role], title=title, x=x, y=y, w=w, h=h, **more)


@pytest.fixture(params=["macos", "windows"])
def system(request):
    AX[0] = request.param == "macos"
    yield request.param
    AX[0] = True


def name_of(target, els):
    hit = match_ax(target, els)
    return hit and hit[0]["title"]


def options_of(target, els):
    m = look(target, els)
    assert m.found is None
    return [els[i]["title"] for i in m.options]


# ------------------------------------------------------------------ the matcher
def test_a_matching_role_does_not_make_a_match(system):
    els = [el("Button", "Create account"), el("Link", "Account", y=50)]
    assert name_of("delete account button", els) is None
    assert options_of("delete account button", els) == ["Create account", "Account"]


def test_a_name_in_any_script_is_a_name(system):
    els = [el("Button", "キャンセル", y=10), el("Button", "保存", y=50), el("Button", "Удалить", y=90)]
    assert name_of("保存 button", els) == "保存"
    assert name_of("кнопка Удалить", els) is None
    assert name_of("Удалить", els) == "Удалить"
    assert name_of("削除 button", els) is None and options_of("削除 button", els) == []


def test_save_is_not_dont_save(system):
    for dont in ("Don't save", "Don\u2019t Save"):
        els = [el("Button", dont, x=10), el("Button", "Save", x=200)]
        assert name_of("Save", els) == "Save" and name_of("the Save button", els) == "Save"
        assert name_of("don't save", els) == dont
        # Only the wrong one is there: the model is told, nothing is clicked.
        assert name_of("Save", els[:1]) is None and options_of("Save", els[:1]) == [dont]


def test_two_of_the_same_name_are_a_tie(system):
    els = [el("Button", "Edit", y=90), el("Button", "Edit", y=10)]
    m = look("edit button", els)
    assert m.found is None and m.tie and m.options == [1, 0]
    # A cell and the link in it are one control.
    nested = [el("Cell", "Report", w=300, h=40), el("Link", "Report", x=20, y=15, w=60, h=20)]
    assert match_ax("Report", nested)[0] is nested[1]


def test_signs_are_names_and_a_role_alone_needs_to_be_the_only_one(system):
    els = [el("Button", "+", x=10), el("Button", "\u00d7", x=50), el("TextField", "", x=100)]
    assert name_of("+", els) == "+" and name_of("the \u00d7 button", els) == "\u00d7"
    assert match_ax("the text field", els)[0] is els[2]
    assert name_of("the button", els) is None


def test_the_mark_of_a_required_field_is_no_part_of_its_name(system):
    fields = [el("TextField", f"{n} name *", y=40 * i) for i, n in enumerate(["First", "Last", "Company"])]
    assert name_of("last name field", fields) == "Last name *"
    assert name_of("First name:", fields) == "First name *"
    assert name_of("first name field", fields[::-1]) == "First name *"
    other = [el("TextField", "Last name (required)"), el("TextField", "First name (required)", y=40)]
    assert options_of("last name field", other) == ["Last name (required)", "First name (required)"]
    # A name is no place in a list either.
    assert match_ax("last name", [el("Cell", "First name"), el("Cell", "Company name", y=40)]) is None


def test_only_equals_are_counted(system):
    save = [el("Button", "Save"), el("Button", "Don't Save", x=100)]
    for target in ("second save button", "first save", "last save"):
        assert options_of(target, save) == ["Save", "Don't Save"], target
    sent = [el("Button", "Delete message"), el("Button", "Send message", y=40)]
    assert options_of("last message", sent) == ["Delete message", "Send message"]
    mixed = [el("Button", "OK"), el("Button", "Cancel", x=100)] + [el("Link", f"Link {i}", y=40 * i) for i in (1, 2, 3)]
    assert name_of("second button", mixed) == "Cancel" and name_of("last button", mixed) == "Cancel"
    assert name_of("third button", mixed) is None
    assert name_of("second link", mixed) == "Link 2" and name_of("the last link", mixed) == "Link 3"
    # One name, each control once: the cell round a link of that name is not another.
    rows = [el("Cell", "Edit", y=50 * i, w=300, h=40) for i in range(3)]
    links = [el("Link", "Edit", x=20, y=50 * i + 10, h=20) for i in range(3)]
    els = [e for pair in zip(rows, links) for e in pair]
    assert match_ax("second edit", els)[0] is links[1]
    people = [el("Cell", n, y=40 * i, w=300) for i, n in enumerate(["Anna: hello", "Bob: hello", "Anna: bye"])]
    assert name_of("last anna", people) == "Anna: bye"
    # A list as long as the client sends may have been cut.
    many = [el("Button", f"B{i}", y=30 * i) for i in range(150)]
    assert name_of("last button", many) is None and name_of("last button", many[:149]) == "B148"
    assert name_of("B7", many) == "B7"


def test_words_for_a_kind_mean_that_kind_and_no_other(system):
    lone = [el("Button", "Delete"), el("TextField", "Name", y=50)]
    for target in ("the radio button", "the menu bar", "second radio button"):
        assert match_ax(target, lone) is None, target
    assert name_of("the File menu button", [el("Button", "File")]) == "File"
    named = [el("Button", "Row actions", y=10), el("Button", "Row actions", y=50)]
    assert match_ax("second row actions button", named)[0] is named[1]
    two = [el("Button", "Delete", y=10), el("Button", "Delete", y=50)]
    assert match_ax("second delete link", two) is None and match_ax("second delete field", two) is None
    assert match_ax("second delete button", two)[0] is two[1]


def test_rows_are_counted_and_not_their_cells_or_buttons(system):
    rows = [el("Row", "", y=40 * r, w=600, h=36) for r in range(3)]
    cells = [el("Cell", f"r{r}c{c}", x=20 + 200 * c, y=40 * r, w=150, h=30) for r in range(3) for c in range(3)]
    buttons = [
        el("Button", n, x=x, y=40 * r + 5, w=60, h=20) for r in range(3) for n, x in (("Edit", 620), ("Delete", 700))
    ]
    assert match_ax("second row", rows + cells)[0] is rows[1]
    assert match_ax("last row", rows + cells + buttons)[0] is rows[2]
    assert match_ax("second row", cells) is None  # side by side: which way to count?
    uneven = [el("Cell", "a", x=0, y=3, h=30), el("Cell", "b", x=200, y=5, h=26)]
    assert match_ax("second row", uneven) is None
    # Rows of one list, and cells that lie in none of them: which list?
    assert match_ax("second row", rows + [el("Cell", f"g{i}", x=900, y=40 * i) for i in range(5)]) is None
    assert match_ax("second row", cells[::3])[0] is cells[3]
    assert match_ax("the button in the second row", rows + buttons) is None


def row_of(role, names, x=0, y=0, w=80, step=90, **more):
    return [el(role, n, x=x + step * i, y=y, w=w, **more) for i, n in enumerate(names)]


def column_of(role, names, x=0, y=0, w=300, step=30, h=30, **more):
    return [el(role, n, x=x, y=y + step * i, w=w, h=h, **more) for i, n in enumerate(names)]


def test_the_buttons_of_a_title_bar_are_never_counted(system):
    bar = row_of("Button", ["Minimize", "Maximize", "Close"], x=300, w=30, step=30)
    asks = [el("Button", "Keep", x=200, y=200), el("Button", "Discard", x=300, y=200)]
    for els in (bar + asks, [el("Button", "Close", x=460, y=8, w=30)] + asks):
        assert name_of("the first button", els) == "Keep" and name_of("last button", els) == "Discard"
        assert name_of("third button", els) is None
    assert options_of("first button", bar) == ["Minimize", "Maximize", "Close"]
    # In another language the client's id tells them.
    named = [dict(b, title=t, id=b["title"]) for b, t in zip(bar, ["Minimieren", "Maximieren", "Schlie\u00dfen"])]
    assert name_of("second button", named) is None and name_of("second button", named + asks) == "Discard"
    # Named like one, at the end of other buttons: counted, and not clicked so.
    ends = row_of("Button", ["Retry", "Ignore", "Close"])
    assert name_of("second button", ends) == "Ignore" and name_of("last button", ends) is None
    assert name_of("close button", ends) == "Close"


def test_a_title_bar_takes_no_other_button_with_it(system):
    bar = row_of("Button", ["Minimise", "Maximise", "Close"], x=900, w=30, step=30)
    helps = row_of("Button", ["Help", "Save", "Cancel"], y=200, step=100)
    assert name_of("first button", bar + helps) is None and name_of("second button", bar + helps) is None
    ends = row_of("Button", ["Retry", "Ignore", "Close"], y=200)
    assert name_of("last button", bar + ends) is None and name_of("second button", bar + ends) == "Ignore"
    # Whatever they are called: alike, side by side, in the top right corner.
    other = row_of("Button", ["Minimieren", "Maximieren", "Schlie\u00dfen"], x=900, w=30, step=30)
    for target in ("first button", "second button", "last button"):
        assert name_of(target, other) is None, target
    # Only a button is one: not a tab or a row of that name.
    tabs = row_of("Tab", ["System", "Display", "Sound"])
    assert name_of("the third tab", tabs) == "Sound" and name_of("first tab", tabs) == "System"


def test_what_is_not_one_place_in_one_list_is_not_counted(system):
    rows = column_of("Row", [f"r{i}" for i in range(20)])
    for target in ("the second to last item", "second to last row", "the first item on the second page"):
        assert match_ax(target, rows) is None, target
    # With a menu open its items are meant.
    menu = column_of("MenuItem", ["Open", "Rename", "Delete"], x=400, w=90)
    assert match_ax("the second item", rows + menu) is None
    assert name_of("the second item", rows + row_of("MenuItem", ["File", "Edit"], y=700)) == "r1"
    # The files of a folder, or a choice, beside the entries of the side bar.
    icons = row_of("Image", ["a.png", "b.png"], x=400)
    radios = column_of("RadioButton", ["Light", "Dark"], x=400)
    tools = row_of("Button", ["New", "Sort"], x=400)
    assert match_ax("second item", rows + icons) is None and match_ax("the second one", rows + radios) is None
    assert match_ax("the second one", rows + tools) is None and name_of("second result", rows + tools) == "r1"
    # A clearly larger gap, and what leads to more results.
    links = column_of("Link", ["One a", "Two b", "Three c"], step=60, h=20)
    for last in (links + [el("Link", "More results", x=0, y=190)], links + [el("Link", "More results", x=0, y=180)]):
        assert match_ax("open the last result", last) is None
    # The options are those round the place that was asked for.
    beside = rows + [el("Link", "Help", x=700)]
    assert options_of("the last result", beside)[-2:] == ["r19", "Help"] or "r19" in options_of(
        "the last result", beside
    )
    assert "r9" in options_of("the tenth result", beside)


def test_two_groups_are_not_counted_as_one(system):
    folders = column_of("Row", ["Inbox", "Sent", "Spam"])
    mails = column_of("Row", [f"Mail {i}" for i in range(5)], y=300)
    for target in ("second row", "fourth row", "last row"):
        assert match_ax(target, folders + mails) is None, target
    assert name_of("fourth row", mails) == "Mail 3" and name_of("last row", folders) == "Spam"
    # One right below the other, less wide: another list.
    assert match_ax("fourth row", folders + column_of("Row", ["a", "b"], y=90, w=500)) is None
    # Side by side.
    assert match_ax("second row", folders + column_of("Row", ["a", "b", "c"], x=400)) is None
    browser, page = row_of("Tab", ["GitHub", "Mail", "News"]), row_of("Tab", ["Code", "Issues", "Pulls"], y=120)
    assert match_ax("fifth tab", browser + page) is None and match_ax("the third tab", browser + page) is None
    assert name_of("the third tab", browser) == "News"
    edits = column_of("Button", ["Edit", "Edit"], x=300, w=60)
    assert match_ax("second edit button", edits)[0] is edits[1]
    assert match_ax("second edit button", edits + [el("Button", "Edit", x=700, y=0)]) is None
    assert match_ax("second edit button", [edits[0], el("Button", "Edit", x=300, y=600)]) is None
    # A clearly larger gap, though all are lined up.
    assert match_ax("third button", row_of("Button", "ABC") + row_of("Button", "DEF", x=600)) is None


def test_radio_buttons_are_tabs_only_where_there_are_no_others(system):
    tabs = row_of("Tab", ["Home", "Insert", "View"])
    radios = row_of("RadioButton", ["Dark", "Light", "System"], y=400)
    assert name_of("the third tab", tabs + radios) == "View"
    assert name_of("the second tab", radios) == "Light"


def test_a_result_is_a_row_or_a_link_of_the_one_list(system):
    rows = column_of("Row", ["Annual report", "Notes", "Budget"], y=100)
    links = column_of("Link", ["Python docs", "Learn Python", "PEP 8"], y=100, step=60, h=20)
    for target in ("open the second result", "the second one", "second item in the list"):
        assert name_of(target, rows) == "Notes" and name_of(target, links) == "Learn Python", target
    assert name_of("last result", rows + column_of("Link", ["a", "b", "c"], x=20, y=105, w=40, h=18)) == "Budget"
    # Not the links of a menu bar, nor a list with links beside it.
    menu = row_of("Link", ["Home", "News", "About"])
    assert options_of("second result", menu) == ["Home", "News", "About"]
    assert match_ax("second result", menu + rows) is None and match_ax("second result", menu + links) is None


def test_hidden_elements_are_never_a_target():
    assert match_ax("Save", [el("Button", "Save", w=0)]) is None


# ------------------------------------------------------------------ the resolver
class Chooses(FakeDecider):
    def __init__(self, choice, sure):
        super().__init__({"target": choice})
        self.sure = sure

    async def decide(self, questions, **kw):
        out = await super().decide(questions, **kw)
        for a in out:
            a.confidence = self.sure
        return out


def resolver(els, choice=None, grounder=None, frame=None, sure=0.9):
    async def query():
        return els

    return Resolver(query, grounder, lambda: frame, chooser=Chooses(choice, sure) if choice else None)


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


def test_the_chooser_hears_that_a_field_has_text_and_not_which():
    asked = []

    class Hears(Chooses):
        async def decide(self, questions, **kw):
            asked.extend(questions[0].options)
            return await super().decide(questions, **kw)

    shell = dict(role="terminal", title="Shell", x=0, y=90, w=99, h=99, value="hunter2")
    r = resolver([el("TextField", "Key", value="hunter2"), el("Button", "Save all", y=50, value="on"), shell])
    r.chooser = Hears("none of these", 0.9)
    asyncio.run(r.find("save it now", wait_s=0))
    assert asked[:2] == ["1. AXTextField 'Key' (has text)", "2. AXButton 'Save all' = 'on'"]
    assert asked[2] == "3. terminal 'Shell' (has text)"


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
    # Not sure, or it does not say how sure.
    for sure in (0.5, None):
        assert isinstance(asyncio.run(find("save everything", els, choice="2. AXButton 'Save all'", sure=sure)), Unsure)
    # What it picks reads like another one: it cannot have told them apart.
    both = [el("Button", "Edit", y=10), el("Button", "Edit", y=50), el("Button", "Edit all", y=90)]
    assert isinstance(asyncio.run(find("lower edit", both, choice="2. AXButton 'Edit'")), Unsure)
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


def test_a_raw_point_is_what_is_there_not_what_is_near(system):
    els = [el("MenuItem", "OK", y=10), el("MenuItem", "Delete all files", y=31), el("MenuItem", "Copy", y=52)]

    async def body(c, a):
        await a.tool_find("OK")
        out = await a.tool_act(["click 50 36"])
        assert not out["ok"] and "not confirmed" in out["error"] and c.lines == []
        assert c.asked == ['click 50 36 (menuitem "Delete all files")']
        await a.tool_find("OK")
        assert (await a.tool_act(["click 52 22"]))["targets"][0].endswith("'OK'")
        await a.tool_find("Copy")
        out = await a.tool_act(["click 50 74"])  # nothing there
        assert not out["ok"] and "find ref" in out["error"] and c.lines == ["click 52 22"]

    live(els, body, approve=False, decider="fake")


def assert_asks(els, line, name):
    async def body(c, a):
        assert not (await a.tool_act([line]))["ok"] and c.lines == []
        assert len(c.asked) == 1 and f'"{name}"' in c.asked[0], c.asked

    live(els, body, approve=False, decider="fake")


def with_menu(layer=None, x=150, y=112):
    """Three rows, and an open menu over (or beside) the first; only macOS tells the layer."""
    more = {"layer": layer} if layer else {}
    items = [
        el("MenuItem", n, x=x, y=y + 24 * i, w=120, h=24, **more) for i, n in enumerate(["Delete forever", "Rename"])
    ]
    return column_of("Row", ["Report", "Photos", "Music"], y=100, w=400) + items


@pytest.mark.parametrize("layer", [None, "menu"])
def test_nothing_is_clicked_through_an_open_menu(system, layer):
    async def body(c, a):
        ref = (await a.tool_find("Report"))["ref"]
        for line in (
            'click @"Report"',
            'double @"Report"',
            'right-click @"Report"',
            'click @"first row"',
            f"click @{ref}",
            "click 200 115",
            "click 204 117",
            'drag @"Report" @"Music"',
            'drag @"Music" @"Report"',
        ):
            out = await a.tool_act([line])
            assert not out["ok"] and out["done"] == [], line
            over, item = out["error"].split("a menu is open over ")[1].split(": ")
            assert over.endswith("'Report'") and "'Delete forever' (@t" in item, (line, out)
        assert c.lines == [] and c.asked == []
        # The item itself is clicked as usual, also by the ref that was offered.
        offered = out["error"].split("(@")[1].split(")")[0]
        for line in (f"click @{offered}", 'click @"Delete forever"'):
            assert not (await a.tool_act([line]))["ok"]
            assert c.asked.pop() == 'click 210 124 (menuitem "Delete forever")', line
        assert (await a.tool_act(['click @"Rename"']))["ok"] and c.lines == ["click 210 148"]

    live(with_menu(layer), body, approve=False, decider="fake")


@pytest.mark.parametrize("layer", [None, "menu"])
def test_a_menu_elsewhere_stops_no_click(system, layer):
    async def body(c, a):
        assert (await a.tool_act(['click @"Report"', 'click @"Photos"']))["ok"]
        assert c.lines == ["click 200 115", "click 200 145"]

    live(with_menu(layer, x=500), body, decider="fake")


def test_a_menu_inside_a_row_covers_it_and_a_link_in_an_item_is_that_item(system):
    async def body(c, a):
        out = await a.tool_act(['click @"Report"'])
        assert "a menu is open over" in out["error"] and c.lines == []

    # A small menu that no edge of a high row shows, and a link right under a menu item.
    item = el("MenuItem", "Rename", x=160, y=110, w=80, h=20)
    live([el("Row", "Report", x=0, y=100, w=400, h=40), item], body)
    live([el("Link", "Report", x=170, y=113, w=40, h=14), item], body)
    # Its own text is part of the item, and a field in the same popover covers nothing.
    label = el("StaticText", "Rename", x=170, y=112, w=50, h=16)
    assert asyncio.run(resolver([item, label]).find("Rename", wait_s=0)).over is None
    pop = [
        el("Button", "Send", x=10, y=10, layer="popover"),
        el("StaticText", "Hi", x=5, y=5, w=90, h=40, layer="popover"),
    ]
    assert asyncio.run(resolver(pop).find("Send", wait_s=0)).over is None


def test_the_gate_takes_an_element_only_where_it_is(monkeypatch):
    from skynet.live.resolve import Aim, LiveAct

    seen = gate_spy(monkeypatch)
    ok = el("Button", "OK")

    async def body(c, a):
        for y in (20, 36):
            await c.s.brain().raw([f"click 50 {y}"], LiveAct("go on", [Aim(50, y, ok)]))

    live([], body)
    assert [t for _, _, t in seen] == [[ok], []]


def test_a_counted_target_is_not_taken_from_a_page_that_is_about_to_change():
    async def body(c, a):
        old = column_of("Row", ["Home", "Settings", "Help"])
        assert (await a.tool_act(["press enter"]))["ok"]
        c.els[:] = old

        looks = []

        async def ax_query():
            if c.s.ring.newest().t < c.s.clock.now():
                asyncio.get_running_loop().call_later(0.05, c.push, (0, 0, 9, 9), 1)
                return old
            looks.append(1)
            if len(looks) < 3:  # still loading
                return []
            return column_of("Row", ["First hit", "Second hit"], y=300)

        a.resolver.ax_query = ax_query
        out = await a.tool_act(['click @"second result"'])
        assert out["targets"] == ["AXRow 'Second hit'"], out

    live([], body)


def test_a_button_on_a_row_is_what_a_click_there_is_for(system):
    els = [el("Row", "Invoice 42", x=0, w=1000, h=20), el("Button", "Delete", x=505, w=25, h=20)]

    async def body(c, a):
        await a.tool_find("Invoice 42")
        assert not (await a.tool_act(["click 510 20"]))["ok"] and c.asked == ['click 510 20 (button "Delete")']
        c.asked.clear()
        els[1].update(x=490)  # right in the middle of it
        assert not (await a.tool_act(['click @"Invoice 42"']))["ok"]
        assert c.asked == ['click 500 20 (button "Delete" (asked for as "Invoice 42"))'] and c.lines == []
        label = (await a.tool_find("Invoice 42"))["label"]
        assert "'Invoice 42', at its " in label and label.endswith("'Delete'")

    live(els, body, approve=False, decider="fake")
    # One button right in the middle of another.
    assert_asks([el("Button", "OK", h=30), el("Button", "Delete", x=40, y=14, w=20)], 'click @"OK"', "Delete")
    # A smaller one behind it is not what the click is for.
    behind = [el("Button", "Save", h=30, dialog="Save it?"), el("Button", "Delete", x=40, y=14, w=20)]
    combo = [el("Button", "Font"), el("TextField", "", x=12, y=12, w=60, h=16)]
    for els, name in ((behind, "Save"), (combo, "Font")):
        f = asyncio.run(resolver(els).find(name, wait_s=0))
        assert f.element is els[0] and f.asked == "" and f.label.endswith(f"'{name}'")
    # What an open menu covers cannot be clicked.
    page = [el("Link", "Home", x=20, w=60, h=18), el("MenuItem", "Delete all", w=200, h=30, layer="menu")]
    assert smallest_at(page, 40, 20) is page[1]
    page[1]["layer"] = "dialog"  # which can lie behind the window
    assert smallest_at(page, 40, 20) is page[0]


def test_a_point_on_a_found_element_keeps_the_words_for_it():
    async def body(c, a):
        a.resolver.chooser = Chooses("1. AXButton ''", 0.9)
        assert (await a.tool_find("the delete icon"))["found"]
        assert not (await a.tool_act(["click 51 20"]))["ok"]
        assert c.asked == ['click 51 20 (button (asked for as "the delete icon"))']

    live([el("Button", "")], body, approve=False, decider="fake")


def test_a_verb_with_a_hyphen_is_the_verb_it_is_short_for():
    async def body(c, a):
        for verb, does in (
            ("double-click", "double"),
            ("right-click", "click"),
            ("Right_Click", "click"),
            ("type-x", "type"),
        ):
            assert live_agent._verb(f'{verb} @"Save"') == does
        c.els.append(el("Button", "Send", x=300, enabled=False))
        assert (await a._resolve_line('right-click @"Save"'))[:2] == ("right-click 50 20", None)
        await a.tool_find("Send")
        for line in ('right-click @"Send"', "right-click 340 20"):
            assert "cannot be used now" in (await a.tool_act([line]))["error"], line

    live([el("Button", "Save")], body)


def test_a_disabled_control_is_named_and_not_clicked(system):
    async def body(c, a):
        found = await a.tool_find("Submit")
        assert found["found"] and found["label"].endswith("'Submit' (disabled)")
        for line in (f"click @{found['ref']}", 'click @"Submit"', "click 50 20"):
            out = await a.tool_act([line])
            assert not out["ok"] and "cannot be used now" in out["error"], line
        assert c.lines == []

    live([el("Button", "Submit", enabled=False)], body)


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


def gate_spy(monkeypatch):
    from skynet.safety.gate import SafetyGate

    seen, real = [], SafetyGate.assess

    async def spy(self, cmd, frame=None, context="", under="", targets=(), **kw):
        seen.append((context, under, list(targets)))
        return await real(self, cmd, frame, context, under, targets, **kw)

    monkeypatch.setattr(SafetyGate, "assess", spy)
    return seen


def test_the_gate_hears_the_words_for_a_counted_target_and_the_whole_request(monkeypatch, system):
    seen = gate_spy(monkeypatch)

    async def body(c, a):
        words = "write to Anna that " + "bla " * 300 + "but do not send it"
        await a._on_event(LiveEvent("transcript_in", text=words, final=True))
        assert (await a.tool_act(['click @"second button"']))["ok"]

    live([el("Button", "Next"), el("Button", "Back", x=100)], body)
    context, under, _ = seen[0]
    assert under == 'button "Back" (asked for as "second button")'
    assert "Task: write to Anna" in context and "do not send it" in context and " [...] " in context


def test_the_gate_reads_the_element_table_for_direct_lines(monkeypatch):
    from skynet.elements import parse_table

    seen = gate_spy(monkeypatch)

    async def body(c, a):
        els = [dict(n=1, role="button", title="Delete", x=0, y=0, w=90, h=90)]
        c.s.elements.put(parse_table({"table": "e1", "frame_seq": 1, "frame": [1280, 800], "elements": els}))
        await c.s.brain().raw(["click 50 50"])

    live([], body, approve=False)
    assert [t["title"] for t in seen[0][2]] == ["Delete"]


def test_typed_text_reaches_neither_the_recap_nor_the_next_risk_check(monkeypatch):
    seen = gate_spy(monkeypatch)

    async def body(c, a):
        out = await a.tool_act(['type "hunter2 (x)"', "press tab"])
        assert out["ok"]
        assert "type [text not shown] (ok" in a.backend.recap and "press tab" in a.backend.recap
        assert "hunter2" not in a.backend.recap and "hunter2" not in seen[-1][0]
        assert "type [text not shown] (ok" in seen[-1][0]

    live([], body)
    for line in ("type hunter2", '- type "hunter2" (denied: x)', 'type #3 "hunter2" (hunter2)'):
        assert "hunter2" not in live_agent.without_text(line), line
    for line in (
        "press minus (ok)",
        "press opt+5 (ok)",
        "press ctrl+alt+q (ok)",
        "press + (ok)",
        "press a, b (ok)",
        "press numpad5 (ok)",
        "press shift+a (ok)",
        "press 4 now (ok)",
        "press 4 (ok)",
        'press "a" (ok, simulated)',
        "hold x (denied: y)",
    ):
        assert "[key not shown] (" in live_agent.without_text(line), line
    for line in (
        "click 1 2 (ok)",
        "press enter (ok)",
        "press ctrl+a (ok)",
        "press f4 (ok)",
        "press shift+tab (ok)",
        "press cmd+shift+4 (ok)",
        "hold mouse (ok)",
        "press page_down (ok)",
    ):
        assert live_agent.without_text(line) == line


def test_new_speech_is_a_new_request_before_its_words_are_known():
    async def body(c, a):
        await a._on_event(LiveEvent("transcript_in", text="delete the report", final=True))
        await a._on_event(LiveEvent("activity", active=True))
        assert "delete" not in a._about([]).task and "not known yet" in a._about([]).task

    live([], body)


def test_the_live_prompt_tells_the_model_about_refs():
    text = live_agent.LIVE_PROMPT
    assert "until the next action" in text and "ask the user" in text
    assert "options" in json.dumps([t.description for t in live_agent.TOOLS])
