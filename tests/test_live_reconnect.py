"""Live outlasts a lost connection (finding 6), loses no answer the model waits
for (finding 7), and a stop holds on the new connection."""

from __future__ import annotations

import asyncio
import base64
import json
import time
from types import SimpleNamespace

import pytest
from websockets.asyncio.server import serve

from skynet.live import base
from skynet.live.base import LiveEvent, Retry, hopeless, refuses
from skynet.live.gemini import GeminiLiveBackend
from skynet.live.openai import OpenAIRealtimeBackend
from test_live_stop import Stage, say, staged


@pytest.fixture(autouse=True)
def quick(monkeypatch):
    monkeypatch.setattr(base, "RETRY_FOR_S", 6.0)


class Server:
    """A provider: each connection is the test's to talk to."""

    def __init__(self):
        self.conns: asyncio.Queue = asyncio.Queue()
        self.port = 0
        self.server = None

    async def up(self):
        async def handler(ws):
            over = asyncio.Event()
            self.conns.put_nowait(SimpleNamespace(ws=ws, over=over))
            await over.wait()

        self.server = await serve(handler, "127.0.0.1", self.port)
        self.port = self.server.sockets[0].getsockname()[1]

    async def down(self):
        self.server.close(close_connections=False)
        await asyncio.sleep(0.05)

    async def next(self):
        c = await self.conns.get()

        async def tell(**msg):
            await c.ws.send(json.dumps(msg))

        async def until(match):
            got = []
            while True:
                got.append(json.loads(await c.ws.recv()))
                if match(got[-1]):
                    return got

        c.tell, c.until = tell, until
        c.lose = lambda: (c.ws.transport.abort(), c.over.set())
        return c


def served(test):
    def run():
        async def go():
            server = Server()
            await server.up()
            async with asyncio.timeout(30):
                await test(server)

        asyncio.run(go())

    run.__name__ = test.__name__
    run.__doc__ = test.__doc__
    return run


def reading(b):
    out: asyncio.Queue = asyncio.Queue()

    async def read():
        async for ev in b.events():
            out.put_nowait(ev)

    async def until(kind):
        got = []
        while not got or got[-1].kind != kind:
            got.append(await out.get())
        return got

    return asyncio.create_task(read()), until


def answers(msgs):
    return [r["id"] for m in msgs for r in m.get("toolResponse", {}).get("functionResponses", [])]


