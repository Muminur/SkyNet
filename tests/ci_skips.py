"""The Python tests that may skip in CI, and the rule that no others do.

The CI jobs set SKYNET_REQUIRE_TESTS=1. There a test that skips fails, unless
SKIPS lists it for this OS with the reason it gives, and an entry that is not
needed any more (its test ran) fails the run too. Elsewhere a skip is a skip.
tests/conftest.py takes the hooks below.
"""

from __future__ import annotations

import os
import sys

import pytest

# Why a test may skip, as the start of the text it skips with -> the tests, as
# "file.py::test" or "file.py" when every test in the file skips.
NOT_IN_THIS_REPO = {
    "no cask in this tree (the public export has none)": ["test_ci_gate.py::test_the_real_cask_can_be_filled"],
    # docs/install.sh is the finished script, not its template.
    "rendered copy": ["test_install_script.py::test_unrendered_template_refuses_to_guess_a_repo"],
    "migration script not in this tree": ["test_migrate_monorepo.py"],
    "translated quick starts live in the dev repo docs/": [
        "test_voice_local.py::test_translated_quick_starts_match_the_product"
    ],
}
# The macOS job runs these files.
MACOS_ONLY = {
    "needs macOS hdiutil": [
        "test_install_script.py::test_good_hash_installs_the_app",
        "test_install_script.py::test_good_hash_replaces_an_older_install",
        "test_install_script.py::test_bad_or_missing_hash_installs_nothing",
        "test_install_script.py::test_bad_hash_keeps_the_existing_install",
    ],
    "needs macOS say and afconvert": [
        "test_voice_local.py::test_voice_file_with_whisper_local_runs_offline",
        "test_voice_local.py::test_spanish_request_drives_a_dry_run_session_through_the_scripted_model",
    ],
}
# The Python job, on Linux, has shellcheck.
NO_SHELLCHECK = {"shellcheck not installed": ["test_install_script.py::test_shellcheck_clean"]}

SKIPS: dict[str, dict[str, list[str]]] = {
    "win32": {
        **NOT_IN_THIS_REPO,
        **MACOS_ONLY,
        **NO_SHELLCHECK,
        "shell-script fakes and POSIX ownership checks": ["test_accounts.py"],
        "POSIX permission bits": ["test_app_notes.py::test_the_notes_file_is_owner_only"],
        "pseudo-terminals are POSIX": [
            "test_confirm_typeahead.py::test_a_yes_typed_before_the_prompt_opens_does_not_approve",
            "test_confirm_typeahead.py::test_a_yes_typed_after_the_prompt_opens_approves",
            "test_confirm_typeahead.py::test_only_the_keys_before_the_prompt_are_dropped",
            "test_confirm_typeahead.py::test_a_flush_that_fails_does_not_approve",
            "test_confirm_typeahead.py::test_the_live_prompt_ignores_live_typed_before_it",
            "test_confirm_typeahead.py::test_the_live_prompt_still_takes_live_typed_after_it",
        ],
        "no Codex is trusted on Windows yet": [
            "test_bench_speed.py::test_codex_stub_planner_runs_a_task_with_its_start_up_delay",
            "test_provider_warm.py",
            "test_chatgpt_provider.py::test_find_codex_uses_trusted_folders_and_never_installs",
            "test_chatgpt_provider.py::test_relative_empty_and_current_folder_path_entries_never_run",
            "test_chatgpt_provider.py::test_usual_install_folders_win_over_earlier_path_folders",
            "test_chatgpt_provider.py::test_codex_others_can_replace_is_refused",
            "test_chatgpt_provider.py::test_login_status_runs_only_the_cli",
            "test_chatgpt_provider.py::test_doctor_reports_presence_and_sign_in_without_tokens",
            "test_chatgpt_provider.py::test_launch_argv_turns_off_tools_and_mcp_servers",
            "test_chatgpt_provider.py::test_plugin_servers_seen_without_the_disable_flags_would_break_the_launch",
            "test_chatgpt_provider.py::test_a_codex_that_cannot_turn_off_the_shell_is_refused",
            "test_chatgpt_provider.py::test_mcp_list_that_cannot_be_read_stops_the_launch",
            "test_chatgpt_provider.py::test_app_server_must_prove_no_mcp_server_is_on",
            "test_chatgpt_provider.py::test_codex_gets_a_trimmed_environment_and_no_api_keys",
            "test_chatgpt_provider.py::test_stub_process_round_trip_is_locked_down_on_the_wire",
            "test_chatgpt_provider.py::test_signed_out_codex_fails_with_the_sign_in_hint",
            "test_chatgpt_provider.py::test_shell_attempt_from_stub_fails_closed",
            "test_chatgpt_provider.py::test_lines_written_as_text_still_go_to_the_parser",
            "test_chatgpt_provider.py::test_a_hung_turn_times_out_and_is_interrupted",
            "test_chatgpt_provider.py::test_one_codex_process_serves_many_turns",
            "test_chatgpt_provider.py::test_open_a_new_safari_tab_reaches_a_dry_run_action_on_fixture_app",
        ],
        "the test server listens on a unix socket": [
            "test_elements.py::test_acknowledged_actions_keep_frame_decision_post_and_ack_marks"
        ],
    },
    "linux": {
        **NOT_IN_THIS_REPO,
        **MACOS_ONLY,
        "argv is decoded as": ["test_app_notes.py::test_cli_json_is_ascii_and_works_under_a_latin1_locale"],
        # The Windows job runs these.
        "Windows-only": [
            "test_windows_control.py::test_windows_serve_and_bridge_end_to_end",
            "test_windows_display.py",
            "test_windows_hook.py",
            "test_windows_input.py::test_input_struct_layout_matches_win32",
            "test_windows_input.py::test_backend_factory_selects_by_platform",
        ],
        "the script builds Windows paths": [
            "test_msi_toolchain.py::test_the_speech_brain_build_gets_separate_arguments"
        ],
        "Windows blocks removal of a file opened without delete sharing": [
            "test_speech_model_storage.py::test_locked_file_can_be_removed_after_the_reader_closes"
        ],
    },
    # For the files the macOS job runs.
    "darwin": {**NOT_IN_THIS_REPO, **NO_SHELLCHECK},
}

