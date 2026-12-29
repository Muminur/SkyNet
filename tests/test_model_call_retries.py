"""A model call that fails for a moment is made again, and a reply that was cut
off never runs its half-written last line.

Offline: scripted planners, a loopback HTTP server and a recording input
backend; no model and no real input.
"""

from __future__ import annotations

import asyncio
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from types import SimpleNamespace
from unittest.mock import AsyncMock

import httpx
import pytest

from skynet.brain import loop
from skynet.brain.loop import RunResult
from skynet.decide.fake import FakeDecider
from skynet.live.resolve import ProviderGrounder
from skynet.providers.anthropic import AnthropicProvider
from skynet.providers.base import Message, ProviderError, StreamTiming, status_of, transient_error
from skynet.providers.fake import FakeProvider
from skynet.providers.gemini import GeminiProvider
from skynet.providers.gemini_computer_use import GeminiComputerUseProvider
from skynet.providers.groq import GroqProvider
from skynet.providers.mistral import MistralProvider
from skynet.providers.openai_compatible import OpenAICompatibleProvider
from skynet.providers.openai_responses import OpenAIResponses
from skynet.providers.vercel import VercelProvider
from skynet.server.dispatch import SessionBrain
from skynet.server.session import failure_message
from skynet.types import Frame

from brain_host import as_brain_host
from test_brain import _clicks, _live
from test_unreadable_reply_retry import PARSE, turn_of

LIMITED = ProviderError("HTTP 429 from 127.0.0.1: slow down", status=429)
BUSY = ProviderError("HTTP 503 from 127.0.0.1: overloaded", status=503)
DROPPED = httpx.RemoteProtocolError("peer closed connection")


class Planner(FakeProvider):
    """One reply per call: a list of chunks and exceptions, and how it ended
    (`StreamTiming.cut`) when the last item is a dict."""

    def __init__(self, *replies):
        super().__init__()
        self.replies = list(replies)
        self.at = []

    async def stream(self, messages, *, images=(), **kw):
        self.calls.append({"messages": messages, "images": len(images)})
        self.at.append(time.monotonic())
        self.timing = StreamTiming()
        reply = self.replies.pop(0) if self.replies else 'done "nothing left"\n'
        for part in reply if isinstance(reply, list) else [reply]:
            if isinstance(part, BaseException):
                raise part
            if isinstance(part, dict):
                self.timing.cut = part["cut"]
            else:
                yield part


@pytest.fixture(autouse=True)
def short_waits(monkeypatch):
    monkeypatch.setattr(loop, "RETRY_WAITS_S", (0.01, 0.02))


def planning(*replies, **cfg):
    brain, _, backend, _ = _live(
        "",
        decider=FakeDecider({"risk": 0, "step_done": 0.99}),
        **{"max_turns": 4, "early_done_threshold": None, **cfg},
    )
    brain.provider = Planner(*replies)
    said = []
    brain.print = said.append
    return brain, backend, said


def run(*replies, **cfg):
    brain, backend, said = planning(*replies, **cfg)
    return asyncio.run(brain.run("open the report")), brain.provider, backend, said


# ---------------------------------------------------------------- the retries
@pytest.mark.parametrize("failure", [LIMITED, BUSY, DROPPED, ProviderError("ended", ended=True)])
def test_a_call_that_fails_for_a_moment_is_made_again(failure):
    result, provider, backend, said = run(failure, "click 100 200\n", max_turns=1)
    assert result.status != "error", result.error
    assert _clicks(backend) == 1 and result.turns == 1
    # The same turn again: it does not use one up.
    assert [turn_of(c) for c in provider.calls] == ["Turn 1 of 1"] * 2
    assert any("Trying again (1 of 2)" in line for line in said), said


def test_two_more_tries_then_the_task_ends_and_says_so():
    result, provider, _, _ = run(BUSY, BUSY, BUSY, 'done "never"\n')
    assert len(provider.calls) == 3 and result.status == "error"
    assert result.error == "HTTP 503 from 127.0.0.1: overloaded (tried 3 times)"


