"""Live mode: a forgotten Live turns itself off (Config.live_idle_s), and only
a person, or work that runs, keeps it on. Offline: a fake backend, a local
session."""

import asyncio
from unittest.mock import patch

import pytest

from skynet import config
from skynet.config import Config, ConfigError, load_config
from skynet.live.base import LiveEvent
from test_live import silence, tone
from test_live_stop import SPEECH, WORDS, Stage, say

WHY = "nobody talked to it for {}, so it turned itself off. Your microphone and screen are no longer shared."
LIMIT = Config().live_idle_s


class IdleStage(Stage):
    """`states` are the live.state events since Live came on. `on` is when it did."""

    async def __aenter__(self):
        await super().__aenter__()
        self.states: list[dict] = []
        emit = self.s.emit

        async def told(kind, **data):
            if kind == "live.state":
                self.states.append(data)
            await emit(kind, **data)

        self.s.emit = told
        assert self.agent.last_used_t == self.agent.metrics.started_t > 0
        self.on = self.agent.last_used_t = 1000.0
        self.after(0)
        return self

    def after(self, seconds):
        self.at(self.on + seconds)

    async def is_on(self):
        for _ in range(30):
            await asyncio.sleep(0)
        return self.s.live is self.agent


def staged(test):
    """Run an async test with an IdleStage."""

    def run():
        async def go():
            async with asyncio.timeout(20), IdleStage() as st:
                await test(st)

        with patch("skynet.live.agent.IDLE_LOOK_S", 0):  # looks at the clock again without waiting
            asyncio.run(go())

    run.__name__, run.__doc__ = test.__name__, test.__doc__
    return run


@staged
async def test_a_forgotten_live_turns_itself_off(st):
    assert LIMIT == 600
    st.after(LIMIT - 1)
    assert await st.is_on()
    st.after(LIMIT)
    assert not await st.is_on()
    assert st.states == [{"on": False, "provider": "fake:fixture", "error": WHY.format("10 minutes")}]
    assert all(t.done() for t in st.agent.loops), "something of it still runs"


@pytest.mark.parametrize(
    ("limit", "time"),
    [(2, "2 seconds"), (89, "89 seconds"), (90, "2 minutes"), (150, "2 minutes"), (3600, "60 minutes")],
)
def test_the_reason_names_the_time_as_the_rust_brain_does(limit, time):
    @staged
    async def run(st):
        st.s.cfg.live_idle_s = float(limit)
        st.after(limit)
        assert not await st.is_on()
        assert st.states[0]["error"] == WHY.format(time)

    run()


@pytest.mark.parametrize("ev", [SPEECH, LiveEvent("activity", active=False), WORDS, LiveEvent("interrupted")])
def test_speech_starts_the_wait_again(ev):
    @staged
    async def run(st):
        st.after(LIMIT - 1)
        st.says(ev)
        await st.settle()
        st.after(2 * LIMIT - 2)
        assert await st.is_on()
        st.after(2 * LIMIT - 1)
        assert not await st.is_on()

    run()


@staged
async def test_words_that_wait_to_be_looked_at_count(st):
    """The events loop is held up, and somebody talks."""
    st.hold.clear()
    st.says(LiveEvent("transcript_out", text="Sure"))
    assert await st.is_on()
    st.after(LIMIT - 1)
    st.says(SPEECH)
    assert await st.is_on()
    st.after(LIMIT + 1)
    assert await st.is_on()


@staged
async def test_typed_words_start_the_wait_again(st):
    st.agent.backend.takes_text = True
    await st.s.stop()
    st.after(LIMIT - 1)
    assert await st.agent.typed("click send", st.agent.stops)
    st.after(LIMIT + 1)
    assert await st.is_on()


@staged
async def test_live_does_not_turn_off_while_typed_words_are_on_their_way(st):
    """They would be lost: neither Live nor a task would do them."""
    sent = asyncio.Event()

    async def send_text(text):
        await sent.wait()

    st.agent.backend.takes_text, st.agent.backend.send_text = True, send_text
    await st.s.stop()
    st.after(LIMIT - 1)
    typing = asyncio.create_task(st.agent.typed("click send", st.agent.stops))
    assert await st.is_on()
    st.after(LIMIT + 1)
    assert await st.is_on()
    sent.set()
    assert await typing


@staged
async def test_the_room_is_not_in_the_next_push_to_talk(st):
    """The client streams its microphone until it hears that Live is off."""
    close = st.agent.backend.close

    async def slow():
        st.hear(tone(0.04))
        await close()

    st.agent.backend.close = slow
    st.after(LIMIT)
    assert not await st.is_on()
    assert st.states and st.s.audio == b"" and st.s.early is None


@staged
async def test_noise_in_the_room_does_not_keep_live_on(st):
    """The microphone is loud, and the provider hears nobody speak."""
    st.deaf()
    st.after(LIMIT - 1)
    for pcm in (tone(0.04), silence(0.04), tone(0.04)):
        st.hear(pcm)
    assert await st.is_on()
    st.after(LIMIT)
    assert not await st.is_on()


@staged
async def test_what_the_model_or_the_provider_says_does_not_keep_live_on(st):
    st.after(LIMIT - 1)
    st.says(
        LiveEvent("transcript_out", text="Still here"),
        LiveEvent("audio_out", audio=b"\0\0"),
        LiveEvent("turn_complete"),
        LiveEvent("usage"),
        LiveEvent("error", text="busy"),
        LiveEvent("tool_cancel", args={"ids": ["c9"]}),
        LiveEvent("reconnecting"),
        LiveEvent("moved"),
    )
    await st.settle()
    assert st.s.live is st.agent
    st.after(LIMIT)
    assert not await st.is_on()


