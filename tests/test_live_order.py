"""Live mode: the calls of a model run in the order it gave them, one response
is asked for at a time, and a user stop ends all of that. The same cases as in
live.rs and live_backends.rs. Offline: a fake backend, a scripted socket."""

import asyncio
import json
from io import BytesIO
from types import SimpleNamespace

from PIL import Image

from skynet.live import agent as live_agent
from skynet.live import openai
from skynet.live.agent import KEEP, MAX_REFUSED, NOT_RUN, STOPPED
from skynet.live.base import LiveEvent
from skynet.live.gemini import GeminiLiveBackend
from skynet.live.openai import MAX_RETRIES, TAG, OpenAIRealtimeBackend, Turns
from skynet.live.qwen import QwenOmniBackend
from skynet.types import Frame
from test_live import tone
from test_live_stop import SPEECH, say, staged

DONE = LiveEvent("turn_complete")
BUSY = {"code": "conversation_already_has_active_response", "message": "x"}


def call(cid, name, args, batch=0, asked=""):
    return LiveEvent("tool_call", call_id=cid, name=name, args=args, batch=batch, asked=asked)


def talk(cid, batch=0, asked=""):
    return call(cid, "say", {"text": cid}, batch, asked)


def acknowledge(st, cmd):
    st.s.resolve(cmd["cmd_id"], {"cmd_id": cmd["cmd_id"], "ok": True, "at": 1.0})


async def quiet_loop():
    for _ in range(50):
        await asyncio.sleep(0)


# ------------------------------------------------------------ the calls of a model


@staged
async def test_calls_run_in_the_order_the_model_gave_them(st):
    for batches in ((1, 1, 1), (2, 3, 4)):
        for b, key in zip(batches, "abc", strict=True):
            st.says(call(f"{key}{b}", "act", {"lines": [f"press {key}"]}, b))
        lines = []
        for _ in range(3):
            cmd = await st.commands.get()
            await quiet_loop()
            assert st.commands.empty()  # the next one waits for this one
            lines.append(cmd["line"][:7])
            acknowledge(st, cmd)
        await asyncio.gather(*st.agent.tasks)
        assert lines == ["press a", "press b", "press c"]
        assert [cid[0] for cid, _ in st.answers] == ["a", "b", "c"]
        st.answers.clear()


@staged
async def test_a_call_waits_for_the_one_before_it_whatever_it_is(st):
    # Neither `say` nor `check` takes the lock of `act`: only the order holds them back.
    async def check(question):
        st.ran.append(question)
        return {"ok": True}

    st.agent.tool_check = check
    st.says(call("c1", "act", {"lines": ["press enter"]}, 1), talk("c2", 1), call("c3", "check", {"question": "c3"}, 2))
    cmd = await st.commands.get()
    await quiet_loop()
    assert st.ran == [] and st.answers == []
    acknowledge(st, cmd)
    await asyncio.gather(*st.agent.tasks)
    assert st.ran == ["c2", "c3"] and st.answers[0][0] == "c1"


@staged
async def test_a_failed_call_takes_the_rest_of_its_turn_with_it(st):
    fails = asyncio.Event()

    async def act(lines):
        await fails.wait()
        return {"ok": False, "error": "no such button"}

    st.agent.tool_act = act
    st.says(call("c1", "act", {"lines": ["click 5 5"]}, 1), talk("c2", 1), talk("c3", 2))
    await quiet_loop()
    assert st.ran == ["c3"]  # c2 does not go ahead of an action that may still fail
    fails.set()
    await st.settle()
    assert st.ran == ["c3"]
    assert dict(st.answers)["c2"] == NOT_RUN and st.quiet == []
    # "Stop that and say hi": the failure was before the stop.
    st.says(call("c4", "nonsense", {}, 3), call("c5", "task", {"op": "stop"}, 3), talk("hi", 3))
    await st.settle()
    assert st.ran == ["c3", "hi"]


