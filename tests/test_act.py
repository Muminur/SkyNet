import asyncio
import time

import pytest

from skynet.act.events import HeldState, plan_events, release_all
from skynet.act.executor import Executor
from skynet.act.interrupt import ESC_KEYCODE, UserInputMonitor
from skynet.act.keys import KEY_CODES, MODIFIER_FLAGS, parse_combo
from skynet.act.mapping import Mapping
from skynet.act.quartz import DryRunBackend
from skynet.clock import SessionClock
from skynet.commands import parse_line
from skynet.safety.killswitch import KillSwitch
from skynet.types import DisplayGeometry, Frame
from brain_host import as_brain_host


@pytest.fixture(autouse=True)
def _mac_brain(monkeypatch):
    # The gates in this file name macOS: the brain reads key names like a Mac
    # on every runner (tests/conftest.py).
    as_brain_host(monkeypatch, "macos")


RETINA = Mapping(shot_w=1280, shot_h=831, origin_x=0, origin_y=0, width_pt=1512, height_pt=982)


def test_failed_chord_releases_only_posted_keys():
    class Failing(DryRunBackend):
        def post(self, event):
            if event.key == "a":
                raise RuntimeError("unavailable")
            super().post(event)

    backend = Failing()
    executor = Executor(backend, SessionClock())
    with pytest.raises(RuntimeError):
        asyncio.run(executor.execute(parse_line("press cmd+a"), None))
    assert [(e.kind, e.key) for e in backend.posted] == [("key_down", "cmd"), ("key_up", "cmd")]
    assert not executor.held.keys


def test_layout_key_up_uses_original_code():
    from types import SimpleNamespace
    from skynet.act.quartz import QuartzBackend

    backend = QuartzBackend.__new__(QuartzBackend)
    backend.source = None
    backend.down_codes = {}
    backend.down_flags = {}
    backend.Q = SimpleNamespace(CGEventCreateKeyboardEvent=lambda source, code, down: (code, down))
    sent = []
    backend._post = lambda event, flags: sent.append((event, flags))
    backend.character_stroke = lambda key: (12, 0x20000)
    down, up = plan("press a")
    backend.post(down)
    backend.character_stroke = lambda key: (0, 0)
    backend.post(up)
    assert sent == [((12, True), 0x20000), ((12, False), 0x20000)]


@pytest.mark.parametrize("hold", ["hold cmd", "hold control", "hold rightcmd"])
def test_text_typed_under_a_held_shortcut_key_goes_down_as_its_own_keys(hold):
    """A unicode event has key code 0: `hold cmd` + `type "d"` could run Cmd+A."""
    from types import SimpleNamespace

    from skynet.act.quartz import QuartzBackend

    us = {"d": (2, 0), "a": (0, 0), "/": (44, 0), "?": (44, MODIFIER_FLAGS["shift"])}
    backend = QuartzBackend.__new__(QuartzBackend)
    backend.source = None
    backend.down_codes = {}
    backend.down_flags = {}
    backend.Q = SimpleNamespace(
        CGEventCreateKeyboardEvent=lambda source, code, down: (code, down),
        CGEventKeyboardSetUnicodeString=lambda ev, n, text: None,
    )
    sent = []
    backend._post = lambda event, flags: sent.append((*event, flags))
    backend.character_stroke = us.__getitem__
    executor = Executor(backend, SessionClock())
    asyncio.run(executor.execute(parse_line(hold), None))
    flags = executor.held.flags
    sent.clear()
    assert asyncio.run(executor.execute(parse_line('type "D/ \\n"'), None)).error is None
    assert sent == [(code, down, flags) for code in (2, 44, 49, 36) for down in (True, False)]
    # A character with no key of its own: the whole line is refused, nothing goes out.
    for text in ("d?", "dé", "d⌘"):
        sent.clear()
        res = asyncio.run(executor.execute(parse_line(f'type "{text}"'), None))
        assert "no plain key" in (res.error or "") and not sent and not res.events, text
    # Without them, and under Shift, it is text.
    for line in ("release all", "hold shift"):
        asyncio.run(executor.execute(parse_line(line), None))
        sent.clear()
        asyncio.run(executor.execute(parse_line('type "d?"'), None))
        assert [s[:2] for s in sent] == [(0, True), (0, False)], line


