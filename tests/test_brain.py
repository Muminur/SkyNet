import asyncio
import re
import time
from pathlib import Path
from unittest.mock import patch

from skynet.act.ax import AXElement
from skynet.act.executor import Executor, ExecResult
from skynet.act.quartz import DryRunBackend
from skynet.brain import Brain, BrainConfig, timing_table
from skynet.brain.loop import (
    DONE_TURNS,
    LOST_STUCK,
    LOST_TURNS,
    NOT_RUN_TWICE,
    QUIET_LEAST_S,
    TALK_STUCK,
    TALK_TURNS,
    UNSEEN_DONE,
    act_key,
    not_run_again,
)
from skynet.capture.ring import FrameRing
from skynet.clock import SessionClock
from skynet.commands import parse_line
from skynet.decide.fake import FakeDecider
from skynet.decide.local import LocalDecider
from skynet.elements import ElementStore, parse_table
from skynet.providers.fake import FakeProvider
from skynet.safety.gate import AX_FOCUS_FAILED, SafetyGate
from skynet.safety.killswitch import KillSwitch
from skynet.server.dispatch import RECOVERY_HINTS, STALE_HINT
from skynet.server.session import failure_message
from skynet.types import DisplayGeometry, Frame

DISPLAY = DisplayGeometry(1, 0, 0, 1512, 982, 2.0)


def make(script, decider=None, delay=0.0, **cfg):
    clock = SessionClock()
    ring = FrameRing()
    ring.push(Frame(b"\xff\xd8jpeg", 1280, 831, clock.now(), display=DISPLAY))
    backend = DryRunBackend()
    ks = KillSwitch()
    provider = FakeProvider(script=script, chunk=5, delay_s=delay)
    decider = decider or FakeDecider({"risk": 0, "step_done": 0.9})
    brain = Brain(
        provider=provider,
        decider=decider,
        ring=ring,
        executor=Executor(backend, clock, ks),
        gate=SafetyGate(decider, platform=cfg.get("platform")),  # the brain's platform, if the test names one
        clock=clock,
        killswitch=ks,
        config=BrainConfig(**{"max_turns": 3, **cfg}),
        printer=lambda msg: None,
    )
    return brain, provider, backend, decider


def test_target_decider_sees_the_newest_frame():
    brain, _, _, decider = make('done "ok"\n', verify_done=False)
    brain.cursor = lambda: (50, 30)
    brain.ax_chain = lambda x, y: [AXElement("AXButton", "Save"), AXElement("AXWindow", "Editor")]
    brain.transcript.append("What does this do?")
    newest = brain.ring.push(Frame(b"new screen", 1280, 831, brain.clock.now(), display=DISPLAY))

    with patch.object(decider, "decide", wraps=decider.decide) as decide:
        asyncio.run(brain.run("Explain the control"))

    decide.assert_awaited_once()
    assert decider.calls[0]["questions"] == ["target"]
    assert decide.await_args.kwargs["images"] == [newest]


def test_commands_dispatch_while_model_is_still_streaming():
    script = "click 10 10\n" + "x" * 200 + '\ndone "ok"\n'
    brain, provider, backend, _ = make(script, delay=0.005)
    result = asyncio.run(brain.run("test"))
    assert result.status == "done"
    first = result.timings[0]
    # The click was dispatched long before the provider finished streaming.
    assert first.dispatched_t is not None
    assert provider.timing.done_at is not None
    assert brain.clock.from_mono(provider.timing.done_at) - first.dispatched_t > 0.1
    assert [e.kind for e in backend.posted][:3] == ["mouse_move", "mouse_down", "mouse_up"]


def test_lines_after_done_never_run():
    brain, provider, backend, _ = make('click 10 10\ndone "ok"\nclick 20 20\ntype "late"\n')
    result = asyncio.run(brain.run("test"))
    assert result.status == "done" and result.commands == 2
    assert [t.command for t in result.timings] == ["click 10 10", 'done "ok"']
    assert [e.kind for e in backend.posted].count("mouse_down") == 1
    assert not any(e.kind == "unicode" for e in backend.posted)


def test_cancelled_run_releases_held_input():
    brain, provider, backend, _ = make("hold shift\n" + "x" * 2000 + "\n", delay=0.01)

    async def go():
        task = asyncio.create_task(brain.run("t"))
        for _ in range(200):
            await asyncio.sleep(0.01)
            if brain.executor.held.keys:
                break
        assert brain.executor.held.keys == ["shift"]
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)

    asyncio.run(go())
    assert brain.executor.held.keys == []
    assert [(e.kind, e.key) for e in backend.posted][-1] == ("key_up", "shift")


def test_context_carries_held_modifiers_and_confirmed_commands():
    scripts = ["hold shift\nclick 5 5\n", 'release shift\ndone "ok"\n']
    brain, provider, backend, _ = make(scripts)
    result = asyncio.run(brain.run("select things"))
    assert result.status == "done" and result.turns == 2
    second_ctx = provider.calls[1]["messages"][1].content
    assert "Held modifiers: shift" in second_ctx
    # Held keys no longer need a confirmation: only sends, deletes, payments, credentials do.
    assert "click 5 5 (ok, simulated" in second_ctx and "would ask user" not in second_ctx
    assert "Mode: dry-run" in second_ctx
    assert brain.executor.held.describe() == "none"


def test_rejected_lines_feed_back_and_risky_commands_are_flagged():
    scripts = ["click 99999 1\n", 'type "pay now"\ndone "x"\n']
    decider = FakeDecider({"risk": 4})
    brain, provider, backend, _ = make(scripts, decider=decider)
    result = asyncio.run(brain.run("t"))
    ctx2 = provider.calls[1]["messages"][1].content
    assert "rejected 'click 99999 1'" in ctx2
    typed = [t for t in result.timings if t.command.startswith("type")][0]
    assert typed.extra["verdict"] == "confirm" and typed.extra["risk"] == 1.0
    assert "risk" in decider.calls[0]["questions"]


def test_live_mode_denies_unconfirmed_risky_action():
    brain, provider, backend, _ = make(['type "delete everything"\ndone "x"\n'], decider=FakeDecider({"risk": 4}))
    brain.cfg.dry_run = False
    brain.gate.live = True  # no confirm callback -> deny
    result = asyncio.run(brain.run("t"))
    assert backend.posted == []
    assert result.timings[0].extra["verdict"] == "deny"


def test_kill_switch_stops_run():
    brain, provider, backend, _ = make(["click 1 1\n" * 50], delay=0.01)

    async def go():
        async def kill():
            # Fire once the first click has landed, not after a wall-clock delay. On
            # Windows the event loop's clock ticks about every 15 ms and it runs any
            # timer due within one tick straight away, so the provider's 10 ms sleeps
            # never wait and the whole script streams out well before 0.05 s.
            while not backend.posted:
                await asyncio.sleep(0)
            brain.killswitch.trigger("test")

        asyncio.create_task(kill())
        return await brain.run("t")

    result = asyncio.run(go())
    assert result.status == "stopped"
    assert len(result.timings) < 50


def test_step_done_verification_and_timing_table():
    brain, provider, backend, decider = make(['done "finished"\n'])
    result = asyncio.run(brain.run("t"))
    assert result.summary == "finished"
    assert any("step_done" in c["questions"] for c in decider.calls)
    table = timing_table(result.timings)
    assert "obs" in table and "done" in table


def test_no_commands_produces_feedback():
    brain, provider, backend, _ = make(["I think I should click.\n", 'done "ok"\n'])
    asyncio.run(brain.run("t"))
    assert "no valid command lines" in provider.calls[1]["messages"][1].content