def test_every_turn_has_its_own_tries():
    result, provider, backend, _ = run(BUSY, BUSY, "click 1 1\n", BUSY, BUSY, "click 9 9\n", max_turns=2)
    assert len(provider.calls) == 6 and _clicks(backend) == 2, result.error


@pytest.mark.parametrize("status", [400, 401, 403, 404, 422, None])
def test_a_refusal_that_will_not_pass_ends_the_task_at_once(status):
    result, provider, _, _ = run(ProviderError(f"HTTP {status} from x: no", status=status), 'done "never"\n')
    assert len(provider.calls) == 1 and result.error == f"HTTP {status} from x: no"


def test_never_again_once_a_line_of_the_turn_was_handed_on():
    result, provider, backend, _ = run(["click 100 200\nclick 30", LIMITED], "click 100 200\n")
    assert len(provider.calls) == 1 and _clicks(backend) <= 1
    assert result.status == "error" and "tried" not in result.error


@pytest.mark.parametrize("failure", [DROPPED, httpx.ReadTimeout("slow"), ProviderError("ended early", ended=True)])
def test_a_connection_lost_after_a_line_ran_goes_on_in_the_next_turn(failure):
    result, provider, backend, _ = run(["click 640 360\nclick 100 20", failure], 'done "ok"\n')
    assert result.status != "error", result.error
    assert _clicks(backend) == 1, "the line that ran stands, the broken one never ran"
    # Two calls, one for each turn: the first was not made again.
    assert [turn_of(c) for c in provider.calls] == ["Turn 1 of 4", "Turn 2 of 4"]
    told = provider.calls[1]["messages"][1].content
    assert loop.CUT_NOTES["closed"] in told and "click 100 20" not in told


def test_a_short_retry_after_is_waited_for():
    result, provider, _, _ = run(ProviderError("HTTP 429", status=429, retry_after=0.4), 'done "ok"\n', max_turns=1)
    assert result.status != "error" and provider.at[1] - provider.at[0] >= 0.39


@pytest.mark.parametrize(
    "status, asked, says",
    [
        (429, 11, "the model service is limiting requests and asks to wait 11 seconds."),
        (429, 300, "the model service is limiting requests and asks to wait 5 minutes."),
        (503, 3601, "the model service is not available and asks to wait 61 minutes."),
    ],
)
def test_a_server_that_asks_for_a_long_wait_ends_the_task_at_once(status, asked, says):
    failure = ProviderError(f"HTTP {status} from x", status=status, retry_after=asked)
    result, provider, _, _ = run(failure, 'done "never"\n')
    assert len(provider.calls) == 1
    assert result.error == f"{says} Try again then, or pick another model. HTTP {status} from x"


def test_a_retry_the_time_limit_leaves_no_room_for_is_not_made():
    result, provider, _, _ = run(ProviderError("HTTP 503", status=503, retry_after=5.0), 'done "x"\n', max_seconds=4.0)
    assert result.status == "error" and result.error == "HTTP 503" and result.failed_model
    assert len(provider.calls) == 1


def test_an_interrupt_does_not_shorten_the_wait():
    async def go():
        brain, _, _ = planning(ProviderError("HTTP 429", status=429, retry_after=0.6), "wait 1\n", max_turns=1)
        task = asyncio.create_task(brain.run("open the report"))
        while not brain.provider.calls:
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.1)
        brain.interrupted.set()
        await task
        return brain.provider.at

    first, second = asyncio.run(go())
    assert second - first >= 0.59


def test_a_stop_ends_the_wait_at_once():
    async def go():
        brain, _, _ = planning(ProviderError("HTTP 429", status=429, retry_after=9.0))
        task = asyncio.create_task(brain.run("open the report"))
        while not brain.provider.calls:
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.1)
        start = time.monotonic()
        brain.killswitch.trigger("esc")
        result = await task
        return result, time.monotonic() - start, brain.provider

    result, took, provider = asyncio.run(go())
    assert result.status == "stopped" and took < 3 and len(provider.calls) == 1