def test_parse_combo_plus_and_safety():
    from skynet.safety.gate import SafetyGate

    assert parse_combo("+") is None
    assert parse_combo("plus") == ["+"]
    assert parse_combo("cmd++") == ["cmd", "+"]
    assert parse_combo("cmd+plus") == ["cmd", "+"]
    gate = SafetyGate(decider=None, platform="macos")
    assert asyncio.run(gate.check(parse_line("press cmd++"))).action == "allow"
    assert asyncio.run(gate.check(parse_line("press cmd+plus"))).action == "allow"


def test_layout_shifted_and_option_punctuation():
    """Italian ISO layout stub: no real keyboard, nothing is posted."""
    from types import SimpleNamespace

    from skynet.act.quartz import QuartzBackend

    shift = MODIFIER_FLAGS["shift"]
    option = MODIFIER_FLAGS["option"]
    iso_map = {
        (0, 0): "a",
        (6, 0): "z",
        (10, 0): "\\",
        (12, 0): "q",
        (24, 0): "ì",
        (29, 0): "0",
        (30, 0): "+",
        (33, 0): "è",
        (43, 0): ",",
        (50, 0): "<",
        (29, shift): "=",
        (43, shift): ";",
        (10, option): "`",
        (30, option): "]",
        (33, option): "[",
    }

    backend = QuartzBackend.__new__(QuartzBackend)
    backend.source = None
    backend.down_codes = {}
    backend.down_flags = {}
    backend._layout_fp = None
    backend._char_table = {}
    backend.Q = SimpleNamespace(
        kCGEventFlagMaskShift=shift,
        kCGEventFlagMaskAlternate=option,
        CGEventCreateKeyboardEvent=lambda source, code, down: (code, down),
    )
    sent = []
    backend._post = lambda event, flags: sent.append((event, flags))
    backend._probe_char = lambda code, flags: iso_map.get((code, flags), "")

    assert backend.character_stroke("+") == (30, 0)
    assert backend.character_stroke("=") == (29, shift)
    assert backend.character_stroke("[") == (33, option)
    assert backend.character_stroke("`") == (10, option)
    with pytest.raises(ValueError, match="unavailable key"):
        backend.character_stroke("~")

    for ev in plan("press cmd+="):
        backend.post(ev)
    assert sent == [
        ((KEY_CODES["cmd"], True), MODIFIER_FLAGS["cmd"]),
        ((29, True), MODIFIER_FLAGS["cmd"] | shift),
        ((29, False), MODIFIER_FLAGS["cmd"] | shift),
        ((KEY_CODES["cmd"], False), 0),
    ]

    # The table is rebuilt when the active layout changes.
    iso_map[(30, 0)] = "]"
    assert backend.character_stroke("]") == (30, 0)


def test_retina_mapping_to_points():
    x, y = RETINA.to_global(640, 415)
    assert abs(x - 756.6) < 1 and abs(y - 491) < 1
    assert RETINA.to_global(0, 0) == (0.6, 0.6)
    # clamps outside points into the screenshot
    gx, gy = RETINA.to_global(5000, -5)
    assert gx < 1512 and gy < 1


def test_secondary_display_with_negative_origin():
    m = Mapping(1280, 720, origin_x=-1920, origin_y=-200, width_pt=1920, height_pt=1080)
    gx, gy = m.to_global(0, 0)
    assert gx < -1918 and gy < -198
    assert m.to_shot(gx, gy) == (0, 0)
    assert m.to_shot(10, 10) is None  # main display point, not on this one


def test_mapping_from_frame():
    d = DisplayGeometry(7, 100, 50, 1000, 500, 2.0)
    f = Frame(b"", 500, 250, 0.0, display=d)
    m = Mapping.for_frame(f)
    assert m.to_global(250, 125) == (601.0, 301.0)


def plan(line, held=None):
    return plan_events(parse_line(line), RETINA, held or HeldState())


def test_click_double_and_buttons():
    evs = plan("click 100 100 right x2")
    kinds = [e.kind for e in evs]
    assert kinds == ["mouse_move", "mouse_down", "mouse_up", "mouse_down", "mouse_up"]
    assert evs[3].click_state == 2 and evs[1].button == "right"
    assert [e.click_state for e in plan("double 1 1") if e.kind == "mouse_down"] == [1, 2]


