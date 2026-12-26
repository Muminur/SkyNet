"""OpenAI Realtime backend for the always-on session (gpt-realtime-2.1).

One persistent WebSocket with server VAD (barge-in cancels the reply), audio
in at 24 kHz, screen frames as still `input_image` conversation items, and
function calling. Realtime has no video input, so every frame is a separate
image item that stays in the context: we send changed regions when they are
small and delete old image items so the 128K context does not fill up.
"""

from __future__ import annotations

import asyncio
import base64
import json
import ssl
import time
from dataclasses import dataclass
from typing import Any, AsyncIterator, Sequence
from urllib.parse import urlencode

import certifi
from websockets.asyncio.client import connect
from websockets.exceptions import ConnectionClosed

from ..config import ws_proxy
from ..providers.base import ProviderError
from ..types import Frame, ToolSpec
from .base import LiveEvent, Usage


def usage_from(u: dict[str, Any]) -> Usage:
    i = u.get("input_token_details") or {}
    o = u.get("output_token_details") or {}
    out = Usage(
        in_text=int(i.get("text_tokens") or 0),
        in_audio=int(i.get("audio_tokens") or 0),
        in_image=int(i.get("image_tokens") or 0),
        out_text=int(o.get("text_tokens") or 0),
        out_audio=int(o.get("audio_tokens") or 0),
    )
    if not i and u.get("input_tokens"):
        out.in_text = int(u["input_tokens"])
    if not o and u.get("output_tokens"):
        out.out_text = int(u["output_tokens"])
    return out


TAG = "skynet"  # the metadata key of a response SkyNet asked for: the server gives it back
ASK_WAIT_S = 10.0  # an asked-for response that has not started after this never will
# The server answers speech by itself (server VAD). It has not, this long after
# the speech ended: SkyNet may ask again.
VAD_WAIT_S = 3.0
# A request that failed is made again this often, after 1, 2 and 4 seconds.
MAX_RETRIES = 3


@dataclass
class _Reply:
    id: str
    batch: int
    old: bool


@dataclass
class _Ask:
    """A request for a response, with what it is for."""

    tag: str
    stops: int
    t: float
    wants: dict[str, float]


