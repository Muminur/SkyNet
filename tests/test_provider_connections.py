"""Model connections: kept between calls, patient while a server of the
person's own loads its model, and plain about a reply that is no stream.
Local stand-in servers only; every key here is made up."""

import asyncio
import json
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import httpx
import pytest

from skynet.config import Config, ConfigError, load_config
from skynet.decide import Question, structured
from skynet.decide.jev import JevDecider
from skynet.decide.nemotron import NemotronDecider
from skynet.decide.openai_decisions import OpenAIDecisions
from skynet.providers import _http, chatgpt
from skynet.providers._http import aclose_all, sse_json
from skynet.providers.anthropic import AnthropicProvider
from skynet.providers.base import Message, ProviderError, transient_error
from skynet.providers.gemini import GeminiProvider
from skynet.providers.gemini_computer_use import GeminiComputerUseProvider
from skynet.providers.openai_compatible import OpenAICompatibleProvider
from skynet.providers.openai_responses import OpenAIResponses
from skynet.providers.vercel import VercelProvider
from skynet.redact import MARK, error_text, redact
from skynet.server import session
from skynet.types import Frame

from test_brain import make as make_brain
from test_chatgpt_provider import MemoryTransport, fake_codex

MSGS = [Message("user", "hi")]


@contextmanager
def server(reply):
    """`reply(handler)` answers each POST; yields the address and the client
    address of each request, one per connection."""
    peers = []

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_POST(self):
            self.rfile.read(int(self.headers.get("content-length", 0)))
            peers.append(self.client_address)
            reply(self)

        def log_message(self, *args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as s:
        s.daemon_threads = True
        s.block_on_close = False
        threading.Thread(target=s.serve_forever, daemon=True).start()
        try:
            yield f"http://127.0.0.1:{s.server_port}", peers
        finally:
            s.shutdown()


def send(handler, body: bytes, kind="text/event-stream", status=200, **headers):
    handler.send_response(status)
    handler.send_header("content-type", kind)
    handler.send_header("content-length", str(len(body)))
    for k, v in headers.items():
        handler.send_header(k, v)
    handler.end_headers()
    handler.wfile.write(body)


def sse(*events) -> bytes:
    return b"".join(b"data: " + (e if isinstance(e, bytes) else json.dumps(e).encode()) + b"\n\n" for e in events)


async def text_of(provider) -> str:
    return "".join([c async for c in provider.stream(MSGS)])


def run(work):
    async def go():
        try:
            return await work()
        finally:
            await aclose_all()

    return asyncio.run(go())


def test_the_decider_keeps_its_connection():
    answer = json.dumps({"answers": {"done": {"type": "noul", "noul": 0.9}}}).encode()
    with server(lambda h: send(h, answer, "application/json")) as (url, peers):

        async def ask():
            jev = JevDecider(api_key="fake", base_url=url)
            for _ in range(3):
                await jev.decide([Question("done", "predicate", "Open?")], text="hi")

        run(ask)
        assert len(peers) == 3 and len(set(peers)) == 1


DONE = sse({"choices": [{"delta": {"content": "ok"}}]}, b"[DONE]")
COMPLETED = sse({"type": "response.output_text.delta", "delta": "ok"}, {"type": "response.completed", "response": {}})
STOPPED = sse({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "ok"}}, {"type": "message_stop"})


@pytest.mark.parametrize(
    "make, events",
    [
        (lambda url: OpenAIResponses("m", api_key="fake", base_url=url), COMPLETED),
        (lambda url: OpenAICompatibleProvider("m", "fake", url), DONE),
        (lambda url: AnthropicProvider("m", "fake", url), STOPPED),
    ],
)
def test_a_whole_reply_leaves_its_connection_for_the_next_one(make, events):
    def reply(h, end=True):
        h.send_response(200)
        h.send_header("content-type", "text/event-stream")
        h.send_header("transfer-encoding", "chunked")
        h.end_headers()
        h.wfile.write(b"%x\r\n%s\r\n" % (len(events), events))
        time.sleep(0.02)
        if end:
            h.wfile.write(b"0\r\n\r\n")
        else:
            time.sleep(1)
            h.close_connection = True

    async def ask(url):
        t0 = time.monotonic()
        for _ in range(3):
            assert await text_of(make(url)) == "ok"
        return time.monotonic() - t0

    with server(reply) as (url, peers):
        run(lambda: ask(url))
        assert len(peers) == 3 and len(set(peers)) == 1
    # A server that does not end its reply holds nobody up.
    with server(lambda h: reply(h, end=False)) as (url, _):
        assert run(lambda: ask(url)) < 2