def test_press_combo_flags_and_order():
    evs = plan("press cmd+shift+t")
    assert [(e.kind, e.key) for e in evs] == [
        ("key_down", "cmd"),
        ("key_down", "shift"),
        ("key_down", "t"),
        ("key_up", "t"),
        ("key_up", "shift"),
        ("key_up", "cmd"),
    ]
    t_down = evs[2]
    assert t_down.flags == MODIFIER_FLAGS["cmd"] | MODIFIER_FLAGS["shift"]
    assert t_down.keycode == KEY_CODES["t"]
    assert evs[-1].flags == 0


def test_hold_applies_flags_to_clicks_and_release_all():
    held = HeldState()
    assert plan("hold cmd", held)[0].kind == "key_down"
    assert plan("hold cmd", held) == []  # idempotent
    click = plan("click 10 10", held)
    assert all(e.flags == MODIFIER_FLAGS["cmd"] for e in click)
    assert held.describe() == "cmd"
    evs = release_all(held)
    assert [(e.kind, e.key) for e in evs] == [("key_up", "cmd")]
    assert held.describe() == "none"


def test_type_chunks_and_scroll_direction():
    evs = plan('type "' + "x" * 45 + '"')
    assert [len(e.text) for e in evs] == [20, 20, 5]
    sc = plan("scroll 10 10 0 400")[1]
    assert sc.kind == "scroll" and sc.dy < 0  # positive DY = scroll down = negative wheel
    assert plan("scroll 10 10 0 -5")[1].dy == 1


def test_drag_has_down_moves_up():
    kinds = [e.kind for e in plan("drag 0 0 100 100") if e.kind != "sleep"]
    assert kinds[0] == "mouse_move" and kinds[1] == "mouse_down" and kinds[-1] == "mouse_up"
    assert kinds.count("mouse_drag") == 8


def test_parse_combo_aliases():
    assert parse_combo("ctrl+alt+del") == ["control", "option", "forwarddelete"]
    assert parse_combo("cmd+nope") is None


@pytest.mark.parametrize(("size", "stop_at"), [(7, 1), (45, 1), (45, 3)])
def test_live_typing_honours_a_stop_even_during_the_last_chunk(size, stop_at):
    ks = KillSwitch()

    class StopDuringTyping(DryRunBackend):
        chunks = 0

        def post(self, event):
            super().post(event)
            if event.kind == "unicode":
                self.chunks += 1
                if self.chunks == stop_at:
                    asyncio.get_running_loop().call_soon(ks.trigger, "stop")

    backend = StopDuringTyping()
    executor = Executor(backend, SessionClock(), ks, live=True)

    async def go():
        await executor.execute(parse_line("hold shift"), None)
        return await executor.execute(parse_line('type "' + "x" * size + '"'), None)

    result = asyncio.run(go())
    assert result.error == "stopped by kill switch" and not result.injected
    assert [e.kind for e in backend.posted] == ["key_down"] + ["unicode"] * stop_at + ["key_up"]
    assert result.events == backend.posted[1:-1]
    assert "".join(e.text for e in result.events) == "x" * min(size, 20 * stop_at)
    assert backend.posted[-1].key == "shift" and not executor.held.keys


def test_live_typing_ignores_earlier_input_and_its_own_tagged_events():
    monitor = UserInputMonitor(KillSwitch())
    monitor.handle("mouse_down", None, tagged=False)

    class Tagged(DryRunBackend):
        def post(self, event):
            super().post(event)
            monitor.handle("key_down", 0, tagged=True)

    backend = Tagged()
    executor = Executor(backend, SessionClock(), live=True)
    executor.user_event_count = lambda: monitor.user_events
    text = "a" * 20 + "b" * 20 + "last"
    result = asyncio.run(executor.execute(parse_line(f'type "{text}"'), None))
    assert result.error is None and result.injected
    assert [e.text for e in backend.posted] == ["a" * 20, "b" * 20, "last"]


