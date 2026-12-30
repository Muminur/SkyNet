"""build_dmg.sh and check_dmg.sh (scripts/) and app/scripts/e2e_update.sh say why hdiutil failed.

Runs the real scripts in a throwaway tree, with stand-ins for the Mac's tools
first on PATH. The stand-in hdiutil fails as each test tells it to and, like the
real one, prints nothing with -quiet. No Mac, no network, nothing outside tmp_path."""

import os
import shutil
import subprocess
import sys
import uuid
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
BUSY = "hdiutil: create failed - Resource busy"
E2E = "app/scripts/e2e_update.sh"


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
script="$2"; shift 3
exec sh "$script" "$@"
"""

TOOLS = {
    # Call N of `hdiutil VERB` fails when log/VERB.N is there: its exit status,
    # then what it says. A failed `create` leaves a half-written image.
    "hdiutil": """
verb="$1"
printf '%s\\n' "$*" >> "$LOG/calls"
n="$(grep -c -E "^$verb( |\\$)" "$LOG/calls")"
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
if [ "$verb" = info ] && [ -f "$LOG/attached" ]; then
  printf 'image-path      : %s/.scratch/e2e-update/x.dmg\\n/dev/disk9\\tGUID_partition_scheme\\n' "$(pwd)"
fi
[ ! -f "$LOG/temp-vanishes" ] || rm -rf "$TMPDIR"
""",
    "sleep": 'echo "$1" >> "$LOG/sleeps"',
    "uname": 'case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac',
    # The build helper (dmg_brain.py): an unsigned build, nothing to stage.
    "python3.13": 'case "$*" in *"--field mode") echo adhoc ;; *"--field why") echo "a test" ;; esac\n'
    # The fake GitHub of e2e_update.sh: says its port (the last argument) if log/serves is there.
    'case "$*" in *" serve "*) for last in "$@"; do :; done; [ ! -f "$LOG/serves" ] || echo 1 > "$last" ;; esac',
    "ditto": 'cp -R "$1" "$2"',
    "ln": ":",
    "strip": ":",
    "shasum": 'echo "0000  $3"',
    "swift": ":",
    "plutil": ":",
    "codesign": ":",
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

    def run(self, script: str, temp: str = "temp", args: str = "", **more: str) -> subprocess.CompletedProcess:
        env = {k: v for k, v in os.environ.items() if not k.startswith("SKYNET_")}
        env["PYTHON"] = "tools/python3.13"  # for e2e_update.sh
        env |= more
        script = script if "/" in script else f"scripts/{script}"
        command = [SH, "-c", START, "sh", str(self.root), script, temp, *args.split()]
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


def test_the_part_with_the_credentials_starts_nothing_it_built(tree):
    """--stage compiles and stages; --finish signs, packs, and does neither."""
    helper = (tree.root / "tools/python3.13").read_text(encoding="utf-8")
    tree.write("tools/python3.13", helper.replace("#!/bin/sh\n", '#!/bin/sh\necho "$2" >> "$LOG/helper-calls"\n'))
    bundle = (tree.root / "app/scripts/bundle.sh").read_text(encoding="utf-8")
    tree.write("app/scripts/bundle.sh", bundle + 'echo built >> "$LOG/bundled"\n')

    def helped() -> list[str]:
        calls = tree.lines("helper-calls")
        (tree.log / "helper-calls").unlink()
        return [c for c in calls if c in ("stage", "sign", "leaks")]

    done = tree.run("build_dmg.sh", args="--finish")
    assert done.returncode == 1 and "run scripts/build_dmg.sh --stage first" in done.stderr
    assert helped() == []
    done = tree.run("build_dmg.sh", args="--stage")
    assert done.returncode == 0 and helped() == ["stage"], done.stderr
    assert not tree.image.exists() and tree.lines("bundled") == ["built"]
    done = tree.run("build_dmg.sh", args="--finish")
    assert done.returncode == 0 and helped() == ["sign", "leaks"], done.stderr
    assert tree.image.exists() and tree.lines("bundled") == ["built"]
    done = tree.run("build_dmg.sh")
    assert done.returncode == 0 and helped() == ["stage", "sign", "leaks"], done.stderr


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


@pytest.fixture
def signed(tree) -> Tree:
    """A mounted image whose app a Developer ID signed and Apple notarized, as
    Apple's tools describe it. Each answer is a file that a test can change."""
    app = "build/dmg/mnt/SkyNet.app"
    tree.write("dist/SkyNet.dmg", "image\n")
    tree.write(f"{app}/Contents/Resources/brain/python/bin/python3", "#!/bin/sh\necho skynet 1.2.3\n")
    thin, universal = b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe"
    for name, magic in (("MacOS/SkyNet", thin), ("Resources/brain/python/lib/x.so", universal)):
        tree.write(f"{app}/Contents/{name}", "")
        (tree.root / app / "Contents" / name).write_bytes(magic + b" and more")
    tree.write(f"{app}/Contents/Resources/read me.txt", "text\n")
    accepted = "accepted\nsource=Notarized Developer ID"
    ours = "Timestamp=1 Jan 2027 at 10:00:00\nTeamIdentifier=TESTTEAM01"
    answers = {
        "app": "CodeDirectory v=20500 flags=0x10000(runtime) hashes=9\n"
        f"Authority=Developer ID Application: Somebody (TESTTEAM01)\nAuthority=Apple Root CA\n{ours}",
        "python": f"CodeDirectory v=20500 flags=0x10000(runtime) hashes=9\n{ours}",
        "library": f"CodeDirectory v=20500 flags=0x0(none) hashes=9\n{ours}",
        "dmg": f"Authority=Developer ID Application: Somebody (TESTTEAM01)\n{ours}",
        "spctl-app": f"/x/SkyNet.app: {accepted}",
        "spctl-dmg": f"/x/SkyNet.dmg: {accepted}",
        "status": "assessments enabled",
    }
    for name, text in answers.items():
        tree.write(f"log/{name}", text + "\n")
    which = 'case "$*" in *.dmg) what=dmg ;; *.so) what=library ;; *python3) what=python ;; *) what=app ;; esac\n'
    tree.write(
        "tools/codesign",
        f'#!/bin/sh\n{which}case "$1" in -d*) cat "$LOG/$what" >&2 ;; esac\n[ ! -f "$LOG/broken-$what" ]\n',
    )
    status = '[ "$1" != --status ] || { cat "$LOG/status"; exit 0; }\n'
    tree.write(
        "tools/spctl",
        f'#!/bin/sh\n{status}{which}cat "$LOG/spctl-$what" >&2\ngrep -q ": accepted" "$LOG/spctl-$what"\n',
    )
    tree.write(
        "tools/file",
        '#!/bin/sh\ncase "$2" in *python3|*/MacOS/SkyNet) echo "Mach-O 64-bit executable arm64" ;;\n'
        '*.so) echo "Mach-O 64-bit bundle arm64" ;; *) echo "ASCII text" ;; esac\n',
    )
    tree.write("tools/xcrun", f'#!/bin/sh\n{which}echo "$*" >> "$LOG/xcrun"\n[ ! -f "$LOG/no-ticket-$what" ]\n')
    tree.write("tools/plutil", "#!/bin/sh\necho 1.2.3\n")
    tree.write("tools/lipo", "#!/bin/sh\necho arm64\n")
    return tree


