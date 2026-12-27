"""Resolve a spoken target ("the search field", "the second result") to a point.

Order, cheapest first:
1. the one element of the accessibility tree that goes by exactly that name
   (from the client: zero model cost, a few ms);
2. a choice question over the numbered tree (the decider, text only);
3. a grounding model on the newest frame (configurable: Gemini computer use,
   any vision model through a provider spec, or a local MLX/LM Studio server
   through `openai-compatible:` / `lmstudio:`).

The live model never sends raw coordinates it is unsure of: it names the
target and this module finds it. What none of them is sure of is not clicked:
the model gets what it could be (`Unsure`).
"""

from __future__ import annotations

import asyncio
import time
from dataclasses import dataclass, field
from typing import Any, Awaitable, Callable

from ..commands import POINTER, Command, parse_line
from ..elements import ElementStore, ElementTable
from ..providers.base import Message
from ..types import Frame

# What the roles of the three clients are to the matcher (AX names from macOS,
# the others from `uia.rs` and `atspi.rs`). Any other role is no target of its
# own (a group, a window, a document).
KINDS = {
    "AXTextField": "field",
    "AXTextArea": "field",
    "AXSearchField": "field",
    "field": "field",
    "AXComboBox": "combobox",
    "combobox": "combobox",
    "AXButton": "button",
    "button": "button",
    "AXMenuButton": "menubutton",
    "AXPopUpButton": "menubutton",
    "AXLink": "link",
    "link": "link",
    "AXCheckBox": "checkbox",
    "checkbox": "checkbox",
    "AXRadioButton": "radio",
    "radio": "radio",
    "AXTab": "tab",
    "tab": "tab",
    "AXMenuItem": "menuitem",
    "AXMenuBarItem": "menuitem",
    "menuitem": "menuitem",
    "AXSlider": "slider",
    "slider": "slider",
    "AXRow": "row",
    "row": "row",
    "AXCell": "cell",
    "cell": "cell",
    "AXDisclosureTriangle": "disclosure",
    "AXImage": "image",
    "image": "image",
    "AXStaticText": "text",
    "text": "text",
}
FIELDS = {"field", "combobox"}
# Before the rows, cells and pictures they sit in or hold.
CONTROLS = FIELDS | {"button", "menubutton", "link", "checkbox", "radio", "tab", "menuitem", "slider"}
ROWS = {"row", "cell"}
ROLE_WORDS: dict[str, set[str]] = {
    "field": FIELDS,
    "box": FIELDS,
    "input": FIELDS,
    "textbox": FIELDS,
    "searchbox": FIELDS,
    "bar": FIELDS,
    "button": {"button", "menubutton"},
    "link": {"link"},
    "checkbox": {"checkbox"},
    "radio": {"radio"},
    "tab": {"tab", "radio"},
    "menu": {"menuitem", "menubutton"},
    "row": ROWS,
}
# Two role words that are one ("the radio button" is no push button; Windows and
# Linux call a menu button a button). Any others
# side by side mean what both do ("menu button"), which can be nothing.
COMPOUND: dict[tuple[str, ...], set[str]] = {
    ("radio", "button"): {"radio"},
    ("tab", "button"): ROLE_WORDS["tab"],
    ("menu", "button"): ROLE_WORDS["button"],
}
# The buttons of a title bar are not what "the first button" means. (By name, or
# by the id Windows gives them in any language.)
CAPTIONS = {
    ("minimize",),
    ("minimise",),
    ("maximize",),
    ("maximise",),
    ("minimize", "restore"),
    ("maximize", "restore"),
    ("restore",),
    ("restore", "down"),
    ("close",),
    ("zoom",),
    ("full", "screen"),
    ("help",),
    ("context", "help"),
    ("system",),
}
# "The second result", "the third item", "the last one": of the list there is.
THINGS = {"result", "item", "one"}
# What else those words can mean, when the screen has it beside the list.
PICKS = {"image", "radio", "checkbox"}
# The first word of a link that is no result, but leads to more of them.
PAGERS = {"more", "next", "previous", "show", "load", "see"}
# Lined up: this close at the top or at the left, in frame pixels.
ALIGNED = 4
# A client sends at most this many elements (`privacy.rs`; LiveSupport.swift) and
# does not say whether there were more: nothing is counted in a list that full.
CUT_AT = (150, 300)
ORDINALS = {
    "first": 1,
    "1st": 1,
    "second": 2,
    "2nd": 2,
    "third": 3,
    "3rd": 3,
    "fourth": 4,
    "4th": 4,
    "fifth": 5,
    "5th": 5,
    "sixth": 6,
    "6th": 6,
    "seventh": 7,
    "eighth": 8,
    "ninth": 9,
    "tenth": 10,
    "last": -1,
}
STOP = {
    "the",
    "a",
    "an",
    "on",
    "in",
    "of",
    "to",
    "at",
    "for",
    "please",
    "that",
    "this",
    "it",
    "one",
    "item",
    "element",
    "named",
    "called",
    "labeled",
    "with",
    "list",
    "page",
    "screen",
    "window",
    "click",
    "open",
    "press",
    "tap",
}
# Around a name: "click the Save button on the page, please".
LEAD = {"click", "press", "tap", "open", "please", "the", "a", "an", "this", "that", "on", "to"}
NAMED = {"named", "called", "labeled", "labelled"}
ARTICLES = {"the", "a", "an", "this", "that", "please", "text"}
PLACES = {"page", "screen", "window", "list"}
# Characters outside ASCII that end a word, as inclusive ranges: spaces,
# punctuation, arrows, icons and emoji. Everything else there belongs to a word,
# whatever its script (`live_resolve.rs` has the same table).
NOT_WORD = (
    (0x80, 0xA9), (0xAB, 0xB4), (0xB6, 0xB9), (0xBB, 0xBF), (0xD7, 0xD7), (0xF7, 0xF7),
    (0x60C, 0x60C), (0x61B, 0x61F), (0x964, 0x965), (0x2000, 0x2BFF), (0x2E00, 0x2E7F),
    (0x3000, 0x3004), (0x3008, 0x3020), (0x3030, 0x3030), (0xE000, 0xF8FF), (0xFE00, 0xFE6F),
    (0xFF00, 0xFF0F), (0xFF1A, 0xFF20), (0xFF3B, 0xFF40), (0xFF5B, 0xFF65), (0x1F000, 0x1FAFF),
)  # fmt: skip
# Signs that can be all there is to a name ("+", "×"): words of their own.
SIGNS = set("+&#@%$*=<>|~^×÷−←↑→↓✕✖✓✔")


