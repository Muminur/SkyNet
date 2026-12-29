"""Provider contract shared by every model adapter.

A provider streams plain text. The brain parses complete command lines out of
that text while the model is still writing, so adapters must yield text
deltas as soon as they arrive and never buffer the whole reply.

Adapter conventions (all providers, including the OpenAI ones):

- Module exposes `create(model: str, config) -> Provider`. `config` is an
  `skynet.config.Config`; use `config.api_key(vendor)` and
  `config.base_url(vendor)` instead of reading env vars directly.
- Set `self.timing` (a `StreamTiming`) at the start of every `stream()` call so
  the brain can split transport time from inference time. Optional: the brain
  falls back to first-token time if it is missing.
- Use httpx directly. No vendor SDKs.
- Never log or raise with the API key in the message.
- Say how the reply ended: `timing.finish(reason)` with the service's own
  finish reason, and `timing.mark_end()` where the stream ends. The brain then
  never runs the half-written last line of a reply that was cut off. A service
  that always sends an end marker raises `ProviderError(ended=True)` without it.
- An adapter that can see the same text twice (a retried turn, a reconnect
  that resends, a tool call delivered again) yields `Delta`s: text with its
  position in the reply and the attempt it belongs to. The brain then runs
  each line once (`brain/stream_guard.py`). Plain `str` deltas are taken as
  they come.
"""

from __future__ import annotations

import time
from dataclasses import dataclass, field
from typing import AsyncIterator, Protocol, Sequence, runtime_checkable

from ..types import Frame, Message, ToolSpec

__all__ = [
    "Frame",
    "Message",
    "ToolSpec",
    "Provider",
    "StreamTiming",
    "ProviderError",
    "Delta",
]


class Delta(str):
    """A text delta that says where it belongs: `offset` is its position in
    the reply's text for this `attempt`. A provider that starts the reply over
    (a retried turn, a reconnect that resends) counts `attempt` up and starts
    again at offset 0. The text is the str itself."""

    offset: int
    attempt: int

    def __new__(cls, text: str, offset: int, attempt: int = 0) -> Delta:
        d = super().__new__(cls, text)
        d.offset = offset
        d.attempt = attempt
        return d


class ProviderError(RuntimeError):
    """Raised for HTTP or protocol errors. The message is scrubbed of
    configured keys and token shapes (`skynet.redact`) as a backstop;
    adapters should still never put a key in it."""

    def __init__(
        self, *args: object, status: int | None = None, retry_after: float | None = None, ended: bool = False
    ) -> None:
        from ..redact import redact

        super().__init__(*(redact(a) if isinstance(a, str) else a for a in args))
        # The HTTP status, or the one an error event of the stream stands for.
        self.status = status
        # How long the server asks to wait (`Retry-After`), in seconds.
        self.retry_after = retry_after
        # The stream just ended, with no word that the reply was over.
        self.ended = ended


# The HTTP statuses of a failure that passes: the same request can work a moment later.
RETRY_STATUSES = frozenset({408, 429, 500, 502, 503, 504, 529})
_NAMED_STATUSES = {
    "rate_limit_error": 429,
    "rate_limit_exceeded": 429,
    "rate_limited": 429,  # Mistral
    "backend_out_of_capacity": 429,  # Mistral
    "resource_exhausted": 429,
    "api_error": 500,
    "server_error": 500,
    "internal_error": 500,
    "internal_server_error": 500,
    "internal": 500,
    "unavailable": 503,
    "service_unavailable": 503,
    "unreachable_backend": 503,  # Mistral
    "timeout_error": 504,
    "deadline_exceeded": 504,
    "overloaded_error": 529,
    "overloaded": 529,
}


def status_of(err: object) -> int | None:
    """The HTTP status an error object inside a stream stands for: its own
    number, else what its name means."""
    if not isinstance(err, dict):
        return None
    for code in (err.get("code"), err.get("raw_status_code")):  # the second is Mistral's
        if isinstance(code, str) and code.isascii() and code.isdigit():
            code = int(code)
        if isinstance(code, int) and 400 <= code < 600:
            return code
    names = (str(err.get(k) or "").lower() for k in ("code", "status", "type"))
    return next((_NAMED_STATUSES[n] for n in names if n in _NAMED_STATUSES), None)


