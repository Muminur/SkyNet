"""scripts/build_dmg.sh and scripts/check_dmg.sh say why hdiutil failed.

Runs the real scripts in a throwaway tree, with stand-ins for the Mac's tools
first on PATH. The stand-in hdiutil fails as each test tells it to and, like the
real one, prints nothing with -quiet. No Mac, no network, nothing outside tmp_path."""

import os
import shutil
import subprocess
import uuid
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
BUSY = "hdiutil: create failed - Resource busy"


def find_sh() -> str | None:
    """`sh`, or on Windows the one that comes with Git, which is often not on PATH."""
    if found := shutil.which("sh"):
        return found
    git = shutil.which("git") if os.name == "nt" else None
    bundled = Path(git).resolve().parents[1] / "bin" / "sh.exe" if git else None
    return str(bundled) if bundled and bundled.is_file() else None


SH = find_sh()
if SH is None:
    pytest.skip("no sh here (on Windows it comes with Git)", allow_module_level=True)

# Git's sh.exe on Windows puts its own tools first on PATH, before the stand-ins.
# So PATH is set inside, and a second sh runs the script.
START = """
cd "$1"
PATH="$(pwd)/tools:$PATH"; LOG="$(pwd)/log"; TMPDIR="$(pwd)/$3"
export PATH LOG TMPDIR
exec sh "scripts/$2"
"""

TOOLS = {
    # Call N of `hdiutil VERB` fails when log/VERB.N is there: its exit status,
    # then what it says. A failed `create` leaves a half-written image.
    "hdiutil": """
verb="$1"
printf '%s\\n' "$*" >> "$LOG/calls"
n="$(grep -c "^$verb " "$LOG/calls")"
for last in "$@"; do :; done
say() { case " $args " in *" -quiet "*) ;; *) cat ;; esac; }
args="$*"
if [ "$verb" = create ]; then
  [ ! -e "$last" ] || echo "try $n" >> "$LOG/leftover"
  echo image > "$last"
fi
if [ -f "$LOG/$verb.$n" ]; then
  [ ! -f "$LOG/helper" ] || { read -r late < "$LOG/helper"; /bin/sleep 20; echo late > "$LOG/$late"; } &
  tail -n +2 "$LOG/$verb.$n" | say >&2
  exit "$(head -n 1 "$LOG/$verb.$n")"
fi
echo "chatter of $verb" | say
[ ! -f "$LOG/temp-vanishes" ] || rm -rf "$TMPDIR"
""",
    "sleep": 'echo "$1" >> "$LOG/sleeps"',
    "uname": 'case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac',
    # The build helper (dmg_brain.py): an unsigned build, nothing to stage.
    "python3.13": 'case "$*" in *"--field mode") echo adhoc ;; *"--field why") echo "a test" ;; esac',
    "ditto": 'cp -R "$1" "$2"',
    "ln": ":",
    "strip": ":",
    "shasum": 'echo "0000  $3"',
    "swift": ":",
}


class Tree:
    """A copy of the scripts, the stand-ins, and what they wrote down."""

    def __init__(self, root: Path):
        self.root = root
        self.log = root / "log"
        self.log.mkdir()
        self.temp = root / "temp"
        self.temp.mkdir()
        self.image = root / "dist" / "SkyNet.dmg"
        shutil.copytree(ROOT / "scripts", root / "scripts", ignore=shutil.ignore_patterns("__pycache__"))
        for name, text in TOOLS.items():
            self.write(f"tools/{name}", f"#!/bin/sh\n{text}\n")
        app = "app/build/SkyNet.app/Contents/MacOS"
        self.write("app/scripts/bundle.sh", f"#!/bin/sh\nmkdir -p {app}\necho app > {app}/SkyNet\n")

    def write(self, name: str, text: str) -> None:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")
        path.chmod(0o755)

    def fail(self, verb: str, call: int, status: int, says: str) -> None:
        self.write(f"log/{verb}.{call}", f"{status}\n{says}\n")

    def run(self, script: str, temp: str = "temp") -> subprocess.CompletedProcess:
        env = {k: v for k, v in os.environ.items() if not k.startswith("SKYNET_")}
        command = [SH, "-c", START, "sh", str(self.root), script, temp]
        return subprocess.run(command, env=env, capture_output=True, text=True, encoding="utf-8", timeout=120)

    def lines(self, name: str) -> list[str]:
        path = self.log / name
        return path.read_text(encoding="utf-8").splitlines() if path.exists() else []

    def calls(self, verb: str) -> list[str]:
        return [c for c in self.lines("calls") if c.split()[0] == verb]


@pytest.fixture
def tree(tmp_path) -> Tree:
    return Tree(tmp_path)


def test_a_build_that_works_calls_create_once_and_stays_quiet(tree):
    done = tree.run("build_dmg.sh")
    assert done.returncode == 0, done.stderr
    assert len(tree.calls("create")) == 1 and len(tree.calls("verify")) == 1
    create = tree.calls("create")[0].replace("-quiet ", "")
    assert create.startswith("create -volname SkyNet -srcfolder ")
    assert create.endswith("/dist/SkyNet.dmg") and " -fs APFS -format ULMO -ov " in create
    assert "==> Built " in done.stdout
    assert "chatter" not in done.stdout + done.stderr and "hdiutil" not in done.stdout + done.stderr
    assert tree.lines("sleeps") == [] and list(tree.temp.iterdir()) == []