def _in_word(c: str) -> bool:
    n = ord(c)
    if n < 0x80:
        return "a" <= c <= "z" or "0" <= c <= "9"
    return not any(a <= n <= b for a, b in NOT_WORD)


def words(text: str) -> list[str]:
    """The words of any script and the signs, lower case, a plural `s` dropped."""
    out: list[str] = []
    cur = ""
    for c in text.lower() + " ":
        if _in_word(c):
            cur += c
            continue
        if cur:
            plural = cur.isascii() and len(cur) > 3 and cur.endswith("s") and not cur.endswith("ss")
            out.append(cur[:-1] if plural else cur)
            cur = ""
        if c in SIGNS:
            out.append(c)
    return out


@dataclass
class Found:
    x: int
    y: int
    label: str
    via: str  # "ax" | "ax+choice" | "grounder:<name>"
    ms: float
    score: float = 1.0
    role: str = ""
    # The frame that showed it there. None: the element tree said so this
    # moment, whatever the newest frame shows.
    frame: Frame | None = None
    element: dict | None = None  # as the client sent it
    asked: str = ""  # the description, when `label` is not exactly that
    over: "Found | None" = None  # what an open menu has over this point: a click is for that
    acts: int = 0  # the agent's count of actions then (LiveAgent._acts)

    def as_dict(self) -> dict[str, Any]:
        return {"x": self.x, "y": self.y, "label": self.label, "via": self.via, "ms": round(self.ms, 1)}


@dataclass
class Aim:
    """What Live meant by the point (x, y) of a line, for the safety gate."""

    x: int
    y: int
    element: dict | None = None
    asked: str = ""  # the model's words for it, when the element is not named exactly so


@dataclass
class LiveAct:
    """What the safety gate cannot see in the pixel lines of a Live call."""

    task: str  # the person's own last words
    aims: list[Aim] = field(default_factory=list)
    frame: Frame | None = None  # the picture the points are from; None: the newest
    more: bool = False  # another line of the same call follows


@dataclass
class Unsure:
    """Nothing on screen is surely the target. `options`: what it could be, in
    reading order. Whoever asked decides; nothing is clicked."""

    options: list[Found]


@dataclass
class Match:
    """What `look` made of a description: indexes into the candidates."""

    found: int | None = None
    score: float = 0.0
    options: list[int] = field(default_factory=list)  # what else it could be
    tie: bool = False  # the options all go by exactly this name


def candidate_text(c: dict) -> str:
    return " ".join(str(c.get(k) or "") for k in ("title", "label", "placeholder", "id", "value"))


