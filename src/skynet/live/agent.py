"""The always-on live session: one realtime model hears the user and watches
the screen; its function calls become SkyNet line commands.

    mic PCM ──────────────┐
    screen frames (≤fps) ─┼─> LiveBackend (Gemini Live / OpenAI Realtime / Qwen)
                          │         │ tool calls          │ transcripts, audio
                          │         v                     v
                          │   act / find / check / say / task   -> client bubble, speaker
                          │     │      │      │            └─ delegate -> planner loop
                          │     │      │      └─ Decider (Decisions API)
                          │     │      └─ Resolver: AX tree -> grounding model
                          │     └─ Session.live_act -> safety gate -> computer.commands

Order: the calls of one model turn run one after another, as the model gave
them, and so do all `act`, `draw` and `check` calls (`_waits`). A call that fails
takes the rest of its turn with it. The model sees what an action did before it
hears the result (`_show_after`). What `find` returned is good until the next
action, or until the screen changes there (`_gone`). A user stop drops every call; the model's own
`task stop` ends only what came before it.
"""

from __future__ import annotations

import asyncio
import json
import re
import sys
import time
from dataclasses import dataclass, field, replace
from io import BytesIO
from typing import Any

from PIL import Image, ImageChops

from .. import draw
from ..commands import MUTATING, POINTER, VERB_ALIASES, Command, Rejected, parse_line
from ..decide.base import Question
from ..types import Frame, ToolSpec
from .base import LiveBackend, LiveEvent, Usage
from .resolve import Aim, Found, LiveAct, Resolver, Unsure

LIVE_PROMPT = f"""You are SkyNet, a voice and screen assistant on the user's {"Windows PC" if sys.platform == "win32" else "Mac"}. You hear the user live and see their screen as a video (about one frame per second; the newest frame is the current screen).

Act with tools as soon as the request is clear, even mid-sentence; harmless steps need no permission. Keep spoken replies to a few words and never read out coordinates.

Tools:
- act(lines): run SkyNet command lines in order, one per item:
    click @"target"    double @"target"    move @"target"    scroll @"target" 0 360
    type "text"        press enter         press {"ctrl" if sys.platform == "win32" else "cmd"}+a       wait 300
  @"target" is a short description of a visible element ("search field", "Search button", "second result"); SkyNet locates it. Use the element's own name when it has one. A ref (@t1) also works, until the next action. Never write pixel coordinates.
  When SkyNet is not sure which element you mean it clicks nothing and lists what it could be, each with a ref: act on the right ref, or ask the user.
  To fill a field: click @"the field", then type "text", then press enter if it should submit.{"" if sys.platform == "win32" else " In Finder, press cmd+backspace moves the selection to the Trash."}
- find(target): check whether an element exists and where; returns a ref like t1, or the elements it could be.
- check(question): yes/no question about the current screen, answered by a fast verifier. Use it to confirm an outcome instead of guessing.
- say(text): show a short message on screen (for things the user must read).
- draw(lines): draw on the user's screen to show where, never acting, one line per item:
    circle @"target" 30    step 1 @"target" "Type here"    label @"target" "This one"    arrow 40 40 @"target"
    answer "a written answer with details"    clear
  @"target" becomes the target's centre. Drawings fade after a few seconds; Esc clears them.
- task(op, text): op "delegate" hands long or multi-app jobs to the planner (it works while you keep talking; you get a note when it ends), "add" notes a task for later, "status" lists tasks, "stop" stops the delegated job.

If a tool fails, fix it or tell the user in a few words. If the user corrects you, follow the correction. Spelled letters ("J E V") mean that exact word."""

TOOLS = [
    ToolSpec(
        "act",
        'Run SkyNet command lines in order (click @"target", type "text", press KEY, scroll, wait). Use @"description" or a find ref instead of coordinates.',
        {
            "type": "object",
            "properties": {
                "lines": {"type": "array", "items": {"type": "string"}, "description": "One command per item."}
            },
            "required": ["lines"],
        },
    ),
    ToolSpec(
        "find",
        "Locate a visible UI element by description. Returns a ref (t1, t2...) for the next act, or found=false, with options when it could be one of several.",
        {"type": "object", "properties": {"target": {"type": "string"}}, "required": ["target"]},
    ),
    ToolSpec(
        "check",
        "Ask a fast verifier a yes/no question about the current screen, e.g. 'Does the result list show Jev?'.",
        {"type": "object", "properties": {"question": {"type": "string"}}, "required": ["question"]},
    ),
    ToolSpec(
        "say",
        "Show a short message to the user on screen.",
        {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
    ),
    ToolSpec(
        "draw",
        'Draw on the user\'s screen to show where (circle, arrow, step badge, label, answer card, clear). Never acts. Use @"description" for a place.',
        {
            "type": "object",
            "properties": {
                "lines": {"type": "array", "items": {"type": "string"}, "description": "One draw line per item."}
            },
            "required": ["lines"],
        },
    ),
    ToolSpec(
        "task",
        "Task list and delegation. op: delegate (planner runs a long job in the background), add, status, stop.",
        {
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": ["delegate", "add", "status", "stop"]},
                "text": {"type": "string"},
            },
            "required": ["op"],
        },
    ),
]

_VERB = re.compile(r"^\s*(?:[-*•>]+\s*|\d+[.)]\s+|`+)?([A-Za-z_]+(?:-[A-Za-z]+)*)\b")
# Keys that type nothing one could read (`press`, `hold`, `release`).
_KEYS = frozenset(
    "enter return tab backtab escape esc backspace delete del forwarddelete home end up down left right page pageup "
    "pagedown pgup pgdn arrow arrowup arrowdown arrowleft arrowright insert capslock menu space shift ctrl control alt "
    "option opt cmd command win windows super meta fn mouse all printscreen volumeup volumedown mute".split()
)
_CHORDS = {"ctrl", "control", "cmd", "command", "win", "windows", "super", "meta"}
REF = re.compile(r'(?:(?<=^)|(?<=[\s(,]))@(?:"([^"]+)"|\'([^\']+)\'|(t\d+)\b)')
# Lines whose @"target" / @tN become coordinates: pointer actions, and
# Guide's `point` (it shows a place, never acts), whose target is only the
# word right after it: `point "instruction"` is text and stays verbatim.
REF_VERBS = POINTER | {"point"}
RAW_TOLERANCE_PX = 16
MAX_REFS = 64  # targets kept for a later call, the newest; each holds its frame
# How long a lookup waits for a picture of what the last action did: the client
# sends one a second even of a screen that does not change.
FRESH_S = 2.0
# Lines that leave the screen as it is: what `find` returned stays good.
KEEPS_REFS = {"move", "wait", "say", "point", "inspect", "note", "task"} | draw.ALL_DRAW_VERBS
# Words that come this long after the model's turn ended are a new request.
NEW_WORDS_S = 2.0
# The answer to a call a stop cancelled, and to one that came too late: that
# says what the model may do now, or it would only try again.
STOPPED = {"ok": False, "error": "stopped by the user"}
SHUT = {"ok": False, "error": "stopped by the user: call no tool until the user says something new"}
# How long a call after a stop waits for the words it may belong to, in seconds
# (_may_wait).
PARK_S = 3.0
# From here on after a stop, words count without a voice: a microphone can be
# too quiet for `voiced`.
QUIET_S = 10.0
# The end of a turn that comes this soon after an answer was sent before it.
HEARD_S = 0.3
# The answer to a call whose turn has failed before it.
NOT_RUN = {"ok": False, "error": "not run: the step before failed"}
# How long the answer to an action waits for a picture of what it did.
SHOW_WAIT_S = 1.0
# A model that goes on calling tools after a stop, this many times: Live ends.
MAX_REFUSED = 20
WENT_ON = (
    "it went on calling tools after your stop, so it was turned off. Your microphone and screen are no longer shared."
)
# Nobody has talked to Live for `Config.live_idle_s`: a forgotten one streams a
# room and a screen.
NOBODY = "nobody talked to it for {time}, so it turned itself off. Your microphone and screen are no longer shared."
IDLE_LOOK_S = 0.5  # how often `_idle` looks whether it is so
# How much of a session's history is kept (a Live can stay on for days).
KEEP = 2000
KEEP_TEXT = 4000
ACTS = MUTATING | {"move", "release"}  # they use the mouse or the keyboard, or change something
ORDERED = {"act", "draw", "check"}  # one at a time, across the model's turns too