def test_create_is_tried_again_while_the_disk_is_busy(tree):
    tree.fail("create", 1, 1, BUSY)
    tree.fail("create", 2, 1, BUSY)
    done = tree.run("build_dmg.sh")
    assert done.returncode == 0, done.stderr
    assert len(tree.calls("create")) == 3 and len(tree.calls("verify")) == 1
    assert done.stderr.count(BUSY) == 2
    assert "try 1 of 3" in done.stderr and "try 2 of 3" in done.stderr
    assert len(tree.lines("sleeps")) == 2
    assert tree.lines("leftover") == [], "a half-written image was there at the next try"
    assert tree.image.exists()


def test_create_gives_up_after_three_busy_tries(tree):
    for call in (1, 2, 3):
        tree.fail("create", call, 1, BUSY)
    done = tree.run("build_dmg.sh")
    assert done.returncode != 0
    assert len(tree.calls("create")) == 3 and tree.calls("verify") == []
    assert done.stderr.count(BUSY) == 3 and "try 3 of 3" in done.stderr
    assert len(tree.lines("sleeps")) == 2
    assert not tree.image.exists()


def test_any_other_failure_of_create_is_final_and_says_why(tree):
    tree.fail("create", 1, 28, "hdiutil: create failed - No space left on device")
    done = tree.run("build_dmg.sh")
    assert done.returncode == 28
    assert len(tree.calls("create")) == 1 and tree.calls("verify") == []
    assert "No space left on device" in done.stderr
    assert "hdiutil create" in done.stderr and "exit status 28" in done.stderr
    assert tree.lines("sleeps") == []


def test_a_failure_without_a_word_is_still_named(tree):
    (tree.log / "create.1").write_text("7\n", encoding="utf-8", newline="\n")
    done = tree.run("build_dmg.sh")
    assert done.returncode == 7
    assert "hdiutil create" in done.stderr and "exit status 7" in done.stderr


def test_a_helper_left_running_does_not_hold_up_the_failure(tree):
    """hdiutil's helper process can outlive it, with hdiutil's output still open."""
    # A name of its own: the helper of an earlier run with the same --basetemp
    # still runs, and writes into this folder.
    late = f"late-{uuid.uuid4().hex}"
    tree.write("log/helper", f"{late}\n")
    tree.fail("create", 1, 1, "hdiutil: create failed - image not recognized")
    done = tree.run("build_dmg.sh")
    assert done.returncode == 1 and "image not recognized" in done.stderr
    assert not (tree.log / late).exists(), "the script waited for the helper"


def test_no_temporary_file_is_a_clear_failure(tree):
    done = tree.run("build_dmg.sh", temp="missing")
    assert done.returncode == 1
    assert "hdiutil create was not run: no temporary file in " in done.stderr
    assert "unbound" not in done.stderr and "not set" not in done.stderr
    assert tree.lines("calls") == [] and tree.lines("sleeps") == []


def test_a_failed_verify_is_never_tried_again(tree):
    # Not even with the words that make `create` try again.
    tree.fail("verify", 1, 1, "hdiutil: verify failed - Resource busy")
    done = tree.run("build_dmg.sh")
    assert done.returncode == 1
    assert len(tree.calls("create")) == 1 and len(tree.calls("verify")) == 1
    assert "verify failed - Resource busy" in done.stderr
    assert "hdiutil verify" in done.stderr and "exit status 1" in done.stderr
    assert "==> Built " not in done.stdout and tree.lines("sleeps") == []


def test_the_check_says_why_it_could_not_mount(tree):
    tree.write("dist/SkyNet.dmg", "image\n")
    tree.fail("attach", 1, 1, "hdiutil: attach failed - Resource busy")
    done = tree.run("check_dmg.sh")
    assert done.returncode == 1
    assert len(tree.calls("attach")) == 1 and tree.calls("detach") == []
    assert "attach failed - Resource busy" in done.stderr and "hdiutil attach" in done.stderr


def test_the_check_says_why_it_could_not_unmount(tree):
    """Said, but the result stays that of the check (here: nothing in the image)."""
    tree.write("dist/SkyNet.dmg", "image\n")
    tree.fail("detach", 1, 16, "hdiutil: couldn't unmount - Resource busy")
    tree.fail("detach", 2, 16, "hdiutil: couldn't eject")
    done = tree.run("check_dmg.sh")
    assert done.returncode == 1
    assert "FAIL: no bundled brain" in done.stderr
    assert "couldn't unmount" in done.stderr and "couldn't eject" in done.stderr
    assert "chatter" not in done.stdout + done.stderr
    assert [" -force " in c for c in tree.calls("detach")] == [False, True]


def test_the_check_unmounts_without_a_temporary_file(tree):
    tree.write("dist/SkyNet.dmg", "image\n")
    tree.write("log/temp-vanishes", "")
    done = tree.run("check_dmg.sh")
    assert done.returncode == 1 and "FAIL: no bundled brain" in done.stderr
    assert "hdiutil detach was not run: no temporary file in " in done.stderr
    assert [" -force " in c for c in tree.calls("detach")] == [True]