def kind(c: dict) -> str:
    """What its role is, whatever the system ("": no target of its own)."""
    return KINDS.get(c.get("role", ""), "")


def describe(c: dict) -> str:
    name = next((c[k] for k in ("title", "label", "placeholder", "id") if c.get(k)), "")
    return f"{c.get('role', '')} '{name}'".strip() + (" (disabled)" if c.get("enabled") is False else "")


def _usable(c: dict) -> bool:
    return c.get("w", 1) > 0 and c.get("h", 1) > 0


def _place(c: dict) -> tuple[int, float]:
    """Reading order: rows of 8 px, then left to right."""
    return round(c.get("y", 0) / 8), c.get("x", 0)


def _meant(run: list[str]) -> set[str] | None:
    """The kinds these role words mean together; None: there are none."""
    if not run:
        return None
    if tuple(run) in COMPOUND:
        return COMPOUND[tuple(run)]
    return set.intersection(*(ROLE_WORDS[w] for w in run)) or {"-"}  # ("-": no kind at all)


def _variants(toks: list[str]) -> list[tuple[int, list[str], set[str] | None]]:
    """The names a description may mean, the fullest first: (words left out,
    the name, the kinds those meant). "the Save button" is a control named "the
    Save button", or a button named "Save"."""
    fronts: list[tuple[int, list[str]]] = [(0, [])]
    roles: list[str] = []
    for i, t in enumerate(toks):
        if t in ROLE_WORDS:
            roles = [*roles, t]
        elif t not in LEAD and t not in NAMED:
            break
        fronts.append((i + 1, roles))
    backs: list[tuple[int, list[str]]] = [(len(toks), [])]
    n, roles = len(toks), []
    while n:
        if toks[n - 1] in ROLE_WORDS:
            roles = [toks[n - 1], *roles]
            n -= 1
        elif toks[n - 1] in ("please", "element", "item"):
            n -= 1
        elif n > 3 and toks[n - 1] in PLACES and toks[n - 2] in ("the", "this") and toks[n - 3] in ("on", "in"):
            n -= 3
        else:
            break
        backs.append((n, roles))
    out = [(a + len(toks) - b, toks[a:b], _meant(ra + rb)) for a, ra in fronts for b, rb in backs if a < b]
    return sorted(out, key=lambda v: v[0])


def _holding(c: dict) -> str:
    """Its value for the chooser; not of what one types into (a field, a
    terminal, a document), which can be a password."""
    if not c.get("value"):
        return ""
    return f" = {str(c['value'])[:40]!r}" if kind(c) in CONTROLS - FIELDS | {"text"} else " (has text)"


def _open(c: dict) -> bool:
    """On a layer that lies over the window. (A dialog can lie behind another.)"""
    return c.get("layer") not in (None, "", "dialog")


def over(c: dict, cands: list[dict], x: float, y: float) -> dict | None:
    """What an open menu has over the element `c` at this point. A menu item
    counts on every system: Windows and Linux do not tell a `layer`."""
    found = []
    for o in cands:
        item, same = kind(o) == "menuitem", kind(o) == kind(c)
        if o is c or not _usable(o) or not kind(o) or not covers(o, x, y):
            continue
        if not item and (not _open(o) or o.get("layer") == c.get("layer")):
            continue
        if same and not covers(c, x, y):
            continue  # beside it in the menu
        if _inside(o, c) and kind(c) in CONTROLS:
            continue  # a part of it, which `_found` tells
        if (_inside(o, c) or _inside(c, o)) and (same or _names(c) and _names(o) == _names(c)):
            continue  # the same, or the text of the item
        found.append(o)
    return min(found, key=_inner, default=None)


def _bare(name: list[str]) -> list[str]:
    """Without the mark of a required field ("Last name *")."""
    while len(name) > 1 and name[-1] == "*":
        name = name[:-1]
    return name


def _names(c: dict) -> list[list[str]]:
    keys = ("title", "label", "placeholder") + (("value",) if kind(c) == "text" else ())
    return [_bare(words(str(c[k]))) for k in keys if c.get(k)]


def _on_top(some: list[int], cands: list[dict]) -> list[int]:
    """What sits in an open menu, popover, sheet or dialog comes first: it is
    on top, and the same name behind it may be covered. Then controls, before
    plain text and what cannot be clicked."""
    some = [i for i in some if cands[i].get("layer")] or some
    return [i for i in some if kind(cands[i]) not in ("", "text")] or some


def _box(c: dict) -> tuple[float, float, float, float]:
    return c.get("x", 0), c.get("y", 0), c.get("w", 1), c.get("h", 1)


