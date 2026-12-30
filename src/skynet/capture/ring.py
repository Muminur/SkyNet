"""Thread-safe ring buffer of timestamped frames with async waiting."""

from __future__ import annotations

import asyncio
import threading
import time
from collections import deque
from dataclasses import dataclass
from typing import Any

from ..types import Frame


# A part of the picture that moves by itself (a spinner, a ticker, a small
# video), as in the Rust brain (frames.rs `Moving`): so many changes since the
# model was asked, the last at most a second ago, all within one area no bigger
# than this share of the picture (a ticker as wide as the window and one line
# high has it, or an animation of 200 x 200). Fewer may be an app that still
# draws, and a video that fills the window says nothing about the rest.
MOVING_CHANGES = 3
MOVING_LATELY_S = 1.0
MOVING_SHARE = 0.04
MOVING_MARGIN = 8  # pixels a change may reach past the area
# The heartbeat that says that the screen is at rest comes this soon after the
# frame with the change; a usual one a second after it.
REST_WITHIN_S = 0.5


@dataclass(frozen=True)
class Moving:
    """The area that moves by itself (`FrameRing.moving`), in frame pixels, and
    the view it was seen in."""

    area: tuple[float, float, float, float]  # left, top, right, bottom
    # Width and height of its largest single change: a panel that opens in the
    # area is no change of its own.
    most: tuple[float, float]
    view: tuple[Any, ...]

    def holds(self, f: Frame) -> bool:
        """Everything that changed in `f` lies in the area, and is about as
        large as what changes there."""
        rect, m = _rect_of(f), MOVING_MARGIN
        if not f.changed or rect is None or _view(f) != self.view:
            return False
        (left, top, right, bottom), a = rect, self.area
        within = left >= a[0] - m and top >= a[1] - m and right <= a[2] + m and bottom <= a[3] + m
        return within and right - left <= self.most[0] + 2 * m and bottom - top <= self.most[1] + 2 * m


def _view(f: Frame) -> tuple[Any, ...]:
    """No window came or went and nothing was resized while this is the same."""
    return f.width, f.height, f.meta.get("region"), f.meta.get("windows")


def _rect_of(f: Frame) -> tuple[float, float, float, float] | None:
    """Where `f` changed: left, top, right, bottom."""
    rect = f.meta.get("changed_rect")
    if not (isinstance(rect, list) and len(rect) == 4 and all(isinstance(v, (int, float)) for v in rect)):
        return None
    x, y, w, h = rect
    return x, y, x + w, y + h


# How long a client that says what changed in its frames is waited for: its
# word (media.frame.meta) comes right behind the pixels.
META_WAIT_S = 0.25