DEVELOPER_ID = {"SKYNET_EXPECT_SIGNATURE": "developer-id", "SKYNET_EXPECT_TEAM": "TESTTEAM01"}
NEXT = "== no build paths inside the app"  # what the check does after the signature


def test_the_check_accepts_a_signed_and_notarized_app(signed):
    done = signed.run("check_dmg.sh", **DEVELOPER_ID)
    assert "notarized: the app and the DMG" in done.stdout and NEXT in done.stdout, done.stderr
    assert "2 programs and libraries, each signed by TESTTEAM01" in done.stdout and "NOT CHECKED" not in done.stdout
    assert [line.split()[:2] for line in signed.lines("xcrun")] == [["stapler", "validate"]] * 2


@pytest.mark.parametrize(
    "file, old, new, why",
    [
        ("spctl-app", "accepted\nsource=Notarized", "rejected\nsource=Unnotarized", "the app as notarized"),
        # Signed only, or a machine whose checks are off: accepted, but not as notarized.
        ("spctl-app", "source=Notarized Developer ID", "source=Developer ID", "the app as notarized"),
        ("spctl-app", "source=Notarized Developer ID", "override=security disabled", "the app as notarized"),
        ("spctl-dmg", "source=Notarized Developer ID", "source=Developer ID", "the DMG as notarized"),
        ("no-ticket-app", "", "", "the app has no notarization ticket"),
        ("no-ticket-dmg", "", "", "the DMG has no notarization ticket"),
        ("broken-dmg", "", "", "the signature of the DMG does not verify as one of TESTTEAM01"),
        ("app", "(runtime)", "(none)", "without the hardened runtime"),
        ("app", "Timestamp=", "Signed Time=", "no secure timestamp"),
        ("dmg", "Timestamp=", "Signed Time=", "the signature of the DMG has no secure timestamp"),
        # Inside the app: the bundled Python and its libraries.
        ("app", "flags=0x10000(runtime)", "flags=0x0(none)", "the app is signed without the hardened runtime"),
        ("library", "TESTTEAM01", "OTHERTEAM1", "the team of Contents/Resources/brain/python/lib/x.so is not"),
        ("library", "TeamIdentifier=TESTTEAM01", "Signature=adhoc", "the team of Contents/Resources"),
        ("library", "Timestamp=", "Signed Time=", "lib/x.so has no secure timestamp"),
        ("broken-library", "", "", "lib/x.so does not verify as one of TESTTEAM01"),
        ("status", "assessments enabled", "no answer", "cannot tell whether Gatekeeper is on"),
        ("app", "TeamIdentifier=TESTTEAM01", "TeamIdentifier=OTHERTEAM1", "the team of the app is not"),
        ("dmg", "TeamIdentifier=TESTTEAM01", "TeamIdentifier=not set", "the team of the DMG is not"),
        ("app", "Somebody (TESTTEAM01)", "Somebody (OTHERTEAM1)", "not signed with a Developer ID of TESTTEAM01"),
        ("app", "Developer ID Application", "Apple Development", "not signed with a Developer ID"),
        ("app", "Authority=Developer", "Signature=adhoc\nAuthority=Developer", "not signed with a Developer ID"),
    ],
)
def test_the_check_refuses_an_unnotarized_signed_app(signed, file, old, new, why):
    path = signed.log / file
    before = path.read_text(encoding="utf-8") if path.exists() else ""
    assert old in before
    signed.write(f"log/{file}", before.replace(old, new) if old else "yes\n")
    done = signed.run("check_dmg.sh", **DEVELOPER_ID)
    assert done.returncode == 1 and "FAIL: " in done.stderr and why in done.stderr, done.stdout + done.stderr
    assert NEXT not in done.stdout