def covers(c: dict, x: float, y: float) -> bool:
    """The point is on this element."""
    cx, cy, w, h = _box(c)
    return cx <= x < cx + w and cy <= y < cy + h


def _holds(a: dict, b: dict) -> bool:
    x, y, w, h = _box(b)
    return covers(a, x + w / 2, y + h / 2)


def _inside(a: dict, b: dict) -> bool:
    """All of `a` is in `b`, on the same layer."""
    (ax, ay, aw, ah), (bx, by, bw, bh) = _box(a), _box(b)
    within = bx - 2 <= ax and by - 2 <= ay and ax + aw <= bx + bw + 2 and ay + ah <= by + bh + 2
    return within and all(a.get(k) == b.get(k) for k in ("layer", "dialog"))


def _inner(c: dict) -> tuple[bool, float]:
    """The control before what it sits in, and the smaller before the larger."""
    _, _, w, h = _box(c)
    return kind(c) not in CONTROLS, w * h


def smallest_at(cands: list[dict], x: float, y: float) -> dict | None:
    """The element a click at this point is for: one of an open menu before what
    it covers. (A dialog can lie behind another window.)"""
    there = [c for c in cands if _usable(c) and kind(c) and covers(c, x, y)]
    on_top = [c for c in there if _open(c)]
    return min(on_top or there, key=_inner, default=None)


def _one_control(some: list[int], cands: list[dict]) -> int | None:
    """The one control all of these are (a link in a cell of the same name)."""
    if not some:
        return None
    best = min(some, key=lambda i: _inner(cands[i]))
    return best if all(i == best or _holds(cands[i], cands[best]) for i in some) else None


def _apart(some: list[int], cands: list[dict]) -> list[int]:
    """Each control once, without the cells and rows of the same name round it."""
    return [
        i
        for i in some
        if not any(j != i and _holds(cands[i], cands[j]) and _inner(cands[j]) < _inner(cands[i]) for j in some)
    ]


def _hit(w: str, names: set[str]) -> bool:
    for x in names:
        if x == w:
            return True
        short, long = sorted((w, x), key=len)
        if short.isascii():
            if len(short) > 2 and long.startswith(short):
                return True
        elif len(short) > 1 and short in long:  # no spaces between the words of some scripts
            return True
    return False


def _caption(c: dict) -> bool:
    """A button of a title bar, or named like one."""
    if kind(c) != "button":
        return False
    names = [*_names(c), words(str(c.get("id") or ""))]
    return any(tuple(w for w in n if w != "button") in CAPTIONS for n in names)


def _bar(cands: list[dict]) -> list[int]:
    """What looks like the buttons of a title bar, whatever they are called: small,
    edge to edge, in the top right corner of all there is."""
    if not cands:
        return []
    top = min(_box(c)[1] for c in cands)
    end = max(_box(c)[0] + _box(c)[2] for c in cands)
    high = [i for i, c in enumerate(cands) if kind(c) == "button" and _box(c)[1] <= top + 2 * ALIGNED]
    run: list[int] = []
    for i in sorted(high, key=lambda i: -_box(cands[i])[0]):
        x, _, w, h = _box(cands[i])
        if w > 2 * h or end - x - w > (2 if run else 3 * ALIGNED):
            break
        run.append(i)
        end = x
    return run if 1 < len(run) <= 4 else []


def _line(some: list[int], cands: list[dict], down: bool = False) -> list[int]:
    """These in order when they are one clear group: of one kind, lined up in one
    column or one row (`down`: a column only), with fairly even gaps. Else
    nothing."""
    if len(some) < 2 or len({kind(cands[i]) for i in some}) > 1 or len({str(cands[i].get("dialog")) for i in some}) > 1:
        return []
    boxes = {i: _box(cands[i]) for i in some}
    rows = kind(cands[some[0]]) in ROWS
    for across, along in ((0, 1),) if rows or down else ((0, 1), (1, 0)):
        edges = [b[across] for b in boxes.values()]
        if max(edges) - min(edges) > ALIGNED:
            continue
        line = sorted(some, key=lambda i: boxes[i][along])
        gaps = [boxes[b][along] - boxes[a][along] - boxes[a][along + 2] for a, b in zip(line, line[1:])]
        small, large = max(min(gaps), 0), max(gaps)
        if min(gaps) < -2 or large - small > max(ALIGNED, small / 10):
            continue
        # Two have but one gap: not across half the window.
        if len(line) == 2 and large > 3 * max(b[3] for b in boxes.values()):
            continue
        # The rows of one list are equally wide.
        wide = [b[2] for b in boxes.values()]
        if rows and max(wide) - min(wide) > 2 * ALIGNED:
            continue
        return line
    return []