@served
async def test_gemini_goes_on_after_a_while_without_a_network(server):
    b = GeminiLiveBackend(api_key="k", base_url=f"http://127.0.0.1:{server.port}/v1beta")
    connecting = asyncio.create_task(b.connect("SYSTEM", []))
    c = await server.next()
    await c.until(lambda m: "setup" in m)
    await c.tell(setupComplete={})
    await connecting
    reader, until = reading(b)
    call = lambda cid: dict(toolCall={"functionCalls": [{"id": cid, "name": "say", "args": {}}]})  # noqa: E731
    await c.tell(**call("sent"))
    await c.tell(**call("unsent"))
    await until("tool_call")
    await until("tool_call")
    await asyncio.sleep(0.05)
    await c.tell(sessionResumptionUpdate={"newHandle": "h1", "resumable": True})
    await asyncio.sleep(0.05)
    await c.tell(**call("later"))
    await until("tool_call")
    await b.send_tool_result("sent", "say", {"ok": True})
    await c.until(lambda m: answers([m]) == ["sent"])
    await server.down()
    c.lose()
    b.recap = "RECAP"
    await until("reconnecting")
    # Neither blocks nor fails meanwhile; old sound is never sent.
    await b.send_audio(b"\1\0" * 480, 24000)
    await b.send_tool_result("unsent", "say", {"ok": True})
    await b.send_tool_result("later", "say", {"ok": True})
    await b.send_text("dropped by the stop")
    b.mark_stop(1)
    await b.send_text("typed")
    await server.up()
    c = await server.next()
    (setup,) = await c.until(lambda m: "setup" in m)
    assert setup["setup"]["sessionResumption"] == {"handle": "h1"}
    assert setup["setup"]["systemInstruction"]["parts"][0]["text"] == "SYSTEM"
    await c.tell(setupComplete={})
    got = await c.until(lambda m: "text" in m.get("realtimeInput", {}))
    assert answers(got) == ["sent", "unsent"] and got[-1]["realtimeInput"] == {"text": "typed"}
    assert not any("audio" in m.get("realtimeInput", {}) for m in got)
    moved = (await until("moved"))[-1]
    assert moved.texts == ("typed",) and moved.state_age > 0
    # The model makes the call again: now it waits for the answer.
    await b.send_tool_result("later", "say", {"ok": True})
    await c.tell(**call("later"))
    await until("tool_call")
    await b.send_tool_result("later", "say", {"ok": True})
    assert answers(await c.until(lambda m: "toolResponse" in m)) == ["later"]
    # Without a handle that works: a new session with the recap, and no answer.
    b.session.state.resumption_handle_at = -1e9
    c.lose()
    await b.send_tool_result("later", "say", {"ok": True})
    c = await server.next()
    (setup,) = await c.until(lambda m: "setup" in m)
    assert setup["setup"]["sessionResumption"] == {}
    assert setup["setup"]["systemInstruction"]["parts"][0]["text"] == "SYSTEM\n\nRECAP"
    await c.tell(setupComplete={})
    assert (await until("moved"))[-1].state_age is None
    await b.send_text("on")
    assert answers(await c.until(lambda m: "text" in m.get("realtimeInput", {}))) == []
    # A close that says no ends it.
    await c.ws.close(1008, "API key not valid")
    assert "API key not valid" in (await until("closed"))[-2].text
    await reader
    await b.close()


@served
async def test_gemini_hears_what_is_said_while_the_server_moves_it(server):
    b = GeminiLiveBackend(api_key="k", base_url=f"http://127.0.0.1:{server.port}/v1beta")
    connecting = asyncio.create_task(b.connect("SYSTEM", []))
    c = await server.next()
    await c.tell(setupComplete={})
    await connecting
    reader, until = reading(b)
    await c.tell(sessionResumptionUpdate={"newHandle": "h1", "resumable": True})
    # (An error it lived through is no reason to end it.)
    await c.tell(error={"status": "INVALID_ARGUMENT", "message": "invalid argument near key-k-1"})
    await c.tell(goAway={"timeLeft": "10s"})
    c2 = await server.next()
    await c2.until(lambda m: "setup" in m)
    await b.send_audio(b"\1\0" * 480, 24000)
    b.mark_stop(1)
    await b.send_audio(b"\2\0" * 480, 24000)
    await c2.tell(setupComplete={})
    (sound,) = await c2.until(lambda m: "audio" in m.get("realtimeInput", {}))
    assert base64.b64decode(sound["realtimeInput"]["audio"]["data"])[:2] == b"\2\0"  # not the one from before the stop
    told = await until("moved")
    assert [ev.kind for ev in told] == ["error", "moved"] and not told[-1].dropped  # nobody is told of a loss
    reader.cancel()
    await b.close()


@served
async def test_gemini_lets_go_of_a_handle_the_server_refuses(server):
    b = GeminiLiveBackend(api_key="k", base_url=f"http://127.0.0.1:{server.port}/v1beta")
    connecting = asyncio.create_task(b.connect("SYSTEM", []))
    c = await server.next()
    await c.tell(setupComplete={})
    await connecting
    reader, until = reading(b)
    await c.tell(sessionResumptionUpdate={"newHandle": "h1", "resumable": True})
    await c.tell(usageMetadata={})
    await until("usage")
    c.lose()
    c = await server.next()
    assert (await c.until(lambda m: "setup" in m))[0]["setup"]["sessionResumption"] == {"handle": "h1"}
    await c.ws.close(1008, "session is gone")
    c = await server.next()
    assert (await c.until(lambda m: "setup" in m))[0]["setup"]["sessionResumption"] == {}
    await c.tell(setupComplete={})
    assert (await until("moved"))[-1].state_age is None
    # The reason comes in a message of its own, and then a close that says nothing.
    await c.tell(error={"status": "RESOURCE_EXHAUSTED", "message": "You exceeded your current quota"})
    await c.ws.close(1011)
    assert "exceeded your current quota" in (await until("closed"))[-2].text
    await reader
    await b.close()