def test_an_unused_connection_is_kept_for_half_a_minute():
    async def keeps():
        return _http.client("https://model.invalid")._transport._pool._keepalive_expiry

    assert run(keeps) == 30


@pytest.mark.parametrize("make", [OpenAICompatibleProvider, VercelProvider])
def test_an_error_of_null_in_a_chat_event_is_no_error(make):
    events = sse({"error": None, "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]}, b"[DONE]")
    with server(lambda h: send(h, events)) as (url, _):
        assert run(lambda: text_of(make("m", "fake", url))) == "ok"


@pytest.mark.parametrize("make", [GeminiProvider, GeminiComputerUseProvider])
def test_an_error_of_null_in_a_gemini_event_is_no_error(make):
    part = {"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}
    with server(lambda h: send(h, sse({"error": None, "candidates": [part]}))) as (url, _):
        assert "ok" in run(lambda: text_of(make("gemini-3-flash", "fake", url)))
    with server(lambda h: send(h, sse({"error": "it broke"}))) as (url, _):
        with pytest.raises(ProviderError, match="Gemini"):
            run(lambda: text_of(make("gemini-3-flash", "fake", url)))


ADAPTERS = {
    "compatible": lambda url: OpenAICompatibleProvider("m", "fake", url),
    "responses": lambda url: OpenAIResponses("m", api_key="fake", base_url=url),
    "gemini": lambda url: GeminiProvider("gemini-3-flash", "fake", url),
}


@pytest.mark.parametrize("name", ADAPTERS)
def test_a_redirect_and_a_reply_that_is_no_stream_are_clear_errors(name):
    def fails(reply) -> str:
        with server(reply) as (url, peers):
            with pytest.raises(ProviderError) as e:
                run(lambda: text_of(ADAPTERS[name](url)))
            assert len(peers) == 1, "never followed"
            return str(e.value)

    moved = fails(lambda h: send(h, b"", status=302, location="https://login.invalid/?token=hunter2"))
    assert moved.startswith("HTTP 302 from 127.0.0.1: a redirect, which is not followed")
    assert "hunter2" not in moved and "login.invalid" not in moved
    page = fails(lambda h: send(h, b"<html>Sign in</html>", "text/html; charset=utf-8"))
    assert page == "127.0.0.1 sent no stream events (reply type text/html)"


def test_only_a_reply_with_no_event_at_all_is_judged_by_its_type():
    async def events(url):
        return [e async for e in sse_json(url, headers={}, payload={})]

    for body, kind, found in [
        (sse({"a": 1}), "text/plain", [{"a": 1}]),
        (sse(b"[DONE]"), "text/plain", []),
        (b"", "text/event-stream", []),
    ]:
        with server(lambda h, body=body, kind=kind: send(h, body, kind)) as (url, _):
            assert run(lambda url=url: events(url)) == found


def test_a_slow_start_is_waited_for_and_a_silence_after_it_is_not(monkeypatch):
    """A server of the person's own loads its model before its first byte."""
    assert _http.LOADING_TIMEOUT_S >= 300 and _http.DEFAULT_TIMEOUT.read == 60
    monkeypatch.setattr(_http, "DEFAULT_TIMEOUT", httpx.Timeout(0.3))
    silent = threading.Event()

    def reply(h):
        time.sleep(0.8)  # loading
        h.send_response(200)
        h.send_header("content-type", "text/event-stream")
        h.end_headers()
        time.sleep(0.8)  # some servers send the headers first
        h.wfile.write(sse({"n": 1}))
        silent.wait(10)

    with server(reply) as (url, _):

        async def go():
            got = []
            t0 = time.monotonic()
            with pytest.raises(httpx.ReadTimeout):
                async for e in sse_json(url, headers={}, payload={}):
                    got.append(e)
            return got, time.monotonic() - t0

        got, took = run(go)
        silent.set()
    assert got == [{"n": 1}] and took < 5


@pytest.mark.parametrize("head", [False, True])
def test_a_server_that_never_begins_is_not_worth_another_try(monkeypatch, head):
    monkeypatch.setattr(_http, "LOADING_TIMEOUT_S", 0.3)
    silent = threading.Event()

    def reply(h):
        if head:
            h.send_response(200)
            h.end_headers()
        silent.wait(10)

    with server(reply) as (url, _):
        with pytest.raises(ProviderError, match="^127.0.0.1 did not begin to answer in time") as e:
            run(lambda: text_of(OpenAICompatibleProvider("m", "fake", url)))
        silent.set()
    assert not transient_error(e.value)


def test_a_sign_in_is_noticed_by_the_next_task():
    account = {"now": None}
    started = []

    async def go():
        peers = []

        def factory(argv, cwd):
            t = MemoryTransport()
            put, mine = t.from_codex.put, account["now"]  # read once, as Codex does

            async def answer(msg):
                if msg and "account" in (msg.get("result") or {}):
                    msg["result"]["account"] = mine
                await put(msg)

            t.from_codex.put = answer
            peers.append(asyncio.create_task(fake_codex(t, None)))
            started.append(t)
            return t

        p = chatgpt.ChatGPTProvider("", argv=["codex", "sign-in"], transport_factory=factory)
        try:
            with pytest.raises(ProviderError, match="not signed in"):
                await p.warm()
            # The checks of a decider take that as it is for a while.
            check = chatgpt.ChatGPTProvider("", argv=["codex", "sign-in"], transport_factory=factory)
            check.for_checks = True
            for _ in range(3):
                with pytest.raises(ProviderError, match="not signed in"):
                    await check.warm()
            assert len(started) == 1
            account["now"] = {"type": "chatgpt"}
            await p.warm()
            await p.warm()
            await check.warm()
        finally:
            for peer in peers:
                peer.cancel()
            await chatgpt.close_all()

    asyncio.run(go())
    assert len(started) == 2, "one before the sign-in, one after"


@pytest.mark.parametrize("name", ["risk_timeout_s", "app_response_timeout_s"])
def test_a_wait_no_brain_can_keep_is_refused_by_name_and_file(tmp_path, monkeypatch, name):
    file = tmp_path / "c.toml"
    for bad in ("-1", "1e300", "inf", "-inf", "nan"):
        file.write_text(f"{name} = {bad}\n", encoding="utf-8")
        with pytest.raises(ConfigError, match=name) as e:
            load_config(file)
        assert str(file) in str(e.value)
    for given, used in ((0.5, 0.5), (0.0, 0.0), (1e12, 1e9)):
        file.write_text(f"{name} = {given}\n", encoding="utf-8")
        assert getattr(load_config(file), name) == used
    monkeypatch.setenv(f"SKYNET_{name.upper()}", "-1")
    with pytest.raises(ConfigError, match=name):
        load_config(file)


@pytest.mark.parametrize("name", ["partial_every_s", "pointer_max_seconds", "max_seconds"])
def test_a_time_that_is_only_compared_may_be_anything_but_no_number(tmp_path, name):
    file = tmp_path / "c.toml"
    for bad in ("inf", "-inf", "nan"):
        file.write_text(f"{name} = {bad}\n", encoding="utf-8")
        with pytest.raises(ConfigError, match=name):
            load_config(file)
    for odd in ("-1", "0", "1e300"):
        file.write_text(f"{name} = {odd}\n", encoding="utf-8")
        assert getattr(load_config(file), name) == float(odd)


KEYS = [
    "sk-abcdefghijklmnop",
    "xoxb-123456789012",
    "vck_abcdefghijklmnopqrst",
    "AIzaSyA1234567890123456789012345678901",
    "AQ.Ab3dEf6hIj9kLm2nOp5qRs8t",
    "eyJhbGciOiJI.eyJzdWIi.abcdEFGH",
    "Bearer abcdef123456",
    "Signature=abcdef123456",
]


@pytest.mark.parametrize("beside", ["\u5bc6\u94a5", "\u00e9", "e\u0301", "\u017f", " "])
def test_a_key_or_url_beside_a_letter_of_any_script_is_found(beside):
    for key in KEYS:
        text = f"{beside}{key}{beside}{beside}{key}\u65e0"
        for out in (redact(text), error_text(text)):
            assert MARK in out and key.split("=")[-1].split(" ")[-1] not in out, (text, out)
    out = error_text(f"{beside}https://h/v1/x?session=abc{beside}")
    assert "https://h/" in out and "session" not in out
    assert redact("task-abcdefghijkl FAQ.abcdefghijklmnopqrstuvwx") == "task-abcdefghijkl FAQ.abcdefghijklmnopqrstuvwx"


def test_a_decider_that_uses_codex_is_one_of_checks():
    decider = structured.create("chatgpt:", Config())
    assert decider.provider.for_checks and not chatgpt.ChatGPTProvider("").for_checks


def test_a_key_at_the_cut_of_a_codex_message_is_not_left_half():
    t = chatgpt.ProcessTransport(["codex"])
    t._err.append("sk-" + "a1" * 20 + " y" * 190)
    assert "a1" not in t.stderr_tail()
    assert "sk-a" not in chatgpt.shown("x" * 190 + " sk-abcdefghijklmnopqrstuvwxyz")


@pytest.mark.parametrize(
    "make",
    [
        lambda url: JevDecider(api_key="fake", base_url=url),
        lambda url: OpenAIDecisions(api_key="fake", base_url=url),
        lambda url: NemotronDecider(base_url=url),
    ],
    ids=["jev", "openai", "nemotron"],
)
def test_where_a_decider_is_redirected_to_is_not_told(make):
    """Not in the line the brain prints, nor in the run log."""
    to = "https://login.invalid/in?ticket=hunter2hunter2"
    with server(lambda h: send(h, b"", status=302, Location=to)) as (url, _):
        brain, *_ = make_brain("", decider=make(url))
        printed, logged = [], []
        brain.print = printed.append
        brain.telemetry = SimpleNamespace(event=lambda kind, **kw: logged.append((kind, kw)))
        question = Question("done", "predicate", "Open?")
        assert run(lambda: brain._decide([question], text="hi")) is None
    assert "302" in printed[0] and logged[0][0] == "decision_error"
    assert "hunter2" not in f"{printed}{logged}" and "login.invalid" not in f"{printed}{logged}"


class SlowDecider:
    """Never answers; notes whether a server may take minutes to begin."""

    def __init__(self):
        self.asked = asyncio.Event()

    async def decide(self, questions, **_):
        self.loaded = _http._loaded.get()
        self.asked.set()
        await asyncio.Event().wait()


def test_a_decide_call_waits_no_minutes_and_ends_on_stop(monkeypatch):
    async def go():
        slow = SlowDecider()
        monkeypatch.setattr(session, "get_decider", lambda *_: slow)
        s = session.Session(Config(decider="fake"))
        s.emit = AsyncMock()
        s.capture = SimpleNamespace(stop=Mock())
        s.ring.push(Frame(b"jpeg", 64, 40, s.clock.now()))
        try:
            question = {"name": "q", "kind": "predicate", "instructions": "Open?"}
            call = asyncio.create_task(s.call("decide", questions=[question]))
            await asyncio.wait_for(slow.asked.wait(), 20)
            await s.stop()
            with pytest.raises(ValueError, match="interrupted"):
                await asyncio.wait_for(call, 20)
            assert slow.loaded and not _http._loaded.get() and not s.asks
        finally:
            await s.close()

    asyncio.run(go())
