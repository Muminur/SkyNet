"""Live in Drive: while its model decides the next step the label says
Thinking, so the person's own input is a takeover there too (the client goes by
the label). Offline: a fake backend, a local session."""

import asyncio

import pytest

from skynet.commands import Command, describe_command, parse_line, question_line
from skynet.config import Config
from skynet.decide.base import Answer
from skynet.decide.local import LocalDecider
from skynet.live import agent as live_agent
from skynet.live.base import LiveEvent
from skynet.safety.gate import SafetyGate
from skynet.server.session import Session
from test_live import tone
from test_live_stop import SPEECH, WORDS, Stage, staged

DONE = LiveEvent("turn_complete")


def act(cid):
    return LiveEvent("tool_call", call_id=cid, name="act", args={"lines": ["press tab"]})


@pytest.fixture(autouse=True)
def quick(monkeypatch):
    monkeypatch.setattr(live_agent, "SHOW_WAIT_S", 0.05)  # no picture comes here
    monkeypatch.setattr("skynet.server.session.scripted", lambda name: False)


def drive(st: Stage, mode: str = "drive") -> list[str]:
    """Live is in `mode`, at 100 s on the clock, and the client does each line:
    the labels from now on."""
    st.deaf()
    st.at(100.0)
    st.s.modes, st.s.mode, st.s.consent = {"dry-run", mode}, mode, True
    labels: list[str] = []
    emit = st.s.emit

    async def told(kind, **data):
        if kind == "computer.label.updated":
            labels.append(data["label"])
            # Not only once the picture for the model has come.
            assert data["label"] != "Thinking" or not st.answers, "too late"
        await emit(kind, **data)

    async def request(key, kind, timeout, **data):
        return True if kind == "confirm.request" else {"cmd_id": key, "ok": True, "at": 1}

    st.s.emit, st.s.request = told, request
    return labels


async def acts(st: Stage, cid: str, name: str = "act", line: str = "press tab") -> None:
    st.answers.clear()
    st.says(LiveEvent("tool_call", call_id=cid, name=name, args={"lines": [line]}))
    while not st.answers:
        await asyncio.sleep(0.01)
    await st.settle()


@pytest.mark.parametrize("over", [DONE, LiveEvent("interrupted"), SPEECH], ids=lambda e: e.kind)
def test_in_drive_the_label_says_thinking_while_the_model_decides_its_next_step(over):
    @staged
    async def go(st):
        labels = drive(st)
        for cid in ("c1", "c2"):
            await acts(st, cid)
            assert labels[-2:] == ["Listening", "Thinking"], labels
        labels.clear()
        # The model asks for something else: that is still the same work.
        st.says(LiveEvent("tool_call", call_id="c3", name="say", args={"text": "hi"}))
        await st.settle()
        assert labels == []
        st.at(101.0)
        st.says(over)
        await st.settle()
        assert labels == ["Listening"]

    go()


@staged
async def test_a_turn_that_only_drew_leaves_the_mouse_to_the_person(st):
    """Live draws a circle round Save and the person clicks Save: that must
    not cut off its answer. Once the turn has acted, a drawing is one step of it."""
    labels = drive(st)
    await acts(st, "d1", "draw", "circle 50 50 20")
    await acts(st, "d2", line='say "here"')
    assert "Thinking" not in labels
    await acts(st, "c1")
    await acts(st, "d3", "draw", "clear")
    assert labels[-2:] == ["Listening", "Thinking"]
    st.says(LiveEvent("audio_out", audio=b"\0\0"), DONE)
    await st.settle()
    await acts(st, "d4", "draw", "clear")
    assert labels[-1] == "Listening"
    await acts(st, "c2")
    await st.s.stop()
    st.at(100.5)
    st.hear(tone(0.04))
    st.says(DONE, WORDS)
    await st.settle()
    labels.clear()
    await acts(st, "d5", "draw", "clear")
    assert "Thinking" not in labels


@staged
async def test_a_new_connection_ends_the_label(st):
    labels = drive(st)
    await acts(st, "c1")
    labels.clear()
    st.says(LiveEvent("moved", state_age=0.0))
    await st.settle()
    assert labels == ["Listening"]


@staged
async def test_the_label_of_a_running_task_is_left_alone(st):
    labels = drive(st)
    await acts(st, "c1")
    st.s.job = asyncio.create_task(asyncio.sleep(60))  # delegated: it thinks now
    labels.clear()
    st.says(LiveEvent("audio_out", audio=b"\0\0"), DONE)
    await st.settle()
    assert labels == [] and st.s.status == "Thinking"
    st.agent.acted = True
    st.s.status = "Listening"
    await st.agent._decides()
    assert labels == [] and st.agent.deciding is None
    st.s.job.cancel()