def test_note_and_task_commands_update_store():
    brain, provider, backend, _ = make(['note "the button is blue"\ntask add "second job"\ndone "ok"\n'])
    asyncio.run(brain.run("first job"))
    titles = [t.title for t in brain.tasks.list()]
    assert titles == ["first job", "second job"]
    assert brain.tasks.notes() == ["the button is blue"]


def test_done_with_low_step_done_is_unverified_in_dry_run():
    brain, provider, backend, _ = make(['done "searched"\n'], decider=FakeDecider({"risk": 0, "step_done": 0.0}))
    result = asyncio.run(brain.run("t"))
    assert result.status == "unverified" and result.verified_p == 0.0
    assert "step_done p=0.00" in result.error and "dry-run" in result.error
    assert len(provider.calls) == 1


def clicks(backend):
    return [e for e in backend.posted if e.kind == "mouse_down"]


def test_early_step_done_ends_task_before_the_next_turn_acts():
    # The model would click again; step_done already sees the task complete.
    scripts = ["click 10 10\n", 'click 20 20\ndone "x"\n']
    # Longer than the pause before a turn (QUIET_S): a quicker answer ends the
    # task without the second model call.
    decider = FakeDecider({"risk": 0, "step_done": 0.9}, delay_s=0.7)
    brain, provider, backend, _ = make(scripts, decider=decider, app_response_timeout_s=0.05)
    brain.cfg.dry_run = False
    result = asyncio.run(brain.run("t"))
    assert result.status == "done" and result.verified_p == 0.9 and result.turns == 1
    assert "step_done" in result.summary
    # The second turn streamed (overlapped) but its click was held, then dropped.
    assert len(provider.calls) == 2
    assert len(clicks(backend)) == 1
    assert [t.command for t in result.timings] == ["click 10 10"]


def test_a_quick_early_step_done_saves_the_next_model_call():
    brain, provider, backend, _ = make(["click 10 10\n", "click 20 20\n"], app_response_timeout_s=0.05)
    brain.cfg.dry_run = False
    result = asyncio.run(brain.run("t"))
    assert result.status == "done" and result.turns == 1
    assert len(provider.calls) == 1 and len(clicks(backend)) == 1


def test_early_step_done_below_threshold_lets_the_turn_act():
    scripts = ["click 10 10\n", 'click 20 20\ndone "x"\n']
    decider = FakeDecider({"risk": 0, "step_done": 0.6}, delay_s=0.05)
    brain, provider, backend, _ = make(scripts, decider=decider, app_response_timeout_s=0.05)
    brain.cfg.dry_run = False
    _screen_moves_after_each_action(brain)  # a click that changes nothing is not done (public #624)
    result = asyncio.run(brain.run("t"))
    assert result.status == "done" and result.turns == 2 and result.summary == "x"
    assert len(clicks(backend)) == 2


def test_early_step_done_is_off_in_dry_run_and_when_disabled():
    scripts = ["click 10 10\n", 'done "x"\n']
    for dry, thr in ((True, 0.8), (False, None)):
        brain, provider, backend, decider = make(scripts, app_response_timeout_s=0.05, early_done_threshold=thr)
        brain.cfg.dry_run = dry
        result = asyncio.run(brain.run("t"))
        assert result.turns == 2 and result.summary == "x"


def test_small_changes_never_trigger_needs_replan():
    brain, *_ = make(['done "x"\n'])
    f = Frame(b"", 1000, 500, 0.0)
    f.meta["changed_rect"] = []
    assert brain._small_change(f)
    f.meta["changed_rect"] = [0, 0, 50, 50]
    assert brain._small_change(f)
    f.meta["changed_rect"] = [0, 0, 400, 300]
    assert not brain._small_change(f)
    del f.meta["changed_rect"]
    assert not brain._small_change(f)


def test_a_new_window_is_never_a_small_change():
    brain, *_ = make(['done "x"\n'])
    base = Frame(b"", 1000, 500, 0.0)
    base.meta["windows"] = 1
    f = Frame(b"", 1000, 500, 1.0)
    f.meta.update(changed_rect=[10, 10, 40, 20], windows=1)
    assert brain._small_change(f, base)
    f.meta["windows"] = 2  # a small dialog opened
    assert not brain._small_change(f, base)
    g = Frame(b"", 1000, 560, 1.0)  # the captured area grew
    g.meta.update(changed_rect=[10, 10, 40, 20], windows=1)
    assert not brain._small_change(g, base)


def test_done_with_low_step_done_keeps_going_in_live_mode():
    scripts = ['done "too early"\n', 'done "really done"\n']
    brain, provider, backend, _ = make(scripts, decider=FakeDecider({"risk": 0, "step_done": 0.1}), max_turns=2)
    brain.cfg.dry_run = False
    result = asyncio.run(brain.run("t"))
    assert len(provider.calls) == 2
    assert "not done yet" in provider.calls[1]["messages"][1].content
    assert result.status == "unverified" and "no turns left" in result.error


def test_step_done_timeout_does_not_report_success_or_repeat_an_action():
    class TimeoutDecider(FakeDecider):
        async def decide(self, questions, **kwargs):
            if questions[0].name == "step_done":
                raise TimeoutError("offline test")
            return await super().decide(questions, **kwargs)

    brain, provider, backend, _ = make(
        'click 10 10\ndone "selected"\n',
        decider=TimeoutDecider({"risk": 0}),
        dry_run=False,
        app_response_timeout_s=0.01,
    )
    _screen_moves_after_each_action(brain)  # the click selected the row
    result = asyncio.run(brain.run("select the row"))
    assert result.status == "unverified" and result.verified_p is None
    assert result.summary == "selected" and "step_done" in result.error
    assert len(provider.calls) == 1 and len(clicks(backend)) == 1


def test_missing_step_done_probability_is_unverified():
    from skynet.decide.base import Answer

    class NoProbability(FakeDecider):
        async def decide(self, questions, **kwargs):
            return [Answer("step_done", "predicate")]

    brain, *_ = make('done "ready"\n', decider=NoProbability(), dry_run=False)
    result = asyncio.run(brain.run("check the label"))
    assert result.status == "unverified" and result.verified_p is None


def test_missing_verifier_preserves_dry_run_and_explicit_opt_out():
    for options in ({"dry_run": True}, {"dry_run": False, "verify_done": False}):
        brain, *_ = make('done "ready"\n', **options)
        brain.decider = None
        result = asyncio.run(brain.run("check the label"))
        assert result.status == "done" and result.verified_p is None


def test_a_question_to_the_user_ends_the_run_instead_of_asking_again():
    """#94: the prompt says "If you need the user, use say". A turn that only
    asks must hand over to the user, not start another turn on the same
    screen and ask the same question again until max_turns."""
    question = 'say "Should I search YouTube or Google?"\n'
    brain, provider, backend, _ = make(question, max_turns=6, dry_run=False, app_response_timeout_s=0.01)
    result = asyncio.run(brain.run("search for news"))
    assert result.status == "asked" and result.turns == 1
    assert result.summary == "Should I search YouTube or Google?"
    assert len(provider.calls) == 1


def test_saying_while_acting_or_waiting_is_not_a_question():
    # Narration with an action, or with a wait for the page, keeps the run going.
    for turn in ('say "Opening Chrome"\npress cmd+space\n', 'say "Waiting for the page"\nwait 100\n'):
        brain, provider, _, _ = make(
            [turn, 'done "ok"\n'], dry_run=False, app_response_timeout_s=0.01, early_done_threshold=None
        )
        result = asyncio.run(brain.run("open chrome"))
        assert result.status == "done" and result.turns == 2, turn


