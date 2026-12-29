"""Gemini Live backend for the always-on session (default: gemini-4-live).

Audio and video go in through `realtimeInput`, function calls come back as
`toolCall` and are answered with `toolResponse`. Built on
`providers.gemini_live.GeminiLiveSession`, which handles the 1 fps video cap,
context window compression (past the 2-minute audio+video cap) and the handles
of session resumption. This backend moves to a new socket with them: past the
socket's time limit, the 120 s idle close, and a lost network.
"""

from __future__ import annotations

import base64
import time
from typing import Any, AsyncIterator, Awaitable, Callable, Sequence

from websockets.exceptions import ConnectionClosed

from ..providers.gemini_live import (
    DEFAULT_BASE_URL,
    GeminiLiveSession,
    LiveSessionConfig,
    ProviderError,
    SocketClosed,
)
from ..redact import redact
from ..types import Frame, ToolSpec
from .base import LiveEvent, Retry, Usage, refuses, resample_pcm16, with_recap


def usage_from(meta: dict[str, Any]) -> Usage:
    """`usageMetadata` -> Usage. Each turn bills the whole context window."""
    u = Usage()
    for d in meta.get("promptTokensDetails") or []:
        n = int(d.get("tokenCount") or 0)
        m = d.get("modality")
        if m == "AUDIO":
            u.in_audio += n
        elif m in ("IMAGE", "VIDEO"):
            u.in_image += n
        else:
            u.in_text += n
    if not meta.get("promptTokensDetails"):
        u.in_text += int(meta.get("promptTokenCount") or 0)
    for d in meta.get("responseTokensDetails") or []:
        n = int(d.get("tokenCount") or 0)
        if d.get("modality") == "AUDIO":
            u.out_audio += n
        else:
            u.out_text += n
    if not meta.get("responseTokensDetails"):
        u.out_text += int(meta.get("responseTokenCount") or 0)
    u.out_text += int(meta.get("thoughtsTokenCount") or 0)
    return u


SAID_S = 10.0  # an error this long before a close is not the reason for it
SOUND_CHUNKS = 250  # about ten seconds of the client's


