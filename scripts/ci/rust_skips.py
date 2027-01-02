"""Fails when a Rust test did not run in the Windows CI job and nobody said so.

    cargo test ... -- --show-output | tee LOG
    python scripts/ci/rust_skips.py LOG

Two ways a test can pass without running: it prints "skipped: ..." and
returns, or it has #[ignore]. IGNORED names every ignored test with the
reason; one that is not named fails, and so does a name that is not needed
any more. SKIPPED does the same for the "skipped: ..." line of a test that
cannot run on GitHub's runner; any other such line fails.
"""

from __future__ import annotations

import re
import sys
from collections import Counter
from pathlib import Path

IGNORED = {
    # Another step of the job runs these with --ignored or --release.
    "full_screen_frames_cover_the_whole_monitor": "captures the screen: the step after the tests runs it",
    "every_monitor_captures_whole_at_its_own_place": "captures the screen: the step after the tests runs it",
    "every_deny_pattern_stays_linear_on_adversarial_repeats": "timing: the release build step runs it",
    # Not a test: other tests start it as their second process.
    "win::ax::tests::window_process": "the process of the other tests' window",
    # No CI job runs these (CONTRIBUTING.md lists them): run them by hand.
    "real_machine_codex_trust": "prints what this machine's own Codex install is trusted for",
    "transcribes_a_recording": "needs a speech model and a recording",
    "win::desktop::tests::running_apps_on_this_desktop": "reads the real desktop's programs",
    "win::launch::tests::opens_and_closes_notepad": "starts Notepad on the real desktop",
    "the_microphone_delivers_24_khz_pcm16": "needs a microphone",
    "microphones_are_listed_and_open_by_id": "needs a microphone",
    "the_speaker_and_the_voice_hush": "needs a speaker",
}

# brain_pair.rs prints this when it tests its own skipping.
EXPECTED_LINE = "skipped: gone"

# The line of a test that skips itself on GitHub's runner, once each, with the
# reason. A browser's test (clients/windows/tests/real_apps) says this line
# where its browser is not installed, also with SKYNET_REQUIRE_E2E=1. The
# runner has Edge, Chrome and Firefox: their lines are not here, so a run
# without one of them fails.
SKIPPED = {
    # a_password_input_in_brave_is_never_read_and_keys_ask_first
    "skipped: Brave is not installed": "Brave is not installed on GitHub's runner; run on a real PC",
}


def problems(log: str) -> list[str]:
    lines = log.splitlines()
    skipped = [line for line in lines if line.startswith("skipped:") and line != EXPECTED_LINE]
    # The first time a listed line is said is its test's; any other is a test that skipped.
    listed = set()
    found = []
    for line in skipped:
        if line in SKIPPED and line not in listed:
            listed.add(line)
        else:
            found.append(f"a test skipped: {line}")
    for line in sorted(SKIPPED.keys() - listed):
        found.append(f"listed in scripts/ci/rust_skips.py but did not skip any more: {line}")
    ignored = Counter(m.group(1) for line in lines if (m := re.match(r"test (\S+) \.\.\. ignored(?:,|$)", line)))
    for name in sorted((ignored - Counter(IGNORED.keys())).keys()):
        found.append(f"ignored and not listed in scripts/ci/rust_skips.py: {name}")
    for name in sorted(IGNORED.keys() - ignored.keys()):
        found.append(f"listed in scripts/ci/rust_skips.py but not ignored any more: {name}")
    if not re.search(r"^test result: ", log, re.M):
        found.append("the log has no test results")
    return found


def main() -> int:
    found = problems(Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace"))
    for problem in found:
        print(f"::error::{problem}")
    if not found:
        print(f"every Rust test ran, but for the {len(IGNORED) + len(SKIPPED)} listed in scripts/ci/rust_skips.py")
        for line, reason in SKIPPED.items():
            print(f"{line} ({reason})")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
