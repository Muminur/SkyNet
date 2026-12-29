"""Live mode: a stop means stop. No tool call that had not started runs after
it, nor one that comes later, until the user says something new.
Offline: a fake backend, a local session."""

import asyncio
import json
from types import SimpleNamespace

import pytest

from skynet.live.base import LiveEvent
from skynet.live.gemini import GeminiLiveBackend
from skynet.live.openai import OpenAIRealtimeBackend
from skynet.live.qwen import QwenOmniBackend
from test_live import local_session, silence, tone


class Stage:
    """Live on with the fake backend; `ran` are the texts of the `say` tools
    that ran, `answers` the replies the model got."""

    def __init__(self):
        self.s, _ = local_session()
        self.ran: list[str] = []
        self.commands: asyncio.Queue = asyncio.Queue()
        self.answers: list[tuple[str, dict]] = []
        self.quiet: list[str] = []  # the ids answered without asking the model to go on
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
        self.agent.look_s = 0  # looks at the clock again without waiting

        async def send_tool_result(call_id, name, result, reply=True):
            self.answers.append((call_id, result))
            if not reply:
                self.quiet.append(call_id)

        self.agent.backend.send_tool_result = send_tool_result
        return self

    def at(self, t):
        """The session clock stands at `t`."""
        self.s.clock = SimpleNamespace(now=lambda: t)

    def deaf(self):
        """The fake model no longer tells when speech starts."""

        async def send_audio(pcm, rate):
            pass

        self.agent.backend.send_audio = send_audio

    def hear(self, pcm):
        self.s.media(bytes([2]) + b"\0" * 12 + pcm)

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
        for _ in range(20):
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
    st.deaf()
    st.at(100.0)
    st.hear(tone(0.04))
    await st.s.stop()
    st.hear(silence(0.04))
    st.says(WORDS, say("late"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["late"]
    # The rest of the sentence the stop fell into is not new, and neither is a
    # call of the turn that ran then.
    st.hear(tone(0.04))
    st.says(WORDS, say("late2"))
    await st.settle()
    assert st.cancelled() == ["late2"]
    st.at(101.0)
    st.hear(tone(0.04))
    st.says(WORDS, say("late3"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["late3"]
    st.says(LiveEvent("interrupted"), say("new"))
    await st.settle()
    assert st.ran == ["new"]


@staged
async def test_a_stop_forgets_the_voice_heard_before_it(st):
    st.deaf()
    st.at(100.0)
    await st.s.stop()
    st.hear(tone(0.04))
    await st.s.stop()
    st.says(WORDS, say("late"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["late"]


async def park(st):
    """The user has stopped and spoken again, and the model's call `c1` came
    before the words it is about."""
    st.deaf()
    st.at(99.0)
    await st.s.stop()
    st.at(99.5)
    st.hear(tone(0.04))
    st.at(100.0)
    st.says(say("c1"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == []  # it waits for the words


@staged
async def test_a_call_that_comes_while_the_user_speaks_is_older_than_that(st):
    """The user says "click Send", stops, "no, open the calendar": the call for the first
    comes while the user says the second, and never waits for its words."""
    st.deaf()
    st.at(100.0)
    await st.s.stop()
    for t in (100.2, 100.5):
        st.at(t)
        st.hear(tone(0.04))
    st.at(100.6)
    st.hear(silence(0.04))
    st.says(say("click Send"))
    await st.settle()
    st.says(WORDS)
    st.at(101.0)
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["click Send"]


@staged
async def test_an_interrupted_turn_takes_the_call_that_waits_with_it(st):
    """The model's turn was cut off, and the call was part of it."""
    await park(st)
    st.says(LiveEvent("interrupted"), WORDS)
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["c1"] and st.quiet == ["c1"]
    st.at(200.0)
    await st.settle()
    assert st.answers == []  # answered once


@staged
async def test_a_call_that_comes_before_its_words_runs_once(st):
    await park(st)
    st.says(say("c1"), say("c2"))  # c1: delivered again meanwhile
    st.at(102.9)
    await st.settle()
    assert st.answers == []
    st.says(WORDS)
    await st.settle()
    assert st.ran == ["c1", "c2"]
    st.says(WORDS)
    st.at(200.0)
    await st.settle()
    assert st.ran == ["c1", "c2"] and len(st.answers) == 2 and st.quiet == []


@staged
async def test_a_call_whose_words_never_come_is_refused_once(st):
    await park(st)
    st.says(say("c1"))  # delivered again meanwhile
    st.at(102.9)
    await st.settle()
    assert st.cancelled() == []
    st.at(103.0)
    await st.settle()
    assert st.cancelled() == ["c1"] and st.quiet == ["c1"]
    st.at(200.0)
    st.says(WORDS)  # too late for that call
    await st.settle()
    assert st.ran == [] and st.answers == []


@staged
async def test_words_after_the_limit_do_not_start_the_call(st):
    """The limit has passed when the words come, and nobody looked meanwhile."""
    await park(st)
    st.at(103.0)
    st.says(WORDS)
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["c1"]


@staged
async def test_a_stop_answers_a_call_that_waits_for_its_words(st):
    await park(st)
    await st.s.stop()
    assert st.cancelled() == ["c1"] and st.quiet == ["c1"]
    st.hear(tone(0.04))
    st.says(WORDS)
    await st.settle()
    st.at(200.0)
    await st.settle()
    assert st.ran == [] and st.answers == []


@staged
async def test_the_models_own_stop_answers_a_call_that_waits_for_its_words(st):
    """The user says "stop that" to Live: what it called before is off too."""
    await park(st)
    st.says(LiveEvent("tool_call", call_id="c2", name="task", args={"op": "stop"}))
    await st.settle()
    assert st.answers == [("c1", {"ok": False, "error": "stopped by the user"}), ("c2", {"ok": True})]
    st.says(WORDS)
    await st.settle()
    assert st.ran == []
    st.says(say("c3"))
    await st.settle()
    assert st.ran == ["c3"]


@staged
async def test_the_model_takes_back_a_call_that_waits_for_its_words(st):
    await park(st)
    st.says(LiveEvent("tool_cancel", args={"ids": ["c1"]}), WORDS)
    await st.settle()
    st.at(200.0)
    await st.settle()
    assert st.ran == [] and st.answers == []  # no answer to a call taken back
    st.says(say("c1"))
    await st.settle()
    assert st.ran == []  # delivered again


@staged
async def test_closing_live_drops_a_call_that_waits_for_its_words(st):
    await park(st)
    st.says(WORDS)
    await st.s.live_stop()
    st.at(200.0)
    await st.settle()
    assert st.ran == [] and st.answers == []


@staged
async def test_a_stop_while_waiting_calls_start_holds_them_back(st):
    """The words have come and one call has its answer; the stop finds the
    other calls neither waiting nor running."""
    await park(st)
    st.says(say("c2"))
    await st.settle()
    start = st.agent._call

    async def call(ev, arrived):
        if ev.call_id == "c2":
            await st.s.stop()
        await start(ev, arrived)

    st.agent._call = call
    st.says(WORDS)
    await st.settle()
    assert st.ran == [] and sorted(st.cancelled()) == ["c1", "c2"]


@staged
async def test_a_call_that_waits_is_older_than_speech_that_starts_now(st):
    await park(st)
    st.says(SPEECH, say("c2"))
    await st.settle()
    assert st.ran == ["c2"] and st.quiet == ["c1"]


@staged
async def test_a_quiet_microphone_does_not_shut_the_user_out(st):
    """Too quiet for `voiced`: words count without a voice from ten seconds
    after the stop."""
    st.deaf()
    st.at(100.0)
    await st.s.stop()
    st.hear(silence(0.04))
    st.at(109.9)
    st.says(WORDS, say("early"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["early"]
    st.at(110.0)
    st.says(say("before its words"))
    await st.settle()
    assert st.cancelled() == []
    st.says(WORDS)
    await st.settle()
    assert st.ran == ["before its words"]


@staged
async def test_nobody_asks_the_model_to_go_on_after_a_refusal(st):
    st.says(say("c0"))
    await st.s.stop()
    st.says(say("c1"), say("c1"))  # delivered again: the same answer, as quiet
    await st.settle()
    assert st.cancelled() == ["c0", "c1", "c1"] and st.quiet == ["c0", "c1", "c1"]
    st.says(SPEECH, say("c2"))
    await st.settle()
    assert st.ran == ["c2"] and len(st.quiet) == 3
    st.answers.clear()
    await st.agent._on_event(say("c3"))  # its task has not begun
    await st.s.stop()
    assert st.cancelled() == ["c3"] and st.quiet[3:] == ["c3"]


@pytest.mark.parametrize("backend", [OpenAIRealtimeBackend, QwenOmniBackend])
def test_a_dropped_call_gets_its_output_and_no_request_for_a_reply(backend):
    b, sent = backend(api_key="k"), []

    async def send(payload):
        sent.append(payload["type"])
        return True

    b._send = send
    asyncio.run(b.send_tool_result("c1", "say", {"ok": False}, reply=False))
    assert sent == ["conversation.item.create"]
    b.turns.call("", "c1")
    asyncio.run(b.send_tool_result("c1", "say", {"ok": True}))
    assert sent[1:] == ["conversation.item.create", "response.create"]


def test_gemini_gets_the_same_one_message_for_a_dropped_call():
    b, sent = GeminiLiveBackend(api_key="k"), []

    async def send_tool_response(responses):
        sent.append(responses)

    b.session = SimpleNamespace(send_tool_response=send_tool_response)
    asyncio.run(b.send_tool_result("c1", "say", {"ok": False}, reply=False))
    assert sent == [[{"id": "c1", "name": "say", "response": {"ok": False}}]]


@staged
async def test_typing_is_a_task_when_the_model_takes_no_text(st):
    """With a model that takes no text (the fake one, Qwen)."""
    st.says(say("old"))
    await st.s.stop()
    await st.s.receive(json.dumps({"type": "input.text.append", "data": {"text": "scroll down"}}))
    assert len(st.s.tasks.list()) == 1  # the task runs as ever
    st.says(say("late"))
    await st.settle()
    assert st.ran == [] and st.cancelled() == ["old", "late"]
    await st.s.stop()


@pytest.mark.parametrize("args", [{"op": "stop"}, {"op": "stop", "text": ""}])
def test_the_models_own_stop_always_gets_through(args):
    @staged
    async def run(st):
        await st.s.stop()
        await st.s.start("scroll down")  # from the app, meanwhile
        assert st.s.turn_busy()
        st.says(LiveEvent("tool_call", call_id="c1", name="task", args=args))
        await st.settle()
        assert st.answers == [("c1", {"ok": True})]
        assert not st.s.turn_busy()
        st.answers.clear()
        st.says(say("c2"))
        await st.settle()
        assert st.ran == [] and st.cancelled() == ["c2"]  # the gate stays shut

    run()


@staged
async def test_nothing_else_gets_through_as_a_stop(st):
    await st.s.stop()
    for i, (name, args) in enumerate(
        [
            ("task", {"op": "delegate", "text": "stop"}),
            ("task", {"op": "add", "text": "stop"}),
            ("task", {"op": "status"}),
            ("task", {"op": "Stop"}),
            ("task", {"op": ["stop"]}),
            ("task", {"text": "stop"}),
            ("task", {"op": "stop", "text": ["x"]}),
            ("task", {"op": "stop", "lines": ["press enter"]}),
            ("task", ["stop"]),
            ("act", {"op": "stop"}),
            ("act", {"op": "stop", "lines": ["press enter"]}),
        ]
    ):
        st.says(LiveEvent("tool_call", call_id=f"c{i}", name=name, args=args))
        await st.settle()
        assert st.cancelled() == [f"c{i}"], (name, args)
    assert not st.s.tasks.list()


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