def test_saying_while_drawing_is_not_a_question():
    # A say with a drawing shows the user something; the run keeps going.
    brain, provider, _, _ = make(
        ['circle 40 18 12\nsay "This is the button"\n', 'done "ok"\n'],
        dry_run=False,
        app_response_timeout_s=0.01,
        early_done_threshold=None,
    )
    result = asyncio.run(brain.run("show me the button"))
    assert result.status == "done" and result.turns == 2


def test_a_question_after_some_work_still_hands_over():
    scripts = ["click 10 10\n", 'note "two results"\nsay "Which of the two results do you want?"\n']
    brain, provider, _, _ = make(
        scripts,
        decider=FakeDecider({"risk": 0, "step_done": 0.1}),
        max_turns=6,
        dry_run=False,
        app_response_timeout_s=0.01,
    )
    result = asyncio.run(brain.run("open the result"))
    assert result.status == "asked" and result.turns == 2 and len(provider.calls) == 2


def _live(script, decider=None, **cfg):
    return make(
        script,
        decider=decider or FakeDecider({"risk": 0, "step_done": 0.1}),
        dry_run=False,
        app_response_timeout_s=0.01,
        **{"max_turns": 6, **cfg},
    )


def _clicks(backend):
    return sum(e.kind == "mouse_down" for e in backend.posted)


def test_the_same_actions_three_turns_running_stop_the_run():
    """#95: a click that does nothing used to be posted every turn until max_turns."""
    brain, provider, backend, _ = _live("click 746 519\n")
    result = asyncio.run(brain.run("open the video"))
    assert result.status == "stuck" and result.turns == 3
    assert len(provider.calls) == 3 and _clicks(backend) == 2  # the third copy never ran
    assert "click 746 519" in result.error
    # The model was told before its third turn.
    assert "exactly the same actions as last turn: click 746 519" in provider.calls[2]["messages"][1].content


def test_doing_something_different_after_the_warning_continues():
    scripts = ["click 746 519\n", "click 746 519\n", "click 100 200\n", 'done "opened"\n']
    brain, provider, backend, _ = _live(
        scripts, decider=FakeDecider({"risk": 0, "step_done": 0.9}), early_done_threshold=None
    )
    result = asyncio.run(brain.run("open the video"))
    assert result.status == "done" and result.turns == 4 and _clicks(backend) == 3


def test_a_repeated_line_is_skipped_but_the_rest_of_the_turn_runs():
    scripts = ["click 746 519\n", "click 746 519\n", 'click 746 519\ntype "cats"\n', 'done "searched"\n']
    brain, provider, backend, _ = _live(
        scripts, decider=FakeDecider({"risk": 0, "step_done": 0.9}), early_done_threshold=None
    )
    result = asyncio.run(brain.run("search cats"))
    assert result.status == "done" and _clicks(backend) == 2
    assert any(e.kind == "unicode" for e in backend.posted)
    assert "click 746 519 (skipped: the same action already ran" in provider.calls[3]["messages"][1].content


def _screen_moves_after_each_action(brain):
    run = brain.executor.execute

    async def execute(cmd, frame):
        res = await run(cmd, frame)
        # The screen moved: a new, changed frame arrives after each action. It
        # reuses the last frame's time, as a coarse clock (Windows) can: the
        # guard must not depend on timestamps to see the change.
        brain.ring.push(
            Frame(b"\xff\xd8moved" + bytes([brain.ring.seq]), 1280, 831, brain.ring.newest().t, display=DISPLAY)
        )
        return res

    brain.executor.execute = execute


def test_scrolling_that_moves_the_screen_is_not_stuck():
    brain, provider, backend, _ = _live("scroll 640 400 0 500\n", max_turns=5)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("find the pricing table"))
    assert result.status == "max_turns" and result.turns == 5


def test_the_same_click_that_keeps_changing_the_screen_is_not_stuck():
    """A wizard's Next button sits in the same place on every page: clicking it
    again is progress as long as each click changes the screen."""
    brain, provider, backend, _ = _live("click 900 700\n", max_turns=5)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("finish the setup wizard"))
    assert result.status == "max_turns" and result.turns == 5 and _clicks(backend) == 5
    assert not any("exactly the same actions" in c["messages"][1].content for c in provider.calls)


def test_the_same_click_stops_once_the_screen_stops_changing():
    """The wizard's last page: Next no longer changes anything, so the
    following repeats count and the run ends as stuck."""
    brain, provider, backend, _ = _live("click 900 700\n", max_turns=8)
    run = brain.executor.execute
    pages = iter(range(2))  # the first two clicks turn a page, later ones do nothing

    async def execute(cmd, frame):
        res = await run(cmd, frame)
        if next(pages, None) is not None:
            brain.ring.push(
                Frame(b"\xff\xd8page" + bytes([brain.ring.seq]), 1280, 831, brain.ring.newest().t, display=DISPLAY)
            )
        return res

    brain.executor.execute = execute
    result = asyncio.run(brain.run("finish the setup wizard"))
    # Clicks 1-2 turn pages, click 3 changes nothing (warned), the 4th copy is skipped.
    assert result.status == "stuck" and result.turns == 4 and _clicks(backend) == 3
    assert "exactly the same actions as last turn: click 900 700" in provider.calls[3]["messages"][1].content
    assert not any("exactly the same actions" in c["messages"][1].content for c in provider.calls[:3])


def test_scrolling_that_changes_nothing_is_stuck():
    brain, provider, backend, _ = _live("scroll 640 400 0 500\n")
    result = asyncio.run(brain.run("find the pricing table"))
    assert result.status == "stuck" and result.turns == 3


def test_press_return_with_no_screen_change_gives_actionable_feedback():
    brain, provider, _, _ = make(
        ["press return\n", 'done "clicked submit"\n'],
        dry_run=False,
        app_response_timeout_s=0.01,
        early_done_threshold=None,
    )
    brain.gate.confirmations = False
    result = asyncio.run(brain.run("submit the search form"))
    assert result.status == "done" and len(provider.calls) == 2
    assert "No visible screen change after press return" in provider.calls[1]["messages"][1].content
    assert "Submit button" in provider.calls[1]["messages"][1].content


def test_no_change_feedback_sends_no_extra_frames():
    """Public #624: the no-change note is text only; each turn still sends the
    model one screenshot, as on a turn whose action changed the screen."""
    brain, provider, _, decider = _live(
        ["click 746 519\n", "click 100 200\n", 'done "opened"\n'],
        decider=FakeDecider({"risk": 0, "step_done": 0.9}),
        early_done_threshold=None,
    )
    seq0 = brain.ring.newest().seq
    result = asyncio.run(brain.run("open the video"))
    assert result.status == "done" and len(provider.calls) == 3
    assert "No visible screen change after click 746 519" in provider.calls[1]["messages"][1].content
    assert "No visible screen change after click 100 200" in provider.calls[2]["messages"][1].content
    assert [c["images"] for c in provider.calls] == [1, 1, 1]
    assert brain.ring.newest().seq == seq0  # nothing captured or synthesized beyond the one frame


def test_an_action_that_changes_nothing_does_not_finish_the_run():
    """Public #624: `click; done` in one turn where the click changed nothing
    is not done. The model is told and gets another turn; a done with no
    action after it (the task was already complete) is accepted."""
    brain, provider, backend, _ = _live(
        ['click 746 519\ndone "submitted"\n', 'done "already submitted"\n'],
        decider=FakeDecider({"risk": 0, "step_done": 0.9}),
        early_done_threshold=None,
    )
    result = asyncio.run(brain.run("submit the form"))
    assert len(provider.calls) == 2, result
    assert "No visible screen change after click 746 519" in provider.calls[1]["messages"][1].content
    assert result.status == "done" and result.summary == "already submitted"