def test_every_verification_asks_for_apples_word_on_the_team(signed):
    """`codesign` alone accepts any certificate, also a self-made one with our team's name."""
    fake = (signed.root / "tools/codesign").read_text(encoding="utf-8")
    signed.write("tools/codesign", fake.replace("#!/bin/sh\n", '#!/bin/sh\nprintf "%s\\n" "$*" >> "$LOG/codesign"\n'))
    assert NEXT in signed.run("check_dmg.sh", **DEVELOPER_ID).stdout
    checks = [c for c in signed.lines("codesign") if c.startswith("--verify") and "--deep" not in c]
    rule = (
        "-R=anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13]"
        ' and certificate leaf[subject.OU] = "TESTTEAM01"'
    )
    assert len(checks) == 4 and all(rule in c for c in checks)  # the app, its two files, the DMG
    done = signed.run("check_dmg.sh", **DEVELOPER_ID | {"SKYNET_EXPECT_TEAM": 'X" or true'})
    assert done.returncode == 1 and "not a team id" in done.stderr


def test_the_build_and_the_check_know_the_same_kinds_of_programs(tmp_path):
    """One list: what the build does not see it does not sign."""
    sys.path.insert(0, str(ROOT / "scripts"))
    try:
        import dmg_brain
    finally:
        sys.path.pop(0)
    lines = (ROOT / "scripts/macho_magic.txt").read_text(encoding="utf-8").split()
    assert len(set(lines)) == 8 and all(len(bytes.fromhex(line)) == 4 for line in lines)
    file = tmp_path / "x"
    for line in lines:
        file.write_bytes(bytes.fromhex(line) + b"...")
        assert dmg_brain.is_macho(file), line
    for data in (b"", b"\xcf\xfa", b"#!/bin/sh"):
        file.write_bytes(data)
        assert not dmg_brain.is_macho(file)
    check = (ROOT / "scripts/check_dmg.sh").read_text(encoding="utf-8")
    assert '"$ROOT/scripts/macho_magic.txt"' in check and "cffaedfe" not in check


