"""README.md and the pages next to it say what the code does.

Each test guards one kind of sentence that went out of date before: the
version, "checked" without saying where, a provider or a tool that is not
there, a limit that is gone, and links that lead nowhere.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
README = (ROOT / "README.md").read_text(encoding="utf-8")
LLMS = (ROOT / "docs/llms.txt").read_text(encoding="utf-8")
OWNER = ROOT / "docs/owner-checks.md"
SCRIPT = ROOT / "clients/scripts/desktop-checks.ps1"
# How to connect other agents, and what they can do. Not `agents.md`: see the test below.
AGENTS_PAGE = "docs/other-agents.md"
VERSION = re.search(r'^version = "([^"]+)"', (ROOT / "pyproject.toml").read_text(encoding="utf-8"), re.M).group(1)


def test_the_download_section_names_the_version_in_pyproject():
    # Red when a release raises the version: README.md and llms.txt go with it.
    assert f"These links lead to the latest release, {VERSION}." in README
    assert f"version {VERSION}." in LLMS.split("\nRepository:")[0]


def test_the_notes_of_this_version_have_no_open_mark():
    # release.yml publishes this file as it is.
    notes = (ROOT / f"docs/release-notes/v{VERSION}.md").read_text(encoding="utf-8")
    marks = [
        f"line {n}: {line}"
        for n, line in enumerate(notes.splitlines(), 1)
        if re.search(r"\b(BENCHMARK|SIZE|TODO)\b", line)
    ]
    assert not marks and "<!--" not in notes, "\n".join(marks)


def test_nothing_that_is_released_is_called_newer_than_a_release():
    owner = OWNER.read_text(encoding="utf-8")
    for name, text in (("README.md", README), ("docs/llms.txt", LLMS), ("docs/owner-checks.md", owner)):
        named = set(re.findall(r"\b[Aa]fter version (\d+\.\d+\.\d+)", text))
        assert named <= {VERSION}, f"{name}: that has been released since"


def test_every_ticked_roadmap_line_that_says_checked_says_where():
    ticked = re.findall(r"^- \[x\] (.+)$", README, re.M)
    assert len(ticked) > 10
    for line in ticked:
        if re.search(r"(?<!-)\b(checked|run|runs)\b", line):
            assert re.search(r"\breal\b|GitHub|stand-in", line), line


def test_every_open_roadmap_line_for_a_person_leads_to_the_checklist():
    still_open = re.findall(r"^- \[ \] (.+)$", README, re.M)
    assert still_open
    for line in still_open:
        assert "docs/owner-checks.md" in line, line


def test_every_provider_string_in_the_table_is_known_to_both_brains():
    table = README.split("| Provider string | Uses |")[1].split("\n\n")[0]
    rows = [row for row in table.splitlines() if row.startswith("| `")]
    names = [n for row in rows for n in re.findall(r"`([a-z-]+):", row.split("|")[1])]
    assert {"anthropic", "openai", "gemini", "groq", "mistral", "ollama", "chatgpt", "fake"} <= set(names)
    python = (ROOT / "src/skynet/providers/__init__.py").read_text(encoding="utf-8")
    python = python.split("VENDORS: dict[str, str] = {")[1].split("}")[0]
    rust = (ROOT / "clients/brain/server/src/provider.rs").read_text(encoding="utf-8")
    for name in names:
        assert f'"{name}":' in python, f"{name}: not in the Python brain"
        assert f'"{name}"' in rust, f"{name}: not in the Rust brain"


def test_the_mcp_table_names_the_tools_of_both_brains():
    table = README.split("| Tool | What it does |")[1].split("\n\n")[0]
    told = set(re.findall(r"`(skynet_\w+)`", "\n".join(row.split("|")[1] for row in table.splitlines() if "`" in row)))
    rust = (ROOT / "clients/brain/server/src/mcp.rs").read_text(encoding="utf-8")
    python = (ROOT / "src/skynet/mcp/__init__.py").read_text(encoding="utf-8")
    assert told and told == set(re.findall(r'\bt\(\s*"(skynet_[a-z_]+)"', rust))
    assert told <= set(re.findall(r"\b(skynet_[a-z_]+)\b", python))


def test_the_agents_page_names_every_agent_that_setup_knows():
    # `skynet-brain mcp setup` and the page about agents know the same agents.
    rust = (ROOT / "clients/brain/server/src/cli.rs").read_text(encoding="utf-8")
    agents = re.findall(r'\("([a-z-]+)", "([^"]+)"\)', rust.split("pub const SETUP_AGENTS")[1].split("];")[0])
    assert len(agents) >= 4
    page = (ROOT / AGENTS_PAGE).read_text(encoding="utf-8")
    heads = re.findall(r"^## (.+)$", page, re.M)
    for agent, name in agents:
        assert any(head.startswith(name) for head in heads), f"{name}: no section of its own"
        assert f"skynet-brain mcp setup {agent}" in page, agent
    assert set(re.findall(r"skynet-brain mcp setup ([a-z][a-z-]*)", page)) == {agent for agent, _ in agents}
    # A later change rewrites what is under this heading, and looks for it by name.
    assert "What SkyNet asks you when an agent drives it" in heads
    # The README's short block and llms.txt lead to the page.
    block = README.split("Use it from other agents (MCP)")[1].split("</details>")[0]
    assert f"]({AGENTS_PAGE}" in block
    assert f"/{AGENTS_PAGE}" in LLMS
    assert f"/{AGENTS_PAGE}" in rust, "`mcp setup` ends with the page's address"


def test_no_page_in_docs_is_named_like_an_agents_instruction_file():
    # A coding agent reads a file called AGENTS.md in the folder it works in as
    # instructions for itself (Codex: learn.chatgpt.com/docs/agent-configuration/agents-md),
    # and on Windows and macOS `agents.md` is that file. The page about agents
    # is a page for people, so it has another name.
    named = [str(path.relative_to(ROOT)) for path in (ROOT / "docs").rglob("*") if path.name.lower() == "agents.md"]
    assert not named, f"{named}: the page about agents is {AGENTS_PAGE}"


# Sentences about limits that are gone, as README.md once had them.
GONE = {
    "a new Mac install starts in Dry-run": "SkyNet starts in Background mode, not in Dry-run",
    "input between two of Live's steps takes over": "does not take over yet",
    "a value is dropped when the field is a password field after the read": "between the check and the read can still be read",
    "Live ends when a Mac is locked": "Live stays on when the Mac is locked",
    "the Mac merges a file another program changed": "each save replaces it, also when another",
    "the Linux client asks": "It cannot ask you anything",
    "a run lasts until its task ends": "A run stops after 30 seconds unless",
    "0.4.0 has an update key": "because this version has no update key",
    "a build with a key asks GitHub when it is told to": "like this one, never contacts GitHub",
    "Clear history deletes the renamed copies": "delete History's by hand",
}


@pytest.mark.parametrize("sentence", GONE.values(), ids=GONE.keys())
def test_the_readme_names_no_limit_that_is_gone(sentence):
    assert sentence not in " ".join(README.split())


def anchors(text: str) -> set[str]:
    """GitHub's anchors of a page's headings."""
    text = re.sub(r"```.*?```", "", text, flags=re.S)
    found = set()
    for heading in re.findall(r"^#+ (.+)$", text, re.M):
        heading = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading).strip().lower()
        found.add(re.sub(r"[^\w\- ]", "", heading).replace(" ", "-"))
    return found


@pytest.mark.parametrize(
    "page", ["README.md", "CONTRIBUTING.md", AGENTS_PAGE, "docs/owner-checks.md", "docs/windows-verification.md"]
)
def test_links_to_files_of_the_repository_lead_somewhere(page):
    text = (ROOT / page).read_text(encoding="utf-8")
    links = re.findall(r"\]\((?!https?:|mailto:)([^)\s]+)\)", text)
    assert links
    for link in links:
        path, _, anchor = link.partition("#")
        target = (ROOT / page).parent / path if path else ROOT / page
        assert target.exists(), f"{page}: {link}"
        if anchor:
            assert anchor in anchors(target.read_text(encoding="utf-8")), f"{page}: {link}"


def test_the_checklist_says_what_to_do_what_should_happen_and_where_to_write_it():
    text = OWNER.read_text(encoding="utf-8")
    heads = [row for row in text.splitlines() if row.startswith("| Do this")]
    assert len(heads) >= 4
    assert set(heads) == {"| Do this | This should happen | What happened (date, version, yes or no) |"}
    # The short ones first.
    times = [int(m) for m in re.findall(r"^## .*\((?:about )?(\d+) minutes", text, re.M)]
    assert times and times[0] == 5 and times == sorted(times)


def test_the_desktop_script_warns_and_asks_before_it_does_anything():
    text = SCRIPT.read_text(encoding="utf-8")
    code = re.sub(r"<#.*?#>", "", text, flags=re.S)
    code = "\n".join(line for line in code.splitlines() if not line.lstrip().startswith("#"))
    asks = code.index("Read-Host")
    assert "moves your real mouse, presses real keys" in code[:asks]
    assert re.search(r"-cne 'yes'\) \{[^}]*exit 0", code[asks:], re.S)
    for acts in ("& cargo", "Start-Process", "SKYNET_WINDOWS_E2E"):
        assert acts not in code[:asks], acts
    assert "SKYNET_WINDOWS_E2E" in code[asks:]
    # cargo runs the tests in another folder: no path may stay relative.
    for path in ("$Out", "$Python", "$env:CARGO_TARGET_DIR"):
        assert code.index(f"{path} = Get-WholePath {path}") < code.index("& cargo"), path
    # The installed SkyNet and the person's settings are not its business.
    for path in (r"Programs\SkyNet", "APPDATA", ".config", "USERPROFILE", "USERNAME"):
        assert path not in code, path


def test_the_desktop_script_says_which_browsers_tests_did_not_run():
    # Where a PC lacks a browser, that browser's test says so and passes.
    tests = (ROOT / "clients/windows/tests/real_apps/mod.rs").read_text(encoding="utf-8")
    assert 'eprintln!("skipped: {} is not installed", self.name);' in tests
    names = re.findall(r'^    name: "([^"]+)",$', tests, re.M)
    assert len(names) >= 3 and "Brave" in names, names
    code = SCRIPT.read_text(encoding="utf-8")
    runs = [line for line in code.splitlines() if "& cargo test" in line]
    assert len(runs) == 1 and "--show-output" in runs[0], runs
    found = re.search(r"\$_ -match '(\^skipped: [^']+\$)'", code)
    assert found, "the script does not look for the tests that did not run"
    for name in names:
        said = re.fullmatch(found.group(1), f"skipped: {name} is not installed")
        assert said and said.group(1) == name, name
    # Nothing else a test may say goes into the table: it could be a folder of the PC.
    for line in (
        r"skipped: C:\Users\me is not installed",
        "skipped: set SKYNET_PYTHON",
        "x skipped: Brave is not installed",
    ):
        assert not re.fullmatch(found.group(1), line), line
    notes = code[found.end() :]
    # Not counted as passed, each of them (a browser can have two tests).
    assert "not run, because not installed:" in notes and "[int]$passed - $skipped.Count" in notes


def test_no_workflow_or_makefile_runs_the_desktop_script():
    files = [ROOT / "Makefile", *(ROOT / ".github").rglob("*.yml")]
    assert len(files) > 2
    for file in files:
        assert SCRIPT.name not in file.read_text(encoding="utf-8"), file


@pytest.mark.skipif(sys.platform != "win32", reason="Windows PowerShell parses the script")
def test_the_desktop_script_parses():
    # Parsed as data, never run.
    command = (
        "$errors = $null; [void][System.Management.Automation.Language.Parser]::ParseFile("
        f"'{SCRIPT}', [ref]$null, [ref]$errors); $errors | ForEach-Object {{ $_.ToString() }}; exit $errors.Count"
    )
    done = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert done.returncode == 0, done.stdout + done.stderr