def test_an_action_that_changes_nothing_does_not_finish_an_unverified_run():
    brain, provider, _, _ = _live(
        ['click 746 519\ndone "submitted"\n', "click 100 200\n"],
        early_done_threshold=None,
        verify_done=False,
        max_turns=2,
    )
    result = asyncio.run(brain.run("submit the form"))
    assert result.status != "done", result
    assert len(provider.calls) == 2


def test_a_change_stamped_with_the_dispatch_time_still_counts_as_a_change():
    """A coarse clock (Windows) can give the frame that shows the click's effect
    the same time as the click: that is a change, not a no-op."""
    brain, provider, _, _ = _live(
        ['click 746 519\ndone "submitted"\n'], decider=FakeDecider({"risk": 0, "step_done": 0.9})
    )
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("submit the form"))
    assert result.status == "done" and result.turns == 1 and len(provider.calls) == 1


REST_SKIPPED = "The lines after the rejected line did not run"


def _context(provider, i):
    return provider.calls[i]["messages"][1].content


def test_lines_after_a_rejected_line_do_not_run():
    # The click that was to focus the field never ran: the text and the Return
    # would go to whatever has the focus.
    for bad in ("click 99999 1", "press #99", "press nosuchkey", "wait 99999", "click Save", "Open Safari"):
        brain, provider, backend, _ = make(
            [f'click 10 10\n{bad}\ntype "x"\npress return\ndone "saved"\n', 'done "ok"\n'],
            dry_run=False,
            app_response_timeout_s=0.01,
            early_done_threshold=None,
        )
        result = asyncio.run(brain.run("t"))
        assert result.status == "done" and result.summary == "ok" and result.turns == 2, bad
        assert len(clicks(backend)) == 1, bad  # the line before it ran
        assert not any(e.kind in ("unicode", "key_down") for e in backend.posted), bad
        assert f"rejected '{bad}'" in _context(provider, 1) and REST_SKIPPED in _context(provider, 1), bad


def test_a_question_followed_only_by_rejected_lines_is_still_a_question():
    for after in ("click Save\n", "Click OK\nOpen Safari\n", 'note "x"\nclick Save\nsay "Tell me."\n'):
        brain, provider, _, _ = make('say "Which account?"\n' + after)
        result = asyncio.run(brain.run("log in"))
        assert result.status == "asked" and len(provider.calls) == 1, after
        assert result.summary == "Which account?", after
    # Not when it was no question, came after the lost line, or a line that can run is lost too.
    for reply in (
        'say "Saving it."\nclick Save\n',
        'click Save\nsay "Which account?"\n',
        'say "Which account?"\nclick Save\nclick 10 10\n',
        'click 10 10\nsay "Which account?"\nclick Save\n',
    ):
        brain, provider, _, _ = make([reply, 'done "ok"\n'])
        assert asyncio.run(brain.run("log in")).status == "done", reply
        assert len(provider.calls) == 2, reply


def test_a_turn_stopped_by_a_rejected_line_is_not_a_model_that_only_talks():
    brain, provider, _, _ = make(["click Save\n"] * TALK_TURNS + ['done "ok"\n'], max_turns=TALK_TURNS + 1)
    assert asyncio.run(brain.run("t")).status == "done" and len(provider.calls) == TALK_TURNS + 1
    # Still bounded.
    brain, provider, _, _ = make("click Save\n", max_turns=LOST_TURNS + 2)
    result = asyncio.run(brain.run("t"))
    assert result.status == "stuck" and result.error == LOST_STUCK and len(provider.calls) == LOST_TURNS


def test_a_question_with_a_malformed_wait_is_still_a_question():
    question = 'say "Which account?"\nwait for the user\n'
    brain, provider, _, _ = make(question)
    result = asyncio.run(brain.run("log in"))
    assert result.status == "asked" and len(provider.calls) == 1
    # Not when an action after it did not run.
    brain, provider, _, _ = make([question + "click 10 10\n", 'done "ok"\n'])
    result = asyncio.run(brain.run("log in"))
    assert result.status == "done" and REST_SKIPPED in _context(provider, 1)


def test_a_caret_after_a_click_ends_the_wait_and_is_no_screen_change():
    brain, provider, backend, _ = _live(
        ["click 200 300\n", 'done "in the field"\n'],
        decider=FakeDecider({"risk": 0, "step_done": 0.9}),
        early_done_threshold=None,
    )
    brain.cfg.app_response_timeout_s = 3600  # only the frame can end the wait
    run = brain.executor.execute

    async def execute(cmd, frame):
        res = await run(cmd, frame)
        if cmd.verb == "click":
            brain.ring.told(brain.ring.newest())
            f = brain.ring.push(Frame(b"\xff\xd8caret", 1280, 831, brain.clock.now() + 0.05, display=DISPLAY))
            f.meta["changed_rect"] = []
            brain.ring.told(f)
        return res

    brain.executor.execute = execute

    async def go():
        async with asyncio.timeout(20):
            return await brain.run("click into the notes field")

    before = brain.ring.changes
    result = asyncio.run(go())
    assert result.status == "done" and len(provider.calls) == 2 and _clicks(backend) == 1
    assert brain.ring.changes == before
    assert "screen change after" not in _context(provider, 1)


def _caret_then_page(brain, page_after):
    """Each click shows a caret at once, which ends the wait for the screen, and
    the new page only later: `page_after(push)` says when."""
    run = brain.executor.execute

    def push(what, rect):
        jpeg = b"\xff\xd8" + what + bytes([brain.ring.seq])
        f = brain.ring.push(Frame(jpeg, 1280, 831, brain.clock.now() + 0.05, display=DISPLAY))
        f.meta["changed_rect"] = rect
        brain.ring.told(f)
        brain.ring.notify()

    async def execute(cmd, frame):
        res = await run(cmd, frame)
        if cmd.verb == "click":
            brain.ring.told(brain.ring.newest())
            push(b"caret", [])
            page_after(lambda: push(b"page", [0, 0, 900, 700]))
        return res

    brain.executor.execute = execute


def test_a_page_that_comes_after_the_caret_is_progress():
    """A wizard: the same click each turn. The turn's check runs before the
    page is there, but the page counts before the next turn is judged."""
    brain, provider, backend, _ = _live(["click 900 700\n"] * 5 + ['done "ok"\n'], max_turns=8)
    brain.cfg.verify_done, brain.cfg.app_response_timeout_s = False, 60
    waiting = []
    _caret_then_page(brain, waiting.append)
    check = brain._after_repeat

    async def then_page(result):
        ended = await check(result)
        while waiting:
            waiting.pop()()
        return ended

    brain._after_repeat = then_page
    result = asyncio.run(brain.run("finish the setup wizard"))
    assert result.status == "done" and _clicks(backend) == 5
    assert not any("exactly the same actions" in _context(provider, i) for i in range(len(provider.calls)))


def test_a_click_is_not_skipped_while_the_page_may_still_come():
    brain, _, backend, _ = _live(["click 900 700\n"] * 5 + ['done "ok"\n'], max_turns=8)
    brain.cfg.verify_done, brain.cfg.app_response_timeout_s = False, 60
    # A model faster than the app: the page comes when the next turn is under way.
    _caret_then_page(brain, lambda push: asyncio.get_running_loop().call_later(0.05, push))
    result = asyncio.run(brain.run("finish the setup wizard"))
    assert result.status == "done" and _clicks(backend) == 5


def test_a_wait_that_is_too_long_is_not_a_question():
    brain, provider, _, _ = make(['say "Waiting for the download"\nwait 60000\n', 'done "ok"\n'])
    result = asyncio.run(brain.run("download it"))
    assert result.status == "done" and "rejected 'wait 60000'" in _context(provider, 1)