@staged
async def test_a_call_that_starts_begins_the_wait_again(st):
    st.after(LIMIT - 1)
    st.says(say("c1"))
    await st.settle()
    assert st.ran == ["c1"]
    st.after(LIMIT + 1)
    assert await st.is_on()
    st.after(2 * LIMIT - 2)
    st.says(say("c1"))  # delivered again: it does not run, so it is no use
    await st.settle()
    assert st.ran == ["c1"]
    st.after(2 * LIMIT)
    assert not await st.is_on()


@staged
async def test_a_refused_call_does_not_keep_live_on(st):
    st.says(SPEECH)  # the provider's own signal, so no call waits for words
    await st.settle()
    await st.s.stop()
    st.after(LIMIT - 1)
    # Its `task stop` runs while the others are refused, and opens nothing.
    stops = LiveEvent("tool_call", call_id="c2", name="task", args={"op": "stop"})
    st.says(say("c1"), LiveEvent("interrupted"), stops, say("c3"))
    await st.settle()
    assert st.ran == [] and sorted(cid for cid, _ in st.answers) == ["c1", "c2", "c3"]
    st.after(LIMIT + 1)
    assert not await st.is_on()


@staged
async def test_a_call_that_waits_for_words_does_not_keep_live_on(st):
    st.deaf()
    await st.s.stop()
    st.after(LIMIT - 5)
    st.hear(tone(0.04))
    st.after(LIMIT - 4)
    st.says(say("c1"))
    assert await st.is_on() and st.agent._parked
    st.after(LIMIT)  # refused by now: its words did not come
    assert not await st.is_on() and st.ran == []


@pytest.mark.parametrize("what", ["call", "task"])
def test_a_running_task_holds_the_wait(what):
    @staged
    async def run(st):
        over = asyncio.Event()
        if what == "task":
            st.s.job = asyncio.create_task(over.wait())
        else:

            async def tool_say(text=""):
                await over.wait()
                return {"ok": True}

            st.agent.tool_say = tool_say
            st.says(say("c1"))
        assert await st.is_on()
        st.after(3 * LIMIT)
        assert await st.is_on()
        over.set()
        await st.settle()
        st.after(4 * LIMIT - 1)  # the wait began when it was over
        assert await st.is_on()
        st.after(4 * LIMIT)
        assert not await st.is_on()

    run()


@pytest.mark.parametrize("what", ["call", "task", "short task"])
def test_work_that_ends_starts_the_wait_again(what):
    """The wait starts when the work ends, not when it was asked for."""

    @staged
    async def run(st):
        over = asyncio.Event()

        async def tool_say(text=""):
            await over.wait()
            return {"ok": True}

        st.agent.tool_say = tool_say
        if what == "call":
            st.says(say("c1"))
        elif what == "task":
            st.s.job = asyncio.create_task(over.wait())
        assert await st.is_on()
        st.after(LIMIT - 5)
        if what == "short task":  # nobody saw it run
            st.s.job = asyncio.get_running_loop().create_future()
            st.s.job.set_result(None)
        assert await st.is_on()
        over.set()
        await st.settle()
        st.after(2 * LIMIT - 6)
        assert await st.is_on()
        st.after(2 * LIMIT - 5)
        assert not await st.is_on()

    run()


@staged
async def test_the_models_own_task_stop_is_no_work(st):
    over = asyncio.Event()

    async def tool_task(**_):
        await over.wait()
        return {"ok": True}

    st.agent.tool_task = tool_task
    await st.s.stop()
    st.says(LiveEvent("tool_call", call_id="c1", name="task", args={"op": "stop"}))
    assert await st.is_on()
    st.after(LIMIT)
    assert await st.is_on()  # it is let finish
    over.set()
    assert not await st.is_on()


@pytest.mark.parametrize("limit", [0.0, -1.0])
def test_zero_turns_the_rule_off(limit):
    @staged
    async def run(st):
        st.s.cfg.live_idle_s = limit
        st.after(1e6)
        assert await st.is_on()

    run()


def test_the_time_comes_from_the_environment_or_the_users_own_file(tmp_path, monkeypatch, capsys):
    monkeypatch.delenv("SKYNET_LIVE_IDLE_S", raising=False)
    file = tmp_path / "skynet.toml"
    file.write_text("live_idle_s = 60\n", encoding="utf-8")
    assert load_config(file).live_idle_s == 60
    # A cloned repo must not keep the microphone open.
    monkeypatch.setattr(config, "CWD_CONFIG", file)
    monkeypatch.setattr(config, "CONFIG_PATHS", [file])
    assert load_config().live_idle_s == LIMIT
    assert "ignoring live_idle_s" in capsys.readouterr().err
    monkeypatch.setenv("SKYNET_LIVE_IDLE_S", "0")
    assert load_config().live_idle_s == 0
    monkeypatch.setenv("SKYNET_LIVE_IDLE_S", "soon")
    with pytest.raises(ConfigError, match="SKYNET_LIVE_IDLE_S"):
        load_config()
    monkeypatch.delenv("SKYNET_LIVE_IDLE_S")
    for bad in ("inf", "nan"):
        file.write_text(f"live_idle_s = {bad}\n", encoding="utf-8")
        with pytest.raises(ConfigError, match="live_idle_s"):
            load_config(file)