@pytest.mark.parametrize("over", ["Paused", "Working", "Waiting for you"])
def test_no_other_label_is_replaced(over):
    @staged
    async def go(st):
        labels = drive(st)
        st.agent.acted, st.s.status = True, over
        await st.agent._decides()
        assert labels == [] and st.agent.deciding is None
        st.agent.deciding = 100.0
        await st.agent.decided()
        assert labels == [] and st.s.status == over

    go()


@pytest.mark.parametrize("when", ["closed", "stopping"])
def test_no_thinking_while_live_closes_or_stops(when):
    @staged
    async def go(st):
        labels = drive(st)
        st.agent.acted = True
        owner = st.agent if when == "closed" else st.s
        setattr(owner, when, True)
        await st.agent._decides()
        setattr(owner, when, False)
        assert labels == [] and st.agent.deciding is None

    go()


@staged
async def test_after_a_stop_nothing_of_the_decision_is_left(st):
    """Else the end of the old turn would take the label of what runs next."""
    labels = drive(st)
    await acts(st, "c1")
    await st.s.stop()
    assert st.agent.deciding is None and not st.agent.acted
    st.s.status = "Thinking"  # another program's question, say
    labels.clear()
    st.says(DONE)
    st.at(111.0)
    await st.settle()
    assert labels == [] and st.s.status == "Thinking"


@staged
async def test_a_call_that_runs_holds_the_quiet_end(st):
    """SkyNet is at work then, however long the model says nothing."""
    labels, go_on = drive(st), asyncio.Event()

    async def tool_find(target=""):
        await go_on.wait()
        return {"ok": True, "found": False}

    st.agent.tool_find = tool_find
    await acts(st, "c1")
    labels.clear()
    st.says(LiveEvent("tool_call", call_id="c2", name="find", args={"target": "Save"}))
    for t in (101.0, 112.0):
        st.at(t)
        for _ in range(20):
            await asyncio.sleep(0)
    assert labels == [] and st.agent.tasks
    go_on.set()
    await st.settle()
    assert labels == []  # its answer starts the wait again
    st.at(122.1)
    await st.settle()
    assert labels == ["Listening"]


class Hears(LocalDecider):
    """Finds nothing risky, and keeps what it was asked."""

    name = "hears"

    def __init__(self):
        self.texts: list[str] = []

    async def decide(self, questions, *, text="", images=(), state=None):
        self.texts.append(text)
        return [Answer(q.name, q.kind, score=0.0) for q in questions]


@pytest.mark.parametrize(
    "line, told, action",
    [
        ('double 640 315 (button "Cancel", harmless)', "double 640 315", "allow"),
        ("drag 1 2 3 4 (harmless)", "drag 1 2 3 4", "allow"),
        ("press x (harmless)", "press x", "allow"),
        ("hold x (harmless)", "hold x", "allow"),
        ("hold mouse left (harmless)", "hold mouse left", "allow"),
        # A note can still make the gate ask.
        ('double 640 315 (button "Delete")', "double 640 315", "confirm"),
        # This is no note: the decider has seen all of it.
        ("open Delete Pro", 'open "Delete Pro"', "allow"),
    ],
)
def test_the_risk_check_does_not_hear_the_models_note(line, told, action):
    cmd = parse_line(line, width=1280, height=720)
    assert isinstance(cmd, Command)
    decider = Hears()
    verdict = asyncio.run(SafetyGate(decider, mode="mutating").assess(cmd))
    assert decider.texts == [f"Proposed action: {told}"] and verdict.action == action


@staged
async def test_live_turned_off_meanwhile_ends_the_label(st):
    labels = drive(st)
    await acts(st, "c1")
    labels.clear()
    await st.s.live_stop()
    assert labels == ["Listening"]


@staged
async def test_the_end_of_the_turn_that_called_is_not_the_end_of_the_work(st):
    labels = drive(st)
    await acts(st, "c1")
    labels.clear()
    st.says(DONE)
    await st.settle()
    assert labels == []
    st.says(LiveEvent("audio_out", audio=b"\0\0"), DONE)
    await st.settle()
    assert labels == ["Listening"]