def _counted(ordinal: int, some: list[int], cands: list[dict], down: bool = False) -> int | None:
    """The one an ordinal means, when these are one clear group (`_line`)."""
    some = _apart(_on_top(some, cands), cands)
    # A row of nothing but the buttons of a title bar, above all the others.
    others = [_box(cands[i])[1] for i in some if not _caption(cands[i])]
    some = [i for i in some if not (_caption(cands[i]) and others and _box(cands[i])[1] < min(others) - ALIGNED)]
    line = _line(some, cands, down)
    at = len(line) - 1 if ordinal == -1 else ordinal - 1
    if at >= len(line) or at < 0 or _caption(cands[line[0]]) or _caption(cands[line[at]]):
        return None  # a title bar begins no list, and nobody asks for its buttons so
    return None if set(line) & set(_bar(cands)) else line[at]


def _rows_only(some: list[int], cands: list[dict]) -> list[int]:
    """Not the cells in the rows; other cells are of another list: nothing."""
    if {kind(cands[i]) for i in some} != ROWS:
        return some
    lines = [i for i in some if kind(cands[i]) == "row"]
    loose = [i for i in some if i not in lines and not any(_holds(cands[r], cands[i]) for r in lines)]
    return [] if loose else lines


def _the_list(some: list[int], cands: list[dict]) -> list[int]:
    """The rows on the screen, or its links when it has no rows; both, when there
    are links beside the rows (which is no clear list). Nothing with a menu open:
    its items are meant (Windows and Linux do not tell a `layer`)."""
    items = [_box(cands[i])[:2] for i in some if kind(cands[i]) == "menuitem"]
    below = any(abs(a[0] - b[0]) <= ALIGNED and b[1] - a[1] > ALIGNED for a in items for b in items)
    if below or any(_open(cands[i]) for i in some):
        return []
    rows = _rows_only([i for i in some if kind(cands[i]) in ROWS], cands)
    links = [i for i in some if kind(cands[i]) == "link" and not any(_holds(cands[r], cands[i]) for r in rows)]
    if not rows and any(kind(cands[i]) in ROWS for i in some):
        return []
    return rows + links


def _in(w: str, names: set[str]) -> bool:
    """A whole word of it (of scripts without spaces, a part)."""
    return w in names or not w.isascii() and any(w in x for x in names)


MAX_OPTIONS = 8


