"""Review findings 5 and 6 on #73: the mouse button is let go where
it went down, not over whatever a drag ended on.

5. MCP act, Live act and Insert (`raw`) never let go of a held button, and
   the caller then went back to Listening.
6. After a 3 s stall on the move back, the server sent the move but not the
   release. The clients' own stops (Esc twice, takeover, closing) are tested
   in Swift (ClientTests) and Rust (session_fake.rs).

The fake planner and a fake decider scoring every action low; no real model.
"""

import asyncio
import json

import pytest

from skynet.live.base import LiveEvent
from skynet.providers.fake import FakeProvider

from test_elements import client, payload
from test_gate_round3 import DELETE, LOW, REPORT
from test_server import frame, send

DRAG = ["move 10 72", "hold mouse", "move 70 74"]  # from Report 01 onto Delete selected


def fast_let_go(monkeypatch):
    monkeypatch.setattr("skynet.brain.loop.LET_GO_TIMEOUT_S", 0.3)


async def _recv(ws, wait):
    try:
        return json.loads(await asyncio.wait_for(ws.recv(), wait))
    except TimeoutError:
        return None


async def _drive(ws, ran, until, ack):
    """Answer the client's side: run (record) each command, acknowledge it
    unless `ack(line, ran)` says no, until `until()`, then drain."""
    async with asyncio.timeout(10):
        while not until():
            event = await _recv(ws, 0.1)
            if event and event["type"] == "computer.commands":
                for c in event["data"]["cmds"]:
                    ran.append(c["line"])
                    if ack(c["line"], ran):
                        await send(ws, "computer.command.results", results=[dict(cmd_id=c["cmd_id"], at=1, ok=True)])
        while event := await _recv(ws, 0.3):
            if event["type"] == "computer.commands":
                ran.extend(c["line"] for c in event["data"]["cmds"])


async def act(monkeypatch, lines, ack=lambda line, ran: True):
    monkeypatch.setenv("SKYNET_FAKE_ANSWERS", json.dumps({"risk": LOW, "step_done": 1.0}))
    ran = []
    async with client(decider="fake") as (ws, s):
        await send(ws, "ax.elements", **payload(REPORT, DELETE))
        await asyncio.sleep(0.05)
        work = asyncio.create_task(s.call("act", lines=lines))
        await _drive(ws, ran, work.done, ack)
        await work
    return ran


def not_the_move_back(line, ran):
    return not (line == "move 10 72" and ran.count(line) == 2)


# ------------------------------------------------ 5: a direct batch lets go
def test_an_act_batch_that_holds_the_mouse_lets_go_where_it_went_down(monkeypatch):
    ran = asyncio.run(act(monkeypatch, DRAG))
    assert ran == DRAG + ["move 10 72", "release mouse"], ran


def test_an_act_batch_that_releases_itself_sends_nothing_more(monkeypatch):
    lines = DRAG[:2] + ["move 20 72", "release mouse"]
    assert asyncio.run(act(monkeypatch, lines)) == lines


# ------------------------------------------------ 6: a stalled move back still gets its release
def test_a_stalled_move_back_is_followed_by_the_release(monkeypatch):
    fast_let_go(monkeypatch)
    ran = asyncio.run(act(monkeypatch, DRAG, ack=not_the_move_back))
    # The client runs lines in order: the button goes up after the move back.
    assert ran == DRAG + ["move 10 72", "release mouse"], ran


def test_a_stopped_task_with_a_stalled_move_back_still_sends_the_release(monkeypatch):
    fast_let_go(monkeypatch)
    monkeypatch.setenv("SKYNET_FAKE_ANSWERS", json.dumps({"risk": LOW, "step_done": 0.0}))
    planner = FakeProvider(script=["\n".join(DRAG) + "\nwait 5000\n"])
    monkeypatch.setattr("skynet.server.session.get_provider", lambda *_: planner)

    async def go():
        ran = []
        async with client(decider="fake") as (ws, s):
            await send(ws, "ax.elements", **payload(REPORT, DELETE))
            await asyncio.sleep(0.05)
            await send(ws, "input.text.append", text="Tidy up.")
            stopping = []

            def ack(line, ran):
                if line == "move 70 74" and not stopping:
                    stopping.append(asyncio.create_task(s.stop()))  # Stop while the button is down
                return not_the_move_back(line, ran)

            await _drive(ws, ran, lambda: bool(stopping) and stopping[0].done(), ack)
        return ran

    ran = asyncio.run(go())
    assert ran[:3] == DRAG
    assert ran[3:] == ["move 10 72", "release mouse"], ran


# ------------------------------------------------ Stop through the connection's own read loop
def stop_with_the_button_held(monkeypatch, body, **limits):
    """A task holds the mouse button down and its drag has just gone out:
    `body(ws, s, move)` takes over there, `move` being the drag's command."""
    # Far past the test's own limit: a let-go that waits for it fails the test.
    monkeypatch.setattr("skynet.brain.loop.LET_GO_TIMEOUT_S", limits.get("let_go", 30))
    monkeypatch.setenv("SKYNET_FAKE_ANSWERS", json.dumps({"risk": LOW, "step_done": 0.0}))
    planner = FakeProvider(script=["\n".join(DRAG) + "\nwait 5000\n"])
    monkeypatch.setattr("skynet.server.session.get_provider", lambda *_: planner)

    async def go():
        async with asyncio.timeout(10), client(decider="fake") as (ws, s):
            await send(ws, "ax.elements", **payload(REPORT, DELETE))
            if limits.get("delegated"):
                await s.live_start("fake:fixture")
                call = {"op": "delegate", "text": "Tidy up."}
                s.live.backend.q.put_nowait(LiveEvent("tool_call", call_id="c1", name="task", args=call))
            else:
                await send(ws, "input.text.append", text="Tidy up.")
            for line in DRAG:
                cmd = await command(ws)
                assert cmd["line"] == line
                if line != DRAG[-1]:
                    await ok(ws, cmd)
            return await body(ws, s, cmd)

    return asyncio.run(go())