def _keep(items: list, item: Any) -> None:
    """Add to a history that never grows past `KEEP`."""
    if len(items) >= KEEP:
        del items[: KEEP // 2]
    items.append(item)


def _verb(line: str) -> str:
    """The command of a line, by its own name."""
    m = _VERB.match(line)
    if not m:
        return ""
    v = m.group(1).lower().replace("-", "_")  # ("right-click", as the parser reads it)
    return VERB_ALIASES.get(v) or (v.split("_")[0] if "-" in m.group(1) else v)


def _types(done: str) -> bool:
    """The key of this line types a character, by itself or with shift or alt."""
    m = _VERB.match(done)
    keys = done[m.end() :].split("(")[0].strip().strip("`\"'").lower() if m else ""
    *mods, key = re.split(r"\s*\+\s*", keys)
    key = (re.split(r"[\s,;\"']", key) or [""])[0].replace("_", "")
    chord = any(m in _CHORDS for m in mods) and not {"alt", "option", "opt", "altgr"} & set(mods)
    return not chord and key not in _KEYS and re.fullmatch(r"f\d+", key) is None


def without_text(done: str) -> str:
    """A line with its outcome, as it may be told to somebody else: not what was
    typed, which can be a password the person dictated."""
    verb = _verb(done)
    if verb in ("type", "el_type"):
        said = "type [text not shown]"
    elif verb in ("press", "hold", "release") and _types(done):  # a PIN, key by key
        said = f"{verb} [key not shown]"
    else:
        return done
    outcome = _trailing_group(done.strip())
    known = outcome is not None and outcome.startswith((*_ACT_FAIL, "ok"))
    return f"{said} ({outcome})" if known else said


def _only_stops(ev: LiveEvent) -> bool:
    """`task stop` and nothing more: it only stops things, so it runs while no
    other call may. `text` is in the tool's schema, and `stop` ignores it."""
    a = ev.args
    return (
        ev.name == "task"
        and isinstance(a, dict)
        and a.get("op") == "stop"
        and set(a) <= {"op", "text"}
        and isinstance(a.get("text", ""), str)
    )


@dataclass
class _Run:
    """A call that has its task, or the watcher of a delegated task (it has the
    place of the call that delegated it, and nobody waits for it)."""

    seq: int
    batch: int
    ordered: bool = False
    stops: bool = False
    watches: bool = False


@dataclass
class LiveMetrics:
    started_t: float = 0.0
    frames_sent: int = 0
    frames_skipped: int = 0
    crops_sent: int = 0
    audio_s: float = 0.0
    tool_calls: list[dict] = field(default_factory=list)  # the newest (KEEP)
    calls: int = 0  # how many there were
    usage: Usage = field(default_factory=Usage)
    decisions: int = 0
    decision_tokens: int = 0
    interrupts: int = 0
    errors: list[str] = field(default_factory=list)
    speech_events: list[tuple[float, bool]] = field(default_factory=list)


def voiced(pcm: bytes, threshold: float = 0.01) -> bool:
    """Cheap energy check on PCM16LE (RMS over full scale)."""
    import array
    import math

    a = array.array("h")
    a.frombytes(pcm[: len(pcm) // 2 * 2][:4800])  # first 100 ms is plenty
    if not a:
        return False
    return math.sqrt(sum(x * x for x in a[::4]) / len(a[::4])) / 32768 > threshold


def diff_box(
    prev: Image.Image | None, cur: Image.Image, threshold: int = 24
) -> tuple[float, tuple[int, int, int, int] | None]:
    """(changed fraction 0..1, bounding box in `cur` pixels) between frames."""
    if prev is None or prev.size != cur.size:
        return 1.0, (0, 0, cur.width, cur.height)
    w = 160
    h = max(1, round(cur.height * w / cur.width))
    a = prev.convert("L").resize((w, h))
    b = cur.convert("L").resize((w, h))
    d = ImageChops.difference(a, b).point(lambda v: 255 if v > threshold else 0)
    box = d.getbbox()
    if box is None:
        return 0.0, None
    sx, sy = cur.width / w, cur.height / h
    full = (int(box[0] * sx), int(box[1] * sy), int(box[2] * sx) + 1, int(box[3] * sy) + 1)
    frac = (box[2] - box[0]) * (box[3] - box[1]) / (w * h)
    return frac, full


# Outcome words that mean the line did not run. They also appear inside text
# the user asked to type, so only the outcome is inspected, never the command.
_ACT_FAIL = ("denied", "error", "skipped", "busy", "refused")


def _escaped(text: str, i: int) -> bool:
    """Whether the quote at text[i] is escaped: an odd run of backslashes
    before it. quote() writes a name ending in a backslash as two backslashes
    and then the closing quote, which is not escaped."""
    n = 0
    while i - n - 1 >= 0 and text[i - n - 1] == "\\":
        n += 1
    return n % 2 == 1


def _trailing_group(text: str) -> str | None:
    """The text inside the last balanced parenthesis group at the end of
    `text`, or None. Parentheses inside double-quoted text (element names,
    typed text; inner quotes are backslash-escaped) do not count."""
    if not text.endswith(")"):
        return None
    depth, quoted = 0, False
    for i in range(len(text) - 1, -1, -1):
        c = text[i]
        if c == '"' and not _escaped(text, i):
            quoted = not quoted
        elif quoted:
            continue
        elif c == ")":
            depth += 1
        elif c == "(":
            depth -= 1
            if depth == 0:
                return text[i + 1 : -1]
    return None


def act_failed(status: str) -> bool:
    """True when one `act` result says that line did not run.

    A result is either a bare outcome (`busy: ...`, `denied: ...`) or a command
    plus the outcome the brain appends (`type "busy" (ok)`,
    `click 1 2 (denied: risk 1.00 (not confirmed))`).
    """
    text = (status or "").strip()
    if not text or text == "no result":
        return True
    # Only the brain's own trailing group counts: a reason can quote an
    # element name such as button "Send (ok)", which must never read as ok.
    outcome = _trailing_group(text)
    if outcome is None or not outcome.startswith((*_ACT_FAIL, "ok", "pointer ")):
        # No outcome group the brain wrote (bare "busy: ...", or a status
        # that cannot be read): fail closed, so it never lets a batch go on.
        return not text.endswith("(ok)")
    if outcome.startswith("ok"):
        return False
    if outcome.startswith("pointer "):
        kind = outcome.split()[1].rstrip(",") if len(outcome.split()) > 1 else ""
        return kind not in {"done", "pressed"}
    return outcome.startswith(_ACT_FAIL)


class LiveAgent:
    def __init__(
        self,
        session,
        backend: LiveBackend,
        resolver: Resolver,
        decider,
        *,
        crop_below: float = 0.3,
        keepalive_s: float = 60.0,
        idle_gap_s: float = 3.0,
        busy_hold_s: float = 4.0,
        speak: bool = False,
    ):
        self.s = session
        self.backend = backend
        self.resolver = resolver
        self.decider = decider
        self.crop_below = crop_below
        self.keepalive_s = keepalive_s
        # Frame pacing (LiveKit-style): the backend's max fps while the user
        # speaks or the agent acts, one frame per `idle_gap_s` otherwise.
        self.idle_gap_s = idle_gap_s
        self.busy_hold_s = busy_hold_s
        # Spoken replies are opt-in: the model's voice goes to the client only
        # when it asked for it (live.start speak: true); transcripts always do.
        self.speak = speak
        self.last_voice_t = -1e9
        self.last_tool_t = -1e9
        self.last_used_t = 0.0  # when somebody last talked to it, or it last did something
        self._last_job: Any = None  # the session's job when `_idle` last looked
        self.trace: list[dict[str, Any]] = []
        self.metrics = LiveMetrics()
        self.refs: dict[str, Found] = {}  # the newest (MAX_REFS)
        self._ref_n = 0
        self._still = 0  # how many of the session's commands were lines of ours that KEEPS_REFS
        self._still_from: int | None = None  # one of these runs: the count before it
        self.tasks: set[asyncio.Task] = set()
        self._tool_tasks: dict[str, asyncio.Task] = {}
        self._cancelled_calls: set[str] = set()
        # Calls whose task has not begun, and those of them a stop dropped.
        self._unbegun: set[asyncio.Task | None] = set()
        self._dropped: set[asyncio.Task | None] = set()
        # Stop means stop (cancel_tools(user=True)): no call runs until the
        # user says something new. `inbox` holds what the backend said with
        # the number of stops there had been when it arrived, so an old event
        # that was not looked at yet is not taken for a new one.
        self.inbox: asyncio.Queue[tuple[int, LiveEvent]] = asyncio.Queue()
        self.stops = 0
        self.stopped_t = 0.0  # when the newest stop came, on the session's clock
        self.waiting = False  # stopped, and the user has said nothing new since
        self.heard = False  # the microphone heard a voice since the stop
        self.voice_t: float | None = None  # when it last did, before the stop too
        self.voice_from = 0.0  # and since when, without a pause
        # The user spoke when the stop came, and has not paused since: the rest
        # of that sentence is no new voice.
        self.mid_voice = False
        self.tells_speech = False  # this model tells when the user starts to speak
        self.passed = 0  # the newest stop the events loop has passed
        self.mid_turn = False  # the model has begun a turn that has not ended
        self.calling = False  # and its newest word in it was a call
        self.old_turn = False  # that turn is from before the stop
        self.cut = False  # it was cut off, and the end of it may still come
        # When the model last got something it owes a turn for: words of the
        # user, or the answer to a call (also "stopped").
        self.owed_t: float | None = None
        # Words the user typed after a stop, for a model without response ids:
        # they let through the calls of its reply to them, and no others. None,
        # when they were sent while an older turn is still to end, or "reply".
        self.typing: float | str | None = None
        self.more = 0  # words typed since, before that reply was over: as many turns more
        self.typed_texts: list[str] = []  # since the stop
        self.opened_t = 0.0  # when new words or speech last opened the gate
        # In Drive the model decides its next step (_decides): since when, and
        # when it last gave a sign of life.
        self.deciding: float | None = None
        self.acted = False  # a line of this turn has acted
        self.sign_t = 0.0
        self.refused = 0  # calls refused since the stop
        # The calls that have their task, by it: `_waits` puts them in order.
        self._runs: dict[asyncio.Task | None, _Run] = {}
        self._seq = 0
        self._moved = asyncio.Event()  # set, and made anew, when one of them is over
        self._failed: list[int] = []  # the newest batches with a call that failed
        self._unseen: dict[int, float] = {}  # batches whose action the model has not seen, and when
        # The screen as the model has it: the newest frame that went out or
        # looked the same, when one last went out, and which.
        self._shown_seq = 0
        self._shown_t = -1e9
        self._shown: Image.Image | None = None
        self._showing = asyncio.Lock()
        # Calls that wait for the user's words, oldest first, each with when it
        # came: Gemini promises no order between the two.
        self._parked: list[tuple[float, LiveEvent]] = []
        self.look_s = 0.1  # how often the events loop looks at them meanwhile
        self._sending: set[asyncio.Task] = set()
        # Answers to finished calls by id (the newest 64): a call the
        # server delivers again, after a reconnect, gets its answer again
        # and never runs a second time.
        self._answered: dict[str, dict] = {}
        self._quiet: set[str] = set()  # those of them a stop dropped (_drop)
        self.repeated_calls = 0
        self.loops: list[asyncio.Task] = []
        self.audio_q: asyncio.Queue[bytes | None] = asyncio.Queue(maxsize=500)
        self.act_lock = asyncio.Lock()
        self.last_act_t: float | None = None
        # The newest lines that changed something, and when (`_on_moved`).
        self._ran: list[tuple[float, str]] = []
        self.agent_text = ""
        self.user_text = ""
        # The person's newest request, for the safety gate, when its last words
        # came, and whether the model has ended a turn since.
        self.said = ""
        self.said_t = -1e9
        self.said_over = False
        self.last_said = ""  # by the model, in its last finished turn
        self.told_lost = False  # the client was told that the connection is lost
        self.closed = False

    # ---------------------------------------------------------------- lifecycle
    async def start(self) -> None:
        await self.backend.connect(LIVE_PROMPT, TOOLS)
        self.metrics.started_t = self.last_used_t = self.s.clock.now()
        self.loops = [
            asyncio.create_task(self._events()),
            asyncio.create_task(self._frames()),
            asyncio.create_task(self._audio()),
            asyncio.create_task(self._read()),
            asyncio.create_task(self._idle()),
        ]

    async def close(self) -> None:
        self.closed = True
        self.cancel_tools()
        # A provider disconnect initiates shutdown from the event loop task itself.
        others = [t for t in self.loops if t is not asyncio.current_task()]
        for t in others:
            t.cancel()
        await asyncio.gather(*others, return_exceptions=True)
        await self.backend.close()

    def cancel_tools(self, user: bool = False) -> list[asyncio.Task]:
        """Cancel the running tool calls and return them, so a caller can wait
        until they have let go of the session. The calling task is left
        alone: `task stop` is itself a tool and has to finish Session.stop
        and send its reply, and only what the model called before it ends.
        `user`: the user pressed stop, so no other call runs until they say
        something new."""
        if user:
            now = self.s.clock.now()
            self.stops += 1
            self.stopped_t = now
            self.waiting, self.heard = True, False
            self.mid_voice = self.voice_t is not None and now - self.voice_t < self._silence_s()
            self.typing, self.more, self.refused, self.typed_texts = None, 0, 0, []
            self.deciding, self.acted = None, False  # the stop has a label of its own
            mark = getattr(self.backend, "mark_stop", None)
            if mark is not None:
                mark(self.stops)
            while not self.audio_q.empty():  # sound from before it
                self.audio_q.get_nowait()
        caller = asyncio.current_task()
        me = None if user or self.closed else self._runs.get(caller)

        def spared(task: asyncio.Task) -> bool:
            run = self._runs.get(task)
            return me is not None and run is not None and (run.seq >= me.seq or run.stops)

        cancelled = [t for t in list(self.tasks) if t is not caller and not t.done() and not spared(t)]
        for t in cancelled:
            if t in self._unbegun:
                # A task cancelled before it begins never runs a line, so the
                # model would get no answer: _tool gives it and does no more.
                self._dropped.add(t)
            else:
                t.cancel()
        self._wake()
        parked = [p for p in self._parked if me is None or p[1].seq < me.seq]
        self._parked = [p for p in self._parked if p not in parked]
        if parked and not self.closed:  # closed: nobody is left to answer
            for _, ev in parked:
                self._note(ev, STOPPED, dropped=True)

            async def answer() -> None:
                for _, ev in parked:
                    await self._send(ev, STOPPED, dropped=True)

            sending = asyncio.create_task(answer())
            self._sending.add(sending)
            sending.add_done_callback(self._sending.discard)
            cancelled.append(sending)
        return cancelled

    def feed_audio(self, pcm: bytes) -> None:
        """Client mic PCM16 24 kHz. Never blocks the receive loop."""
        if voiced(pcm):
            now = self.s.clock.now()
            anew = self.voice_t is None or now - self.voice_t >= self._silence_s()
            if anew:
                self.voice_from = now
            if self.waiting:
                if anew:
                    self.mid_voice = False
                self.heard = self.heard or not self.mid_voice
            self.voice_t = now
        try:
            self.audio_q.put_nowait(pcm)
        except asyncio.QueueFull:
            pass

    # ------------------------------------------------------------------- pumps
    async def _audio(self) -> None:
        while True:
            pcm = await self.audio_q.get()
            if pcm is None:
                return
            self.metrics.audio_s += len(pcm) / 2 / 24000
            if voiced(pcm):
                self.last_voice_t = self.s.clock.now()
            await self.backend.send_audio(pcm, 24000)

    def frame_gap(self) -> float:
        """Seconds between frames right now (see __init__)."""
        now = self.s.clock.now()
        busy = now - self.last_voice_t < 1.0 or now - self.last_tool_t < self.busy_hold_s or bool(self.tasks)
        fast = 1.0 / max(0.05, self.backend.max_fps)
        return fast if busy else max(fast, self.idle_gap_s)

    async def _frames(self) -> None:
        """Change-gated frames at <= the backend's fps (paced by activity);
        crops of small changes for backends that bill each image separately."""
        ring = self.s.ring
        looked = 0
        while True:
            looked = max(looked, self._shown_seq)
            f = await ring.wait_for(lambda f, after=looked: f.seq > after, timeout=5)
            if f is None:
                f = ring.newest()
                idle = getattr(self.backend, "idle_s", 0.0)
                if f is not None and self._shown is not None and idle > self.keepalive_s:
                    await self.backend.send_frame(f)  # keeps the 120 s idle timer away
                continue
            # Wait out the gap, but wake early when the user starts talking.
            while (wait := self.frame_gap() - (time.monotonic() - self._shown_t)) > 0:
                await asyncio.sleep(min(wait, 0.1))
            f = ring.newest()
            if await self._show(f):
                looked = f.seq
            else:
                await asyncio.sleep(0.2)  # the provider's rate cap: once more

    async def _show(self, f: Frame, now: bool = False) -> bool:
        """Send `f` unless the model has it, or a newer one. `now`: past the
        provider's rate cap. False: the provider did not take it."""
        async with self._showing:
            if f.seq <= self._shown_seq:
                return True
            try:
                with Image.open(BytesIO(f.jpeg)) as im:
                    img = im.convert("RGB")
            except Exception:
                return True
            frac, box = diff_box(self._shown, img)
            if box is None:
                self.metrics.frames_skipped += 1
                self._shown_seq = f.seq
                return True
            frame, note = f, ""
            if self.backend.prefers_crops and self._shown is not None and frac < self.crop_below:
                frame, note = self._crop(f, img, box)
                self.metrics.crops_sent += 1
            send = self.backend.send_frame
            if now:
                send = getattr(self.backend, "send_frame_now", send)
            if not await send(frame, note):
                return False
            self.metrics.frames_sent += 1
            self._shown_t = time.monotonic()
            self._shown, self._shown_seq = img, f.seq
            return True

    async def _show_after(self, run: _Run) -> None:
        """`run` is done. When its turn has acted and this was the turn's last
        call, the model gets a picture taken after the action first."""
        if any(r.batch == run.batch and r.seq > run.seq and not r.stops and not r.watches for r in self._runs.values()):
            return  # the last one does it
        acted = self._unseen.pop(run.batch, None)
        if acted is None:
            return
        if await self.s.ring.wait_for(lambda f: f.t > acted + 0.15, timeout=SHOW_WAIT_S) is None:
            return
        try:
            await self._show(self.s.ring.newest(), now=True)  # it waited for the oldest that new
        except Exception as exc:
            _keep(self.metrics.errors, f"frame: {exc}"[:200])

    def _crop(self, f: Frame, img: Image.Image, box) -> tuple[Frame, str]:
        x0, y0, x1, y1 = box
        pad = 24
        x0, y0 = max(0, x0 - pad), max(0, y0 - pad)
        x1, y1 = min(img.width, x1 + pad), min(img.height, y1 + pad)
        buf = BytesIO()
        img.crop((x0, y0, x1, y1)).save(buf, "JPEG", quality=75)
        note = f"Screen update: only the region x={x0} y={y0} w={x1 - x0} h={y1 - y0} of the {img.width}x{img.height} screen changed; this image is that region."
        return Frame(
            buf.getvalue(), x1 - x0, y1 - y0, f.t, seq=f.seq, meta=dict(f.meta, crop=[x0, y0, x1 - x0, y1 - y0])
        ), note

    async def _read(self) -> None:
        """Note when each event arrived, whatever the one before it waits for."""
        async for ev in self.backend.events():
            if self._is_talk(ev):
                self._used()
            self.inbox.put_nowait((self.stops, ev))

    def _is_talk(self, ev: LiveEvent) -> bool:
        """Whether this says that somebody talks to Live. A loud room does not,
        nor does what the model says: neither keeps a forgotten Live on. (The
        calls it makes: _call.)"""
        if ev.kind == "interrupted":  # by a voice, unless a stop cut it off
            return not self._shut()
        return ev.kind in ("activity", "transcript_in")

    def _used(self) -> None:
        self.last_used_t = self.s.clock.now()

    def _idle_too_long(self) -> str | None:
        """Nobody has talked to Live for `Config.live_idle_s`, and nothing runs:
        why it turns off."""
        limit = self.s.cfg.live_idle_s
        if limit <= 0:
            return None
        job, before = self.s.job, self._last_job
        self._last_job = job
        # Work keeps it on, and the wait starts when it ends: also when a task
        # was so short that no look saw it run. The model's own `task stop` is
        # no work, and only let finish.
        begun = job is not None and job is not before
        if begun or self._task_runs() or any(not r.stops for r in self._runs.values()):
            self._used()
            return None
        if self._runs or self.s.clock.now() - self.last_used_t < limit:
            return None
        return NOBODY.format(time=f"{limit:.0f} seconds" if limit < 90 else f"{limit / 60:.0f} minutes")

    async def _idle(self) -> None:
        """A task of its own: `_events` waits for the model's next word."""
        while True:
            await asyncio.sleep(IDLE_LOOK_S)
            why = self._idle_too_long()
            if why and self.s.live is self:
                await self.s.live_stop(why=why)
                return

    async def _next(self) -> tuple[int, LiveEvent] | None:
        """What the backend said next; None: nothing for `look_s`, and calls
        are waiting for the user's words, or the model decides."""
        if not self._parked and self.deciding is None:
            said = await self.inbox.get()
        else:
            try:
                async with asyncio.timeout(self.look_s):
                    said = await self.inbox.get()
            except TimeoutError:
                return None
        return None if said[1].kind == "deciding" else said

    async def _events(self) -> None:
        while True:
            said = await self._next()
            # First: words that come after the limit start none of these.
            await self._drop_parked(PARK_S)
            if (
                self.deciding is not None
                and self.s.clock.now() - self.sign_t >= QUIET_S
                and all(r.watches for r in self._runs.values())
            ):
                await self.decided()  # a model that says no more has no next step
            if said is None:
                continue
            arrived, ev = said
            try:
                await self._on_event(ev, arrived)
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                _keep(self.metrics.errors, f"{type(exc).__name__}: {exc}"[:200])
            if ev.kind == "closed":
                if self.s.live is self:
                    await self.s.live_stop(disconnected=True)
                return
            if self.closed:
                return

    async def _on_event(self, ev: LiveEvent, arrived: int | None = None) -> None:
        """`arrived`: the number of stops there had been then (None: now)."""
        s = self.s
        old = arrived is not None and arrived != self.stops
        now = s.clock.now()
        if not old and self.passed != self.stops:  # the first event after a stop
            self.passed, self.old_turn = self.stops, self.mid_turn
        if ev.kind in ("audio_out", "transcript_out", "tool_call"):
            self.sign_t = now
        # (Not transcript_out: Gemini sends it on its own, in no promised order.)
        if ev.kind in ("audio_out", "tool_call"):
            if isinstance(self.typing, float) and not self.mid_turn and self._replies():
                self.typing = "reply"
            self.mid_turn, self.calling, self.cut = True, ev.kind == "tool_call", False
            if self.waiting and not self.heard and not self._replies():
                # Nobody has asked for anything since the stop: it is an older turn.
                self.old_turn = True
        elif ev.kind == "transcript_out":
            self.cut = False
        elif ev.kind in ("turn_complete", "interrupted"):
            cut_off = ev.kind == "interrupted"
            # Right after a call: the model goes on with its answer. It has
            # none yet, or got it so lately that the model had not heard it here.
            open_ = (
                any(not r.watches for r in self._runs.values())
                or bool(self._parked)
                or (self.owed_t is not None and now - self.owed_t < HEARD_S)
            )
            goes_on = self.mid_turn and self.calling and not cut_off and open_
            if isinstance(self.typing, float):
                self.typing = "reply"
            elif not goes_on and (cut_off or not self.cut):
                if self.typing is not None and self.more:
                    self.more -= 1
                else:
                    self.typing = None
            self.mid_turn, self.old_turn, self.cut = False, False, cut_off
            if not goes_on:
                self.owed_t = None
                await self.decided()
        if ev.kind == "typed":
            if not old and self._replies():
                # No stop since the words before these: what runs for them goes on.
                self.more += self.typing == "reply"
                self.typing = "reply"
            elif not old:
                owed = self.owed_t is not None and now - self.owed_t < QUIET_S
                self.typing = float(now) if self.mid_turn or owed else "reply"
        elif ev.kind == "tool_call":
            await self._call(ev, self.stops if arrived is None else arrived)
        elif ev.kind == "tool_cancel":
            for cid in ev.args.get("ids") or ():
                cid_str = str(cid)
                task = self._tool_tasks.get(cid_str)
                if task is not None and not task.done():
                    self._cancelled_calls.add(cid_str)
                    self._fail(self._runs.get(task))
                    task.cancel()
                for _, call in self._parked:
                    if call.call_id == cid_str:
                        # No answer, and never run when it is delivered again.
                        self._note(call, {"ok": False, "error": "cancelled"}, dropped=True)
                self._parked = [(t, call) for t, call in self._parked if call.call_id != cid_str]
        elif ev.kind == "transcript_in":
            # (Without a new voice since: the words of the request, come late.)
            if self.deciding is not None and not self.tells_speech and self.voice_from > self.deciding:
                await self.decided()  # a new request
            if not self.waiting:
                self.owed_t = now
            if not old and self.waiting and self._words_count():
                self.waiting, self.opened_t = False, now
            if not old and self._parked and not self._shut():
                # Like calls that come now: a stop meanwhile holds them back.
                stops, (parked, self._parked) = self.stops, (self._parked, [])
                for _, call in parked:
                    await self._call(call, stops)
            self._hear(ev.text, ev.final)
            self.user_text = ((self.user_text + ev.text) if not ev.final else ev.text)[-KEEP_TEXT:]
            _keep(self.trace, {"t": round(now, 3), "user": self.user_text[-200:]})
            self._recap()
            await s.emit("live.transcript", role="user", text=self.user_text[-400:], final=ev.final)
        elif ev.kind == "transcript_out":
            self.agent_text = (self.agent_text + ev.text)[-KEEP_TEXT:]
            await s.emit("live.transcript", role="agent", text=self.agent_text[-400:], final=False)
        elif ev.kind == "audio_out":
            if self.speak:
                await s.emit_media(3, ev.audio)
        elif ev.kind == "activity":
            _keep(self.metrics.speech_events, (now, ev.active))
            _keep(self.trace, {"t": round(now, 3), "vad": "start" if ev.active else "end"})
            if ev.active:
                self.tells_speech, self.owed_t = True, now
                if not old:
                    if self.waiting:
                        self.opened_t = now
                    self.waiting = self.old_turn = False
                self.user_text = self.said = ""  # what comes is a new request
                # This model does tell: what it called before this speech is
                # not about it.
                await self._drop_parked(0.0)
                await self.decided()
            await s.emit("live.activity", who="user", active=ev.active)
        elif ev.kind == "interrupted":
            # Discard the partial reply before either turn_complete or the next reply arrives.
            self.agent_text = ""
            self.metrics.interrupts += 1
            await self._drop_parked(0.0)  # its calls are cut off with it
            await s.emit("live.activity", who="agent", active=False, interrupted=True)
        elif ev.kind == "turn_complete":
            self.said_over = True
            if self.agent_text.strip():
                _keep(self.trace, {"t": round(now, 3), "agent": self.agent_text[-200:]})
                await s.emit("live.transcript", role="agent", text=self.agent_text[-400:], final=True)
                self.last_said = self.agent_text
            self.agent_text = ""
            self._recap()
        elif ev.kind == "reconnecting":
            self.told_lost = True
            _keep(self.trace, {"t": round(now, 3), "live": "reconnecting"})
            await s.emit("say", text="Live lost its connection. Reconnecting\u2026")
        elif ev.kind == "moved":
            await self._on_moved(ev, old)
        elif ev.kind == "usage" and ev.usage:
            self.metrics.usage.add(ev.usage)
        elif ev.kind == "error":
            _keep(self.metrics.errors, ev.text[:200])

    async def _on_moved(self, ev: LiveEvent, old: bool) -> None:
        """The model is on a new connection: the turn on the old one has no end.
        It may go on from a state before the last stop, or before the user's
        words since: what it calls then is no new request."""
        await self.decided()  # no next step comes from the old turn
        now = self.s.clock.now()
        if self.stops and ev.state_age is not None and now - ev.state_age <= max(self.stopped_t, self.opened_t):
            self.waiting, self.heard = True, False
        self.mid_turn = self.calling = self.old_turn = self.cut = False
        self.owed_t, self.more = None, 0
        typed = sum(t in self.typed_texts for t in ev.texts)
        self.said_over = True  # what the user says now is a new request
        if ev.dropped or ev.state_age is None:
            self.said_t = -1e9  # (else a sentence can go on, for NEW_WORDS_S)
        if old or self.typing is None or not typed:
            self.typing = None
        else:  # the words typed after the stop: in a new session the first it hears
            self.typing, self.more = "reply" if ev.state_age is None else float(now), typed - 1
        _keep(self.trace, {"t": round(now, 3), "live": "moved", "resumed": ev.state_age is not None})
        self._shown = None  # it has not seen this screen, or not surely
        told, self.told_lost = self.told_lost, False
        await self._drop_parked(0.0)  # nobody on this connection waits for these
        if told:
            await self.s.emit("say", text="Live is connected again.")
        ran = [line for t, line in self._ran if ev.state_age is not None and t > now - ev.state_age]
        if ran and not self.waiting and not old:
            # The model goes on from before these, and would do them again.
            note = f"[SkyNet note] The connection changed. These lines have run already: {'; '.join(ran)}."
            await self.backend.send_text(f"{note} Do not run them again."[:1000])

    def _recap(self) -> None:
        """What a new session is to know, should the connection be lost: words
        only. What was asked for before is over, never to be done again."""

        from ..server.dispatch import one_line

        parts = ["The connection was lost and this is a new one. What came before, for your information only:"]
        for what, text in (
            ("The user said last", one_line(self.said)),
            ("You said last", one_line(self.last_said)),
            ("You ran last", "; ".join(self.s.live_recent)),
        ):
            if text:
                parts.append(f"{what}: {text}")
        parts.append(
            "That is over: do not repeat or continue any of it by yourself. Wait until the user asks for something."
        )
        self.backend.recap = "\n".join(parts)

    def _hear(self, text: str, final: bool) -> None:
        """Words of the person. `final`: the whole of what they said."""
        now = self.s.clock.now()
        new = final or self.said_over and now - self.said_t > NEW_WORDS_S
        self.said = (text if new else self.said + text)[-KEEP_TEXT:]
        self.said_over, self.said_t = final, now

    # -------------------------------------------------------------------- stops
    def _silence_s(self) -> float:
        return self.s.cfg.live_silence_ms / 1000

    def _in_old_turn(self) -> bool:
        return self.old_turn and self.s.clock.now() - self.stopped_t < QUIET_S

    def _replies(self) -> bool:
        """What the model does now is its reply to what the user typed."""
        if isinstance(self.typing, float):  # no end of a turn came: there was none
            return self.s.clock.now() - self.typing >= QUIET_S
        return self.typing is not None

    def _shut(self) -> bool:
        """No call may start that comes now."""
        return not self._replies() and (self.waiting or self._in_old_turn())

    @property
    def wakes(self) -> bool:
        """Stopped, and what the user types can wake it (`typed`)."""
        return self.waiting and getattr(self.backend, "takes_text", False) is True

    async def typed(self, text: str, stops: int) -> bool:
        """Words the user typed while Live was stopped for the `stops`-th time,
        for its model: the reply to them may act. False: they did not get
        there. A stop since then drops them."""
        if stops != self.stops:
            await self.s.label("Paused")
            return True
        if self.closed or not self.waiting:
            return False
        self.typed_texts = [*self.typed_texts[-15:], text]
        self._used()  # before they go out, or Live could turn off meanwhile and lose them
        try:
            await self.backend.send_text(text)
        except Exception as exc:
            _keep(self.metrics.errors, f"typed: {exc}"[:200])
            return stops != self.stops
        if not getattr(self.backend, "response_ids", False):  # else they tell which calls are the reply's
            self.inbox.put_nowait((stops, LiveEvent("typed")))
        self._hear(text, True)
        _keep(self.trace, {"t": round(self.s.clock.now(), 3), "typed": text[-200:]})
        await self.s.emit("live.transcript", role="user", text=text[-400:], final=True)
        return True

    # ------------------------------------------------------------ the next step
    def _task_runs(self) -> bool:
        return self.s.job is not None and not self.s.job.done()

    async def _decides(self) -> None:
        """A step is over and the model decides what comes next. In Drive the
        label says so once the turn has acted: input of the person then stops
        Live, as it does between two steps of a task (the client goes by the
        label). Not in a turn that only drew: the person may click what a
        drawing shows. Never over the label of a stop or of a task."""
        s = self.s
        busy = not self.acted or self.closed or s.stopping or self._task_runs()
        if s.mode != "drive" or busy or s.status not in ("Listening", "Thinking"):
            return
        self.deciding = self.sign_t = s.clock.now()
        self.inbox.put_nowait((self.stops, LiveEvent("deciding")))  # _next looks at the clock from now on
        await s.label("Thinking")

    async def decided(self) -> None:
        """No next step comes: the model's turn is over, the person asks for
        something new, the model is silent, its connection is a new one, or
        Live ends."""
        deciding, self.deciding, self.acted = self.deciding, None, False
        if deciding is not None and self.s.status == "Thinking" and not self._task_runs():
            await self.s.label("Listening")

    # ------------------------------------------------------------------- tools
    def _wake(self) -> None:
        """A call is over or was cancelled: the others look whether they are next."""
        self._moved.set()
        self._moved = asyncio.Event()

    def _waits(self, run: _Run) -> bool:
        """Whether `run` is not next yet: a call before it, of the same turn or
        on the same screen, has no answer so far."""
        return not run.stops and any(
            r.seq < run.seq and not r.watches and (r.stops or r.batch == run.batch or (r.ordered and run.ordered))
            for r in self._runs.values()
        )

    def _fail(self, run: _Run | None) -> None:
        if run is not None:
            self._failed = [*self._failed[-63:], run.batch]

    def _words_count(self) -> bool:
        """Whether words of the user would count as new. Words of an older
        sentence can come long after a stop (their order is not guaranteed):
        they count only from a model that has never told when speech starts,
        and after a new voice (or long after the stop: QUIET_S)."""
        return not self.tells_speech and (self.heard or self.s.clock.now() - self.stopped_t >= QUIET_S)

    def _may_wait(self) -> bool:
        """Whether a call that comes now may be about words that are still to
        come. Not while the user speaks: the model answers a sentence only
        after `live_silence_ms` without a voice, so that call is about an
        older one."""
        if not self._words_count() or self._in_old_turn():
            return False
        return not self.heard or self.voice_t is None or self.s.clock.now() - self.voice_t >= self._silence_s()

    async def _call(self, ev: LiveEvent, arrived: int) -> None:
        """Start a call of the model, unless it ran before or a stop holds it
        back. `arrived`: as in _on_event."""
        t = round(self.s.clock.now(), 3)
        parked = any(p.call_id == ev.call_id for _, p in self._parked)
        if ev.call_id and (ev.call_id in self._tool_tasks or ev.call_id in self._answered or parked):
            # The same call again (a reconnect that resends it): never a
            # second click. A running call answers when it finishes.
            self.repeated_calls += 1
            _keep(self.trace, {"t": t, "repeated_call": ev.name})
            if ev.call_id in self._answered:
                await self._reply(ev, self._answered[ev.call_id], dropped=ev.call_id in self._quiet)
            return
        if not ev.seq:
            self._seq += 1
            ev.seq = self._seq
            ev.batch = ev.batch or -ev.seq  # not told: a turn of its own
        old = arrived != self.stops
        stops = _only_stops(ev)
        if ev.asked:
            shut = old or ev.asked == "old"
        else:
            shut = (old or self._shut()) and not stops
        if shut:
            if not old and not ev.asked and self._may_wait():
                # Its words may still come: they take it from here (_events
                # when they do not).
                _keep(self.trace, {"t": t, "parked_call": ev.name})
                self._parked.append((self.s.clock.now(), ev))
                return
            _keep(self.trace, {"t": t, "stopped_call": ev.name})
            await self._reply(ev, SHUT, dropped=True)
            await self._refuse(1)
            return
        if not (stops and self._shut()):  # that opens nothing
            self.refused = 0
            self._used()
        task = asyncio.create_task(self._tool(ev))
        self._runs[task] = _Run(ev.seq, ev.batch, ordered=ev.name in ORDERED, stops=stops)
        self.tasks.add(task)
        self._unbegun.add(task)
        if ev.call_id:
            self._tool_tasks[ev.call_id] = task

        def _done(task: asyncio.Task, cid: str = ev.call_id) -> None:
            self.tasks.discard(task)
            self._unbegun.discard(task)
            self._dropped.discard(task)
            self._runs.pop(task, None)
            self._wake()
            if cid:
                self._cancelled_calls.discard(cid)
                # Cancelled before it answered: still never run again.
                self._answered.setdefault(cid, {"ok": False, "error": "cancelled"})
                if self._tool_tasks.get(cid) is task:
                    self._tool_tasks.pop(cid, None)

        task.add_done_callback(_done)

    async def _refuse(self, calls: int) -> None:
        """The model called these after a stop, and nobody had asked for them."""
        self.refused += calls
        if self.refused >= MAX_REFUSED and self.s.live is self:
            await self.s.live_stop(why=WENT_ON)

    async def _drop_parked(self, age_s: float) -> None:
        """Refuse the calls that have been parked for `age_s`."""
        now = self.s.clock.now()
        out = [ev for t, ev in self._parked if now - t >= age_s]
        self._parked = [(t, ev) for t, ev in self._parked if now - t < age_s]
        for ev in out:
            self._note(ev, SHUT, dropped=True)
        for ev in out:
            await self._send(ev, SHUT, dropped=True)
        if out:
            await self._refuse(len(out))

    async def _tool(self, ev: LiveEvent) -> None:
        task = asyncio.current_task()
        run = self._runs[task]
        while task not in self._dropped and self._waits(run):
            await self._moved.wait()
        self._unbegun.discard(task)
        if task in self._dropped:
            await self._reply(ev, STOPPED, dropped=True)
            return
        t0 = self.s.clock.now()
        self.last_tool_t = t0
        handler = {
            "act": self.tool_act,
            "find": self.tool_find,
            "check": self.tool_check,
            "say": self.tool_say,
            "task": self.tool_task,
            "draw": self.tool_draw,
        }.get(ev.name)
        skip = run.batch in self._failed and not run.stops
        try:
            if skip:
                result = dict(NOT_RUN)
            else:
                result = await handler(**ev.args) if handler else {"ok": False, "error": f"unknown tool {ev.name}"}
        except asyncio.CancelledError:
            if ev.call_id in self._cancelled_calls:
                self._cancelled_calls.discard(ev.call_id)
                raise
            await self._reply(ev, STOPPED, dropped=True)
            raise
        except TypeError as exc:
            result = {"ok": False, "error": f"bad arguments: {exc}"[:200]}
        except Exception as exc:
            result = {"ok": False, "error": f"{type(exc).__name__}: {exc}"[:200]}
        done = self.s.clock.now()
        self.last_tool_t = done
        ok = bool(result.get("ok", True))
        if run.stops:
            self._failed = [b for b in self._failed if b != run.batch]  # what comes after it is new
        elif not ok and not skip:
            self._fail(run)
        self.metrics.calls += 1
        _keep(self.metrics.tool_calls, {"t": t0, "done_t": done, "name": ev.name, "args": ev.args, "ok": ok})
        _keep(
            self.trace,
            {"t": round(t0, 3), "ms": round((done - t0) * 1000), "tool": ev.name, "args": ev.args, "result": result},
        )
        try:
            if ev.name in ("act", "draw") and not skip:
                await self._decides()
            await self._show_after(run)
        except asyncio.CancelledError:
            # What the call did stands, and the model is not asked to go on.
            if ev.call_id not in self._cancelled_calls:
                await self._reply(ev, result, dropped=True)
            raise
        await self._reply(ev, result)

    async def _reply(self, ev: LiveEvent, result: dict, dropped: bool = False) -> None:
        """`dropped`: a stop kept the call from running, so the model gets its
        answer and is not asked to go on."""
        self._note(ev, result, dropped)
        await self._send(ev, result, dropped)

    def _note(self, ev: LiveEvent, result: dict, dropped: bool) -> None:
        """Note the answer to a call, for when it is delivered again."""
        if not ev.call_id:
            return
        self._answered[ev.call_id] = result
        if dropped:
            self._quiet.add(ev.call_id)
        while len(self._answered) > 64:
            self._answered.pop(next(iter(self._answered)))
        self._quiet &= self._answered.keys()

    async def _send(self, ev: LiveEvent, result: dict, dropped: bool) -> None:
        self.owed_t = self.sign_t = self.s.clock.now()
        try:
            if dropped:
                await self.backend.send_tool_result(ev.call_id, ev.name, result, reply=False)
            else:
                await self.backend.send_tool_result(ev.call_id, ev.name, result)
        except Exception as exc:
            _keep(self.metrics.errors, f"tool reply: {exc}"[:200])

    def _acts(self) -> int:
        """Grows with every line that may have changed the screen, whoever ran
        it: Live, a delegated task, an instant command."""
        return (self.s.serial if self._still_from is None else self._still_from) - self._still

    async def _run(self, lines: list[str], about: LiveAct | None = None) -> list[str]:
        """Session.live_act; lines that leave the screen as it is do not count."""
        before = self.s.serial
        still = all(_verb(line) in KEEPS_REFS for line in lines)
        self._still_from = before if still else None
        try:
            return await self.s.live_act(lines, about)
        finally:
            self._still_from = None
            if still:
                self._still += self.s.serial - before

    async def _after_act(self) -> Frame | None:
        """The newest frame, once there is one from after the last action.
        None: none came, so nobody knows what the screen shows."""
        ring, t = self.s.ring, self.last_act_t
        if t is not None and not await ring.wait_for(lambda f: f.t > t + 0.15, timeout=FRESH_S):
            return None
        return ring.newest()

    async def _find(self, target: str, wait_s: float = 1.5) -> Found | Unsure | None:
        acts = self._acts()  # before the look: an action meanwhile makes it an old one
        f = await self.resolver.find(target, wait_s=wait_s, newest=self._after_act)
        for one in f.options if isinstance(f, Unsure) else [f] if f else []:
            one.acts = acts
        return f

    def _ref(self, found: Found) -> str:
        self._ref_n += 1
        key = f"t{self._ref_n}"
        self.refs[key] = found
        while len(self.refs) > MAX_REFS:
            self.refs.pop(next(iter(self.refs)))
        return key

    def _gone(self, f: Found) -> bool:
        """The screen may no longer have `f` where it was seen."""
        from ..server.dispatch import changed_there

        latest = self.s.ring.newest()
        if f.acts != self._acts():
            return True
        if f.frame is None or latest is None or latest.seq == f.frame.seq:
            return False
        return changed_there(f.frame, latest, f.x, f.y, f.x, f.y)

    def _by_ref(self, key: str) -> tuple[Found | None, str]:
        """What `find` returned as `key`, or why it cannot be used."""
        f = self.refs.get(key)
        if f is None:
            old = key[1:].isdecimal() and 0 < int(key[1:]) <= self._ref_n
            return None, f"@{key} is too old: find it again" if old else f"unknown ref {key}"
        if self._gone(f):
            return None, f"not done: the screen has changed since @{key} was found, find it again"
        return f, ""

    def _options(self, unsure: Unsure) -> list[dict]:
        """What a description could be, each with a ref to act on."""
        return [{"ref": self._ref(o), "label": o.label, "at": [o.x, o.y]} for o in unsure.options]

    async def _by_name(self, desc: str) -> tuple[Found | None, str]:
        """The element a description means, or why nothing was done."""
        f = await self._find(desc)
        if isinstance(f, Found):
            self._ref(f if f.frame else replace(f, frame=self.s.ring.newest()))
            return f, ""
        if f is None:
            return None, f"could not find {desc!r} on screen"
        could = ", ".join(f"@{o['ref']} {o['label']} at {o['at'][0]} {o['at'][1]}" for o in self._options(f))
        return None, f"not done: not sure what {desc!r} is. It could be {could}. Use the right ref, or ask the user"

    async def tool_find(self, target: str = "") -> dict:
        # Before the look: a tree from before the page changed is not taken for
        # what this picture shows.
        seen = await self._after_act() or self.s.ring.newest()
        f = await self._find(target, wait_s=0.6)
        if f is None:
            return {"ok": True, "found": False, "target": target}
        if isinstance(f, Unsure):
            return {"ok": True, "found": False, "target": target, "options": self._options(f)}
        if f.frame is None:
            f.frame = seen
        await self.s.emit(
            "ink.draw",
            shape="circle",
            params={"x": f.x - 14, "y": f.y - 14, "w": 28, "h": 28},
            color="#4285ff",
            ttl_ms=900,
        )
        found = {"ok": True, "found": True, "ref": self._ref(f), "label": f.label, "via": f.via}
        return {**found, "covered_by": f.over.label} if f.over else found

    async def _resolve_line(self, line: str) -> tuple[str | None, str | None, list[tuple[int, int, Found]]]:
        """Replace @"target" / @tN with coordinates. Returns (line, error, what
        is at each of its points)."""
        m_verb = _VERB.match(line)
        verb = _verb(line)
        resolved = line
        used: list[tuple[int, int, Found]] = []
        if m_verb and verb in REF_VERBS and REF.search(resolved):
            parts: list[str] = []
            pos = 0
            target_at = len(line) - len(line[m_verb.end() :].lstrip())
            for m in REF.finditer(resolved):
                if verb == "point" and m.start() != target_at:
                    continue
                parts.append(resolved[pos : m.start()])
                desc = m.group(1) or m.group(2)
                f, err = await self._by_name(desc) if desc else self._by_ref(m.group(3))
                if f is None:
                    return None, err, []
                used.append((f.x, f.y, f))
                parts.append(f"{f.x} {f.y}")
                pos = m.end()
            parts.append(resolved[pos:])
            resolved = "".join(parts)
        frame = self.s.ring.newest()
        p = parse_line(resolved, width=frame.width if frame else None, height=frame.height if frame else None)
        if isinstance(p, Rejected):
            return None, f"bad line {line!r}: {p.reason}", []
        if p is None:
            return None, f"not a command: {line!r}", []
        if p.verb in POINTER:
            pts = (
                [(p.args["x1"], p.args["y1"]), (p.args["x2"], p.args["y2"])]
                if p.verb == "drag"
                else [(p.args["x"], p.args["y"])]
            )
            for x, y in pts:
                if any((x, y) == (a, b) for a, b, _ in used):
                    continue
                near = [
                    f
                    for f in self.refs.values()
                    if abs(f.x - x) <= RAW_TOLERANCE_PX and abs(f.y - y) <= RAW_TOLERANCE_PX and not self._gone(f)
                ]
                # Near it is not on it: what the tree has there now, or nothing.
                there = next((f for f in near if (f.x, f.y) == (x, y)), None)
                if there is None and near:
                    meant = min(near, key=lambda f: abs(f.x - x) + abs(f.y - y))
                    there = await self.resolver.at(x, y, meant.element)
                    same = next((f for f in near if there and f.element == there.element), None)
                    if there and there.over:  # told of what was meant, not of the item
                        there = replace(meant, x=x, y=y, over=there.over)
                    elif there and same:
                        there = replace(there, asked=same.asked, frame=same.frame)
                if there is None:
                    return None, f'{line!r}: use @"description" or a find ref, not raw coordinates', []
                used.append((x, y, there))
        if verb in ("click", "double", "drag"):
            for _, _, f in used:
                if f.over is not None:
                    item = replace(f.over, acts=f.acts or self._acts(), frame=f.frame or self.s.ring.newest())
                    why = f"{item.label} (@{self._ref(item)}) covers it. Use that ref if you mean it, or close the menu"
                    return None, f"not done: a menu is open over {f.label}: {why}", []
            off = next((f for _, _, f in used if f.element and f.element.get("enabled") is False), None)
            if off is not None:
                return None, f"not done: {off.label} cannot be used now", []
        return resolved, None, used

    def _about(self, used: list[tuple[int, int, Found]]) -> LiveAct:
        """What the safety gate is to know of a line that lands on `used`."""
        frames = [f.frame for _, _, f in used if f.frame is not None]
        return LiveAct(
            self.said.strip() or "a spoken request, its words not known yet",
            [Aim(x, y, f.element, f.asked) for x, y, f in used],
            min(frames, key=lambda f: f.seq, default=None),
        )

    async def tool_act(self, lines: list[str] | str = ()) -> dict:
        if isinstance(lines, str):
            lines = [l for l in lines.splitlines() if l.strip()]
        if not lines:
            return {"ok": False, "error": "no lines"}
        done: list[str] = []
        targets: list[str] = []

        def out_of(**result) -> dict:
            return {**result, "targets": targets} if targets else result

        async with self.act_lock:
            # One turn for the whole batch: a typed request, an instant
            # command or a delegated task cannot start between two lines
            # (while the next target is looked up) and act in the middle.
            with self.s.live_turn() as held:
                if not held:
                    return {
                        "ok": False,
                        "done": done,
                        "error": "busy: another action is running (task stop to cancel it)",
                    }
                owed = False  # the last line that ran left the label as it was
                try:
                    for i, line in enumerate(lines[:12], 1):
                        resolved, err, used = await self._resolve_line(line.strip())
                        if err:
                            return out_of(ok=False, done=done, error=err)
                        owed = i < len(lines[:12])
                        about = replace(self._about(used), more=owed)
                        out = await self._run([resolved], about)
                        self._recap()
                        status = out[-1] if out else "no result"
                        # Its words for a target can fit something else: what it was.
                        targets += [f.label for _, _, f in used]
                        done.append(status)
                        self.last_act_t = self.s.clock.now()
                        # (An error can come after a part of it was done.)
                        if not act_failed(status) or (_trailing_group(status) or "").startswith("error"):
                            self.acted = self.acted or _verb(resolved or "") in ACTS
                        if act_failed(status):
                            return out_of(ok=False, done=done, error=status)
                        if _verb(resolved or "") in MUTATING:
                            self._ran = [*self._ran[-7:], (self.last_act_t, without_text(status))]
                        if _verb(resolved or "") in MUTATING and (run := self._runs.get(asyncio.current_task())):
                            self._unseen[run.batch] = self.last_act_t
                finally:
                    # Between two lines SkyNet is still at work: in Drive the
                    # user's own input then stops it (the client goes by the label).
                    if owed:
                        await self.s.label("Listening")
        return out_of(ok=True, done=done)

    async def tool_draw(self, lines: list[str] | str = ()) -> dict:
        """Draw lines only (draw.py), through the same path as act: the brain's
        draw limits, the client's checks. @"target" becomes its centre."""
        if isinstance(lines, str):
            lines = [l for l in lines.splitlines() if l.strip()]
        if not lines:
            return {"ok": False, "error": "no lines"}
        frame = self.s.ring.newest()
        ready: list[str] = []
        for line in lines[:12]:
            line = line.strip()
            while m := REF.search(line):
                desc = m.group(1) or m.group(2)
                f, err = await self._by_name(desc) if desc else self._by_ref(m.group(3))
                if f is None:
                    return {"ok": False, "error": err}
                line = line[: m.start()] + f"{f.x} {f.y}" + line[m.end() :]
            p = parse_line(line, width=frame.width if frame else None, height=frame.height if frame else None)
            if not isinstance(p, Command) or p.verb not in draw.ALL_DRAW_VERBS:
                reason = p.reason if isinstance(p, Rejected) else "not a draw line"
                return {"ok": False, "error": f"{line!r}: {reason}"}
            ready.append(p.raw)
        async with self.act_lock:
            out = await self._run(ready)
        return {"ok": not any("denied" in o or "error" in o or "not drawn" in o for o in out), "done": out}

    async def tool_check(self, question: str = "") -> dict:
        if self.last_act_t is not None:
            # look at a frame taken after the last action
            await self.s.ring.wait_for(lambda f: f.t > self.last_act_t + 0.15, timeout=1.2)
        frame = self.s.ring.newest()
        if frame is None:
            return {"ok": False, "error": "no screen frame"}
        q = Question(name="check", kind="predicate", instructions=question or "Is the task done?")
        async with asyncio.timeout(8):
            answers = await self.decider.decide([q], images=[frame])
        self.metrics.decisions += 1
        p = answers[0].probability if answers else None
        if p is None:
            return {"ok": False, "error": "no answer"}
        return {"ok": True, "answer": "yes" if p >= 0.5 else "no", "probability": round(p, 2)}

    async def tool_say(self, text: str = "") -> dict:
        await self.s.emit("say", text=text[:300])
        return {"ok": True}

    async def tool_task(self, op: str = "status", text: str = "") -> dict:
        s = self.s
        if op == "delegate":
            if not text.strip():
                return {"ok": False, "error": "delegate needs text"}
            try:
                # The live model wrote this text: never a user task for memory.
                t = await s.start(text, user=False)
            except ValueError as exc:
                return {"ok": False, "error": str(exc)}
            watcher = asyncio.create_task(self._watch_delegate(t["task_id"]))
            self.tasks.add(watcher)
            run = self._runs.get(asyncio.current_task())
            if run is not None:
                self._runs[watcher] = _Run(run.seq, 0, watches=True)

            def _done(task: asyncio.Task) -> None:
                self.tasks.discard(task)
                self._runs.pop(task, None)

            watcher.add_done_callback(_done)
            return {
                "ok": True,
                "task_id": t["task_id"],
                "state": t["state"],
                "note": "the planner is working; you will get a note when it ends",
            }
        if op == "add":
            t = s.tasks.add(text)
            await s.publish_tasks()
            return {"ok": True, "task_id": t.id}
        if op == "stop":
            await s.stop(user=False)
            return {"ok": True}
        return {"ok": True, "tasks": [s.describe(t) for t in s.tasks.recent(8)]}

    async def _watch_delegate(self, task_id: int) -> None:
        job = self.s.job
        if job is not None:
            await asyncio.gather(job, return_exceptions=True)
        d = self.s.describe(self.s.tasks.get(task_id))
        note = (d.get("notes") or [""])[-1]
        await self.backend.send_text(f"[SkyNet note] Delegated task #{task_id} ended ({d['state']}): {note}"[:500])

    # ----------------------------------------------------------------- report
    def summary(self) -> dict[str, Any]:
        m = self.metrics
        mins = max(1e-6, (self.s.clock.now() - m.started_t) / 60)
        return {
            "provider": self.backend.name,
            "frames_sent": m.frames_sent,
            "frames_per_min": round(m.frames_sent / mins, 1),
            "crops_sent": m.crops_sent,
            "audio_s": round(m.audio_s, 1),
            "tool_calls": m.calls,
            "usage": json.loads(json.dumps(m.usage.__dict__)),
            "cost_usd": round(m.usage.cost(self.backend.model), 5),
            "resolver": dict(self.resolver.stats),
            "decisions": m.decisions,
            "interrupts": m.interrupts,
            "errors": m.errors[-5:],
        }
