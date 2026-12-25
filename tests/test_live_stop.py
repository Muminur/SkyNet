"""Live mode: a stop means stop. No tool call that had not started runs after
it, nor one that comes later, until the user says or types something new.
Offline: a fake backend, a local session."""

import asyncio
import json

import pytest

from skynet.live.base import LiveEvent
from test_live import local_session, silence, tone


class Stage:
    """Live on with the fake backend; `ran` are the texts of the `say` tools
    that ran, `answers` the replies the model got."""

    def __init__(self):
        self.s, _ = local_session()
        self.ran: list[str] = []
        self.commands: asyncio.Queue = asyncio.Queue()
        self.answers: list[tuple[str, dict]] = []
        self.hold = asyncio.Event()  # the client takes a transcript only once this is set
        self.hold.set()

    async def __aenter__(self):
        async def emit(kind, **data):
            if kind == "say":
                self.ran.append(data["text"])
            elif kind == "computer.commands":
                self.commands.put_nowait(data["cmds"][0])
            elif kind == "live.transcript":
                await self.hold.wait()

        self.s.local, self.s.emit = False, emit
        await self.s.live_start()
        self.agent = self.s.live

        async def send_tool_result(call_id, name, result):
            self.answers.append((call_id, result))

        self.agent.backend.send_tool_result = send_tool_result
        return self

    async def __aexit__(self, *_):
        self.hold.set()
        await self.s.close()

    def says(self, *events):
        for ev in events:
            self.agent.backend.q.put_nowait(ev)

    async def settle(self):
        """Everything the model said is handled and its tools have ended."""
        inbox = getattr(self.agent, "inbox", None)
        for _ in range(200):
            await asyncio.sleep(0)
            if self.agent.backend.q.empty() and (inbox is None or inbox.empty()) and not self.agent.tasks:
                break
        for _ in range(5):
            await asyncio.sleep(0)
        assert not self.agent.tasks, "a tool still runs"

    def cancelled(self):
        """The ids answered since the last look; each one a stop's answer."""
        answers, self.answers[:] = list(self.answers), []
        for cid, r in answers:
            assert r["ok"] is False and r["error"].startswith("stopped by the user"), (cid, r)
        return [cid for cid, _ in answers]


def say(cid):
    return LiveEvent("tool_call", call_id=cid, name="say", args={"text": cid})


SPEECH = LiveEvent("activity", active=True)
WORDS = LiveEvent("transcript_in", text="click send", final=True)


def staged(test):
    """Run an async test with a Stage."""

    def run():
        async def go():
            async with asyncio.timeout(20), Stage() as st:
                await test(st)

        asyncio.run(go())

    run.__name__, run.__doc__ = test.__name__, test.__doc__
    return run


@staged
async def test_a_stop_drops_the_call_that_waits(st):
    st.says(say("c1"))
    await st.s.stop()
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["c1"]
    assert st.s.live is st.agent  # Live stays on


@staged
async def test_a_stop_cancels_the_running_call_and_drops_the_waiting_ones(st):
    st.says(LiveEvent("tool_call", call_id="c1", name="act", args={"lines": ["press enter"]}))
    await st.commands.get()  # it runs: the client never acknowledges the key
    second = LiveEvent("tool_call", call_id="c2", name="act", args={"lines": ["press tab"]})
    await st.agent._on_event(second)  # has its task, which has not begun
    st.says(say("c3"))
    await st.s.stop()
    await st.settle()
    assert st.ran == [] and st.commands.empty()
    assert sorted(st.cancelled()) == ["c1", "c2", "c3"]
    assert not st.s.turn_busy()


@staged
async def test_after_a_stop_no_call_runs_until_the_user_speaks(st):
    st.says(SPEECH, LiveEvent("activity", active=False))
    await st.settle()
    await st.s.stop()
    st.s.media(bytes([2]) + b"\0" * 12 + tone(0.04))
    st.says(
        say("late"),
        # None of these is the user saying something new: the words of what
        # they said before the stop, its end, the model talking.
        WORDS,
        LiveEvent("activity", active=False),
        LiveEvent("transcript_out", text="Sure"),
        LiveEvent("interrupted"),
        LiveEvent("turn_complete"),
        say("again"),
    )
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["late", "again"]
    st.says(SPEECH, say("new"))
    await st.settle()
    assert st.ran == ["new"] and st.answers == [("new", {"ok": True})]
    st.answers.clear()
    st.says(say("late"))  # delivered again: answered, and still never runs
    await st.settle()
    assert st.ran == ["new"] and st.cancelled() == ["late"]