@staged
async def test_the_models_own_stop_ends_only_what_came_before_it(st):
    st.says(call("c1", "act", {"lines": ["press enter"]}, 1))
    await st.commands.get()
    st.says(talk("before", 1), call("c4", "task", {"op": "stop"}, 3), talk("after", 3))
    await st.settle()
    assert st.ran == ["after"]
    assert dict(st.answers) == {"c1": STOPPED, "before": STOPPED, "c4": {"ok": True}, "after": {"ok": True}}


@staged
async def test_a_user_stop_drops_the_calls_that_wait_their_turn(st):
    st.says(call("c1", "act", {"lines": ["press enter"]}, 1, "new"))
    await st.commands.get()
    st.says(talk("c2", 1, "new"), call("c3", "act", {"lines": ["press tab"]}, 2, "new"), talk("c4", 2, "new"))
    await quiet_loop()
    await st.s.stop()
    await st.settle()
    assert st.ran == [] and st.commands.empty()
    assert sorted(st.cancelled()) == ["c1", "c2", "c3", "c4"]
    assert len(st.quiet) == 4  # nobody asks the model to go on
    assert not st.agent._runs and not st.s.turn_busy()


@staged
async def test_the_ids_of_a_response_decide_not_the_gate(st):
    await st.s.stop()
    st.says(talk("old", asked="old"), talk("typed", asked="new"))
    await st.settle()
    assert st.ran == ["typed"]
    st.answers.remove(("typed", {"ok": True}))
    st.says(SPEECH, talk("old2", asked="old"), call("old3", "task", {"op": "stop"}, asked="old"))
    await st.settle()
    assert st.ran == ["typed"] and st.cancelled() == ["old", "old2", "old3"]
    # New when it came, and the stop is newer.
    st.agent.inbox.put_nowait((st.agent.stops, talk("c1", asked="new")))
    await st.s.stop()
    await st.settle()
    assert st.ran == ["typed"] and st.cancelled() == ["c1"]


async def type_text(st, text):
    await st.s.receive(json.dumps({"type": "input.text.append", "data": {"text": text}}))