@pytest.mark.parametrize("failure", [BUSY, ProviderError(PARSE)])
def test_the_new_call_is_told_all_the_failed_one_was(failure):
    async def go():
        brain, _, _ = planning(failure, "wait 1\n", max_turns=1)
        brain.feedback.append("click 1 2 did not run")
        brain.extra_images.append(Frame(b"zoom", 10, 10, 0.0))
        brain._repeat_warning = "You wrote exactly the same"
        brain._moved = lambda *a, **kw: False
        await brain.run("open the report")
        return brain.provider.calls

    first, second = asyncio.run(go())
    assert first["images"] == second["images"] > 1
    for part in ("click 1 2 did not run", "You wrote exactly the same"):
        assert [c["messages"][1].content.count(part) for c in (first, second)] == [1, 1], part


def test_the_app_shows_why_it_waits_until_the_next_label():
    session = SimpleNamespace(emit=AsyncMock(), status="Thinking")
    brain = SimpleNamespace(executor=SimpleNamespace(s=session))
    asyncio.run(SessionBrain._detail(brain, "why"))
    asyncio.run(SessionBrain._detail(brain, ""))
    sent = [(c.args, c.kwargs) for c in session.emit.await_args_list]
    label = ("computer.label.updated",)
    assert sent == [(label, {"label": "Thinking", "detail": "why"}), (label, {"label": "Thinking"})]


# ------------------------------------------------------------ cut-off replies
@pytest.mark.parametrize("why", ["length", "closed", "blocked"])
def test_the_half_written_last_line_never_runs(why):
    # `click 100 20` may be the start of `click 100 200`.
    result, provider, backend, _ = run(["click 640 360\nclick 100 20", {"cut": why}], 'done "ok"\n')
    assert _clicks(backend) == 1 and result.status != "error"
    assert len(provider.calls) == 2, "the turn after it goes on"
    told = provider.calls[1]["messages"][1].content
    assert loop.CUT_NOTES[why] in told and "click 100 20" not in told
    assert "no valid command lines" not in told


def test_a_reply_that_closed_before_its_first_whole_line_is_asked_for_again():
    result, provider, backend, _ = run(["click 100 20", {"cut": "closed"}], "click 100 200\n", max_turns=1)
    assert [turn_of(c) for c in provider.calls] == ["Turn 1 of 1"] * 2
    assert _clicks(backend) == 1 and result.status != "error"


def test_a_whole_reply_still_runs_a_last_line_with_no_newline():
    _, _, backend, _ = run("click 640 360\nclick 100 200", max_turns=1)
    assert _clicks(backend) == 2


@pytest.mark.parametrize("why, says", [("length", "length limit 3 times"), ("blocked", "content filter stopped")])
def test_a_model_that_is_always_cut_off_before_a_line_is_stopped_and_named_why(why, says):
    result, provider, backend, _ = run(*[["I will think about", {"cut": why}]] * 9, max_turns=9)
    assert result.status == "stuck" and len(provider.calls) == 3 and _clicks(backend) == 0
    # What the app's user is told, and the CLI's.
    assert says in failure_message(result) and says in result.error


@pytest.mark.parametrize(
    "end, says",
    [
        (DROPPED, "the connection to the model keeps breaking"),
        ({"cut": "closed"}, "the connection to the model keeps breaking"),
        ({"cut": "length"}, "the model reached its length limit 3 times in a row"),
    ],
)
def test_replies_that_are_always_cut_off_after_a_line_end_the_task(end, says):
    result, provider, _, _ = run(*[['say "Opening the report"\nclick 1', end]] * 9, max_turns=9)
    assert result.status == "stuck" and len(provider.calls) == 3
    assert failure_message(result).startswith(f"Stopped: {says}")