@pytest.mark.parametrize("env", [{}, {"SKYNET_EXPECT_SIGNATURE": "developer-id", "SKYNET_EXPECT_TEAM": "TESTTEAM01"}])
def test_archives_in_the_app_are_named_because_nobody_looks_inside(signed, env):
    lib = "build/dmg/mnt/SkyNet.app/Contents/Resources/brain/python/lib"
    for name in ("libx.a", "w.whl", "base_library.zip"):
        signed.write(f"{lib}/{name}", "x\n")
    done = signed.run("check_dmg.sh", **env)
    assert "NOT CHECKED: 3 archives in the app" in done.stdout and NEXT in done.stdout, done.stderr
    for name in ("libx.a", "w.whl", "base_library.zip"):
        assert f"      Contents/Resources/brain/python/lib/{name}\n" in done.stdout


def test_a_program_is_known_by_its_bytes_not_by_what_it_is_called(signed):
    """`file` may fail or say something else: then it is checked like a program."""
    signed.write("tools/file", "#!/bin/sh\necho data\n")
    done = signed.run("check_dmg.sh", **DEVELOPER_ID)
    assert done.returncode == 1 and "lib/x.so is signed without the hardened runtime" in done.stderr


@pytest.mark.skipif(os.name == "nt", reason="POSIX permission bits")
def test_a_name_that_would_be_read_as_two_files_is_refused(signed):
    app = signed.root / "build/dmg/mnt/SkyNet.app/Contents"
    (app / "a\nb.dylib").write_bytes(b"\xcf\xfa\xed\xfe")
    done = signed.run("check_dmg.sh", **DEVELOPER_ID)
    assert done.returncode == 1 and "control characters in its name" in done.stderr


def test_a_gatekeeper_that_is_off_proves_nothing_and_the_check_says_so(signed):
    signed.write("log/status", "assessments disabled\n")
    off = "accepted\nsource=Notarized Developer ID\noverride=security disabled\n"
    for what in ("app", "dmg"):
        signed.write(f"log/spctl-{what}", f"/x/{what}: {off}")
    done = signed.run("check_dmg.sh", **DEVELOPER_ID)
    assert NEXT in done.stdout and done.stdout.count("NOT CHECKED: Gatekeeper is off") == 2, done.stderr
    # An answer it does not give when it is off, and Apple's ticket still counts.
    signed.write("log/spctl-app", "/x/SkyNet.app: accepted\nsource=Notarized Developer ID\n")
    assert "not one we know" in signed.run("check_dmg.sh", **DEVELOPER_ID).stderr
    signed.write("log/spctl-app", f"/x/SkyNet.app: {off}")
    signed.write("log/no-ticket-app", "")
    assert "no notarization ticket" in signed.run("check_dmg.sh", **DEVELOPER_ID).stderr