class Turns:
    """The responses of a Realtime session (`Turns` in live_backends.rs).

    Only one may run at a time: a `response.create` that comes while one runs is
    an error, and nothing asks again. So the answers to calls go out at once,
    and one request for the next response waits until the running one is done
    and all its calls are answered. The server's own id of each response also
    tells what a user stop is about."""

    def __init__(self, tagless: bool = False) -> None:
        self.tagless = tagless  # this server may leave the metadata out (Qwen)
        self.stops = 0
        self.silent = False  # the user has not spoken since the newest stop
        self.replies: list[_Reply] = []  # the newest ones, oldest first
        self.batch = 0
        self.loose: int | None = None  # the batch of calls that name no response
        self.active: str | None = None  # the response that runs ("": its id was not told)
        self.speaking = False
        self.spoke_t: float | None = None  # when the speech the server is to answer ended
        self.calls: dict[str, str] = {}  # unanswered calls, and the response each is of
        # What the model has not reacted to yet (a response whose calls were
        # answered, a text), and since when.
        self.wants: dict[str, float] = {}
        self.ask: _Ask | None = None  # the request not yet begun
        self.asks = 0
        self.doing: dict[str, float] = {}  # what the running response is to answer
        self.tries = 0  # requests that failed in a row, and when the next may go out
        self.hold_t = 0.0

    def created(self, resp: dict[str, Any], now: float) -> str | None:
        """A response starts. Returns its id when it belongs to something from
        before a stop, so it is to be cancelled."""
        rid = str(resp.get("id") or "")
        meta = resp.get("metadata")
        tag = meta.get(TAG) if isinstance(meta, dict) else None
        stops = None
        if isinstance(tag, str) and tag.split("-")[0].isdigit():
            stops = int(tag.split("-")[0])
        elif self.tagless and self.ask and "metadata" not in resp and now - self.ask.t < ASK_WAIT_S:
            stops = self.ask.stops
        old = self.silent if stops is None else stops != self.stops
        self.doing = {}
        if stops is not None:
            if self.ask and not old:
                self.doing = self.ask.wants
            self.ask = None
        else:
            if not old and (self.speaking or self.spoke_t is not None):
                # The answer to that speech has seen what was sent before it ended.
                seen = now if self.spoke_t is None else self.spoke_t
                open_ = set(self.calls.values())
                self.wants = {k: t for k, t in self.wants.items() if t > seen or k in open_}
                if self.ask:
                    self.ask.wants = {k: t for k, t in self.ask.wants.items() if t > seen}
            self.speaking, self.spoke_t = False, None
        self.batch += 1
        self.loose = None
        self.active = rid
        self.replies = [*self.replies[-15:], _Reply(rid, self.batch, old)]
        return rid if old else None

    def call(self, rid: str, call_id: str) -> tuple[int, str]:
        """A finished call of response `rid` ("": not told): its batch and `asked`."""
        rid = rid or self.active or ""
        for r in reversed(self.replies):
            if r.id == rid:
                if not r.old:
                    self.calls[call_id] = rid
                    if rid == self.active:
                        self.doing = {}  # its answer asks for the next one
                return r.batch, "old" if r.old else "new"
        self.speaking, self.spoke_t = False, None  # the server answers
        if self.loose is None:
            self.batch += 1
            self.loose = self.batch
        self.calls[call_id] = f"?{self.loose}"
        return self.loose, ""

    def done(self, rid: str, failed: bool = False, now: float = 0.0) -> None:
        if self.active is not None and (self.active == rid or not self.active or not rid):
            self.active = None
            doing, self.doing = self.doing, {}
            if failed and doing:
                self._again(doing, now)
            elif not failed:
                self.tries = 0
        self.loose = None

    def _again(self, wants: dict[str, float], now: float | None) -> None:
        """The request for these failed: they are asked for once more, after a
        while (`now` None: at once), unless that failed too often."""
        self.tries += 1
        if self.tries > MAX_RETRIES:
            self.tries = 0
            return
        self.hold_t = 0.0 if now is None else now + 2.0 ** (self.tries - 1)
        self.wants = {**wants, **self.wants}

    def speech(self, active: bool, now: float) -> None:
        if active:
            self.silent = False
        self.speaking, self.spoke_t = active, None if active else now

    def answered(self, call_id: str, go_on: bool, now: float) -> None:
        """The answer to a call went out; `go_on`: the model is to react to it."""
        rid = self.calls.pop(call_id, None)
        if rid is not None and go_on:  # None: a stop came since
            self.wants[rid] = now

    def text(self, now: float) -> None:
        self.wants["text"] = now

    def stop(self, n: int) -> str | None:
        """The user pressed stop: everything so far is old, and nobody asks
        the model to go on with it. Returns the running response, to cancel."""
        self.stops, self.silent, self.loose = n, True, None
        self.calls.clear()
        self.wants.clear()
        self.doing, self.tries, self.hold_t = {}, 0, 0.0
        for r in self.replies:
            r.old = True
        return self.active

    def error(self, err: dict[str, Any], now: float) -> bool:
        """Whether this server error is about the bookkeeping here only."""
        code, words = str(err.get("code") or ""), str(err.get("message") or "")
        if code == "response_cancel_not_active" or "no active response" in words:
            return True  # it ended just before its cancel came
        if code == "conversation_already_has_active_response" or "already has an active response" in words:
            # The server had just started one by itself: ask after that one.
            if self.ask and self.ask.stops == self.stops:
                self.wants = {**self.ask.wants, **self.wants}
            self.ask = None
            self.active = self.active or ""
            return True
        if self.ask and err.get("event_id") == self.ask.tag:
            ask, self.ask = self.ask, None
            if ask.stops == self.stops:
                self._again(ask.wants, now)
        return False

    def due(self, now: float) -> str | None:
        """The tag of a request for a response, when one is due."""
        if (
            self.active is not None
            or (self.ask and now - self.ask.t < ASK_WAIT_S)
            or now < self.hold_t
            or self.speaking
            or (self.spoke_t is not None and now - self.spoke_t < VAD_WAIT_S)
        ):
            return None
        if self.ask:  # it never began
            ask, self.ask = self.ask, None
            if ask.stops == self.stops:
                self._again(ask.wants, None)
        open_ = set(self.calls.values())
        ready = {k: t for k, t in self.wants.items() if k not in open_}
        if not ready:
            return None
        self.wants = {k: t for k, t in self.wants.items() if k in open_}
        self.spoke_t = None
        self.asks += 1
        tag = f"{self.stops}-{self.asks}"
        self.ask = _Ask(tag, self.stops, now, ready)
        return tag