class GeminiLiveBackend:
    max_fps = 1.0
    audio_rate = 16_000  # native rate; the API also resamples other rates
    prefers_crops = False  # frames are a video stream: keep them whole
    takes_text = True

    def __init__(
        self,
        model: str = "gemini-4-live",
        *,
        api_key: str | None,
        base_url: str = DEFAULT_BASE_URL,
        silence_ms: int | None = 300,
        proactive_video: bool = False,
        thinking_level: str | None = None,
        media_resolution: str | None = "MEDIA_RESOLUTION_LOW",
    ):
        if not api_key:
            raise ProviderError("no Gemini API key (set GEMINI_API_KEY)")
        self.model = model.removeprefix("models/")
        self.name = f"gemini-live:{self.model}"
        self._key = api_key
        self.base_url = base_url
        self.config = LiveSessionConfig(
            input_audio_transcription=True,
            silence_duration_ms=silence_ms,
            proactive_video=proactive_video,
            thinking_level=thinking_level,
            media_resolution=media_resolution,
            max_reconnects=1_000_000,
        )
        self.session: GeminiLiveSession | None = None
        self.frames_sent = 0
        self.recap = ""  # what a new session is told of this one
        self._system = ""
        self._retry = Retry()
        self._since: float | None = None  # when the state came this connection goes on from
        self._moving = False  # no socket: nothing is sent
        self._texts: list[str] = []  # words that wait for the new one
        self._stops = 0
        # What the microphone heard while the socket changes as the server asked
        # (`goAway`). When it was lost there is no saying how old that would be.
        self._leaving = False
        self._sound: list[bytes] = []
        # When the newest calls came, and those of them the model does not know
        # of on this connection: it goes on from a state before them.
        self._calls: dict[str, float] = {}
        self._lost: set[str] = set()
        # Answers that did not go out, and those that did since the state that
        # would be resumed (when).
        self._unsent: list[tuple[str, dict]] = []
        self._sent: list[tuple[float, str, dict]] = []

    async def connect(self, system: str, tools: Sequence[ToolSpec]) -> None:
        self._system = system
        self.session = GeminiLiveSession(
            model=self.model,
            api_key=self._key,
            base_url=self.base_url,
            config=self.config,
            system_instruction=system,
            tools=tools,
        )
        await self.session.connect()

    @property
    def reconnects(self) -> int:
        return self.session.state.reconnect_count if self.session else 0

    @property
    def idle_s(self) -> float:
        s = self.session
        if s is None or s.last_send_at is None:
            return 0.0
        return s._clock() - s.last_send_at

    async def _deliver(self, send: Callable[[], Awaitable[Any]]) -> Any:
        """What `send` returns; None: the connection is lost, and a new one on
        its way."""
        if self._moving:
            return None
        try:
            return await send()
        except ConnectionClosed:
            return None  # `events` finds that too

    async def send_audio(self, pcm: bytes, rate: int) -> None:
        chunk = resample_pcm16(pcm, rate, self.audio_rate)
        if self._moving and self._leaving:
            self._sound = [*self._sound[-SOUND_CHUNKS:], chunk]
            return
        await self._deliver(lambda: self.session.send_audio(chunk, sample_rate=self.audio_rate))

    async def send_frame(self, frame: Frame, note: str = "") -> bool:
        ok = bool(await self._deliver(lambda: self.session.send_frame(frame, wait=False)))
        if ok:
            self.frames_sent += 1
        return ok

    async def send_frame_now(self, frame: Frame, note: str = "") -> bool:
        """Past the 1 fps cap: the picture after an action."""
        if self.session is not None:
            self.session._last_frame_at = None
        return await self.send_frame(frame, note)

    def mark_stop(self, n: int) -> None:
        self._stops = n
        self._texts.clear()  # nothing the user said before it goes out after it
        self._sound = []

    async def send_text(self, text: str) -> None:
        self._texts.append(text)

        async def send() -> bool:
            if text in self._texts:  # no stop meanwhile
                await self.session.send_text(text)
            return True

        if await self._deliver(send) and text in self._texts:
            self._texts.remove(text)

    async def send_tool_result(self, call_id: str, name: str, result: dict, reply: bool = True) -> None:
        # `reply` changes nothing: there is no separate request for a reply.
        await self._answer(call_id, {"id": call_id, "name": name, "response": result})

    async def _answer(self, call_id: str, response: dict) -> None:
        if call_id in self._lost:
            return  # the model on this connection never made that call

        async def send() -> bool:
            await self.session.send_tool_response([response])
            return True

        if await self._deliver(send):
            self._sent = [*self._sent[-63:], (time.monotonic(), call_id, response)]
        else:
            self._unsent.append((call_id, response))

    async def _reopen(self) -> None:
        """A new socket with the resumption handle; without one a new session,
        which is told in words what came before (`recap`)."""
        s = self.session
        assert s is not None
        self._moving = True
        old, s._ws_cm, s._ws = s._ws_cm, None, None
        if old is not None:
            try:
                await old.__aexit__(None, None, None)
            except Exception:
                pass
        for _ in range(2):
            handle = s.state.valid_handle(s._clock())
            since = s.state.resumption_handle_at if handle else None
            s.system_instruction = self._system if handle else with_recap(self._system, self.recap)
            s.state.go_away_received = False
            try:
                await s.connect()
                break
            except ProviderError as exc:
                refused = "setup error" in str(exc) or getattr(exc, "code", 0) in (1007, 1008)
                if not handle or not refused:
                    raise
                # The server answers, and does not take the handle.
                s.state.resumption_handle = s.state.resumption_handle_at = None
        s.state.reconnect_count += 1
        self._since = since
        # Lost until the model makes that call again, whatever comes after.
        self._lost |= {cid for cid, t in self._calls.items() if since is None or t > since}
        self._calls = {cid: t for cid, t in self._calls.items() if cid not in self._lost}

    async def _moved(self) -> LiveEvent:
        """The new socket is in use. What the model waits for goes out first:
        never sound, and no answer to a call it does not know of."""
        self._moving = False
        since, texts, stops, dropped = self._since, tuple(self._texts), self._stops, not self._leaving
        again = [(cid, r) for t, cid, r in self._sent if since is not None and t > since]
        again += self._unsent
        self._sent, self._unsent, self._texts = [], [], []
        for cid, response in again:
            await self._answer(cid, response)
        sound, self._sound, self._leaving = self._sound, [], False
        for chunk in sound:
            if self._stops != stops:
                break
            await self._deliver(lambda chunk=chunk: self.session.send_audio(chunk, sample_rate=self.audio_rate))
        for text in texts:
            if self._stops == stops:
                await self.send_text(text)
        age = None if since is None or self.session is None else self.session._clock() - since
        return LiveEvent("moved", dropped=dropped, state_age=age, texts=texts if self._stops == stops else ())

    async def events(self) -> AsyncIterator[LiveEvent]:
        s = self.session
        recv = getattr(s, "recv_one", None) or s.recv_message
        batch = 0
        said, said_t = "", 0.0  # the provider's last error, and when
        while True:
            try:
                if (state := getattr(s, "state", None)) and state.go_away_received and state.valid_handle(s._clock()):
                    self._leaving = True
                    raise SocketClosed("Gemini Live moves to a new socket")
                msg = await recv()
            except ProviderError as exc:
                why = str(exc)
                if not self._leaving and time.monotonic() - said_t < SAID_S:
                    why = f"{said} ({why})"
                    said_t = 0.0
                goes_on = self._leaving or isinstance(exc, SocketClosed) and not refuses(exc.code, why)
                if goes_on and not s._closed:
                    async for ev in self._retry.again(self._reopen):
                        self._leaving, self._sound = False, []
                        yield ev
                    why = self._retry.error
                    if not why:
                        yield await self._moved()
                        continue
                yield LiveEvent("error", text=why)
                yield LiveEvent("closed")
                return
            if (at := getattr(getattr(s, "state", None), "resumption_handle_at", None)) is not None:
                self._sent = [a for a in self._sent if a[0] > at]
            if "error" in msg:
                err = msg["error"]
                said, said_t = (
                    f"{err.get('status') or err.get('code') or ''} {err.get('message') or ''}",
                    time.monotonic(),
                )
                said = redact(said, (self._key,))
                yield LiveEvent("error", text=str(err.get("status") or err.get("code") or "error"))
                continue
            call = msg.get("toolCall")
            if isinstance(call, dict):
                batch += 1
                for fc in call.get("functionCalls") or []:
                    self._calls.pop(cid := str(fc.get("id", "")), None)
                    self._calls = dict([*self._calls.items()][-63:]) | {cid: time.monotonic()}
                    self._lost.discard(cid)
                    yield LiveEvent(
                        "tool_call",
                        call_id=str(fc.get("id", "")),
                        name=fc.get("name", ""),
                        args=fc.get("args") or {},
                        batch=batch,
                    )
            cancel = msg.get("toolCallCancellation") or msg.get("tool_call_cancellation")
            if isinstance(cancel, dict):
                ids = [str(i) for i in (cancel.get("ids") or [])]
                if ids:
                    yield LiveEvent("tool_cancel", args={"ids": ids})
            va = msg.get("voiceActivity")
            if isinstance(va, dict):
                yield LiveEvent("activity", active=va.get("type") == "ACTIVITY_START")
            sc = msg.get("serverContent")
            if isinstance(sc, dict):
                tx = sc.get("inputTranscription")
                if isinstance(tx, dict) and tx.get("text"):
                    yield LiveEvent("transcript_in", text=tx["text"], final=bool(tx.get("finished")))
                # Text riding on the interrupted message is the tail of the
                # reply just cut off. LiveAgent clears its reply on
                # "interrupted", so yielding that tail after it would open the
                # next reply with it. Display only: audio is left as it was.
                interrupted = bool(sc.get("interrupted"))
                if interrupted:
                    yield LiveEvent("interrupted")
                turn = sc.get("modelTurn")
                if isinstance(turn, dict):
                    for part in turn.get("parts") or []:
                        if not isinstance(part, dict) or part.get("thought"):
                            continue
                        inline = part.get("inlineData")
                        if isinstance(inline, dict) and inline.get("data"):
                            yield LiveEvent("audio_out", audio=base64.b64decode(inline["data"]))
                        if part.get("text") and not interrupted:
                            yield LiveEvent("transcript_out", text=part["text"])
                out = sc.get("outputTranscription")
                if isinstance(out, dict) and out.get("text") and not interrupted:
                    yield LiveEvent("transcript_out", text=out["text"])
                if sc.get("turnComplete") and sc.get("interactionStatus") != "IN_PROGRESS":
                    yield LiveEvent("turn_complete")
            meta = msg.get("usageMetadata")
            if isinstance(meta, dict):
                yield LiveEvent("usage", usage=usage_from(meta))

    async def close(self) -> None:
        if self.session is not None:
            await self.session.close()


def create(model: str, config, **kw) -> GeminiLiveBackend:
    return GeminiLiveBackend(
        model or "gemini-4-live",
        api_key=config.api_key("gemini"),
        base_url=config.base_url("gemini") or DEFAULT_BASE_URL,
        **kw,
    )