def test_a_held_key_is_still_let_go_after_a_rejected_line():
    brain, provider, backend, _ = make(["hold shift\nclick 99999 1\nclick 5 5\nrelease shift\n", 'done "ok"\n'])
    asyncio.run(brain.run("t"))
    assert clicks(backend) == [] and "Held modifiers: none" in _context(provider, 1)


def test_a_drag_under_way_goes_on_after_a_rejected_line():
    script = "move 100 100\nhold mouse\nmove 5000 300\nclick 7 7\nmove 400 300\nrelease mouse\nmove 9 9\n"
    brain, _, _, _ = make([script, 'done "ok"\n'])
    result = asyncio.run(brain.run("drag it"))
    ran = [t.command for t in result.timings]
    assert ran == ["move 100 100", "hold mouse", "move 400 300", "release mouse", 'done "ok"']


def test_a_sentence_that_starts_like_a_command_stops_nothing():
    brain, _, backend, _ = make(["Scroll down to find the prices.\nclick 10 10\n", 'done "ok"\n'])
    asyncio.run(brain.run("t"))
    assert len(clicks(backend)) == 1
    brain, provider, _, _ = make('say "Which account?"\nTask paused until you answer.\n')
    result = asyncio.run(brain.run("t"))
    assert result.status == "asked" and len(provider.calls) == 1


def test_lines_after_a_rejected_drawing_or_note_still_run():
    for bad in ("circle 99999 10 5", 'note "cut', "inspect 10 10 0 0", 'say "cut'):
        brain, provider, backend, _ = make([f"{bad}\nclick 10 10\n", 'done "ok"\n'])
        asyncio.run(brain.run("t"))
        assert len(clicks(backend)) == 1, bad
        assert "rejected" in _context(provider, 1) and REST_SKIPPED not in _context(provider, 1), bad


def test_a_task_with_a_rejected_line_is_not_judged_done_early():
    brain, provider, _, _ = make(
        ['click 10 10\nclick 99999 1\ntype "x"\n', 'done "ok"\n'], dry_run=False, app_response_timeout_s=0.01
    )
    result = asyncio.run(brain.run("t"))
    assert result.summary == "ok" and len(provider.calls) == 2


def test_saying_with_a_rejected_action_is_not_a_question():
    for turn in ('say "Opening Settings"\nclick 99999 20\n', 'click 99999 20\nsay "Clicked"\n'):
        brain, provider, _, _ = make([turn, 'done "ok"\n'], dry_run=False, app_response_timeout_s=0.01)
        result = asyncio.run(brain.run("open settings"))
        assert result.status == "done" and result.turns == 2, turn
        assert "rejected 'click 99999 20'" in _context(provider, 1)


def _replan_during(script, reason="needs_replan"):
    """Interrupt the first turn while its reply streams, once `say` ran."""
    brain, provider, backend, _ = make([script, 'done "ok"\n'], delay=0.005, dry_run=False, replan_check=False)

    async def go():
        async def stop():
            while script.startswith("say") and not brain.said or not provider.calls:
                await asyncio.sleep(0)
            if reason == "needs_replan":
                brain.feedback.append("The screen changed unexpectedly; re-plan from the new screenshot.")
            brain.interrupt(reason)

        stopper = asyncio.create_task(stop())
        result = await brain.run("t")
        await stopper
        return result

    return asyncio.run(go()), provider, backend


def test_saying_before_a_replan_is_not_a_question():
    result, provider, backend = _replan_during('say "I will click Save"\n' + "x" * 400 + "\nclick 10 10\n")
    assert result.status == "done" and len(provider.calls) == 2 and clicks(backend) == []


def test_a_whole_question_stays_one_when_the_user_moves_the_mouse():
    brain, provider, _, _ = make(['say "Which account?"\n', 'done "ok"\n'], dry_run=False, replan_check=False)
    turn = brain._turn

    async def then_mouse(n):
        ended = await turn(n)
        brain.interrupt("user mouse_down")
        return ended

    brain._turn = then_mouse
    result = asyncio.run(brain.run("log in"))
    assert result.status == "asked" and len(provider.calls) == 1


def test_a_whole_question_stays_one_when_the_screen_changes_just_after_it():
    brain, provider, _, _ = make(['say "Which account?"\n', 'done "ok"\n'], dry_run=False, replan_check=False)
    turn = brain._turn

    async def then_replan(n):
        ended = await turn(n)
        brain.interrupt("needs_replan")
        return ended

    brain._turn = then_replan
    result = asyncio.run(brain.run("log in"))
    assert result.status == "asked" and len(provider.calls) == 1


def _local(script, moves=True, **cfg):
    """A live run with the default decider, on a screen that answers every action."""
    brain, provider, backend, _ = _live(script, decider=LocalDecider(), **cfg)
    if moves:
        _screen_moves_after_each_action(brain)
    return brain, provider, backend


def test_a_done_written_with_an_action_is_confirmed_on_a_new_picture():
    """The default decider never sees the screen: it has no verdict to give."""
    brain, provider, backend = _local(['click 10 10\ndone "saved"\n', 'done "saved"\n'])
    result = asyncio.run(brain.run("save it"))
    assert result.status == "done" and len(provider.calls) == 2 and len(clicks(backend)) == 1
    assert UNSEEN_DONE in _context(provider, 1)

    # `done` alone, on a picture taken after the last action, needs no more turns.
    for first in ("click 10 10\n", 'note "seen"\n'):
        brain, provider, _ = _local([first, 'done "saved"\n'])
        result = asyncio.run(brain.run("save it"))
        assert result.status == "done" and len(provider.calls) == 2, first
        assert UNSEEN_DONE not in _context(provider, 1)


def test_a_done_that_always_comes_with_another_action_ends_unverified():
    scripts = [f'click {10 * i} 10\ndone "saved"\n' for i in range(1, 9)]
    brain, provider, _ = _local(scripts, max_turns=8)
    result = asyncio.run(brain.run("save it"))
    assert result.status == "unverified" and len(provider.calls) == DONE_TURNS
    assert "without seeing the result of its last action (it said so 4 times in a row)" in result.error


def test_the_same_lines_written_with_done_again_run_once():
    again = 'click 10 10\ndone "saved"\n'
    brain, provider, backend = _local([again] * 8, max_turns=8)
    result = asyncio.run(brain.run("save it"))
    assert result.status == "unverified" and len(provider.calls) == DONE_TURNS and len(clicks(backend)) == 1
    assert UNSEEN_DONE in _context(provider, 1)
    for i in (2, 3):
        assert not_run_again(["click 10 10"]) in _context(provider, i)

    # It looks, and says so.
    brain, provider, backend = _local([again, again, 'done "saved"\n'])
    result = asyncio.run(brain.run("save it"))
    assert result.status == "done" and len(provider.calls) == 3 and len(clicks(backend)) == 1

    # Once more on purpose: without `done` it runs, also after it was not run with it.
    for scripts in ([again, "click 10 10\n"], [again, again, "click 10 10\n"]):
        brain, provider, backend = _local([*scripts, 'done "saved"\n'])
        result = asyncio.run(brain.run("save it"))
        assert result.status == "done" and len(clicks(backend)) == 2, scripts

    # Not when a reply between them has no command, nor beside a line that cannot be read.
    for scripts in ([again, "Hm.\n", again], ['click 10 10\nClick on the button to finish.\ndone "saved"\n'] * 2):
        brain, provider, backend = _local([*scripts, 'done "saved"\n'])
        result = asyncio.run(brain.run("save it"))
        assert result.status == "done" and len(clicks(backend)) == 1, scripts

    # Lines that differ run, all of them, in order.
    for reply, n in (
        ('click 10 10\nclick 30 30\ndone "saved"\n', 3),
        ('click 10 11\ndone "saved"\n', 2),
        ('say "Again."\nclick 10 10\ndone "saved"\n', 1),
    ):
        brain, provider, backend = _local([again, reply, 'done "saved"\n'])
        result = asyncio.run(brain.run("save it"))
        assert result.status == "done" and len(clicks(backend)) == n, reply


