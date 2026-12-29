"""Small shared HTTP helpers for adapters (httpx only, no vendor SDKs)."""

from __future__ import annotations

import asyncio
import json
from contextlib import asynccontextmanager, contextmanager
from contextvars import ContextVar
from typing import Any, AsyncIterator, Iterator

import httpx

from ..config import _is_loopback
from ..redact import redact_provider_text
from .base import ProviderError, StreamTiming, retry_info

DEFAULT_TIMEOUT = httpx.Timeout(connect=10.0, read=60.0, write=30.0, pool=10.0)
# What a server of the person's own (http://) gets until its first byte: it
# may have a model to load first. After that the read timeout counts again.
LOADING_TIMEOUT_S = 300.0
# A connection nobody used for longer is not trusted: something on the way may
# have dropped it without a word. Under it, the next call saves the handshake.
KEEP_S = 30.0
USER_AGENT = "skynet/0.1"

# base URL -> (event loop, pooled client). An httpx.AsyncClient belongs to
# the loop that first used it (its pool holds loop-owned sockets and locks),
# so a client from a finished loop must never be handed to the next one: the
# CLI runs several asyncio.run() blocks in one process.
_clients: dict[str, tuple[asyncio.AbstractEventLoop, httpx.AsyncClient]] = {}


def _origin(url: str) -> str:
    """Keep local and remote pools separate without caching paths or query strings."""
    target = httpx.URL(url)
    return f"{target.scheme}://{target.netloc.decode('ascii')}"


def client(base_url: str = "") -> httpx.AsyncClient:
    """One pooled client per base URL and event loop so TLS sessions are reused."""
    loop = asyncio.get_running_loop()
    entry = _clients.get(base_url)
    if entry is None or entry[0] is not loop or entry[1].is_closed:
        # Match doctor: a local model should not require NO_PROXY to be reachable.
        c = httpx.AsyncClient(
            timeout=DEFAULT_TIMEOUT,
            limits=httpx.Limits(max_connections=100, max_keepalive_connections=20, keepalive_expiry=KEEP_S),
            headers={"user-agent": USER_AGENT},
            trust_env=not _is_loopback(httpx.URL(base_url).host),
        )
        _clients[base_url] = (loop, c)
    else:
        c = entry[1]
    return c


async def aclose_all() -> None:
    """Close this loop's pooled clients. Clients from another loop cannot be
    closed safely from here; they are dropped and reclaimed by the GC."""
    loop = asyncio.get_running_loop()
    for key in [k for k, (owner, _) in _clients.items() if owner is loop]:
        await _clients.pop(key)[1].aclose()


def _field_error(item: object) -> str:
    if not isinstance(item, dict):
        return "invalid request"
    loc = item.get("loc")
    parts = [str(p) for p in loc if type(p) in (str, int)] if isinstance(loc, list) else []
    msg = item.get("msg")
    return ": ".join(t for t in (".".join(parts), msg if isinstance(msg, str) else "") if t) or "invalid request"


def _safe_error_text(body: bytes, limit: int = 400) -> str:
    """Error message only, with credentials scrubbed. Drops account ids and
    other echoed fields; keeps the error code when the body has one."""
    text = body.decode("utf-8", "replace")
    try:
        data = json.loads(text)
        err = data.get("error", data) if isinstance(data, dict) else data
        if isinstance(err, list) and err and isinstance(err[0], dict):
            err = err[0].get("error", err[0])
        said = err.get("message") if isinstance(err, dict) else None
        # Under `message` too: some servers put the whole object there.
        holder = said if isinstance(said, dict) else err if isinstance(err, dict) and not said else {}
        detail = holder.get("detail")
        if isinstance(detail, str) and detail:
            text = detail  # Mistral's 401, and any FastAPI server
        elif isinstance(detail, list) and detail:
            # Its 422: which field, and why; never `input`, which is the request's own.
            text = "; ".join(_field_error(d) for d in detail)
        elif isinstance(err, dict):
            text = str(err.get("message") or err.get("type") or err.get("status") or err)
            code = err.get("code") or err.get("status")
            if isinstance(code, (str, int)) and str(code) not in text:
                # After the message, not before: "invalid_api_key: Incorrect..."
                # reads to redact() as "api_key: <value>" and loses a word.
                text = f"{text} ({code})"
        else:
            text = str(err)
    except (ValueError, AttributeError):
        pass
    # Scrub before cutting, so a key is never left half-visible at the limit.
    return redact_provider_text(text)[:limit]


def http_error(resp: httpx.Response, body: bytes, limit: int = 400) -> ProviderError:
    """What a reply with an error status says: `HTTP <status> from <host>:
    <scrubbed reason>`, with what the brain needs to decide on another try.
    A redirect (a mistyped address, a sign-in page) is one too: it is never
    followed, and where it points is not told, since such a link may hold a
    secret."""
    if 300 <= resp.status_code < 400:
        return ProviderError(
            f"HTTP {resp.status_code} from {resp.request.url.host}: a redirect, which is not followed; "
            "check the server's address in the settings",
            status=resp.status_code,
        )
    reason = _safe_error_text(body, limit)
    try:
        # Its other form, a date, is not read.
        wait = float(resp.headers.get("retry-after", ""))
    except ValueError:
        wait = -1.0
    try:
        data = json.loads(body)
        data = data[0] if isinstance(data, list) and data else data
        wait = max(wait, retry_info(data.get("error")) or -1.0)  # Gemini says it in the body
    except (ValueError, AttributeError):
        pass
    return ProviderError(
        f"HTTP {resp.status_code} from {resp.request.url.host}" + (f": {reason}" if reason else ""),
        status=resp.status_code,
        retry_after=wait if 0 <= wait < 1e9 else None,
    )