@pytest.fixture
def notary(tree) -> Tree:
    """A build with a certificate; log/answer is what Apple's notary says."""
    helper = (
        '#!/bin/sh\ncase "$*" in *"--field mode") echo notarize ;; *"--field identity") echo "Somebody" ;;'
        ' *"--field notary") printf "%s\\n" --key "/a path/k.p8" --key-id ID1 ;; esac\n'
    )
    tree.write("tools/python3.13", helper)
    tree.write(
        "tools/xcrun",
        '#!/bin/sh\nfor a in "$@"; do printf "<%s>" "$a"; done >> "$LOG/xcrun"; echo >> "$LOG/xcrun"\n'
        'case "$2" in submit) cat "$LOG/answer" ;; log) echo "Apple: the binary is not signed" ;; esac\n',
    )
    tree.write("tools/plutil", '#!/bin/sh\nsed -n "s/.*\\"$2\\":\\"\\([^\\"]*\\)\\".*/\\1/p" "$6"\n')
    tree.write("tools/spctl", "#!/bin/sh\n")
    tree.write("tools/ditto", '#!/bin/sh\nif [ "$1" = -c ]; then echo zip > "$5"; else cp -R "$1" "$2"; fi\n')
    return tree


def test_an_accepted_app_and_dmg_are_stapled(notary):
    notary.write("log/answer", '{"id":"abc-1","status":"Accepted","message":"Processing complete"}\n')
    done = notary.run("build_dmg.sh")
    assert done.returncode == 0, done.stderr
    calls = [c.split("><")[:2] for c in notary.lines("xcrun")]
    assert calls[:4] == [["<notarytool", "submit"], ["<stapler", "staple"]] * 2
    assert "<--key></a path/k.p8><--key-id><ID1>" in notary.lines("xcrun")[0]


@pytest.mark.parametrize(
    "answer, says",
    [
        ('{"id":"abc-1","status":"Invalid","message":"Processing complete"}', "Invalid"),
        ('{"id":"abc-1","status":"In Progress"}', "In Progress"),  # the time was up
        ('{"id":"abc-1","message":"Accepted"}', "no answer"),
        ("", "no answer"),
    ],
)
def test_an_app_that_apple_refuses_stops_the_build_and_shows_why(notary, answer, says):
    """notarytool ends with 0 all the same."""
    notary.write("log/answer", answer + "\n")
    done = notary.run("build_dmg.sh")
    assert done.returncode == 1 and f"Apple's notary: {says}" in done.stdout
    assert "Apple did not notarize" in done.stderr
    assert ("Apple: the binary is not signed" in done.stderr) == ("abc-1" in answer)
    assert not [c for c in notary.lines("xcrun") if "stapler" in c] and not notary.image.exists()


def test_the_part_that_signs_runs_nothing_that_a_build_left(tree):
    """Not a Python in .venv, and nothing in the app."""
    assert tree.run("build_dmg.sh", args="--stage").returncode == 0
    planted = '#!/bin/sh\necho "$0" >> "$LOG/planted"\n'
    tree.write(".venv/bin/python", planted)
    app = "build/dmg/stage/SkyNet.app/Contents"
    for name in ("MacOS/SkyNet", "Resources/brain/python/bin/python3", "Resources/brain/python/bin/codesign"):
        tree.write(f"{app}/{name}", planted)
    done = tree.run("build_dmg.sh", args="--finish")
    assert done.returncode == 0, done.stderr
    assert tree.lines("planted") == []