used: set[str] = set()


def required() -> bool:
    return os.environ.get("SKYNET_REQUIRE_TESTS") == "1"


def allowed() -> dict[str, str]:
    """The entries for this OS: test or file -> its reason."""
    return {test: reason for reason, tests in SKIPS.get(sys.platform, {}).items() for test in tests}


def keys(nodeid: str) -> list[str]:
    """The entries that could name this test: itself without its parameters, and its file."""
    file, _, test = nodeid.split("[", 1)[0].partition("::")
    file = file.replace("\\", "/").rpartition("/")[2]
    return [f"{file}::{test}", file] if test else [file]


def refuse_unlisted_skip(report) -> None:
    """Turns a skip that is not listed into a failure."""
    if not required() or not report.skipped or hasattr(report, "wasxfail"):
        return
    # A skip's longrepr is (file, line, "Skipped: <reason>").
    reason = str(report.longrepr[2]).removeprefix("Skipped: ")
    entries = allowed()
    for key in keys(report.nodeid):
        if key in entries and reason.startswith(entries[key]):
            used.add(key)
            return
    report.outcome = "failed"
    report.longrepr = f"SKYNET_REQUIRE_TESTS=1: this may not skip here (tests/ci_skips.py): {reason}"


@pytest.hookimpl(wrapper=True)
def pytest_runtest_makereport():
    report = yield
    refuse_unlisted_skip(report)
    return report


@pytest.hookimpl(wrapper=True)
def pytest_make_collect_report():
    report = yield
    refuse_unlisted_skip(report)
    return report


def unneeded(session: pytest.Session) -> list[str]:
    """The entries whose test was in this run and did not skip."""
    ran = {key for item in session.items for key in keys(item.nodeid)}
    return sorted(key for key in allowed() if key in ran and key not in used)


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    complete = exitstatus in (pytest.ExitCode.OK, pytest.ExitCode.TESTS_FAILED) and not session.shouldstop
    if required() and complete and not session.config.option.collectonly and unneeded(session):
        session.exitstatus = pytest.ExitCode.TESTS_FAILED


def pytest_terminal_summary(terminalreporter) -> None:
    session = terminalreporter._session
    if required() and session is not None and not session.config.option.collectonly and not session.shouldstop:
        for key in unneeded(session):
            terminalreporter.write_line(f"SKYNET_REQUIRE_TESTS=1: {key} did not skip: take it out of tests/ci_skips.py")
