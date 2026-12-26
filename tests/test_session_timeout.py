import asyncio
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from brain_host import as_brain_host
from skynet.config import Config
from skynet.providers.fake import FakeProvider
from skynet.server.session import Session
from test_server import ack, client, frame, send


def test_session_timeout_reports_a_stopped_task_with_a_timeout_reason():
    async def run():
        session = Session(Config(max_seconds=0))
        session.emit = AsyncMock()
        task = session.tasks.add("offline test", activate=True)
        session.current = task.id

        async def wait_for_model(_):
            await asyncio.Event().wait()

        try:
            await session.plan(SimpleNamespace(run=wait_for_model), task)
            session.emit.assert_any_await("error", code="timeout", message="Task exceeded its time limit")
            assert session.describe(session.tasks.get(task.id))["state"] == "stopped"
            assert session.tasks.notes(task.id) == ["Task exceeded its time limit"]
            assert session.current is None
            assert session.status == "Listening"
        finally:
            await session.close()

    asyncio.run(run())


# Wide margins: the limit leaves a stalled CI runner seconds for its own work,
# and the user alone takes longer than it. With two questions neither answer
# does, only both together.
@pytest.mark.parametrize(("answers", "user_s"), [(1, 4.5), (2, 2.5)])
def test_the_time_the_user_takes_to_answer_does_not_count_against_the_task(monkeypatch, answers, user_s):
    as_brain_host(monkeypatch, "macos")
    planner = FakeProvider(script=["press cmd+delete\n"] * answers + ['done "deleted"\n'])
    monkeypatch.setattr("skynet.server.session.get_provider", lambda *_: planner)
    monkeypatch.setenv("SKYNET_FAKE_ANSWERS", json.dumps({"risk": 0, "step_done": 0.0}))

    async def run():
        async with asyncio.timeout(60), client("background", target_app="FixtureApp") as (ws, s):
            s.cfg.max_seconds, s.cfg.app_response_timeout_s = 4.0, 0.05
            await send(ws, "input.text.append", text="Delete it")
            for i in range(answers):
                q = await event(ws, "confirm.request")
                await asyncio.sleep(user_s)
                assert s.time_limit.when() is None
                await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=True)
                cmd = (await event(ws, "computer.commands"))["cmds"][0]
                assert cmd["line"] == "press cmd+delete"
                await ws.send(frame(18 + i, ("red", "blue")[i]))
                await ack(ws, cmd)
            # The next turn starts: neither the session's clock nor the planner's ran out.
            assert (await event(ws, "computer.commands"))["cmds"][0]["line"] == 'done "deleted"'
            await s.stop()

    asyncio.run(run())


def test_the_time_limit_goes_on_after_the_answer(monkeypatch):
    as_brain_host(monkeypatch, "macos")

    class Planner(FakeProvider):
        async def stream(self, *a, **kw):
            yield "press cmd+delete\n"
            await asyncio.Event().wait()

    monkeypatch.setattr("skynet.server.session.get_provider", lambda *_: Planner())

    async def run():
        async with asyncio.timeout(60), client("background", target_app="FixtureApp") as (ws, s):
            s.cfg.max_seconds = 3.0
            await send(ws, "input.text.append", text="Delete it")
            q = await event(ws, "confirm.request")
            await asyncio.sleep(3.5)
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=True)
            await ack(ws, (await event(ws, "computer.commands"))["cmds"][0])
            assert (await event(ws, "error"))["code"] == "timeout"
            assert s.time_limit is None

    asyncio.run(run())


async def event(ws, kind):
    while True:
        e = json.loads(await ws.recv())
        if e["type"] == kind:
            return e["data"]