def test_a_whole_reply_starts_the_count_of_cut_ones_again():
    cut = ['say "Opening the report"\nclick 1', DROPPED]
    result, provider, _, _ = run(cut, cut, "wait 1\n", cut, cut, 'done "ok"\n', max_turns=9)
    assert result.status != "stuck" and len(provider.calls) == 6, result.error


def test_a_mix_of_cut_replies_names_neither_reason():
    replies = [["I will", {"cut": why}] for why in ("length", "length", "blocked")]
    result, _, _, _ = run(*replies, max_turns=9)
    assert failure_message(result).startswith("Stopped: the model's last 3 replies were cut off")


def test_after_a_lost_connection_the_user_is_told_and_the_next_call_waits(monkeypatch):
    monkeypatch.setattr(loop, "RETRY_WAITS_S", (0.4, 0.4))
    brain, _, _ = planning(["wait 1\nclick 1", DROPPED], 'done "ok"\n')
    shown = []

    async def detail(text):
        shown.append((text, time.monotonic()))

    brain._detail = detail
    asyncio.run(brain.run("open the report"))
    assert [t for t, _ in shown] == ["The connection to the model was lost. Going on with the next step", ""]
    assert brain.provider.at[1] - shown[0][1] >= 0.39


def test_a_stop_ends_the_wait_after_a_lost_connection(monkeypatch):
    monkeypatch.setattr(loop, "RETRY_WAITS_S", (9.0, 9.0))
    brain, _, _ = planning(["wait 1\nclick 1", DROPPED], 'done "ok"\n')

    async def detail(text):
        if text:
            asyncio.get_running_loop().call_later(0.1, brain.killswitch.trigger, "esc")

    brain._detail = detail
    start = time.monotonic()
    result = asyncio.run(brain.run("open the report"))
    assert result.status == "stopped" and len(brain.provider.calls) == 1 and time.monotonic() - start < 5


def test_the_repeated_lines_are_still_never_told():
    result = RunResult("stuck", error='skipped a third attempt at the same actions: type "secret"')
    assert failure_message(result) == "Stopped: the same actions kept repeating without progress"


def test_a_long_error_keeps_the_count_of_its_tries():
    result = RunResult("error", error=loop.gave_up(httpx.ConnectError("x " * 400), 2), failed_model="openrouter:a/b-c")
    assert failure_message(result).endswith("(tried 3 times)")


def test_the_retry_text_goes_when_the_model_answers_not_after_its_lines_ran():
    brain, backend, _ = planning(BUSY, "click 100 200\n", max_turns=1)
    shown = []

    async def detail(text):
        shown.append((bool(text), _clicks(backend)))

    brain._detail = detail
    asyncio.run(brain.run("open the report"))
    assert shown == [(True, 0), (False, 0)] and _clicks(backend) == 1


def test_a_cut_guide_answer_is_not_the_end():
    result, provider, _, _ = run(
        ['say "First."\nsay "Sec', {"cut": "length"}], 'say "Second."\n', guide=True, verify_done=False
    )
    assert (result.status, result.summary, len(provider.calls)) == ("done", "First. Second.", 2)
    # With no turn left, what was shown is the answer.
    result, _, _, _ = run(['say "First."\nsay "Sec', {"cut": "length"}], guide=True, max_turns=1)
    assert (result.status, result.summary) == ("done", "First.")


def test_a_grounder_never_uses_the_line_its_reply_broke_off_in():
    def locate(*reply):
        g = ProviderGrounder.__new__(ProviderGrounder)
        g.provider, g.calls, g.input_tokens, g.output_tokens = Planner(list(reply)), 0, 0, 0
        return asyncio.run(g.locate("Search", Frame(b"", 1280, 720, 0.0)))

    assert locate("click 640 352") == (640, 352)
    assert locate("click 640 35", {"cut": "length"}) is None
    assert locate('click 640 352\nsay "o', {"cut": "length"}) == (640, 352)


