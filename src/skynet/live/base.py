"""Shared types for always-on live sessions.

A live backend is one persistent realtime session with a multimodal model:
mic audio and screen frames go in continuously, and events come out (user and
agent transcripts, agent audio, function calls, barge-in, usage). The
`LiveAgent` (agent.py) turns function calls into SkyNet line commands.
"""

from __future__ import annotations

import asyncio
import re
import time
from dataclasses import dataclass, field
from typing import Any, AsyncIterator, Awaitable, Callable, Protocol, Sequence

from ..types import Frame, ToolSpec

# $ per 1M tokens, from research/08-pricing.md (paid tier, 2026-12-14).
# Keys: in_text, in_audio, in_image, out_text, out_audio.
PRICES: dict[str, dict[str, float]] = {
    "gemini-4-live": dict(in_text=0.75, in_audio=3.00, in_image=1.00, out_text=4.50, out_audio=12.00),
    "gpt-realtime-2.1": dict(in_text=4.00, in_audio=32.00, in_image=5.00, out_text=24.00, out_audio=64.00),
    "gpt-realtime-2.1-mini": dict(in_text=0.60, in_audio=10.00, in_image=0.80, out_text=2.40, out_audio=20.00),
    "qwen3.8-omni-flash-realtime": dict(in_text=0.23, in_audio=0.93, in_image=0.23, out_text=0.70, out_audio=1.87),
    # planner and helper models
    "gemini-3.5-flash-lite": dict(in_text=0.30, in_audio=0.30, in_image=0.30, out_text=2.50, out_audio=2.50),
    "gemini-3.1-flash-lite": dict(in_text=0.25, in_audio=0.50, in_image=0.25, out_text=1.50, out_audio=1.50),
    "gpt-6-luna": dict(in_text=0.10, in_audio=0.10, in_image=0.10, out_text=0.50, out_audio=0.50),
}
DECISIONS_PER_M_INPUT = 0.10  # OpenAI Decisions API, output free
STT_PER_MIN = {"gpt-4o-mini-transcribe": 0.003, "gpt-4o-transcribe": 0.006}


@dataclass
class Usage:
    """Token counts by modality, summed over a session."""

    in_text: int = 0
    in_audio: int = 0
    in_image: int = 0
    out_text: int = 0
    out_audio: int = 0

    def add(self, other: "Usage") -> None:
        for k in self.__dataclass_fields__:
            setattr(self, k, getattr(self, k) + getattr(other, k))

    def cost(self, model: str) -> float:
        p = PRICES.get(model)
        if p is None:
            return 0.0
        return sum(getattr(self, k) * p[k] for k in p) / 1e6

    def total(self) -> int:
        return sum(getattr(self, k) for k in self.__dataclass_fields__)


@dataclass
class LiveEvent:
    """One thing that happened in the live session.

    kind: transcript_in | transcript_out | audio_out | tool_call | tool_cancel |
          interrupted | activity | turn_complete | usage | error | closed |
          typed (not the provider's: LiveAgent.typed sent words after a stop) |
          reconnecting (the connection is lost, and the first try at a new one
          failed) | moved (what comes from here on is from a new connection)
    """

    kind: str
    text: str = ""
    final: bool = False
    call_id: str = ""
    name: str = ""
    args: dict[str, Any] = field(default_factory=dict)
    audio: bytes = b""
    active: bool = False
    usage: Usage | None = None
    # A tool call: the calls of one model turn share a batch (one Gemini
    # message, one Realtime response; 0: not told). `asked`: whether its
    # response was asked for before the newest stop ("old": it never runs) or
    # after it ("new"); "": not known, so LiveAgent's own gate decides. `seq`:
    # its place among all calls, given by LiveAgent.
    batch: int = field(default=0, compare=False)
    asked: str = field(default="", compare=False)
    seq: int = field(default=0, compare=False)
    # moved: how old the state is that the model goes on from (nothing later has
    # happened for it; None: a new session, which knows only the recap), and the
    # words that went out on the new connection first. `dropped`: the old one was
    # lost (or else left in time, and the user's sentence goes on).
    dropped: bool = True
    state_age: float | None = None
    texts: tuple[str, ...] = ()