def test_the_check_wants_a_signature_it_knows(signed):
    for env, why in (
        ({"SKYNET_EXPECT_SIGNATURE": ""}, "SKYNET_EXPECT_SIGNATURE is ''"),  # a step's output that was not set
        ({"SKYNET_EXPECT_SIGNATURE": "developer id"}, "not adhoc or developer-id"),
        ({"SKYNET_EXPECT_SIGNATURE": "developer-id"}, "SKYNET_EXPECT_TEAM is not set"),
        ({"SKYNET_EXPECT_SIGNATURE": "adhoc"}, "expected an ad-hoc signature, found: Authority=Developer ID"),
    ):
        done = signed.run("check_dmg.sh", **env)
        assert done.returncode == 1 and why in done.stderr, done.stderr
    assert NEXT in signed.run("check_dmg.sh").stdout, "without the variable it only describes"


@pytest.fixture
def e2e(tree) -> Tree:
    """The updater's end-to-end script, with the stand-ins in place of /usr/bin.
    Its fake GitHub never starts here, so a run ends there at the latest."""
    text = (ROOT / E2E).read_text(encoding="utf-8")
    tree.write(E2E, text.replace("/usr/bin/", ""))
    return tree


def test_the_update_check_says_why_it_could_not_create_its_image(e2e):
    e2e.fail("create", 1, 28, "hdiutil: create failed - No space left on device")
    done = e2e.run(E2E)
    assert done.returncode == 28
    assert len(e2e.calls("create")) == 1 and e2e.lines("sleeps") == [], "it must not be tried again"
    assert "No space left on device" in done.stderr
    assert "hdiutil create" in done.stderr and "exit status 28" in done.stderr


def test_the_update_check_is_quiet_while_hdiutil_works(e2e):
    e2e.write("log/attached", "")
    done = e2e.run(E2E)
    assert done.returncode == 1 and "fake GitHub did not start" in done.stderr
    assert len(e2e.calls("detach")) == 1
    assert "chatter" not in done.stdout + done.stderr and "hdiutil" not in done.stdout + done.stderr
    assert list(e2e.temp.iterdir()) == []


def test_the_update_check_says_why_it_could_not_unmount(e2e):
    e2e.write("log/attached", "")
    e2e.fail("detach", 1, 16, "hdiutil: couldn't eject - Resource busy")
    done = e2e.run(E2E)
    assert done.returncode == 1 and "fake GitHub did not start" in done.stderr
    assert len(e2e.calls("detach")) == 1
    assert "couldn't eject" in done.stderr and "exit status 16" in done.stderr


def test_the_update_check_unmounts_without_a_temporary_file(e2e):
    e2e.write("log/attached", "")
    e2e.write("log/temp-vanishes", "")
    done = e2e.run(E2E)
    assert done.returncode == 1
    assert "hdiutil detach was not run: no temporary file in " in done.stderr
    assert e2e.calls("detach") == ["detach /dev/disk9 -force"]


@pytest.fixture
def e2e_end(e2e) -> Tree:
    """The same script without its middle: the fixtures, then the last check.
    The update steps between them need the real app's updater."""
    text = (e2e.root / E2E).read_text(encoding="utf-8")
    start, rest = text.split("# ------------------------------------------------------------- tamper cases\n")
    end = rest.split('ok "rolled back to 0.2.0"\n')[1]
    e2e.write(E2E, start + end)
    e2e.write("log/serves", "")
    return e2e


def test_the_update_check_ends_with_no_image_attached(e2e_end):
    done = e2e_end.run(E2E)
    assert done.returncode == 0, done.stderr
    assert "no disk image left attached" in done.stdout and "PASS 1 checks" in done.stdout


def test_the_update_check_names_an_image_left_attached(e2e_end):
    e2e_end.write("log/attached", "")
    done = e2e_end.run(E2E)
    assert done.returncode == 1 and "PASS" not in done.stdout
    assert "FAIL disk images left attached: /dev/disk9" in done.stderr


def test_the_update_check_does_not_pass_when_it_cannot_list_the_images(e2e_end):
    e2e_end.fail("info", 1, 1, "hdiutil: info failed - Resource busy")
    done = e2e_end.run(E2E)
    assert done.returncode == 1 and "PASS" not in done.stdout
    assert "FAIL could not list the disk images" in done.stderr
    assert "info failed - Resource busy" in done.stderr