# --------------------------------------------------------------- the providers
class Server:
    """A loopback model server: one (status, headers, body, breaks) per call.
    `breaks`: the connection drops in the middle of the body."""

    def __init__(self, *replies):
        outer = self
        self.calls = 0

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                self.rfile.read(int(self.headers.get("content-length") or 0))
                status, headers, body, breaks = replies[outer.calls]
                outer.calls += 1
                self.send_response(status)
                for k, v in {"content-type": "text/event-stream", **headers}.items():
                    self.send_header(k, v)
                self.send_header("content-length", str(len(body) + (50 if breaks else 0)))
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

            def log_message(self, *a):
                pass

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.httpd.shutdown()
        self.httpd.server_close()


def adapter(api, url):
    key = "test-key-0000"
    return {
        "chat": lambda: OpenAICompatibleProvider(vendor="ollama", model="m", api_key=None, base_url=url),
        "vercel": lambda: VercelProvider(model="m", api_key=key, base_url=url),
        "groq": lambda: GroqProvider(model="m", api_key=key, base_url=url),
        "mistral": lambda: MistralProvider(model="m", api_key=key, base_url=url),
        "responses": lambda: OpenAIResponses(model="m", api_key=key, base_url=url),
        "anthropic": lambda: AnthropicProvider(model="m", api_key=key, base_url=url),
        "gemini": lambda: GeminiProvider(model="m", api_key=key, base_url=url),
        "computer use": lambda: GeminiComputerUseProvider(model="m", api_key=key, base_url=url),
    }[api]()