def test_lines_are_remembered_only_until_something_else_is_done():
    again = 'click 10 10\ndone "saved"\n'
    # Another action between them, and another task.
    brain, _, backend = _local([again, "click 30 30\n", again, 'done "saved"\n'])
    assert asyncio.run(brain.run("save it")).status == "done" and len(clicks(backend)) == 3
    brain, _, backend = _local([again, 'done "saved"\n'] * 2)
    for n in (1, 2):
        assert asyncio.run(brain.run("save it")).status == "done" and len(clicks(backend)) == n


def test_lines_that_did_not_all_run_are_not_held_back():
    both = 'click 10 10\nclick 30 30\ndone "saved"\n'
    brain, provider, backend = _local([both, both, 'done "saved"\n'])
    brain.stops_on_refused_line = False  # as behind a client in Background
    run, sent = brain.executor.execute, []

    async def fails_once(cmd, frame):
        res = await run(cmd, frame)
        sent.append(cmd.as_written)
        return ExecResult(cmd, error="input: post: denied") if sent == ["click 10 10", "click 30 30"] else res

    brain.executor.execute = fails_once
    assert asyncio.run(brain.run("save it")).status == "done"
    assert [line for line in sent if line.startswith("click")] == ["click 10 10", "click 30 30"] * 2


def test_a_wait_written_again_is_not_waited_for_again():
    again = 'click 10 10\nwait 20\nsay "Saved."\ndone "saved"\n'
    brain, _, backend = _local([again, again, 'done "saved"\n'])
    assert asyncio.run(brain.run("save it")).status == "done" and len(clicks(backend)) == 1
    ran = [line.split(" ")[0] for line in brain.confirmed if "skipped" not in line]
    assert ran.count("wait") == 1 and ran.count("say") == 2, brain.confirmed


def test_the_user_hears_of_lines_that_were_not_run_when_no_turn_follows():
    again = 'click 10 10\ndone "saved"\n'
    brain, _, backend = _local([again, again], max_turns=2)
    result = asyncio.run(brain.run("save it"))
    assert (result.status, len(clicks(backend))) == ("unverified", 1) and NOT_RUN_TWICE in failure_message(result)
    # A reply that was cut off.
    brain, provider, backend = _local([again, 'click 10 10\ndone "sa'], max_turns=2)
    stream = provider.stream

    async def cut_the_second(*a, **k):
        async for chunk in stream(*a, **k):
            yield chunk
        provider.timing.cut = "length" if len(provider.calls) == 2 else None

    provider.stream = cut_the_second
    result = asyncio.run(brain.run("save it"))
    assert (result.status, len(clicks(backend))) == ("max_turns", 1)
    assert failure_message(result) == f"Stopped after 2 turns without finishing: {NOT_RUN_TWICE}"
    # Nothing to say when all ran.
    brain, _, _ = _local("click 10 10\n", max_turns=2)
    assert failure_message(asyncio.run(brain.run("t"))) == "Stopped after 2 turns without finishing"


def test_a_wanted_repeat_that_was_left_out_does_not_end_silently():
    """ "Press Next twice": the second click is not run, and the model calls it done."""
    again, done = 'click 640 700\ndone "Pressed twice."\n', 'done "Pressed twice."\n'
    brain, _, backend = _local([again, again, done, done])
    result = asyncio.run(brain.run("press Next twice"))
    assert (result.status, result.summary, len(clicks(backend))) == ("done", "Pressed twice.", 1)
    assert result.notice == NOT_RUN_TWICE and not result.error
    # The next task starts without it.
    assert asyncio.run(brain.run("and now?")).notice == ""

    # Run after all: nothing was left out.
    brain, _, backend = _local([again, again, "click 640 700\n", done])
    result = asyncio.run(brain.run("press Next twice"))
    assert (result.status, len(clicks(backend)), result.notice) == ("done", 2, "")
    # Something else runs, and only one of two lines: it still was.
    both = 'click 10 10\nclick 30 30\ndone "x"\n'
    for later in ("click 50 50\n", "click 10 10\n"):
        brain, _, _ = _local([both, both, later, 'done "x"\n'])
        assert asyncio.run(brain.run("t")).notice == NOT_RUN_TWICE, later
    # The first of two was, though the second ran after all.
    other = 'click 30 30\ndone "x"\n'
    brain, _, _ = _local([again, again, "click 30 30\n", other, other, "click 30 30\n", done], max_turns=9)
    assert asyncio.run(brain.run("t")).notice == NOT_RUN_TWICE
    # Any other end says it once, however long ago it was, and however often.
    for scripts, turns in (([again, again, "wait 1\n"], 3), ([again] * 4, 9)):
        brain, _, _ = _local(scripts, max_turns=turns)
        result = asyncio.run(brain.run("press Next twice"))
        assert result.status in ("max_turns", "unverified") and result.error.count(NOT_RUN_TWICE) == 1
        assert result.notice == ""


def test_a_repeat_left_out_of_a_reply_that_was_cut_off_is_told_when_done():
    brain, provider, _ = _local(['click 10 10\ndone "saved"\n', 'click 10 10\ndone "sa', 'done "saved"\n'])
    stream = provider.stream

    async def cut_the_second(*a, **k):
        async for chunk in stream(*a, **k):
            yield chunk
        provider.timing.cut = "length" if len(provider.calls) == 2 else None

    provider.stream = cut_the_second
    result = asyncio.run(brain.run("save it"))
    assert (result.status, result.notice) == ("done", NOT_RUN_TWICE)


def test_the_same_lines_in_a_reply_that_was_cut_off_do_not_run_again():
    """Nobody knows whether `done` was to follow."""
    brain, provider, backend = _local(['click 10 10\ndone "saved"\n', 'click 10 10\ndone "sa', 'done "saved"\n'])
    stream = provider.stream

    async def cut_the_second(*a, **k):
        async for chunk in stream(*a, **k):
            yield chunk
        provider.timing.cut = "length" if len(provider.calls) == 2 else None

    provider.stream = cut_the_second
    result = asyncio.run(brain.run("save it"))
    assert result.status == "done" and len(clicks(backend)) == 1
    assert not_run_again(["click 10 10"]) in _context(provider, 2)


def test_a_number_that_names_another_element_now_is_pressed():
    """#3 opened a dialog, whose #3 is another button."""

    def table(name, seq):
        el = dict(n=3, role="AXButton", title=name, x=10, y=10, w=80, h=20)
        return parse_table(dict(table=name, frame_seq=seq, frame=[1280, 831], elements=[el]))

    for later, presses in (("Open", 1), ("Save", 2)):
        brain, _, _ = _local(['press #3\ndone "saved"\n'] * 2 + ['done "saved"\n'])
        brain.elements, sent = ElementStore(), []
        brain.elements.put(table("Open", 1))

        async def execute(cmd, frame, brain=brain, sent=sent, later=later):
            if cmd.verb == "el_press":
                sent.append(cmd.args["element"]["title"])
                _show(brain, f"after {len(sent)}", [0, 0, 900, 600])
                brain.elements.put(table(later, brain.ring.seq))
            return ExecResult(cmd)

        brain.executor.execute = execute
        assert asyncio.run(brain.run("save it")).status == "done"
        assert sent == ["Open", "Save"][:presses]