def retry_info(err: object) -> float | None:
    """The seconds a Google error object asks to wait: the `retryDelay`
    ("34.07s") of the google.rpc.RetryInfo among its `details`."""
    details = err.get("details") if isinstance(err, dict) else None
    for d in details if isinstance(details, list) else ():
        if isinstance(d, dict) and str(d.get("@type")).endswith("google.rpc.RetryInfo"):
            try:
                wait = float(str(d.get("retryDelay")).removesuffix("s"))
            except ValueError:
                return None
            return wait if 0 <= wait < 1e9 else None
    return None


def transient_error(exc: BaseException) -> bool:
    """Whether the same model call can work a moment later: a rate limit, a
    server error, no connection, or a reply that broke off."""
    return connection_lost(exc) or (isinstance(exc, ProviderError) and exc.status in RETRY_STATUSES)


def connection_lost(exc: BaseException) -> bool:
    """No connection, no answer in time, or a reply that broke off."""
    if isinstance(exc, ProviderError):
        return exc.ended
    import httpx

    if isinstance(exc, (httpx.UnsupportedProtocol, httpx.LocalProtocolError)):
        return False  # nothing could be sent
    return isinstance(exc, (httpx.TransportError, ConnectionError, TimeoutError))


def unreadable_reply(exc: BaseException) -> bool:
    """The model server ended the stream because it could not parse the
    model's own reply (public #1060): Ollama runs its Qwen tool-call parser
    over every reply, even with no tools sent, and a line that looks like
    `<tool_call>` XML ends the stream with an error event such as "XML syntax
    error on line 3: unexpected EOF" ("qwen tool call parsing failed" in its
    log). The request itself was fine, so planning the turn once more can
    work. Any other provider error is not this."""
    if not isinstance(exc, ProviderError):
        return False
    text = str(exc).lower()
    return "xml syntax error" in text or "tool call parsing failed" in text


# Why a reply ended before the model was done with it, by the finish reason of
# any service: at the token limit, by its content filter, or it gave up.
CUT_REASONS = {
    **dict.fromkeys(
        ("length", "max_tokens", "max_output_tokens", "model_length", "model_context_window_exceeded"), "length"
    ),
    **dict.fromkeys(
        (
            "content_filter",
            "refusal",
            "safety",
            "recitation",
            "blocklist",
            "prohibited_content",
            "spii",
            "language",
        ),
        "blocked",
    ),
    **dict.fromkeys(("error", "insufficient_system_resource", "other"), "closed"),
}


@dataclass
class StreamTiming:
    """Wall-clock marks (time.monotonic seconds) for one streamed request."""

    request_start: float = field(default_factory=time.monotonic)
    headers_at: float | None = None  # response headers received (transport done)
    first_token_at: float | None = None  # first non-empty text delta
    done_at: float | None = None
    input_tokens: int | None = None
    output_tokens: int | None = None
    # How the reply ended: `cut` is None for a whole one, else "length",
    # "blocked" or "closed" (no end marker); its last line may be half written.
    finished: bool = False
    cut: str | None = None

    def finish(self, reason: object) -> None:
        """The service said why the reply is over."""
        self.finished = True
        self.cut = CUT_REASONS.get(str(reason).lower())

    def mark_end(self) -> None:
        """The stream ended: without an end marker the reply was cut off."""
        if not self.finished:
            self.cut = "closed"

    def mark_headers(self) -> None:
        if self.headers_at is None:
            self.headers_at = time.monotonic()

    def mark_token(self) -> None:
        if self.first_token_at is None:
            self.first_token_at = time.monotonic()

    def mark_done(self) -> None:
        self.done_at = time.monotonic()


@runtime_checkable
class Provider(Protocol):
    name: str  # "openai:gpt-6.1-terra"
    supports_images: bool
    supports_audio_in: bool
    # Optional: `max_images`, the most images one request may carry. The
    # planner reads it and says in its text what it left out.

    def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncIterator[str]:
        """Yield text deltas. Implemented as `async def ... yield`."""
        ...