class FrameRing:
    def __init__(self, size: int = 8):
        self._frames: deque[Frame] = deque(maxlen=size)
        self._lock = threading.Lock()
        self._waiters: set[tuple[asyncio.AbstractEventLoop, asyncio.Event]] = set()
        self._seq = 0
        self.last_changed_t: float | None = None
        # Counts frames marked changed. Unlike last_changed_t it never ties
        # with a clock reading taken just before (coarse clocks on Windows).
        self.changes = 0
        # The newest frame, its bytes different, while the client has not said
        # yet whether it only is a heartbeat (`told`), and when it came.
        self._pending: tuple[Frame, float] | None = None
        self._tells = False  # this client sends the metadata of its frames
        # The frames whose bytes differ from the one before, counted or not.
        self._differ: deque[int] = deque(maxlen=size)

    def push(self, frame: Frame, *, seq: int | None = None) -> Frame:
        with self._lock:
            self._seq = self._seq + 1 if seq is None else seq
            frame.seq = self._seq
            self._settle_pending()
            self._frames.append(frame)
            if frame.changed:
                self._differ.append(frame.seq)
                if self._tells:
                    frame.changed = False
                    self._pending = (frame, time.monotonic())
                else:
                    self._count(frame)
            waiters = self._take_waiters()
        self._wake(waiters)
        return frame

    def told(self, frame: Frame) -> None:
        """The client's metadata of `frame` is in: `changed_rect: []` is a
        heartbeat, no screen change, though its JPEG bytes may differ (a caret
        under the client's threshold). Without a rect the bytes decide."""
        with self._lock:
            self._tells = True
            if self._pending is not None and self._pending[0] is frame:
                if frame.meta.get("changed_rect") == []:
                    self._pending = None
                else:
                    self._settle_pending()

    def _count(self, frame: Frame) -> None:
        frame.changed = True
        self.last_changed_t = frame.t
        self.changes += 1

    def _settle_pending(self, after: float = 0.0) -> None:
        """Under the lock: the frame still waiting for its metadata after this
        many seconds counts as changed, as its bytes say."""
        if self._pending is not None and time.monotonic() - self._pending[1] >= after:
            frame, self._pending = self._pending[0], None
            self._count(frame)

    def notify(self) -> None:
        """Wake readers after a kept frame changed in place (its metadata arrived
        after the pixels): a predicate may match it now without a new push."""
        with self._lock:
            waiters = self._take_waiters()
        self._wake(waiters)

    def _take_waiters(self) -> set[tuple[asyncio.AbstractEventLoop, asyncio.Event]]:
        # Under the lock. Coalesce a burst until each reader has rescanned the ring.
        waiters, self._waiters = self._waiters, set()
        return waiters

    @staticmethod
    def _wake(waiters: set[tuple[asyncio.AbstractEventLoop, asyncio.Event]]) -> None:
        # Capture can run on a worker thread. Wake each reader on its own loop.
        for loop, ready in waiters:
            try:
                loop.call_soon_threadsafe(ready.set)
            except RuntimeError:
                if not loop.is_closed():
                    raise

    def latest(self, n: int = 1) -> list[Frame]:
        with self._lock:
            return list(self._frames)[-n:] if n > 0 else []

    def newest(self) -> Frame | None:
        with self._lock:
            return self._frames[-1] if self._frames else None

    @property
    def seq(self) -> int:
        return self._seq

    def changed_after(self, t: float) -> Frame | None:
        """First kept frame marked changed with capture time > t."""
        with self._lock:
            for f in self._frames:
                if f.changed and f.t > t:
                    return f
        return None

    def last_differing_t(self) -> float | None:
        """When the newest frame whose bytes differ from the one before came,
        counted as a screen change or not."""
        with self._lock:
            return next((f.t for f in reversed(self._frames) if f.changed or f.seq in self._differ), None)

    def rest_after(self, t: float, client_t: float | None = None, least: float = 0.0) -> bool:
        """The screen changed after a line and has come to rest: the newest
        frame is one of which the client says that it shows the same picture (a
        heartbeat, `changed_rect: []`). `least`: only after a change of at least
        this share of the picture."""

        def large(f: Frame) -> bool:
            left, top, right, bottom = _rect_of(f) or (0, 0, 0, 0)
            return least <= 0 or (right - left) * (bottom - top) >= least * f.width * f.height

        with self._lock:
            if not self._frames or self._frames[-1].meta.get("changed_rect") != []:
                return False
            return any(f.changed and shows_after(f, t, client_t) and large(f) for f in self._frames)

    def elements_seq(self, seq: int) -> int:
        """The seq of the frame whose elements are those of the picture in frame
        `seq`: the one before it when `seq` only says, with the same bytes, that
        the screen is at rest since. Any other frame, a usual heartbeat too,
        needs elements of its own: they may have changed since."""
        with self._lock:
            frames = list(self._frames)
            differ = set(self._differ)
        for change, rest in zip(frames, frames[1:]):
            if rest.seq == seq:
                a, b = change.meta.get("captured"), rest.meta.get("captured")
                after = rest.t - change.t if a is None or b is None else b - a
                same = rest.meta.get("changed_rect") == [] and seq not in differ
                return change.seq if same and change.changed and after < REST_WITHIN_S else seq
        return seq

    def moving(self, since: float, now: float) -> Moving | None:
        """The part of the picture that has been moving by itself since
        `since`, when the model was asked: nobody has done anything since."""
        with self._lock:
            frames = list(self._frames)
        changes = [f for f in frames if f.changed and f.t > since]
        if len(changes) < MOVING_CHANGES or now - changes[-1].t > MOVING_LATELY_S:
            return None
        rects = [r for f in changes if _view(f) == _view(frames[-1]) and (r := _rect_of(f)) is not None]
        if len(rects) < len(changes):
            return None
        area = (min(r[0] for r in rects), min(r[1] for r in rects), max(r[2] for r in rects), max(r[3] for r in rects))
        share = (area[2] - area[0]) * (area[3] - area[1])
        if share > MOVING_SHARE * frames[-1].width * frames[-1].height:
            return None
        most = max(r[2] - r[0] for r in rects), max(r[3] - r[1] for r in rects)
        return Moving(area, most, _view(frames[-1]))

    def last_outside_t(self, moving: Moving, t: float, client_t: float | None = None) -> float | None:
        """`last_differing_t` for what changed outside `moving`, once a line had
        an effect there. None: no such effect was seen (it may lie in that area,
        or still come), so nothing is left out."""
        with self._lock:
            outside = [f for f in self._frames if (f.changed or f.seq in self._differ) and not moving.holds(f)]
        if not any(f.changed and shows_after(f, t, client_t) for f in outside):
            return None
        return outside[-1].t

    async def wait_for(self, predicate, timeout: float, poll: float | None = None) -> Frame | None:
        """Wait for a matching frame. Pass poll for predicates that can change without a push."""
        loop = asyncio.get_running_loop()
        deadline = loop.time() + timeout
        while True:
            with self._lock:
                self._settle_pending(META_WAIT_S)
                for f in self._frames:
                    if predicate(f):
                        return f
                remaining = deadline - loop.time()
                if remaining <= 0:
                    return None
                if poll is None:
                    # Register under the scan lock so a frame cannot arrive in the gap.
                    ready = asyncio.Event()
                    self._waiters.add((loop, ready))
                    # Look again once a frame's metadata is overdue.
                    wake = deadline if self._pending is None else min(deadline, loop.time() + META_WAIT_S)
            if poll is not None:
                await asyncio.sleep(min(poll, remaining))
                continue
            try:
                async with asyncio.timeout_at(wake):
                    await ready.wait()
            except TimeoutError:
                # A push may have won the lock just before the timeout callback.
                # Scan once more against the same deadline.
                continue
            finally:
                with self._lock:
                    self._waiters.discard((loop, ready))

    async def wait_first(self, timeout: float = 5.0) -> Frame | None:
        return await self.wait_for(lambda f: True, timeout)

    async def wait_change_after(self, t: float, timeout: float, client_t: float | None = None) -> Frame | None:
        """First frame marked changed that shows the screen after an action.

        `t` is session time (for a client, when its acknowledgement arrived).
        With `client_t`, when the client posted the input on its own clock, a
        frame whose meta carries `captured` (when its pixels were captured, same
        clock) is judged by that instead: such a frame can reach the brain
        before the acknowledgement does, and one captured before the input
        never counts, however late it arrives."""
        return await self.wait_for(lambda f: f.changed and shows_after(f, t, client_t), timeout)

    async def wait_reaction_after(self, t: float, timeout: float, client_t: float | None = None) -> Frame | None:
        """`wait_change_after` for the wait after an action: a frame with other
        bytes ends it too when the client calls it a heartbeat (the caret in a
        field just clicked), though it is no screen change (`changes`)."""
        loop = asyncio.get_running_loop()
        deadline = loop.time() + timeout
        while True:
            found = await self.wait_for(
                lambda f: (f.changed or f.seq in self._differ) and shows_after(f, t, client_t),
                max(0.0, deadline - loop.time()),
            )
            if found is None:
                return None
            # Whether it counts, and when it was captured, is in its metadata,
            # right behind the pixels: one from before the action ends nothing.
            await self.wait_for(lambda _: self._pending is None, META_WAIT_S)
            if shows_after(found, t, client_t):
                return found


def shows_after(f: Frame, t: float, client_t: float | None) -> bool:
    captured = f.meta.get("captured")
    if client_t is not None and isinstance(captured, (int, float)) and not isinstance(captured, bool):
        return captured > client_t
    return f.t > t