def test_a_number_names_another_element_in_another_table():
    def press(name, x=10):
        table = {3: {"role": "AXButton", "title": name, "frame": [x, 10, 80, 20]}}
        return act_key(parse_line("press #3", elements=table))

    assert press("Open") == press("Open", x=90) != press("Save")


def test_a_done_the_check_never_accepts_ends_the_run():
    brain, provider, _, _ = _live('done "booked"\n', max_turns=20)
    result = asyncio.run(brain.run("book it"))
    assert result.status == "unverified" and len(provider.calls) == DONE_TURNS
    assert "4 times in a row" in result.error


def test_a_model_that_only_talks_is_stopped():
    brain, provider, _, _ = _live("I cannot install software here.\n", max_turns=20)
    result = asyncio.run(brain.run("install it"))
    assert result.status == "stuck" and len(provider.calls) == TALK_TURNS
    assert result.notice == TALK_STUCK and "cannot install" not in result.notice
    # One reply without a command is no reason to stop.
    talk = "Let me think.\n"
    brain, provider, _, _ = _live(
        [talk, talk, "click 10 10\n", talk, talk, 'say "Which one?"\n'], early_done_threshold=None
    )
    assert asyncio.run(brain.run("t")).status == "asked" and len(provider.calls) == 6


def _settles(brain):
    """How long the brain waited for the screen before each turn, in ms."""
    waits = []

    class Log:
        def event(self, type_, **fields):
            if type_ == "turn":
                waits.append(fields.get("settle_ms"))

    brain.telemetry = Log()
    return waits


def test_an_action_is_waited_for_once_and_a_line_never_sent_not_at_all():
    scripts = ["click 10 10\n", 'note "a"\n', 'note "b"\n', 'done "ok"\n']
    brain, _, _, _ = _live(scripts, decider=FakeDecider({"step_done": 0.6}))
    brain.cfg.app_response_timeout_s = 0.3
    waits = _settles(brain)
    assert asyncio.run(brain.run("t")).status == "done"
    assert waits[0] is None and waits[1] >= 290 and waits[2:] == [None, None]

    for refused in (True, False):
        brain, _, _, _ = _live(["click 10 10\n", 'done "ok"\n'], decider=FakeDecider({"step_done": 0.6}))
        brain.cfg.app_response_timeout_s = 0.3
        brain.stops_on_refused_line = False

        async def fails(cmd, frame, refused=refused):
            return ExecResult(cmd, error="it failed" if cmd.verb == "click" else None, refused=refused)

        brain.executor.execute = fails
        waits = _settles(brain)
        assert asyncio.run(brain.run("t")).status == "done"
        assert waits[1] is None if refused else waits[1] >= 290, "an unknown failure may have acted"


def test_a_release_is_waited_for_before_the_done_after_it():
    """Letting go ends a drag: what it did is waited for like any action."""
    scripts = ["move 300 300\nhold mouse\nmove 400 300\n", 'release mouse\ndone "moved"\n', 'done "moved"\n']
    for decider, calls in ((LocalDecider(), 3), (FakeDecider({"risk": 0, "step_done": 0.6}), 2)):
        brain, provider, _, _ = _live(scripts, decider=decider)
        brain.cfg.app_response_timeout_s = 0.3
        waits, settle, took = _settles(brain), brain._settle, []

        async def settled(brain=brain, settle=settle, took=took):
            before = brain._settled_t
            await settle()
            took.append(brain._settled_t != before)

        brain._settle = settled
        assert asyncio.run(brain.run("drag it")).status == "done" and len(provider.calls) == calls
        assert waits[1] >= 290 and sum(took) == 2, "after the drag, and after the button-up"
        if calls == 3:
            assert waits[2] >= 290 and UNSEEN_DONE in _context(provider, 2)


def test_a_button_let_go_between_two_turns_is_waited_for():
    """A replan ends the turn with a button down: the brain moves back and lets go before it asks again."""
    scripts = ["move 300 300\nhold mouse\nmove 400 300\n", 'done "ok"\n']
    brain, provider, backend, _ = _live(scripts, decider=FakeDecider({"risk": 0, "step_done": 0.6}), replan_check=False)
    brain.cfg.app_response_timeout_s = 0.3
    turn, waited = brain._turn, []

    async def then_replan(n):
        waited.append(brain._last_dispatch_t == brain._settled_t)
        ended = await turn(n)
        if n == 1:
            brain.interrupt("needs_replan")
        return ended

    brain._turn = then_replan
    assert asyncio.run(brain.run("drag it")).status == "done"
    assert any(e.kind == "mouse_up" for e in backend.posted) and waited == [True, True]


def test_after_a_failed_fast_try_a_refusal_is_no_proof_that_nothing_happened():
    """The first try may have moved the focus."""
    brain, _, _, _ = _live(["click 10 10\n", 'done "ok"\n'], decider=FakeDecider({"risk": 0, "step_done": 0.6}))
    brain.cfg.app_response_timeout_s = 0.3
    brain.stops_on_refused_line = False
    assess, tries = brain.gate.assess, []

    async def fast(cmd, frame, context, *, allow_fast=True, **kw):
        verdict = await assess(cmd, frame, context, allow_fast=allow_fast, **kw)
        verdict.fast = allow_fast and cmd.verb == "click"
        return verdict

    async def fails(cmd, frame):
        if cmd.verb != "click":
            return ExecResult(cmd)
        tries.append(cmd)
        return ExecResult(cmd, error=AX_FOCUS_FAILED if len(tries) == 1 else "refused", refused=len(tries) > 1)

    brain.gate.assess, brain.executor.execute = fast, fails
    waits = _settles(brain)
    assert asyncio.run(brain.run("t")).status == "done" and len(tries) == 2
    assert waits[1] is not None and waits[1] >= 290


def test_a_stop_or_a_takeover_in_the_pause_before_a_turn_sends_nothing_to_the_model():
    for how, status, calls in [("stop", "stopped", 1), ("mouse", "done", 2)]:
        brain, provider, _, _ = _live(["click 10 10\n", 'done "ok"\n'], decider=FakeDecider({"step_done": 0.6}))
        quiet, made = brain._quiet, []

        async def interrupted(early, how=how, quiet=quiet, brain=brain, provider=provider, made=made):
            if not made:
                brain.killswitch.trigger("Esc") if how == "stop" else brain.interrupt("user mouse_down")
            await quiet(early)
            made.append(len(provider.calls))

        brain._quiet = interrupted
        result = asyncio.run(brain.run("t"))
        assert (result.status, len(provider.calls), result.turns) == (status, calls, calls), how
        assert made[0] == 1
        if how == "mouse":
            assert "The user interrupted; re-check the screen before acting." in _context(provider, 1)


def test_the_next_turn_waits_for_new_pixels_to_come_to_rest():
    brain, _, _, _ = _live("click 10 10\n")

    async def go():
        loop, frames = asyncio.get_running_loop(), []

        def push(i):
            frames.append(loop.time())
            brain.ring.push(Frame(f"part {i}".encode(), 1280, 831, brain.clock.now(), changed=True))

        # The last after 250 ms: a client that sends four pictures a second is still drawing.
        for i, at in enumerate((0, 0.08, 0.16, 0.41)):
            loop.call_later(at, push, i)
        await asyncio.sleep(0.02)
        await brain._quiet(None)
        assert len(frames) == 4 and loop.time() - frames[-1] >= QUIET_LEAST_S - 0.03
        start = loop.time()
        await brain._quiet(None)
        assert loop.time() - start < 0.1, "at rest already"

    asyncio.run(go())