def test_a_stop_while_waiting_words_go_out_holds_the_rest_back():
    async def run():
        b, sent = OpenAIRealtimeBackend(api_key="k"), []

        async def send(payload):
            sent.append(payload)
            if len(sent) == 1:
                b.mark_stop(1)
            return True

        b._send, b._texts = send, ["one", "two"]
        assert await b._flush() == ()
        assert [m["type"] for m in sent] == ["conversation.item.create"] and b.turns.wants == {}

    asyncio.run(run())


def test_a_connection_that_never_lasts_is_given_up(monkeypatch):
    async def run():
        retry = Retry()

        async def connect():
            retry.last = float("-inf")

        for _ in range(base.MAX_LOSSES):
            assert [ev async for ev in retry.again(connect)] == [] and not retry.error
            retry.last = float("-inf")  # it was a good one, for a while
        assert [ev async for ev in retry.again(connect)] == []
        assert "it kept closing" in retry.error

    asyncio.run(run())


@served
async def test_openai_starts_a_new_session_with_a_recap_and_nothing_old(server):
    b = OpenAIRealtimeBackend(api_key="k", base_url=f"ws://127.0.0.1:{server.port}")
    await b.connect("SYSTEM", [])
    c = await server.next()
    await c.until(lambda m: m["type"] == "session.update")
    reader, until = reading(b)
    item = {"type": "function_call", "status": "completed", "call_id": "old", "name": "say", "arguments": "{}"}
    await c.tell(type="response.created", response={"id": "r1", "metadata": None})
    await c.tell(type="response.output_item.done", response_id="r1", item=item)
    await until("tool_call")
    batch = b.turns.batch
    b.recap = "RECAP"
    await c.tell(type="error", error={"code": "session_expired", "message": "60 minutes"})
    await until("error")
    b.mark_stop(1)
    await c.ws.close(1001)
    c.over.set()
    c = await server.next()
    (update,) = await c.until(lambda m: m["type"] == "session.update")
    assert update["session"]["instructions"] == "SYSTEM\n\nRECAP"
    await b.send_tool_result("old", "say", {"ok": True})
    await b.send_text("dropped by the stop")
    b.mark_stop(2)
    await b.send_text("typed")
    await c.tell(type="session.updated")
    got = await c.until(lambda m: m["type"] == "response.create")
    assert [m["type"] for m in got] == ["conversation.item.create", "response.create"]
    assert got[0]["item"]["content"] == [{"type": "input_text", "text": "typed"}]
    assert (await until("moved"))[-1].state_age is None
    await b.send_tool_result("old", "say", {"ok": True})  # no more now than then
    assert b.turns.silent and b.turns.stops == 2 and b.turns.batch == batch
    # What the new one starts by itself is from nobody.
    await c.tell(type="response.created", response={"id": "n1", "metadata": None})
    assert [m["type"] for m in await c.until(lambda m: m["type"] == "response.cancel")] == ["response.cancel"]
    # Refused: it ends at once, with the reason.
    c.lose()
    c = await server.next()
    await c.tell(type="error", error={"code": "insufficient_quota", "message": "You exceeded your current quota"})
    assert "exceeded your current quota" in (await until("closed"))[-2].text
    await reader
    await b.close()