@staged
async def test_what_waited_at_the_stop_is_not_new_input(st):
    """Speech that arrived before the stop and was not looked at yet."""
    st.hold.clear()
    st.says(LiveEvent("transcript_out", text="Sure"), SPEECH, say("old"))
    for _ in range(20):  # it all arrives; the events loop is held at the first
        await asyncio.sleep(0)
    await st.s.stop()
    st.says(say("late"))
    st.hold.set()
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["old", "late"]


@staged
async def test_without_speech_signals_a_transcript_counts_with_a_voice_after_the_stop(st):
    async def send_audio(pcm, rate):
        pass  # the fake would tell when speech starts

    st.agent.backend.send_audio = send_audio

    def hear(pcm):
        st.s.media(bytes([2]) + b"\0" * 12 + pcm)

    hear(tone(0.04))
    await st.s.stop()
    hear(silence(0.04))
    st.says(WORDS, say("late"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["late"]
    hear(tone(0.04))
    st.says(say("still"))
    await st.settle()
    assert st.cancelled() == ["still"], "a noise alone is no request"
    st.says(WORDS, say("new"))
    await st.settle()
    assert st.ran == ["new"]


@staged
async def test_typing_something_new_lets_live_act_again(st):
    async def typed(text, **data):
        try:
            event = {"type": "input.text.append", "data": {"text": text, **data}}
            await st.s.receive(json.dumps(event))
        except ValueError:
            pass  # an empty line

    await st.s.stop()
    await typed(" ")
    await typed("scroll down", replay=True)  # a History replay is not new
    st.says(say("late"))
    await st.agent._on_event(say("late2"))
    assert st.ran == [] and "late2" in st.cancelled()
    await st.s.stop()
    await typed("scroll down")
    await st.agent._on_event(say("new"))
    await asyncio.gather(*st.agent.tasks)
    assert st.ran == ["new"]
    await st.s.stop()


@staged
async def test_stopping_twice_or_with_nothing_to_stop_leaves_nothing_behind(st):
    before = asyncio.all_tasks()
    await st.s.stop()
    await st.s.stop()
    await st.settle()
    assert st.answers == []
    st.says(say("c1"))
    await st.s.stop()
    await st.s.stop()
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["c1"]  # answered once
    st.says(SPEECH, say("c2"))
    await st.settle()
    assert st.ran == ["c2"]
    assert asyncio.all_tasks() == before


@staged
async def test_a_stop_before_the_task_of_a_call_begins_is_not_missed(st):
    for name, args in [("say", {"text": "c1"}), ("task", {"op": "delegate", "text": "scroll down"})]:
        await st.agent._on_event(LiveEvent("tool_call", call_id=name, name=name, args=args))
        await st.s.stop()
        await st.settle()
        assert st.ran == [] and not st.s.tasks.list()
        assert st.cancelled() == [name]
        await st.agent._on_event(SPEECH)


@staged
async def test_the_models_own_task_stop_does_not_shut_it_out(st):
    """The user has just asked for something ("stop that and open the mail")."""
    st.says(LiveEvent("tool_call", call_id="c1", name="task", args={"op": "stop"}))
    await st.settle()
    st.says(say("c2"))
    await st.settle()
    assert st.ran == ["c2"]


@pytest.mark.parametrize("begun", [False, True])
def test_a_call_the_model_cancels_gets_no_answer(begun):
    @staged
    async def run(st):
        call = LiveEvent("tool_call", call_id="c1", name="act", args={"lines": ["press enter"]})
        await st.agent._on_event(call)
        if begun:
            await st.commands.get()
        await st.agent._on_event(LiveEvent("tool_cancel", args={"ids": ["c1"]}))
        await st.settle()
        assert st.answers == [] and st.commands.empty()

    run()
