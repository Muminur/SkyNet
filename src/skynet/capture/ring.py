"""Thread-safe ring buffer of timestamped frames with async waiting."""

from __future__ import annotations

import asyncio
import threading
import time
from collections import deque

from ..types import Frame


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