async def event(ws, kind, **fields):
    while True:
        e = json.loads(await ws.recv())
        if e["type"] == kind and fields.items() <= e["data"].items():
            return e["data"]


async def command(ws):
    return (await event(ws, "computer.commands"))["cmds"][0]


async def ok(ws, cmd):
    await send(ws, "computer.command.results", results=[dict(cmd_id=cmd["cmd_id"], at=1, ok=True)])


def test_a_nack_with_the_button_held_reads_the_acknowledgements_it_waits_for(monkeypatch):
    async def body(ws, s, move):
        await send(ws, "computer.input.nack", scope="user-input", cmd_ids=[], released=[])
        back = await command(ws)
        assert back["line"] == "move 10 72"
        await ok(ws, back)
        release = await command(ws)
        assert release["line"] == "release mouse"
        await ok(ws, release)
        await event(ws, "computer.label.updated", label="Paused")
        assert s.job.done() and not s.turn_busy()

    stop_with_the_button_held(monkeypatch, body)


def test_what_comes_after_a_stop_waits_for_it_and_keeps_its_order(monkeypatch):
    async def body(ws, s, move):
        await send(ws, "computer.input.nack", scope="user-input", cmd_ids=[], released=[])
        await send(ws, "memory.set", text="first")
        await send(ws, "input.text.append", text="scroll down")
        await send(ws, "memory.set", text="second")
        back = await command(ws)
        # A frame is taken at once: the let-go is not over yet.
        await ws.send(frame(18, "red"))
        await s.ring.wait_for(lambda f: f.seq == 18, 5)
        assert s.stopping and s.memory == "" and len(s.tasks.list()) == 1
        await ok(ws, back)
        await ok(ws, await command(ws))
        await event(ws, "computer.label.updated", label="Paused")
        # Not refused as busy: it starts once the stop is done.
        assert (await event(ws, "task.updated", state="active"))["title"] == "scroll down"
        assert s.memory == "second"

    stop_with_the_button_held(monkeypatch, body)


def test_drive_consent_taken_back_counts_at_once_even_while_a_stop_finishes(monkeypatch):
    async def body(ws, s, move):
        s.consent, s.mode = True, "drive"
        s.scripted_ok = lambda mode: True  # the fake planner stands for a real one
        await send(ws, "computer.input.nack", scope="user-input", cmd_ids=[], released=[])
        back = await command(ws)
        await send(ws, "client.state", drive_consent=False)
        await send(ws, "media.frame.meta", seq="bad")  # its error says the state before it was read
        await event(ws, "error", code="bad_event")
        assert s.stopping and s.consent is False
        await ok(ws, back)
        release = await command(ws)  # letting go needs no consent
        assert release["line"] == "release mouse"
        await ok(ws, release)
        await event(ws, "computer.label.updated", label="Paused")
        while s.mode != "dry-run":
            await asyncio.sleep(0.01)

    stop_with_the_button_held(monkeypatch, body)


def test_a_client_that_leaves_while_a_stop_lets_go_is_cleaned_up(monkeypatch):
    async def body(ws, s, move):
        await send(ws, "computer.input.nack", scope="user-input", cmd_ids=[], released=[])
        await send(ws, "input.text.append", text="scroll down")
        await command(ws)
        await ws.close()
        while s._worker is not None or not s.job.done():
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.05)
        # What was still waiting for the stop starts nothing any more.
        assert len(s.user_tasks) == 1 and s.job.done() and not s.pending and not s.stopping

    stop_with_the_button_held(monkeypatch, body, let_go=0.3)


@pytest.mark.parametrize("late", [False, True])
def test_the_apps_stop_lets_a_task_live_started_go_where_the_button_went_down(monkeypatch, late):
    # The app's Stop sends live.stop and then a nack. Ending Live cancels the
    # task it delegated, so the nack finds that task letting go already.
    async def body(ws, s, move):
        await send(ws, "live.stop")
        nack = dict(scope="escape", cmd_ids=[], released=[])
        if not late:
            await send(ws, "computer.input.nack", **nack)
        back = await command(ws)
        assert back["line"] == "move 10 72"
        assert s.turn_busy() and s.status != "Paused"
        if late:
            # Told to hurry: the release goes out behind the move, not without it.
            await send(ws, "computer.input.nack", **nack)
        else:
            await ok(ws, back)
        release = await command(ws)
        assert release["line"] == "release mouse"
        await ok(ws, release)
        await event(ws, "computer.label.updated", label="Paused")
        assert s.job.done() and not s.turn_busy()

    stop_with_the_button_held(monkeypatch, body, delegated=True)