def test_the_tries_end_and_only_a_loss_is_tried_again(monkeypatch):
    monkeypatch.setattr(base, "RETRY_FOR_S", 0.8)

    async def run(why):
        tries, retry = [], Retry()

        async def connect():
            tries.append(time.monotonic())
            raise OSError(why)

        told = [ev.kind async for ev in retry.again(connect)]
        return len(tries), told, retry.error

    assert asyncio.run(run("nobody there")) == (2, ["reconnecting"], "could not reconnect: nobody there")
    assert asyncio.run(run("HTTP 401")) == (1, [], "HTTP 401")
    for code, why in [(1000, ""), (1001, ""), (1006, "closed"), (1011, "internal error"), (4000, "session_expired x")]:
        assert not refuses(code, why), (code, why)
    for code, why in [(1008, ""), (3000, "x"), (1011, "You exceeded your current quota"), (1000, "invalid_api_key")]:
        assert refuses(code, why), (code, why)
    assert hopeless("server rejected WebSocket connection: HTTP 403")
    assert not hopeless("server rejected WebSocket connection: HTTP 429")
    assert not hopeless("server rejected WebSocket connection: HTTP 503")


# ------------------------------------------------------------------- the stop gate
def moved(age, *texts):
    return LiveEvent("moved", state_age=age, texts=texts)


def takes_text(st):
    async def send_text(text):
        pass

    st.agent.backend.takes_text, st.agent.backend.send_text = True, send_text


def test_a_stop_holds_on_a_new_connection():
    async def one(age, spoke, typed, sent, runs):
        async with Stage() as st:
            takes_text(st)
            await st.agent._on_event(LiveEvent("activity", active=True))
            await st.s.stop()
            st.agent.stopped_t -= 5
            if spoke:
                await st.agent._on_event(LiveEvent("activity", active=True))
                st.agent.opened_t -= 2
            if typed:
                assert await st.agent.typed("scroll down", st.agent.stops)
                await st.settle()
            await st.agent._on_event(moved(age, *(["scroll down"] if typed and not sent else [])))
            await st.agent._on_event(say("c1"))
            await st.settle()
            assert st.ran == (["c1"] if runs else []), (age, spoke, typed, sent)
            await st.agent._on_event(LiveEvent("activity", active=True))
            await st.agent._on_event(say("c2"))
            await st.settle()
            assert st.ran[-1] == "c2"
            await st.s.stop()
            await st.agent._on_event(moved(None))
            await st.agent._on_event(say("c3"))
            await st.settle()
            assert st.ran[-1] == "c2"

    async def run():
        async with asyncio.timeout(20):
            for case in [
                (None, False, False, False, False),
                (1, False, False, False, False),
                (8, True, False, False, False),  # the state is older than the stop
                (1, True, False, False, True),
                (3, True, False, False, False),  # it is older than what the user said since
                (None, True, False, False, True),
                (None, False, True, False, True),  # typed after the stop, the first it hears
                (None, False, True, True, False),  # gone with the old connection
                (1, False, True, False, False),  # an older turn may come first
            ]:
                await one(*case)

    asyncio.run(run())


@staged
async def test_a_second_typed_message_does_not_stop_the_first_ones_work(st):
    takes_text(st)
    await st.s.stop()
    await st.agent.typed("open the mail", st.agent.stops)
    st.says(say("mail1"))
    await st.settle()
    await st.agent.typed("then answer Anna", st.agent.stops)
    st.says(say("mail2"))
    await st.settle()
    assert st.ran == ["mail1", "mail2"]
    st.agent.owed_t -= 1
    st.says(LiveEvent("transcript_out", text="Open."), LiveEvent("turn_complete"), say("anna"))
    await st.settle()
    assert st.ran[2:] == ["anna"]
    st.says(LiveEvent("audio_out", audio=b"1"), LiveEvent("turn_complete"), say("more"))
    await st.settle()
    assert st.ran[3:] == []
    await st.agent.typed("one", st.agent.stops)
    await st.agent.typed("two", st.agent.stops)
    await st.s.stop()
    st.says(say("s1"), LiveEvent("turn_complete"), say("s2"))
    await st.settle()
    assert st.ran[3:] == []