def look(target: str, candidates: list[dict]) -> Match:
    """Which candidate a description means. Only one that goes by exactly that
    name is found, or one counted out of one clear group ("second result").
    The rest (several of that name, names that only share words with it) are
    options."""
    toks = _bare(words(target))
    cands = candidates
    usable = [i for i, c in enumerate(cands) if _usable(c)]
    names = {i: _names(cands[i]) for i in usable}

    def exact(variants: list[tuple[int, list[str], set[str] | None]]) -> list[int]:
        for cut in sorted({v[0] for v in variants}):
            hits = [
                i
                for i in usable
                if any(
                    n == cut and name in names[i] and (roles is None or kind(cands[i]) in roles)
                    for n, name, roles in variants
                )
            ]
            if hits:
                return hits
        return []

    def options(some: list[int]) -> list[int]:
        return sorted(some[:MAX_OPTIONS], key=lambda i: _place(cands[i]))

    def near(some: list[int], ordinal: int) -> list[int]:
        """The options round the place that was asked for."""
        some = sorted(some, key=lambda i: _place(cands[i]))
        last = max(0, len(some) - MAX_OPTIONS)
        start = last if ordinal == -1 else min(last, max(0, ordinal - 1 - MAX_OPTIONS // 2))
        return some[start : start + MAX_OPTIONS]

    hits = _on_top(exact(_variants(toks)), cands)
    if hits:
        one = _one_control(hits, cands)
        return Match(one, 1.0) if one is not None else Match(options=options(hits), tie=True)

    # ("Last name" is a name, whatever else is there.)
    counts = [n for n, t in enumerate(toks) if t in ORDINALS and toks[n + 1 : n + 2] != ["name"]]
    # ("The second to last", "the first item on the second page": not one place.)
    ordinal = ORDINALS[toks[counts[0]]] if len(counts) == 1 else None
    at_role = [n for n, t in enumerate(toks) if t in ROLE_WORDS]
    # One kind is meant, not one inside another ("the button in the second row").
    simple = not at_role or at_role[-1] - at_role[0] == len(at_role) - 1
    roles = _meant([toks[n] for n in at_role]) or set()
    after = toks[1:] + [""]
    content = [
        t
        for t, nxt in zip(toks, after)
        if t not in STOP
        and t not in ORDINALS
        and t not in ROLE_WORDS
        and not (t == "text" and ROLE_WORDS.get(nxt) == FIELDS)
    ]

    def coverage(i: int) -> float:
        if not content:
            return 1.0 if kind(cands[i]) in roles else 0.0
        have = set(words(candidate_text(cands[i])))
        return sum(_hit(w, have) for w in content) / len(content)

    cover = {i: coverage(i) for i in usable}
    if ordinal is not None:
        n = counts[0]
        rest = exact(_variants(toks[:n] + toks[n + 1 :]))
        if len(_apart(_on_top(rest, cands), cands)) < 2 and not simple:
            rest = []
        elif len(_apart(_on_top(rest, cands), cands)) < 2:
            # No two of one name: controls of one role ("second button"), or the
            # rows of a list and what is named like them but for a number.
            words_of = {i: set(words(candidate_text(cands[i]))) for i in usable}
            if content:
                rest = [
                    i
                    for i in usable
                    if all(_in(w, words_of[i]) for w in content)
                    and kind(cands[i]) not in ("", "text")
                    and (not roles or kind(cands[i]) in roles)
                ]
                alike = {tuple(w for w in (names[i] or [[]])[0] if not (w.isascii() and w.isdigit())) for i in rest}
                if len(alike) > 1 and not all(kind(cands[i]) in ROWS for i in rest):
                    rest = []
            else:
                rest = [i for i in usable if kind(cands[i]) in roles]
                if roles == ROLE_WORDS["tab"] and any(kind(cands[i]) == "tab" for i in rest):
                    rest = [i for i in rest if kind(cands[i]) == "tab"]  # macOS alone calls its tabs radio buttons
            rest = _rows_only(rest, cands)
        whole = len(cands) not in CUT_AT
        found = _counted(ordinal, rest, cands) if whole else None
        if found is None and not at_role and THINGS & set(toks) and set(content) <= THINGS:
            some = _the_list(usable, cands)
            # What else could be meant, beside the list.
            picks = PICKS | (CONTROLS - {"link", "menuitem"} if "one" in toks else set())
            beside = [
                i for i in usable if kind(cands[i]) in picks and not any(_holds(cands[r], cands[i]) for r in some)
            ]
            if len(beside) < 2 and whole:
                found = _counted(ordinal, some, cands, down=True)
            if found is not None and any(n[:1] and n[0] in PAGERS for n in names[found]):
                found = None
            if found is None and some:
                return Match(options=near(some, ordinal))
        if found is not None:
            return Match(found, 0.9)
        if len(rest) > 1:
            return Match(options=near(rest, ordinal))
    elif not content and roles:
        pool = _on_top([i for i in usable if cover[i] > 0], cands)
        plain = all(t in ROLE_WORDS or t in ARTICLES for t in toks)
        if len(pool) == 1 and plain and simple:
            return Match(pool[0], 0.9)
        return Match(options=options(pool))

    def weight(i: int) -> float:
        what = kind(cands[i])
        s = cover[i] * (0.5 if roles and what not in roles else 1.0)
        return s * (0.8 if what == "text" else 1.0 if what else 0.6)

    some = [i for i in usable if cover[i] >= 0.5]
    return Match(options=options(sorted(some, key=weight, reverse=True)))


def match_ax(target: str, candidates: list[dict]) -> tuple[dict, float] | None:
    """The candidate a description surely means, or None (`look`)."""
    m = look(target, candidates)
    return (candidates[m.found], m.score) if m.found is not None else None


class ProviderGrounder:
    """Ask a vision model for one `click X Y` line on the newest frame.

    Works with `gemini-computer-use:<model>` (native computer-use actions on
    a 0-999 grid, mapped back to frame pixels by the adapter), any provider
    that takes images, and local servers (MLX via `mlx_vlm.server` or LM
    Studio) through `openai-compatible:` / `lmstudio:` specs.
    """

    def __init__(self, spec: str, config):
        from ..providers import get_provider

        self.spec = spec
        self.provider = get_provider(spec, config)
        self.name = spec
        self.calls = 0
        self.input_tokens = 0
        self.output_tokens = 0

    async def locate(self, target: str, frame: Frame) -> tuple[int, int] | None:
        from ..commands import GRID, NORM1000, coordinate_space, grid_to_frame

        grid = coordinate_space(self.provider) == NORM1000  # e.g. Gemini models point on a 0-1000 grid
        units = (
            f"on a 0-{GRID} grid (0 0 top-left, {GRID} {GRID} bottom-right)"
            if grid
            else f"in screenshot pixels (the screenshot is {frame.width}x{frame.height})"
        )
        prompt = (
            f"Click the center of: {target}.\n"
            f'Reply with exactly one line `click X Y` {units}, or `say "not found"` if it is not visible.'
        )
        msgs = [
            Message("system", "You are a GUI grounding model. Output one command line only."),
            Message("user", prompt),
        ]
        text = ""
        self.calls += 1
        async for chunk in self.provider.stream(msgs, images=[frame], max_tokens=200):
            text += chunk
        t = getattr(self.provider, "timing", None)
        if getattr(t, "cut", None):
            text = text[: text.rfind("\n") + 1]  # `click 640 35` may be the start of `click 640 352`
        self.input_tokens += getattr(t, "input_tokens", 0) or 0
        self.output_tokens += getattr(t, "output_tokens", 0) or 0
        for line in text.splitlines():
            if grid:
                p = parse_line(line, width=GRID + 1, height=GRID + 1)
                p = grid_to_frame(p, frame.width, frame.height) if isinstance(p, Command) else p
            else:
                p = parse_line(line, width=frame.width, height=frame.height)
            if isinstance(p, Command) and p.verb in POINTER and "x" in p.args:
                return int(p.args["x"]), int(p.args["y"])
        return None


AxQuery = Callable[[], Awaitable[list[dict] | None]]
AX_POLL_S = 0.25
Newest = Callable[[], Awaitable[Frame | None]]


class Resolver:
    """Tiers: the exact name in the AX tree (free, ms) -> a choice question over
    the numbered AX table (Decisions API, text only) -> pixel grounder on the
    frame. What none of them is sure of comes back as `Unsure`."""

    def __init__(
        self,
        ax_query: AxQuery | None,
        grounder: ProviderGrounder | None,
        frame: Callable[[], Frame | None],
        chooser=None,
        max_choices: int = 40,
        *,
        elements: ElementStore | None = None,
    ):
        self.ax_query = ax_query
        self.elements = elements
        self.grounder = grounder
        self.frame = frame
        self.chooser = chooser  # a Decider; None disables the choice tier
        self.max_choices = max_choices
        self.stats = {"ax": 0, "ax_choice": 0, "grounder": 0, "miss": 0}

    def _found(
        self, c: dict, cands: list[dict], target: str, via: str, t0: float, score: float, frame: Frame | None = None
    ) -> Found:
        x, y = int(c.get("x", 0) + c.get("w", 0) / 2), int(c.get("y", 0) + c.get("h", 0) / 2)
        # A button in the middle of a row, or of another button, is what a click
        # there presses. (One of the same name is the same, and one that is not
        # inside it lies behind it.)
        top = smallest_at([o for o in cands if _inside(o, c)], x, y)
        if top is not None and kind(top) in CONTROLS and _names(top) != _names(c):
            hit = top if _names(top) or kind(c) not in CONTROLS else c
        else:
            hit = c
        exact = via == "ax" and score == 1.0 and hit is c
        above = over(c, cands, x, y)
        return Found(
            x,
            y,
            describe(c) if hit is c else f"{describe(c)}, at its {describe(hit)}",
            via,
            (time.perf_counter() - t0) * 1000,
            score,
            c.get("role", ""),
            frame=frame,
            element=hit,
            asked="" if exact else target,
            over=self._found(above, [], "", "ax", t0, 1.0, frame) if above else None,
        )

    async def _choose(self, target: str, cands: list[dict]) -> tuple[dict | None, bool]:
        """(the element it chose, whether it answered at all): no element and
        an answer means that none of them is the target."""
        from ..decide.base import Question

        usable = [c for c in cands if c.get("w", 0) > 0 and c.get("h", 0) > 0][: self.max_choices]
        if not usable:
            return None, False
        # Reading order, numbered, so "second" and "below X" are answerable.
        usable.sort(key=_place)
        options = [f"{i + 1}. {describe(c)}" + _holding(c) for i, c in enumerate(usable)]
        says = [o.split(". ", 1)[1] for o in options]
        if len(says) > 1 and len(set(says)) == 1:
            return None, False  # they all read the same: nothing to choose by
        options.append("none of these")
        q = Question(
            name="target",
            kind="choice",
            instructions=f"Elements of the app on screen, in reading order (top to bottom). Which one does the user mean by: {target!r}?",
            options=options,
        )
        try:
            async with asyncio.timeout(6):
                answers = await self.chooser.decide([q])
        except Exception:
            return None, False
        a = answers[0] if answers else None
        if a is None or not a.choice or a.choice not in options:
            return None, False
        p = (a.probabilities or {}).get(a.choice, a.confidence)
        if p is None or p <= 0.5:  # no better than a guess, or not told
            return None, False
        if a.choice == "none of these":
            return None, True
        i = options.index(a.choice)
        if says.count(says[i]) > 1:
            return None, False  # another one reads the same: the choice was a guess
        return usable[i], True

    async def _wait_for_retry(self, target: str, previous: ElementTable | None, delay: float) -> None:
        """A matching push wakes a fresh AX query; never act on the pushed coordinates."""
        if self.elements is None:
            await asyncio.sleep(delay)
            return
        try:
            async with asyncio.timeout(delay):
                while True:
                    previous = await self.elements.next_table(previous)
                    if match_ax(target, list(previous.elements.values())):
                        return
        except TimeoutError:
            pass  # The table can be truncated or the client may not push one.

    async def find(self, target: str, *, wait_s: float = 1.5, newest: Newest | None = None) -> Found | Unsure | None:
        """AX first (retrying briefly: the element may be about to appear),
        then the choice question, then the grounder. `newest`: waits for a
        frame that shows what the last action did (None: there is none)."""
        t0 = time.perf_counter()
        deadline = t0 + wait_s
        cands: list[dict] | None = None
        m = Match()
        looked = 0
        start = self.frame()
        settled = False
        while self.ax_query is not None:
            # A table can arrive while the client is answering ax.query.
            previous = self.elements.latest if self.elements is not None else None
            cands = await self.ax_query()
            if cands is None:  # client cannot answer AX queries
                break
            looked += 1
            m = look(target, cands)
            if m.found is not None and m.score < 1 and not settled:
                # Counted: not on a page that is about to change.
                settled = True
                seen = await newest() if newest is not None else start
                if seen is not start:
                    start = seen
                    continue
            if m.found is not None:
                self.stats["ax"] += 1
                return self._found(cands[m.found], cands, target, "ax", t0, m.score)
            # Several of that name will not become one. Others that share a word
            # with it: one more look, then somebody has to choose.
            if m.tie or m.options and looked > 1:
                break
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                break
            await self._wait_for_retry(target, previous, min(AX_POLL_S, remaining))
        if not cands and self.grounder is None:
            self.stats["miss"] += 1
            return None
        # What follows is slow: the picture it is about is this one.
        src = await newest() if newest is not None else self.frame()
        if self.ax_query is not None and cands is not None and src is not start:
            # The tree may be from before that picture: once more, after it.
            cands = await self.ax_query()
            m = look(target, cands or [])
        if cands and m.found is not None:
            self.stats["ax"] += 1
            return self._found(cands[m.found], cands, target, "ax", t0, m.score)
        options = [cands[i] for i in m.options] if cands else []
        none_of_them = False
        if cands and self.chooser is not None:
            # The likely ones first: only so many are asked about.
            rest = [] if m.tie else [c for i, c in enumerate(cands) if i not in m.options]
            c, none_of_them = await self._choose(target, options + rest)
            if c is not None:
                self.stats["ax_choice"] += 1
                return self._found(c, cands, target, "ax+choice", t0, 0.8, src)
        # A grounder is no tie-breaker: it looks only for what the tree does not have.
        if src is not None and (not options or none_of_them and not m.tie):
            f = await self._ground(target, cands or [], t0, src)
            if f is not None:
                self.stats["grounder"] += 1
                return f
        self.stats["miss"] += 1
        return Unsure([self._found(c, cands or [], target, "ax", t0, 0.5, src) for c in options]) if options else None

    async def at(self, x: int, y: int, near: dict | None = None) -> Found | None:
        """What the element tree has at this point; `near`: the element it was
        meant for."""
        t0 = time.perf_counter()
        cands = (await self.ax_query() if self.ax_query is not None else None) or []
        el = smallest_at(cands, x, y)
        if el is None:
            return None
        above = over(near or el, cands, x, y)
        f = self._found(el, [], "", "ax", t0, 1.0)
        f.x, f.y, f.over = x, y, self._found(above, [], "", "ax", t0, 1.0) if above else None
        return f

    async def _ground(self, target: str, cands: list[dict], t0: float, frame: Frame) -> Found | None:
        if self.grounder is None:
            return None
        try:
            async with asyncio.timeout(15):
                pt = await self.grounder.locate(target, frame)
        except Exception:
            return None
        if not pt:
            return None
        x, y = pt
        el = smallest_at(cands, x, y)  # for the safety gate to read
        ms = (time.perf_counter() - t0) * 1000
        label = describe(el) if el else target
        return Found(x, y, label, f"grounder:{self.grounder.name}", ms, 0.7, frame=frame, element=el, asked=target)
