"""Live in Drive: while its model decides the next step the label says
Thinking, so the person's own input is a takeover there too (the client goes by
the label). Offline: a fake backend, a local session."""

import asyncio

import pytest

from skynet.commands import Command, describe_command, parse_line, question_line
from skynet.config import Config
from skynet.live import agent as live_agent
from skynet.live.base import LiveEvent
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


async def acts(st: Stage, cid: str) -> None:
    st.answers.clear()
    st.says(act(cid))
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