_loaded: ContextVar[bool] = ContextVar("skynet_loaded", default=False)


@contextmanager
def no_loading() -> Iterator[None]:
    """In here a server at an http:// address gets no longer than any other: no
    LOADING_TIMEOUT_S."""
    token = _loaded.set(True)
    try:
        yield
    finally:
        _loaded.reset(token)


def _not_begun(url: httpx.URL, exc: httpx.ReadTimeout) -> Exception:
    """The error of a reply that did not begin in time. A server that had
    LOADING_TIMEOUT_S is not worth another try, which would wait as long again."""
    if url.scheme != "http" or _loaded.get():
        return exc
    return ProviderError(f"{url.host} did not begin to answer in time; it may be stuck loading the model")


@asynccontextmanager
async def post_stream(
    c: httpx.AsyncClient, url: str, *, headers: dict[str, str], payload: dict[str, Any]
) -> AsyncIterator[httpx.Response]:
    """POST `payload`; the reply is for `reply_lines` to read."""
    t = DEFAULT_TIMEOUT
    if httpx.URL(url).scheme == "http" and not _loaded.get():
        t = httpx.Timeout(connect=t.connect, read=LOADING_TIMEOUT_S, write=t.write, pool=t.pool)
    request = c.build_request("POST", url, headers=headers, json=payload, timeout=t)
    try:
        resp = await c.send(request, stream=True)
    except httpx.ReadTimeout as exc:
        raise _not_begun(request.url, exc) from None
    try:
        yield resp
    finally:
        await resp.aclose()


async def reply_lines(resp: httpx.Response) -> AsyncIterator[str]:
    """The reply's lines. Once it has begun, it may not be silent for longer
    than any other (`post_stream` gave it the time to begin)."""
    lines = resp.aiter_lines()
    wait = None
    while True:
        try:
            async with asyncio.timeout(wait):
                line = await anext(lines, None)
        except TimeoutError as exc:
            raise httpx.ReadTimeout("the reply went silent", request=resp.request) from exc
        except httpx.ReadTimeout as exc:
            if wait is None:
                raise _not_begun(resp.request.url, exc) from None
            raise
        if line is None:
            return
        wait = DEFAULT_TIMEOUT.read
        yield line


async def finish(rest: AsyncIterator[Any]) -> None:
    """Read what follows the last event, which is only the reply's end: a
    connection is kept for the next call once its reply was read to the end.
    A server that does not end it at once loses the connection, as before."""
    try:
        async with asyncio.timeout(0.1):
            async for _ in rest:
                pass
    except (TimeoutError, httpx.HTTPError):
        pass


def not_a_stream(resp: httpx.Response) -> ProviderError | None:
    """What to say of a reply without one stream event: None for an event
    stream, which may be empty; else what it was instead (a sign-in page)."""
    kind = resp.headers.get("content-type", "").split(";")[0].strip()
    if kind.lower() == "text/event-stream":
        return None
    return ProviderError(f"{resp.request.url.host} sent no stream events (reply type {kind or 'no content type'})")


async def _sse_data(resp: httpx.Response, timing: StreamTiming | None = None) -> AsyncIterator[str | None]:
    """Mark event boundaries with None, including a missing final blank line."""
    empty = True
    lines = reply_lines(resp)
    async for line in lines:
        if not line:
            yield None
        elif line.startswith("data:"):
            empty = False
            data = line[5:].strip()
            if data == "[DONE]":
                if timing:
                    timing.finished = True
                await finish(lines)
                break
            if data:
                yield data
    if empty and (wrong := not_a_stream(resp)):
        raise wrong
    yield None


async def sse_json(
    url: str,
    *,
    headers: dict[str, str],
    payload: dict[str, Any],
    timing: StreamTiming | None = None,
    base_url: str = "",
) -> AsyncIterator[dict[str, Any]]:
    """POST `payload` and yield each SSE `data:` JSON object as it arrives."""
    c = client(base_url or _origin(url))
    async with post_stream(c, url, headers=headers, payload=payload) as resp:
        if timing:
            timing.mark_headers()
        if not resp.is_success:
            raise http_error(resp, await resp.aread())
        pending: list[str] = []
        async for data in _sse_data(resp, timing):
            if data is None:
                if not pending:
                    continue
                raw = "\n".join(pending)
                pending.clear()
            elif pending:
                pending.append(data)
                continue
            else:
                # Some compatible servers omit separators between complete objects.
                raw = data
            try:
                event = json.loads(raw)
            except json.JSONDecodeError as exc:
                # Only an incomplete first line can continue after a newline.
                if data is not None and exc.pos == len(raw):
                    pending.append(data)
                continue
            if isinstance(event, dict):
                yield event


async def post_json(
    url: str, *, headers: dict[str, str], payload: dict[str, Any], base_url: str = "", timeout: float | None = None
) -> dict[str, Any]:
    c = client(base_url or _origin(url))
    resp = await c.post(url, headers=headers, json=payload, timeout=timeout or DEFAULT_TIMEOUT)
    if not resp.is_success:
        raise http_error(resp, resp.content)
    return resp.json()