class OpenAIRealtimeBackend:
    max_fps = 0.5  # every image is a separate item billed on each reply
    audio_rate = 24_000
    prefers_crops = True
    keep_images = 2
    vendor = "openai"
    takes_text = True
    response_ids = True
    function_call_event = "response.output_item.done"

    def __init__(
        self,
        model: str = "gpt-realtime-2.1",
        *,
        api_key: str | None,
        base_url: str = "https://api.openai.com/v1",
        silence_ms: int = 300,
        speak: bool = False,
        transcribe: str | None = "gpt-4o-mini-transcribe",
    ):
        if not api_key:
            raise ProviderError(f"no {self.vendor} API key")
        self.model = model
        self.name = f"{self.vendor}-realtime:{model}"
        self._key = api_key
        self.base_url = base_url.rstrip("/")
        self.silence_ms = silence_ms
        self.speak = speak
        self.transcribe = transcribe
        self._ws = None
        self._cm = None
        self._lock = asyncio.Lock()
        self._images: list[str] = []
        self._crops_since_full = 0
        self._seq = 0
        self.frames_sent = 0
        self.reconnects = 0
        self._last_audio = 0
        self.turns = Turns(tagless=self.vendor == "qwen")
        self._cancels: set[asyncio.Task] = set()

    def url(self) -> str:
        return self.base_url.replace("https://", "wss://", 1) + "/realtime?" + urlencode({"model": self.model})

    def session_update(self, system: str, tools: Sequence[ToolSpec]) -> dict:
        audio_in: dict[str, Any] = {
            "format": {"type": "audio/pcm", "rate": 24000},
            "turn_detection": {
                "type": "server_vad",
                "silence_duration_ms": self.silence_ms,
                "create_response": True,
                "interrupt_response": True,
            },
        }
        if self.transcribe:
            audio_in["transcription"] = {"model": self.transcribe}
        session: dict[str, Any] = {
            "type": "realtime",
            "instructions": system,
            "output_modalities": ["audio"] if self.speak else ["text"],
            "audio": {"input": audio_in},
            "tools": [
                {"type": "function", "name": t.name, "description": t.description, "parameters": t.parameters}
                for t in tools
            ],
            "tool_choice": "auto",
        }
        return {"type": "session.update", "session": session}

    async def connect(self, system: str, tools: Sequence[ToolSpec]) -> None:
        url = self.url()
        self._cm = connect(
            url,
            ssl=ssl.create_default_context(cafile=certifi.where()),
            additional_headers={"Authorization": f"Bearer {self._key}"},
            max_size=16 << 20,
            proxy=ws_proxy(url),
        )
        self._ws = await self._cm.__aenter__()
        self.turns = Turns(tagless=self.vendor == "qwen")
        await self._send(self.session_update(system, tools))
        self._images.clear()
        self._crops_since_full = 0
        self.prefers_crops = False  # no full screen in the new conversation yet

    async def _send(self, payload: dict) -> None:
        if self._ws is None:
            raise ProviderError("Realtime WebSocket is not connected")
        async with self._lock:
            await self._ws.send(json.dumps(payload))

    async def send_audio(self, pcm: bytes, rate: int) -> None:
        from .base import resample_pcm16

        await self._send(
            {"type": "input_audio_buffer.append", "audio": base64.b64encode(resample_pcm16(pcm, rate, 24000)).decode()}
        )

    def image_content(self, frame: Frame) -> dict:
        return {"type": "input_image", "image_url": f"data:{frame.mime};base64,{frame.b64()}"}

    async def send_frame(self, frame: Frame, note: str = "") -> bool:
        crop = "crop" in frame.meta
        if crop and (not self._images or not self.prefers_crops):
            return False
        self._seq += 1
        item_id = f"img_{self._seq:06d}"
        content = [self.image_content(frame)]
        if note:
            content.insert(0, {"type": "input_text", "text": note})
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"id": item_id, "type": "message", "role": "user", "content": content},
            }
        )
        # Crops are relative to the previous update. Keep the whole chain
        # from its full screen, then replace it with a fresh full screen.
        rebase = self._crops_since_full > 0 and not crop
        while self._images and (rebase or len(self._images) >= self.keep_images):
            index = -1 if rebase else 0  # retire dependent crops before their base
            await self._send({"type": "conversation.item.delete", "item_id": self._images[index]})
            self._images.pop(index)
        self._images.append(item_id)
        self._crops_since_full = self._crops_since_full + 1 if crop else 0
        self.prefers_crops = self._crops_since_full + 1 < self.keep_images
        self.frames_sent += 1
        return True

    async def _ask(self) -> None:
        """Ask for the next response, when it is due."""
        tag = self.turns.due(time.monotonic())
        if tag is None:
            return
        create: dict[str, Any] = {"type": "response.create"}
        if self.vendor == "openai":
            create.update(event_id=tag, response={"metadata": {TAG: tag}})
        await self._send(create)

    async def _cancel(self, rid: str) -> None:
        """End response `rid` ("": the one that runs). Qwen documents no id."""
        cancel = {"type": "response.cancel"}
        if rid and self.vendor == "openai":
            cancel["response_id"] = rid
        try:
            await self._send(cancel)
        except (ConnectionClosed, ProviderError):
            pass  # `events` tells that it is closed

    def mark_stop(self, n: int) -> None:
        rid = self.turns.stop(n)
        if rid is not None:
            task = asyncio.get_running_loop().create_task(self._cancel(rid))
            self._cancels.add(task)
            task.add_done_callback(self._cancels.discard)

    async def send_text(self, text: str) -> None:
        stops = self.turns.stops
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
            }
        )
        if self.turns.stops == stops:
            self.turns.text(time.monotonic())
        await self._ask()

    async def send_tool_result(self, call_id: str, name: str, result: dict, reply: bool = True) -> None:
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"type": "function_call_output", "call_id": call_id, "output": json.dumps(result)},
            }
        )
        # If not `reply`, the next speech starts one (server VAD).
        self.turns.answered(call_id, reply, time.monotonic())
        await self._ask()

    async def events(self) -> AsyncIterator[LiveEvent]:
        while True:
            try:
                await self._ask()
                # Looks again now and then: the limits in Turns are in time.
                async with asyncio.timeout(0.5):
                    ev = json.loads(await self._ws.recv())
            except TimeoutError:
                continue
            except ConnectionClosed as exc:
                yield LiveEvent("error", text=f"closed ({exc.code})")
                yield LiveEvent("closed")
                return
            kind = ev.get("type", "")
            now = time.monotonic()
            if kind == "response.created":
                old = self.turns.created(ev.get("response") or {}, now)
                if old is not None:
                    await self._cancel(old)
                continue
            if kind in ("response.output_text.delta", "response.output_audio_transcript.delta"):
                yield LiveEvent("transcript_out", text=ev.get("delta", ""))
            elif kind == "response.output_audio.delta":
                yield LiveEvent("audio_out", audio=base64.b64decode(ev.get("delta", "")))
            elif kind == "conversation.item.input_audio_transcription.delta":
                yield LiveEvent("transcript_in", text=ev.get("delta", ""))
            elif kind == "conversation.item.input_audio_transcription.completed":
                yield LiveEvent("transcript_in", text=ev.get("transcript", ""), final=True)
            elif kind == "input_audio_buffer.speech_started":
                self.turns.speech(True, now)
                yield LiveEvent("activity", active=True)
            elif kind == "input_audio_buffer.speech_stopped":
                self.turns.speech(False, now)
                yield LiveEvent("activity", active=False)
            elif kind == self.function_call_event:
                rid = str(ev.get("response_id") or "")
                if kind == "response.output_item.done":
                    # The argument stream can end even when the call is interrupted.
                    ev = ev.get("item") or {}
                    if ev.get("type") != "function_call" or ev.get("status") != "completed":
                        continue
                try:
                    args = json.loads(ev.get("arguments") or "{}")
                except ValueError:
                    args = {"_raw": ev.get("arguments")}
                cid = ev.get("call_id", "")
                batch, asked = self.turns.call(rid, cid)
                yield LiveEvent("tool_call", call_id=cid, name=ev.get("name", ""), args=args, batch=batch, asked=asked)
            elif kind == "response.done":
                resp = ev.get("response") or {}
                self.turns.done(str(resp.get("id") or ""), resp.get("status") == "failed", now)
                if resp.get("status") == "cancelled":
                    yield LiveEvent("interrupted")
                if resp.get("usage"):
                    yield LiveEvent("usage", usage=usage_from(resp["usage"]))
                yield LiveEvent("turn_complete")
            elif kind == "error":
                err = ev.get("error") or {}
                if self.turns.error(err, now):
                    continue
                yield LiveEvent("error", text=str(err.get("code") or err.get("message") or "error"))

    async def close(self) -> None:
        cm, self._cm, self._ws = self._cm, None, None
        if cm is not None:
            try:
                await cm.__aexit__(None, None, None)
            except Exception:
                pass


def create(model: str, config, **kw) -> OpenAIRealtimeBackend:
    return OpenAIRealtimeBackend(
        model or "gpt-realtime-2.1",
        api_key=config.api_key("openai"),
        base_url=config.base_url("openai") or "https://api.openai.com/v1",
        **kw,
    )