@staged
async def test_a_reply_that_ends_silently_after_its_result_is_over(st):
    takes_text(st)
    await st.s.stop()
    await st.agent.typed("scroll down", st.agent.stops)
    st.says(say("reply"))
    await st.settle()
    st.agent.owed_t -= 1
    st.says(LiveEvent("turn_complete"), say("more"))
    await st.settle()
    assert st.ran == ["reply"]


@staged
async def test_a_new_connection_starts_a_new_request_and_refuses_parked_calls(st):
    st.says(LiveEvent("transcript_in", text="delete the report"))
    await st.settle()
    st.agent._parked = [(st.s.clock.now(), say("parked"))]
    st.says(moved(None), LiveEvent("transcript_in", text=" open the settings"))
    await st.settle()
    assert st.agent._about([]).task == "open the settings"
    # Left in time, the sentence goes on.
    st.says(LiveEvent("moved", dropped=False, state_age=1.0), LiveEvent("transcript_in", text=" and no more"))
    await st.settle()
    assert st.agent._about([]).task == "open the settings and no more"
    st.says(LiveEvent("moved", dropped=False, state_age=1.0))
    await st.settle()
    st.agent.said_t -= 10
    st.says(LiveEvent("transcript_in", text="thanks"))
    await st.settle()
    assert st.agent._about([]).task == "thanks"
    assert st.ran == [] and st.agent._parked == [] and st.cancelled() == ["parked"]


@staged
async def test_a_model_resumed_from_before_a_click_hears_that_it_ran(st):
    sent = []

    async def send_text(text):
        sent.append(text)

    st.agent.backend.send_text = send_text
    now = st.s.clock.now()
    st.agent._ran = [(now - 9, "click 1 1 (ok)"), (now - 2, "click 2 2 (ok)")]
    st.says(moved(1), moved(None))
    await st.settle()
    assert sent == []
    st.says(moved(5))
    await st.settle()
    assert len(sent) == 1 and "click 2 2" in sent[0] and "click 1 1" not in sent[0]
    await st.s.stop()
    st.says(moved(500))
    await st.settle()
    assert len(sent) == 1


@staged
async def test_the_label_stays_at_working_between_the_lines_of_a_call(st):
    labels, real = [], st.s.label

    async def label(value):
        labels.append(value)
        await real(value)

    st.s.label = label

    async def request(key, kind, timeout, **data):
        return {"cmd_id": key, "ok": True, "at": 1}

    st.s.request = request
    assert (await st.agent.tool_act(["press tab", "press enter"]))["ok"]
    assert labels == ["Working", "Working", "Listening"]
    assert "press tab (ok" in st.agent.backend.recap and "; press enter (ok" in st.agent.backend.recap
    assert len(st.agent._ran) == 2
    assert not (await st.agent.tool_act(["press tab", "nothing"]))["ok"]
    assert labels[3:] == ["Working", "Listening"]


@staged
async def test_the_client_is_told_of_a_loss_and_its_end(st):
    said = []
    emit = st.s.emit

    async def spy(kind, **data):
        if kind == "say":
            said.append(data["text"])
        await emit(kind, **data)

    st.s.emit = spy
    st.agent._shown = object()
    st.says(LiveEvent("transcript_in", text="open\nthe mail", final=True))
    st.says(moved(None))  # too short to tell
    await st.settle()
    assert said == [] and st.agent._shown is None
    assert "The user said last: open the mail" in st.agent.backend.recap and "do not repeat" in st.agent.backend.recap
    st.says(LiveEvent("reconnecting"), moved(None))
    await st.settle()
    assert said == ["Live lost its connection. Reconnecting\u2026", "Live is connected again."]