@staged
async def test_typing_after_a_stop_wakes_live_for_the_reply(st):
    typed = []

    async def send_text(text):
        typed.append(text)

    st.agent.backend.takes_text, st.agent.backend.send_text = True, send_text
    st.says(say("old"))
    await st.s.stop()
    st.says(say("late"))  # of a turn from before the stop, which has not ended
    await st.settle()
    await type_text(st, "scroll down")
    assert typed == ["scroll down"] and not st.s.tasks.list()  # not done twice
    assert st.s.status == "Listening"
    st.says(say("late2"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["old", "late", "late2"]
    st.says(DONE, say("new"), DONE, say("new2"))  # the reply goes on with the result
    await st.settle()
    assert st.ran == ["new", "new2"]
    st.answers.clear()
    st.says(LiveEvent("audio_out", audio=b"Done"), LiveEvent("transcript_out", text="Done"), DONE, say("more"))
    await st.settle()
    assert st.ran == ["new", "new2"] and st.cancelled() == ["more"]  # the reply is over
    # A stop after the words wins, whether they were looked at or not.
    await type_text(st, "scroll up")
    await st.settle()
    await st.s.stop()
    await type_text(st, "scroll left")
    await st.s.stop()
    st.says(say("stopped"))
    await st.settle()
    assert st.ran == ["new", "new2"] and st.cancelled() == ["stopped"]
    # And one that came before they went out drops them.
    typed.clear()
    assert await st.agent.typed("scroll right", st.agent.stops - 1)
    assert typed == [] and st.s.status == "Paused"


def takes_text(st):
    async def send_text(text):
        pass

    st.agent.backend.takes_text, st.agent.backend.send_text = True, send_text


@staged
async def test_typed_words_wait_for_the_reaction_to_a_stopped_call(st):
    """Gemini's answer to "stopped by the user" may be a turn of its own."""
    takes_text(st)
    st.at(100.0)
    st.says(call("c1", "act", {"lines": ["press enter"]}, 1), DONE)
    await st.commands.get()
    await quiet_loop()
    await st.s.stop()
    await type_text(st, "scroll down")
    st.says(say("reaction"), DONE, say("reply"))
    await st.settle()
    assert st.ran == ["reply"]
    st.answers.remove(("reply", {"ok": True}))
    assert st.cancelled() == ["c1", "reaction"]
    # The words go on with a reply that is allowed already.
    st.says(DONE)
    await type_text(st, "and up")
    st.says(say("reply2"))
    await st.settle()
    assert st.ran == ["reply", "reply2"]
    # A call refused at once: the end of its own turn comes after the answer.
    st.answers.clear()
    await st.s.stop()
    st.says(say("late"), DONE)
    await st.settle()
    await type_text(st, "scroll left")
    st.says(say("reaction2"), DONE, say("reply3"))
    await st.settle()
    assert st.ran == ["reply", "reply2", "reply3"]
    # Long after it no reaction is to come.
    await st.s.stop()
    st.says(say("late2"), DONE)
    await st.settle()
    st.at(111.0)
    await type_text(st, "scroll right")
    st.says(say("reply4"))
    await st.settle()
    assert st.ran == ["reply", "reply2", "reply3", "reply4"]


@staged
async def test_the_reply_to_typed_words_ends_whatever_was_in_it(st):
    takes_text(st)
    audio, text = LiveEvent("audio_out", audio=b"x"), LiveEvent("transcript_out", text="Done")
    # Nothing at all, its words alone, and nothing after a call's own end.
    for i, reply in enumerate(([], [text], [say("c"), DONE], [say("d"), DONE, text])):
        await st.s.stop()
        st.agent.owed_t = None
        await type_text(st, "scroll down")
        st.says(*reply, DONE)
        await st.settle()
        st.answers.clear()
        st.says(say(f"more{i}"))
        await st.settle()
        assert st.cancelled() == [f"more{i}"], reply
        st.says(DONE)
        await st.settle()
    assert st.ran == ["c", "d"]
    # The end of the turn the words cut off is not the end of the reply.
    st.says(audio)
    await st.settle()
    await st.s.stop()
    await type_text(st, "scroll down")
    st.says(LiveEvent("interrupted"), DONE, say("reply"))
    await st.settle()
    assert st.ran == ["c", "d", "reply"]


@staged
async def test_a_backend_with_response_ids_needs_no_gate_for_typed_words(st):
    assert OpenAIRealtimeBackend.response_ids and not getattr(GeminiLiveBackend, "response_ids", False)
    takes_text(st)
    st.agent.backend.response_ids = True
    await st.s.stop()
    await type_text(st, "scroll down")
    st.says(talk("unannounced"), talk("reply", asked="new"))
    await st.settle()
    assert st.ran == ["reply"]


@staged
async def test_a_noise_before_a_stop_is_no_older_request(st):
    takes_text(st)  # (the fake model answers a text by itself)
    st.deaf()
    st.at(100.0)
    st.hear(tone(0.04))
    st.says(LiveEvent("audio_out", audio=b"x"), DONE, LiveEvent("transcript_out", text="late"))
    await st.settle()
    await st.s.stop()
    st.at(103.0)
    await type_text(st, "scroll down")
    st.says(say("reply"))
    await st.settle()
    assert st.ran == ["reply"]


@staged
async def test_a_stop_does_not_wait_for_typed_words_to_go_out(st):
    never = asyncio.Event()

    async def send_text(text):
        await never.wait()

    st.agent.backend.takes_text, st.agent.backend.send_text = True, send_text
    await st.s.stop()
    st.s.connected = True  # there is a read loop
    async with asyncio.timeout(5):
        await type_text(st, "scroll down")
        await st.s.stop()
    never.set()
    await quiet_loop()
    assert not st.s.tasks.list()


@staged
async def test_words_that_do_not_reach_the_model_are_a_task(st):
    async def send_text(text):
        raise OSError("gone")

    st.agent.backend.takes_text, st.agent.backend.send_text = True, send_text
    await st.s.stop()
    await type_text(st, "scroll down")
    assert len(st.s.tasks.list()) == 1
    await st.s.stop()


@staged
async def test_a_model_that_goes_on_after_a_stop_is_turned_off(st):
    ends, emit = [], st.s.emit

    async def told(kind, **data):
        if kind == "live.state":
            ends.append(data)
        await emit(kind, **data)

    st.s.emit = told
    await st.s.stop()
    for i in range(MAX_REFUSED):
        assert st.s.live is not None, i
        st.says(say(f"c{i}"))
        await quiet_loop()
    assert st.s.live is None and st.ran == []
    assert ends[0]["on"] is False and "after your stop" in ends[0]["error"]


@staged
async def test_calls_that_waited_for_words_and_its_own_stop_count_too(st):
    st.deaf()
    st.at(100.0)
    await st.s.stop()
    for i in range(MAX_REFUSED):
        st.at(120.0 + 10 * i)
        st.says(say(f"c{i}"), call(f"s{i}", "task", {"op": "stop"}))
        assert st.s.live is not None, i
        await quiet_loop()
        # The model's own stop has answered it, or the limit does.
        st.says(say(f"d{i}"))
        await quiet_loop()
        st.at(124.0 + 10 * i)
        st.says(LiveEvent("usage"))
        await quiet_loop()
        if i < MAX_REFUSED - 1:
            assert st.agent.refused == i + 1
    assert st.s.live is None and st.ran == []


@staged
async def test_the_model_sees_what_it_did_before_it_hears_the_result(st):
    sent, now = [], [100.0]
    st.s.clock = SimpleNamespace(now=lambda: now[0])

    async def send_frame(frame, note=""):
        sent.append(len(st.answers))
        return True

    st.agent.backend.send_frame = send_frame
    st.says(call("c1", "act", {"lines": ["press enter"]}, 1), talk("c2", 1))
    acknowledge(st, await st.commands.get())
    await quiet_loop()
    assert [cid for cid, _ in st.answers] == ["c1"]  # c2, the turn's last call, waits for a frame
    buf = BytesIO()
    Image.new("RGB", (64, 64), "white").save(buf, "JPEG")
    st.s.ring.push(Frame(buf.getvalue(), 64, 64, t=101.0))
    await asyncio.gather(*st.agent.tasks)
    assert sent == [1] and len(st.answers) == 2


def test_histories_do_not_grow_for_good():
    items: list = []
    for i in range(3 * KEEP):
        live_agent._keep(items, i)
    assert len(items) <= KEEP and items[-1] == 3 * KEEP - 1


# ------------------------------------------------------- one response at a time


def test_one_reply_is_asked_for_after_the_response_and_all_its_calls():
    t = Turns()
    assert t.created({"id": "r1", "metadata": None}, 0) is None
    assert t.call("r1", "c1") == (1, "new")
    t.answered("c1", True, 0)
    assert t.due(0) is None  # r1 still runs
    assert t.call("r1", "c2") == (1, "new")
    t.done("r1")
    assert t.due(0) is None  # c2 has no answer
    t.answered("c2", True, 0)
    tag = t.due(0)
    assert tag and t.due(0) is None  # asked once
    t.text(0)
    assert t.due(0) is None  # the one asked for has not begun
    t.created({"id": "r2", "metadata": {TAG: tag}}, 0)
    t.done("r2")
    assert t.due(0)
    t.text(0)
    assert t.due(9.9) is None and t.due(10)  # a server that never starts it


def test_the_answer_to_speech_is_not_asked_for_again():
    t = Turns()
    t.created({"id": "r1", "metadata": None}, 0)
    t.call("r1", "c1")
    t.speech(True, 0)
    t.done("r1")
    t.answered("c1", True, 0.01)
    assert t.due(0.02) is None  # the user speaks
    t.speech(False, 0.5)
    assert t.due(0.51) is None  # the server is about to answer
    t.created({"id": "r2", "metadata": None}, 0.52)
    t.done("r2")
    assert t.due(0.53) is None
    t.call("r2", "c2")
    t.speech(True, 0.6)
    t.answered("c2", True, 0.61)
    t.speech(False, 0.7)
    assert t.due(3.6) is None and t.due(3.7)  # it did not answer after all


def test_a_refused_request_is_made_again_after_the_running_response():
    t = Turns()
    t.text(0)
    assert t.due(0)
    assert t.error(BUSY, 0) and t.due(0) is None
    t.done("whatever ran")
    assert t.due(0)
    assert t.stop(1) is None
    assert t.error(BUSY, 0)
    t.done("")
    assert t.due(0) is None  # what it was for is off


def failing(t, how, now):
    """The request `t` just made fails: refused, never begun, or begun and failed."""
    if how == "refused":
        assert not t.error({"code": "server_error", "event_id": t.ask.tag}, now)
    elif how == "failed":
        t.created({"id": "r", "metadata": {TAG: t.ask.tag}}, now)
        t.done("r", True, now)
    else:
        now += openai.ASK_WAIT_S
    return now


def test_a_request_that_fails_is_made_again_a_few_times():
    for how in ("refused", "silent", "failed"):
        t, now, tags = Turns(), 0.0, set()
        t.created({"id": "r1", "metadata": None}, 0)
        t.call("r1", "c1")
        t.answered("c1", True, 0)
        t.done("r1")
        while (tag := t.due(now)) is not None:  # and nothing new is wanted meanwhile
            tags.add(tag)
            now = failing(t, how, now)
            if how != "silent" and len(tags) <= MAX_RETRIES:
                assert t.due(now) is None, how  # not at once
            now += 60
        assert len(tags) == 1 + MAX_RETRIES, how
        t.text(now)  # and it goes on with what is new
        assert t.due(now), how

        # One that works ends the count, and nothing is asked for twice.
        now = failing(t, how, now) + 60
        t.created({"id": "r2", "metadata": {TAG: t.due(now)}}, now)
        t.done("r2")
        assert t.due(now + 60) is None and t.tries == 0, how

        # What a stop came after is off.
        t.text(now)
        assert t.due(now)
        t.stop(1)
        assert t.due(failing(t, how, now) + 60) is None, how


def test_the_answer_to_speech_also_answers_a_request_that_was_refused():
    t = Turns()
    t.text(0)
    t.speech(False, 1)
    assert t.due(4)
    t.speech(True, 4.1)
    t.speech(False, 5)
    t.created({"id": "r1", "metadata": None}, 5.1)
    assert t.error(BUSY, 5.2)
    t.done("r1")
    assert t.due(60) is None


def test_only_qwen_may_leave_the_metadata_out():
    assert OpenAIRealtimeBackend(api_key="k").turns.tagless is False
    assert QwenOmniBackend(api_key="k").turns.tagless is True
    for tagless in (False, True):
        t = Turns(tagless)
        t.stop(1)
        t.text(0)
        assert t.due(0)
        assert t.created({"id": "r1"}, 0) == (None if tagless else "r1")


def test_a_stop_ages_every_response_asked_for_before_it():
    t = Turns()
    t.created({"id": "r1", "metadata": None}, 0)
    t.call("r1", "c1")
    t.call("r1", "c2")
    t.answered("c1", True, 0)
    assert t.stop(1) == "r1"
    t.answered("c2", True, 0)
    t.done("r1")
    assert t.due(60) is None  # no held request outlives the stop
    assert t.created({"id": "r2", "metadata": None}, 0) == "r2"
    assert t.call("r2", "c3")[1] == "old"
    t.done("r2")
    t.speech(True, 0)
    assert t.call("r1", "c4")[1] == "old"  # also once the user speaks
    assert t.created({"id": "r3", "metadata": None}, 0) is None
    assert t.call("r3", "c5")[1] == "new"
    t.answered("c5", True, 0)
    t.done("r3")
    tag = t.due(0)
    assert t.stop(2) is None  # before the one asked for begins
    assert t.created({"id": "r4", "metadata": {TAG: tag}}, 0) == "r4"
    t.done("r4")
    t.text(0)
    tag = t.due(0)
    assert t.created({"id": "r5", "metadata": None}, 0) == "r5"  # an older one of the server
    assert t.created({"id": "r6", "metadata": {TAG: tag}}, 0) is None
    assert t.call("r6", "c6")[1] == "new"


def test_openai_holds_its_request_and_cancels_at_a_stop():
    async def go():
        b, sent, says = OpenAIRealtimeBackend(api_key="k"), [], asyncio.Queue()

        class Socket:
            async def send(self, text):
                sent.append(json.loads(text))

            async def recv(self):
                return json.dumps(await says.get())

        b._ws = Socket()
        out: asyncio.Queue = asyncio.Queue()

        async def read():
            async for ev in b.events():
                out.put_nowait(ev)

        def kinds():
            return [m["type"] for m in sent]

        reader = asyncio.create_task(read())
        says.put_nowait({"type": "response.created", "response": {"id": "r1", "metadata": None}})
        item = {"type": "function_call", "status": "completed", "call_id": "c1", "name": "say", "arguments": "{}"}
        says.put_nowait({"type": "response.output_item.done", "response_id": "r1", "item": item})
        ev = await out.get()
        assert (ev.call_id, ev.batch, ev.asked) == ("c1", 1, "new")
        await b.send_tool_result("c1", "say", {"ok": True})
        await quiet_loop()
        assert kinds() == ["conversation.item.create"]
        says.put_nowait({"type": "response.done", "response": {"id": "r1", "status": "completed"}})
        await quiet_loop()
        assert kinds()[1:] == ["response.create"]
        meta = sent[-1]["response"]["metadata"]
        says.put_nowait({"type": "response.created", "response": {"id": "r2", "metadata": meta}})
        await quiet_loop()
        b.mark_stop(1)
        await quiet_loop()
        assert sent[2:] == [{"type": "response.cancel", "response_id": "r2"}]
        reader.cancel()
        await asyncio.gather(reader, return_exceptions=True)

    asyncio.run(go())


def test_a_request_held_back_for_speech_nobody_answers_still_goes_out(monkeypatch):
    monkeypatch.setattr(openai, "VAD_WAIT_S", 0.1)

    async def go():
        b, sent, says = OpenAIRealtimeBackend(api_key="k"), [], asyncio.Queue()

        async def send(payload):
            sent.append(payload["type"])
            return True

        async def recv():
            return json.dumps(await says.get())

        async def read():
            async for _ in b.events():
                pass

        b._send, b._ws = send, SimpleNamespace(recv=recv)
        b.turns.call("", "c1")
        says.put_nowait({"type": "input_audio_buffer.speech_started"})
        says.put_nowait({"type": "input_audio_buffer.speech_stopped"})
        reader = asyncio.create_task(read())
        await quiet_loop()  # it reads on, and the server says no more
        await b.send_tool_result("c1", "say", {"ok": True})
        assert sent == ["conversation.item.create"]
        async with asyncio.timeout(5):
            while len(sent) < 2:
                await asyncio.sleep(0.05)
        assert sent[1:] == ["response.create"]
        reader.cancel()
        await asyncio.gather(reader, return_exceptions=True)

    asyncio.run(go())