def test_live_typing_stops_on_esc_twice_during_the_last_chunk():
    # Esc x2 reaches the kill switch through the input monitor, as on a real
    # keyboard. Fake input only: nothing is posted to the OS.
    ks = KillSwitch()
    monitor = UserInputMonitor(ks)

    class EscTwice(DryRunBackend):
        def post(self, event):
            super().post(event)
            if event.kind == "unicode":
                monitor.handle("key_down", ESC_KEYCODE, tagged=False, now=10.0)
                monitor.handle("key_down", ESC_KEYCODE, tagged=False, now=10.2)

    backend = EscTwice()
    executor = Executor(backend, SessionClock(), ks, live=True)
    executor.user_event_count = lambda: monitor.user_events

    async def go():
        await executor.execute(parse_line("hold shift"), None)
        return await executor.execute(parse_line('type "seven!!"'), None)

    result = asyncio.run(go())
    assert ks.reason == "Esc pressed twice"
    assert result.error == "stopped by kill switch" and not result.injected
    assert [e.kind for e in backend.posted] == ["key_down", "unicode", "key_up"]
    assert backend.posted[-1].key == "shift" and not executor.held.keys


def test_executor_dry_run_records_and_honours_killswitch():
    async def go():
        ks = KillSwitch()
        backend = DryRunBackend()
        ex = Executor(backend, SessionClock(), ks, live=False)
        frame = Frame(b"", 1280, 831, 0.0, display=DisplayGeometry(1, 0, 0, 1512, 982))
        r = await ex.execute(parse_line("click 10 10"), frame)
        assert r.error is None and not r.injected and len(backend.posted) == 3
        r = await ex.execute(parse_line('say "hi"'), frame)
        assert r.events == []
        ks.trigger("test")
        r = await ex.execute(parse_line("click 10 10"), frame)
        assert r.error == "stopped by kill switch"

    asyncio.run(go())


def test_input_monitor_logic():
    ks = KillSwitch()
    seen = []
    killed = []
    mon = UserInputMonitor(
        ks, on_user_input=lambda kind, keycode, at: seen.append(kind), on_kill=lambda: killed.append(1)
    )
    mon.handle("mouse_move", None, tagged=True, now=0.0)  # our own event: ignored
    assert seen == []
    mon.handle("mouse_down", None, tagged=False, now=0.1)
    assert seen == ["mouse_down"]
    mon.handle("key_down", ESC_KEYCODE, tagged=False, now=1.0)
    assert not ks.stopped
    mon.handle("key_down", ESC_KEYCODE, tagged=False, now=2.5)  # too slow
    assert not ks.stopped
    mon.handle("key_down", ESC_KEYCODE, tagged=False, now=3.2)
    assert ks.stopped and killed == [1]


@pytest.mark.parametrize("by", ["kill switch", "user input"])
def test_a_local_wait_ends_and_lets_go_when_the_user_stops_or_takes_over(by):
    ks = KillSwitch()
    monitor = UserInputMonitor(ks)
    backend = DryRunBackend()
    executor = Executor(backend, SessionClock(), ks, live=True)
    executor.user_event_count = lambda: monitor.user_events

    def user():
        if by == "kill switch":
            ks.trigger("Esc pressed twice")
        else:
            monitor.handle("mouse_down", None, tagged=False)

    async def go():
        await executor.execute(parse_line("hold shift"), None)
        asyncio.get_running_loop().call_later(0.02, user)
        async with asyncio.timeout(5):
            return await executor.execute(parse_line("wait 10000"), None)

    result = asyncio.run(go())
    assert by in result.error and not result.injected
    assert [(e.kind, e.key) for e in backend.posted] == [("key_down", "shift"), ("key_up", "shift")]
    assert not executor.held.keys


def test_a_local_wait_lasts_as_long_as_it_says(monkeypatch):
    slept, sleep = [], asyncio.sleep

    async def slice_(s):
        slept.append(s)
        await sleep(s)

    monkeypatch.setattr("skynet.act.executor.asyncio.sleep", slice_)

    async def go():
        t0 = time.perf_counter()
        result = await Executor(DryRunBackend(), SessionClock()).execute(parse_line("wait 300"), None)
        return result, time.perf_counter() - t0

    result, took = asyncio.run(go())
    assert result.error is None and max(slept) <= 0.05
    # Late timers (15.6 ms ticks on Windows) must not add up over the slices.
    assert 0.27 <= took < 2 and sum(slept) <= 0.35