def ending(api, text, why):
    """The events of a reply of `text` that ends for `why` in the API's own
    words (None: it just stops)."""
    if api == "responses":
        events = [{"type": "response.output_text.delta", "delta": text}]
        if why == "completed":
            events.append({"type": "response.completed", "response": {}})
        elif why:
            events.append({"type": "response.incomplete", "response": {"incomplete_details": {"reason": why}}})
    elif api == "anthropic":
        events = [{"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}}]
        if why:
            events += [{"type": "message_delta", "delta": {"stop_reason": why}}, {"type": "message_stop"}]
    elif api == "gemini":
        events = [{"candidates": [{"content": {"parts": [{"text": text}]}}]}]
        if why:
            events.append({"candidates": [{"finishReason": why}]})
    else:
        events = [{"choices": [{"delta": {"content": text}, "finish_reason": None}]}]
        if why:
            events.append({"choices": [{"delta": {}, "finish_reason": why}]})
    return "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()


async def read(provider):
    return "".join([t async for t in provider.stream([Message("user", "go")], max_tokens=50)])


WORDS = {
    "chat": ("stop", "length", "content_filter"),
    "vercel": ("stop", "length", "content_filter"),
    "groq": ("stop", "length", "content_filter"),
    "mistral": ("stop", "model_length", "content_filter"),
    "responses": ("completed", "max_output_tokens", "content_filter"),
    "anthropic": ("end_turn", "max_tokens", "refusal"),
    "gemini": ("STOP", "MAX_TOKENS", "SAFETY"),
}


@pytest.mark.parametrize("api", WORDS)
def test_every_adapter_says_when_its_reply_was_cut_off(api):
    half = "wait 1\nclick 640 35"
    ends = [*WORDS[api], None, WORDS[api][0]]

    async def go(url):
        p, seen = adapter(api, url), []
        for _ in ends:
            try:
                assert await read(p) == half
                seen.append(p.timing.cut)
            except ProviderError as exc:
                assert api in ("responses", "anthropic") and exc.ended and transient_error(exc)
                seen.append("closed")
        return seen

    with Server(*[(200, {}, ending(api, half, why), False) for why in ends]) as s:
        assert asyncio.run(go(s.url)) == [None, "length", "blocked", "closed", None]


@pytest.mark.parametrize("api", WORDS)
def test_every_adapter_says_whether_a_failed_call_can_be_made_again(api):
    no = b'{"error": {"message": "no"}}'
    json_type = {"content-type": "application/json"}

    async def go(url):
        p, seen = adapter(api, url), []
        for _ in range(5):
            with pytest.raises((ProviderError, httpx.TransportError)) as e:
                await read(p)
            exc = e.value
            seen.append((getattr(exc, "status", None), getattr(exc, "retry_after", None), transient_error(exc)))
        return seen

    with Server(
        (429, {**json_type, "retry-after": "7"}, no, False),
        (429, {**json_type, "retry-after": "Wed, 21 Oct 2026 07:28:00 GMT"}, no, False),
        (503, json_type, no, False),
        (401, json_type, no, False),
        (200, {}, ending(api, "wait 1\n", None), True),
    ) as s:
        seen = asyncio.run(go(s.url))
    assert seen == [(429, 7.0, True), (429, None, True), (503, None, True), (401, None, False), (None, None, True)]


@pytest.mark.parametrize("api", ["gemini", "computer use"])
def test_gemini_says_how_long_to_wait_in_the_body(api):
    def body(delay):
        info = {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay}
        details = [{"@type": "type.googleapis.com/google.rpc.QuotaFailure"}, info]
        return {"error": {"code": 429, "message": "quota", "status": "RESOURCE_EXHAUSTED", "details": details}}

    json_type = {"content-type": "application/json"}
    with Server(
        (429, json_type, json.dumps(body("34.5s")).encode(), False),
        (429, {**json_type, "retry-after": "1"}, json.dumps([body("2s")]).encode(), False),
        (429, {**json_type, "retry-after": "7"}, json.dumps(body("soon")).encode(), False),
        (200, {}, f"data: {json.dumps(body('8s'))}\n\n".encode(), False),
    ) as s:
        p = adapter(api, s.url)
        for want in (34.5, 2.0, 7.0, 8.0):
            with pytest.raises(ProviderError) as e:
                asyncio.run(read(p))
            assert (e.value.status, e.value.retry_after) == (429, want)


@pytest.mark.parametrize(
    "why, lines, cut",
    [
        ("STOP", 'say "First."\nsay "I will op"\n', None),
        ("MAX_TOKENS", 'say "First."\n', "length"),
        (None, 'say "First."\n', "closed"),
    ],
)
def test_computer_use_never_says_a_sentence_that_broke_off(why, lines, cut):
    with Server((200, {}, ending("gemini", "First.\nI will op", why), False)) as s:
        p = adapter("computer use", s.url)
        assert asyncio.run(read(p)) == lines and p.timing.cut == cut


def test_a_tool_call_cut_in_its_arguments_is_no_command():
    def part(i, name, args):
        return {"choices": [{"delta": {"tool_calls": [{"index": i, "function": {"name": name, "arguments": args}}]}}]}

    events = [part(0, "wait", '{"ms": 5}'), part(1, "click", '{"x": 640, "y": 35')]
    events.append({"choices": [{"delta": {}, "finish_reason": "length"}]})
    body = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()
    with Server((200, {}, body, False)) as s:
        p = adapter("vercel", s.url)
        assert asyncio.run(read(p)) == "\nwait 5\n" and p.timing.cut == "length"


def test_a_tool_call_never_ends_a_text_line_that_broke_off():
    call = {"index": 0, "function": {"name": "wait", "arguments": '{"ms": 5}'}}
    events = [
        {"choices": [{"delta": {"tool_calls": [call]}}]},
        {"choices": [{"delta": {"content": "wait 1\nclick 640 35"}}]},
        {"choices": [{"delta": {}, "finish_reason": "length"}]},
    ]
    body = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()
    with Server((200, {}, body, False)) as s:
        assert asyncio.run(read(adapter("vercel", s.url))) == "wait 1\nclick 640 35"


def test_a_responses_stream_that_closes_inside_an_event_broke_off():
    part = b'data: {"type": "response.output_te'
    with Server((200, {}, part, False), (200, {}, part + b"\n\n", False)) as s:
        p = adapter("responses", s.url)
        with pytest.raises(ProviderError) as broke_off:
            asyncio.run(read(p))
        with pytest.raises(ProviderError, match="not valid JSON") as bad:
            asyncio.run(read(p))
    assert transient_error(broke_off.value) and not transient_error(bad.value)


@pytest.mark.parametrize(
    "err, status",
    [
        ({"code": 429, "message": "x"}, 429),
        ({"code": "502"}, 502),
        ({"code": None, "type": "api_error"}, 500),
        ({"code": 400, "type": "api_error"}, 400),
        ({"type": "overloaded_error"}, 529),
        ({"code": 503, "status": "UNAVAILABLE"}, 503),
        ({"status": "RESOURCE_EXHAUSTED"}, 429),
        ({"object": "error", "type": "rate_limited", "code": "1300"}, 429),
        ({"object": "error", "type": "backend_out_of_capacity", "code": "3505"}, 429),
        ({"object": "error", "type": "unreachable_backend", "code": "1100"}, 503),
        ({"object": "error", "type": "x", "code": "1000", "raw_status_code": 503}, 503),
        ({"status": "INVALID_ARGUMENT"}, None),
        ("just words", None),
    ],
)
def test_an_error_event_stands_for_a_status(err, status):
    assert status_of(err) == status


@pytest.mark.parametrize("api", ["mistral", "vercel"])
def test_an_error_that_is_the_whole_event_fails_the_call(api):
    """Mistral's own error object is the event itself, not under `error`."""
    error = {"object": "error", "message": "Rate limit exceeded", "type": "rate_limited", "code": "1300"}
    for event in (error, {"object": "error", "error": error}):
        with Server((200, {}, f"data: {json.dumps(event)}\n\n".encode(), False)) as s:
            with pytest.raises(ProviderError, match="Rate limit exceeded") as e:
                asyncio.run(read(adapter(api, s.url)))
        assert (e.value.status, transient_error(e.value)) == (429, True)


def test_the_gateway_reads_an_answer_in_chunks():
    content = [{"type": "thinking", "text": "click 9 9\n"}, {"type": "text", "text": "wait 5\n"}]
    event = {"choices": [{"delta": {"content": content}, "finish_reason": "stop"}]}
    with Server((200, {}, f"data: {json.dumps(event)}\n\n".encode(), False)) as s:
        assert asyncio.run(read(adapter("vercel", s.url))) == "wait 5\n"


def test_a_task_goes_through_a_rate_limit_and_a_cut_reply_over_http():
    limited = (429, {"content-type": "application/json", "retry-after": "0"}, b'{"error": "slow"}', False)
    with Server(
        limited,
        (200, {}, ending("chat", "click 10", None), True),
        (200, {}, ending("chat", "click 640 360\nclick 100 20", "length"), False),
        (200, {}, ending("chat", 'done "ok"\n', "stop"), False),
    ) as s:
        brain, backend, _ = planning()
        brain.provider = adapter("chat", s.url)
        result = asyncio.run(brain.run("open the report"))
        assert (s.calls, _clicks(backend), result.turns) == (4, 1, 2), result.error
    assert result.status != "error"


# ------------------------------------------------------------- the CLI's clock
def test_the_time_a_terminal_question_is_open_does_not_count(monkeypatch):
    as_brain_host(monkeypatch, "macos")
    brain, _, _ = planning("press cmd+delete\n", 'done "ok"\n', max_seconds=60.0, platform="macos")
    # The clocks jump while the question is open, so the test waits for nothing.
    ahead = [0.0]
    now = brain.clock.now
    monkeypatch.setattr(brain.clock, "now", lambda: now() + ahead[0])
    clocks = {k: getattr(time, k) for k in dir(time) if not k.startswith("_")}
    clocks["monotonic"] = lambda: time.monotonic() + ahead[0]
    monkeypatch.setattr(loop, "time", SimpleNamespace(**clocks))

    async def confirm(cmd, verdict):
        ahead[0] += 1000.0
        return True

    brain.gate.confirm, brain.gate.live = confirm, True
    result = asyncio.run(brain.run("open the report"))
    assert result.status != "timeout" and len(brain.provider.calls) == 2
    assert brain._answer_s >= 1000.0