class LiveBackend(Protocol):
    name: str  # "gemini-live:gemini-4-live"
    model: str
    max_fps: float  # frames per second the provider accepts
    audio_rate: int  # PCM16 sample rate the provider wants (we resample if needed)
    prefers_crops: bool  # each image is a separate, costly item: send changed regions
    recap: str  # what a new session is told, should the connection be lost

    async def connect(self, system: str, tools: Sequence[ToolSpec]) -> None: ...
    async def send_audio(self, pcm: bytes, rate: int) -> None: ...
    async def send_frame(self, frame: Frame, note: str = "") -> bool: ...
    async def send_text(self, text: str) -> None: ...
    async def send_tool_result(self, call_id: str, name: str, result: dict, reply: bool = True) -> None:
        """reply=False: a stop dropped the call, so do not ask the model to go
        on. It waits for the user."""
        ...

    # Optional:
    #   takes_text = True: what the user types after a stop may go to `send_text`
    #   response_ids = True: its calls tell which response they are of (`asked`)
    #   async send_frame_now(frame, note): send_frame past the rate cap
    #   mark_stop(n): the user pressed stop, the n-th time
    def events(self) -> AsyncIterator[LiveEvent]: ...
    async def close(self) -> None: ...


# How long a lost connection is tried again before Live ends, the waits before
# each try (the last one repeats), and how long a socket has to last to be a good
# one: the next loss is a new one.
RETRY_FOR_S = 60.0
RETRY_WAITS_S = (0.0, 0.5, 1.0, 2.0, 4.0, 8.0)
STABLE_S = 10.0
# A connection that is lost this often within so many seconds is no connection.
MAX_LOSSES, LOSSES_S = 8, 300.0
HOPELESS = (
    "api key",
    "api_key",
    "quota",
    "billing",
    "permission denied",
    "permission_denied",
    "unauthenticated",
    "not found",
    "not_found",
    "invalid argument",
    "invalid_argument",
)


def hopeless(why: str) -> bool:
    """The provider will say the same again: a wrong key, no credit, no such model."""
    why = why.lower()
    http = re.search(r"\bhttp (?:error: )?4(?!08|29)\d\d\b", why)
    return http is not None or any(w in why for w in HOPELESS)


def refuses(code: int, why: str) -> bool:
    """A close that a new connection does not mend: the code says the client did
    something wrong, or is the provider's own."""
    if "session_expired" in why:
        return False  # its time was up, whatever the code: a new session has its own
    return code in (1002, 1003) or 1007 <= code <= 1010 or 3000 <= code <= 4999 or hopeless(why)


def with_recap(system: str, recap: str) -> str:
    """The instructions of a new session that takes over from a lost one."""
    return f"{system}\n\n{recap}" if recap else system


class Retry:
    """The tries at a fresh connection (`Retry` in live_backends.rs)."""

    def __init__(self) -> None:
        self.since = 0.0
        self.last = float("-inf")
        self.tries = 0
        self.losses: list[float] = []
        self.error = ""  # why they ended, when no connection is up

    async def again(self, connect: Callable[[], Awaitable[None]]) -> AsyncIterator[LiveEvent]:
        """`connect` until it works, or there is no more hope of that."""
        if time.monotonic() - self.last >= STABLE_S:
            self.since, self.tries = time.monotonic(), 0
        why = "it kept closing"
        now = time.monotonic()
        self.losses = [t for t in self.losses if now - t < LOSSES_S] + [now]
        if len(self.losses) > MAX_LOSSES:
            self.error = f"could not reconnect: {why}"
            return
        while True:
            wait = RETRY_WAITS_S[min(self.tries, len(RETRY_WAITS_S) - 1)]
            await asyncio.sleep(max(0.0, self.last + wait - time.monotonic()))
            if time.monotonic() - self.since >= RETRY_FOR_S:
                self.error = f"could not reconnect: {why}"
                return
            self.tries += 1
            try:
                await connect()
                self.error = ""
                return
            except Exception as exc:
                why = str(exc) or type(exc).__name__
            finally:
                self.last = time.monotonic()
            if hopeless(why):
                self.error = why
                return
            if self.tries == 1:
                yield LiveEvent("reconnecting")


def resample_pcm16(pcm: bytes, src: int, dst: int) -> bytes:
    """Linear resample of mono PCM16LE. Cheap and good enough for speech."""
    if src == dst or not pcm:
        return pcm
    import array

    a = array.array("h")
    a.frombytes(pcm[: len(pcm) // 2 * 2])
    n = len(a)
    m = max(1, int(n * dst / src))
    out = array.array("h", bytes(2 * m))
    ratio = src / dst
    for i in range(m):
        x = i * ratio
        j = int(x)
        f = x - j
        s0 = a[j] if j < n else a[-1]
        s1 = a[j + 1] if j + 1 < n else s0
        out[i] = int(s0 + (s1 - s0) * f)
    return out.tobytes()