PAGE, SPIN, TEXT = [0, 0, 1000, 600], [1100, 20, 48, 48], [200, 200, 300, 20]


def _show(brain, jpeg, rect, **meta):
    """A frame as a client sends it: the pixels, then what changed ([]: nothing)."""
    f = Frame(jpeg.encode(), 1280, 831, brain.clock.now(), changed=brain.ring.newest().jpeg != jpeg.encode())
    brain.ring.push(f)
    f.meta.update(changed_rect=rect, **meta)
    brain.ring.told(f)
    return f


def _quiet_for(before, after):
    """How long `_quiet` waits (ms) after a line, while the client sends these
    frames: when (ms after the line), the bytes, and what changed."""
    brain, _, _, _ = _live("click 10 10\n", decider=LocalDecider())
    ring = brain.ring

    def show(jpeg, rect):
        _show(brain, jpeg, rect)

    async def go():
        loop = asyncio.get_running_loop()
        ring.push(Frame(b"first", 1280, 831, brain.clock.now(), changed=True))
        ring.told(ring.newest())
        asked = brain.clock.now()
        await asyncio.sleep(0.03)
        for jpeg, rect in before:
            show(jpeg, rect)
            await asyncio.sleep(0.03)
        brain._moving = ring.moving(asked, brain.clock.now())
        brain._last_dispatch_t = brain.clock.now()
        start = loop.time()
        await asyncio.sleep(0.02)
        for at, jpeg, rect in after:
            loop.call_at(start + at / 1000, show, jpeg, rect)
        await asyncio.sleep(0.05)
        await brain._quiet(None)
        return 1000 * (loop.time() - start)

    return asyncio.run(go())


def test_what_moves_by_itself_does_not_hold_the_next_turn_up():
    spun = [("a", SPIN), ("b", SPIN), ("c", SPIN)]
    spins = [(at, f"spin {at}", SPIN) for at in range(150, 1300, 100)]
    beside = [(50, "typed", TEXT), *spins]
    assert 310 < _quiet_for(spun, beside) < 700
    assert _quiet_for([], beside) > 950, "it only began with the line"
    assert _quiet_for(spun, spins) > 950, "what the line did may lie in it, or still come"
    video = [(jpeg, PAGE) for jpeg, _ in spun]
    assert _quiet_for(video, [(50, "typed", TEXT), *[(at, j, PAGE) for at, j, _ in spins]]) > 950


def test_a_dialog_inside_a_moving_area_is_waited_for():
    # A mark that moves about in 200 x 200, and something drawn over it later.
    spun = [("a", [400, 300, 40, 40]), ("b", [560, 460, 40, 40]), ("c", [400, 300, 40, 40])]
    dialog = [(50, "typed", TEXT), (200, "d", [560, 460, 40, 40]), (330, "dialog", [410, 320, 180, 150])]
    assert _quiet_for(spun, dialog) > 610
    # A panel of 23 % is no spinner, whatever moved in it.
    panel = [("a", [300, 200, 500, 500]), ("b", [400, 300, 40, 40]), ("c", [400, 300, 40, 40])]
    assert _quiet_for(panel, dialog) > 610


def test_an_area_that_moves_by_itself_is_known_and_bounded():
    """At most 4 % of 1280 x 831, and a change in it only when it is about as large as those before."""

    def ring(*rects):
        brain, _, _, _ = _live("click 10 10\n")
        brain.ring.told(brain.ring.newest())
        asked = brain.clock.now()
        time.sleep(0.02)  # longer than a tick of a coarse clock
        for i, rect in enumerate(rects):
            _show(brain, f"{i}", rect)
        return brain, brain.ring.moving(asked, brain.clock.now())

    # Together 200 x 212 (3.99 %), and one line more.
    assert ring([100, 100, 40, 40], [260, 272, 40, 40], [100, 100, 40, 40])[1]
    assert not ring([100, 100, 40, 40], [260, 273, 40, 40], [100, 100, 40, 40])[1]
    assert not ring(SPIN, SPIN)[1], "two changes may be an app that still draws"

    def outside(rect):
        """The change after a line, beside a mark that moves in 200 x 200, counts."""
        brain, moving = ring([100, 100, 40, 40], [260, 260, 40, 40], [100, 100, 40, 40])
        t = brain.clock.now() - 1
        _show(brain, "typed", TEXT)
        f = _show(brain, "next", rect)
        f.t = t + 5
        return brain.ring.last_outside_t(moving, t) == f.t

    assert not outside([150, 150, 40, 40]) and not outside([150, 150, 56, 56])
    assert outside([150, 150, 57, 40]) and outside([150, 150, 40, 57]), "wider, or higher"
    assert outside([91, 150, 40, 40]) and not outside([92, 150, 40, 40])


def test_a_moving_area_ends_with_a_new_window_and_soon_after_it_stops():
    brain, _, _, _ = _live("click 10 10\n")
    ring = brain.ring
    ring.told(ring.newest())
    asked = brain.clock.now()
    time.sleep(0.02)
    for jpeg in "abc":
        last = _show(brain, jpeg, SPIN, windows=1)
    assert ring.moving(asked, last.t + 0.99)
    assert not ring.moving(asked, last.t + 1.01), "it stopped"
    moving = ring.moving(asked, last.t)
    t = last.t - 1
    _show(brain, "typed", TEXT, windows=1).t = t + 5
    f = _show(brain, "spins", SPIN, windows=1)
    f.t = t + 6
    assert ring.last_outside_t(moving, t) == t + 5
    f.meta["windows"] = 2
    assert ring.last_outside_t(moving, t) == t + 6, "another picture"


def test_beside_a_spinner_the_wait_counts_from_the_action():
    """The frame that shows it can come before the acknowledgement."""
    brain, _, _, _ = _live("click 10 10\n", decider=LocalDecider())

    async def go():
        loop = asyncio.get_running_loop()
        asked = brain.clock.now()
        for jpeg in "abc":
            await asyncio.sleep(0.03)
            _show(brain, jpeg, SPIN, captured=0.5)
        brain._moving = brain.ring.moving(asked, brain.clock.now())
        assert brain._moving
        _show(brain, "typed", TEXT, captured=2.0)
        await asyncio.sleep(0.2)
        brain._last_dispatch_t, brain._last_dispatch_client_t = brain.clock.now(), 1.0
        start = loop.time()
        for i in range(12):
            loop.call_later(0.05 + i / 10, _show, brain, f"spin {i}", SPIN)
        await brain._quiet(None)
        return 1000 * (loop.time() - start)

    assert 270 < asyncio.run(go()) < 700


def test_the_two_brains_tell_the_model_the_same():
    """planner.rs has no Python to share these words with."""
    source = Path(__file__).parents[1] / "clients/brain/server/src/planner.rs"
    rust = re.sub(r"\\\n\s*", "", source.read_text(encoding="utf-8").replace("\r\n", "\n")).replace('\\"', '"')
    again = not_run_again(["X"]).removeprefix("X")
    for words in (again, NOT_RUN_TWICE, UNSEEN_DONE, STALE_HINT, *RECOVERY_HINTS.values()):
        assert words in rust, words


def test_the_model_is_told_who_interrupted():
    script = "x" * 400 + "\nclick 10 10\n"
    _, provider, _ = _replan_during(script)
    assert "The screen changed unexpectedly" in _context(provider, 1)
    assert "The user interrupted" not in _context(provider, 1)
    # The reply was cut before its first line: it was not a reply without commands.
    assert "no valid command lines" not in _context(provider, 1)
    _, provider, _ = _replan_during(script, "user mouse_down")
    assert "The user interrupted; re-check the screen before acting." in _context(provider, 1)