@staged
async def test_only_new_words_end_the_decision(st):
    """The words of the request can come after its first step, and the person
    can still be saying them."""
    labels = drive(st)
    st.hear(tone(0.04))
    await acts(st, "c1")
    labels.clear()
    st.at(100.2)
    st.hear(tone(0.04))
    st.says(WORDS)
    await st.settle()
    assert labels == []
    st.at(101.0)
    st.hear(tone(0.04))
    st.says(WORDS)
    await st.settle()
    assert labels == ["Listening"]


@staged
async def test_the_thinking_label_ends_after_ten_quiet_seconds(st):
    """Also when the model never says another word."""
    labels = drive(st)
    await acts(st, "c1")
    labels.clear()
    st.at(105.0)
    st.says(LiveEvent("transcript_out", text="Next"))
    await st.settle()
    st.at(114.9)
    await st.settle()
    assert labels == []
    st.at(115.1)
    await st.settle()
    assert labels == ["Listening"]


@pytest.mark.parametrize("mode", ["dry-run", "background", "guide"])
def test_outside_drive_no_thinking_label_is_sent(mode):
    @staged
    async def go(st):
        labels = drive(st, mode)
        await acts(st, "c1")
        assert "Thinking" not in labels

    go()


@staged
async def test_a_stop_while_the_model_decides_stays_paused(st):
    labels = drive(st)
    await acts(st, "c1")
    st.answers.clear()
    await st.s.stop()
    labels.clear()
    st.says(DONE, act("c2"))
    await st.settle()
    st.at(111.0)
    await st.settle()
    await st.s.live_stop()
    assert labels == [] and st.cancelled() == ["c2"] and st.s.status == "Paused"


@staged
async def test_a_stop_while_the_answer_waits_for_its_picture_stays_paused(st):
    labels = drive(st)
    st.says(act("c1"))
    while "Thinking" not in labels:
        await asyncio.sleep(0)
    assert st.answers == []
    await st.s.stop()
    await st.settle()
    assert labels[-2:] == ["Thinking", "Paused"] and st.quiet == ["c1"]


@staged
async def test_an_mcp_decide_leaves_the_label_of_live_alone(st):
    """Typing during another program's question is no takeover."""
    labels = drive(st)
    st.s.cfg.decider = "fake"
    question = {"name": "q", "kind": "predicate", "instructions": "Is a dialog open?"}
    await st.s.call("decide", questions=[question])
    assert labels == []
    await acts(st, "c1")
    labels.clear()
    await st.s.call("decide", questions=[question])
    assert labels == [] and st.s.status == "Thinking"


@pytest.mark.parametrize(
    "line, asked",
    [
        ('double 640 315 (button "Cancel")', "double 640 315"),
        ("drag 1 2 3 4 Cancel", "drag 1 2 3 4"),
        ("scroll 5 5 0 300 (list)", "scroll 5 5 0 300"),
        ('press enter (button "Cancel")', "press enter"),
        ("hold mouse right (x)", "hold mouse right"),
        ("hold shift, (x)", "hold shift"),
        ('hold mouse left (button "Save + Close")', "hold mouse left"),
        ("release shift (a+b)", "release shift"),
        ("type hi (x).", 'type "hi (x)."'),
        # All of this is typed.
        ('type hi (button "Cancel")', r'type "hi (button \"Cancel\")"'),
        ('type "a (b)"', 'type "a (b)"'),
        ("press ctrl + a", "press ctrl + a"),
        ("click 1 2 right", "click 1 2 right"),
    ],
)
def test_a_question_has_none_of_the_models_notes(line, asked):
    cmd = parse_line(line, width=1280, height=720)
    assert isinstance(cmd, Command)
    assert question_line(cmd) == asked and describe_command(cmd) == asked


def test_the_confirmation_names_what_skynet_found_and_not_what_the_model_wrote():
    async def run():
        s = Session(Config(decider="fake"))
        asked, s.cmd_id = [], "c1"

        async def request(key, kind, timeout, **data):
            asked.append(data["summary"])

        s.request = request
        from skynet.safety.gate import Verdict
        from skynet.server.dispatch import WireGate

        cmd = parse_line('double 640 315 (button "Cancel")', width=1280, height=720)
        gate = WireGate.__new__(WireGate)
        gate.s, gate.held = s, set()
        for reason in ('target is button "Delete"', "risk 0.90"):
            assert not await gate.ask(cmd, Verdict("confirm", reason))
        await s.close()
        assert asked == ['double 640 315 (button "Delete")', "double 640 315"]

    asyncio.run(run())
