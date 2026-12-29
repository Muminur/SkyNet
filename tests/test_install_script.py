"""The one-line installer (install.sh served by the website).

Runs the real script against a fake release folder (file:// URL) with a good
hash, a bad hash and a missing entry. A bad or missing hash must fail and
install nothing. No network, no sudo, nothing outside tmp_path."""

import hashlib
import os
import plistlib
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
# Dev tree: the website source; exported tree: the website itself.
CANDIDATES = [ROOT / "scripts" / "public" / "site" / "install.sh", ROOT / "docs" / "install.sh"]
SCRIPT = next((p for p in CANDIDATES if p.exists()), None)
if SCRIPT is None:
    pytest.skip("install.sh not present", allow_module_level=True)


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

# Git's sh.exe on Windows puts its own tools first on PATH, before the stand-ins
# of linux_system(). So PATH is set inside, and a second sh runs the script.
START = 'PATH="$(cd "$1" && pwd):$PATH"; export PATH; exec sh "$2"'

IS_MAC = sys.platform == "darwin" and shutil.which("hdiutil") is not None
DMG = "SkyNet-macOS.dmg"
APPIMAGE = "SkyNet-linux-x86_64.AppImage"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write_sums(release: Path, entries: dict[str, str]) -> None:
    (release / "SHA256SUMS.txt").write_text("".join(f"{h}  {n}\n" for n, h in entries.items()), encoding="utf-8")


PIPEWIRE = "\tlibpipewire-0.3.so.0 (libc6,x86-64) => /lib/x86_64-linux-gnu/libpipewire-0.3.so.0"


def linux_system(tmp_path: Path, glibc: str = "glibc 2.39", libs: str = PIPEWIRE) -> Path:
    """What the script asks a Linux system, answered: `getconf` and `ldconfig`."""
    tools = tmp_path / "system"
    tools.mkdir(exist_ok=True)
    answers = {"getconf": ("GNU_LIBC_VERSION", glibc), "ldconfig": ("-p", libs)}
    for name, (asked, answer) in answers.items():
        text = f"#!/bin/sh\n[ \"$*\" = {asked} ] || exit 2\n[ -n '{answer}' ] || exit 1\nprintf '%s\\n' '{answer}'\n"
        (tools / name).write_text(text, encoding="utf-8", newline="\n")
        (tools / name).chmod(0o755)
    return tools


def mac_system(tmp_path: Path, app: bool = True, **fails: str) -> Path:
    """The Mac's tools, answered: `hdiutil VERB` fails with the words given for
    that verb and, like the real one, prints nothing with -quiet. The image it
    mounts has SkyNet.app in it, unless `app` is off."""
    tools = linux_system(tmp_path)
    for verb, words in fails.items():
        (tools / f"{verb}.fails").write_text(words + "\n", encoding="utf-8", newline="\n")
    hdiutil = """
here="$(dirname "$0")"; verb="$1"; args="$*"
echo "$args" >> "$here/calls"
say() { case " $args " in *" -quiet "*) ;; *) cat ;; esac; }
case "$args" in *" -force "*) [ ! -f "$here/force-works" ] || exit 0 ;; esac
if [ -f "$here/$verb.fails" ]; then say < "$here/$verb.fails" >&2; exit 16; fi
echo "chatter of $verb" | say
[ "$verb" = attach ] || exit 0
while [ "$1" != -mountpoint ]; do shift; done
"""
    texts = {
        "hdiutil": hdiutil + ('mkdir "$2/SkyNet.app"; echo new > "$2/SkyNet.app/app"' if app else ":"),
        "sw_vers": "echo 15.0",
        "sysctl": '[ "$*" = "-n hw.optional.arm64" ] && [ ! -f "$(dirname "$0")/intel" ] && echo 1',
        "ditto": 'cp -R "$1" "$2"',
        "xattr": ":",
        "pgrep": "exit 1",
    }
    for name, text in texts.items():
        (tools / name).write_text(f"#!/bin/sh\n{text}\n", encoding="utf-8", newline="\n")
        (tools / name).chmod(0o755)
    return tools


def run(tmp_path: Path, release: Path, dest: Path, **extra: str) -> subprocess.CompletedProcess:
    tmpdir = tmp_path / "t"
    tmpdir.mkdir(exist_ok=True)
    system = tmp_path / "system"
    if not system.exists():
        linux_system(tmp_path)
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
        "HOME": str(tmp_path / "home"),
        "TMPDIR": str(tmpdir),
        "SKYNET_RELEASE_URL": release.as_uri(),
        "SKYNET_INSTALL_DIR": str(dest),
        "SKYNET_NO_OPEN": "1",
        **extra,
    }
    command = [SH, "-c", START, "sh", str(system), str(SCRIPT)]
    return subprocess.run(command, env=env, capture_output=True, text=True, timeout=120)


def leftovers(tmp_path: Path) -> list[Path]:
    return list((tmp_path / "t").iterdir())


def mounted(tmp_path: Path) -> bool:
    """Is anything still mounted under the script's temp folder? (Checks mount
    points, not `hdiutil info`: macOS may attach a new DMG on its own to scan it.)"""
    table = subprocess.run(["mount"], capture_output=True, text=True).stdout
    t = tmp_path / "t"
    return str(t) in table or str(t.resolve()) in table


@pytest.fixture
def mac_release(tmp_path):
    """A release folder with a real DMG holding a tiny SkyNet.app."""
    if not IS_MAC:
        pytest.skip("needs macOS hdiutil")
    src = tmp_path / "dmgroot"
    app = src / "SkyNet.app" / "Contents"
    (app / "MacOS").mkdir(parents=True)
    (app / "Info.plist").write_bytes(
        plistlib.dumps(
            {"CFBundleIdentifier": "test.skynet.fake", "CFBundleExecutable": "SkyNet", "CFBundleVersion": "9.9"}
        )
    )
    exe = app / "MacOS" / "SkyNet"
    exe.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    exe.chmod(0o755)
    release = tmp_path / "release"
    release.mkdir()
    subprocess.run(
        [
            "hdiutil",
            "create",
            "-quiet",
            "-srcfolder",
            str(src),
            "-volname",
            "SkyNet",
            "-format",
            "UDZO",
            "-ov",
            str(release / DMG),
        ],
        check=True,
        timeout=120,
    )
    yield release
    detach_images_under(tmp_path)


def detach_images_under(root: Path) -> None:
    """macOS sometimes attaches a freshly made DMG by itself (no mount point)
    to scan it. Detach any image of ours so the test leaves nothing behind."""
    out = subprocess.run(["hdiutil", "info", "-plist"], capture_output=True, timeout=30).stdout
    try:
        images = plistlib.loads(out).get("images", [])
    except Exception:
        return
    prefixes = (str(root), str(root.resolve()))
    for image in images:
        if str(image.get("image-path", "")).startswith(prefixes):
            devs = [e["dev-entry"] for e in image.get("system-entities", []) if "dev-entry" in e]
            if devs:
                subprocess.run(
                    ["hdiutil", "detach", "-force", "-quiet", min(devs, key=len)], capture_output=True, timeout=30
                )


@pytest.fixture
def linux_release(tmp_path):
    release = tmp_path / "release"
    release.mkdir()
    (release / APPIMAGE).write_bytes(b"\x7fELF fake appimage\n")
    return release


def test_shellcheck_clean():
    sc = shutil.which("shellcheck")
    if not sc:
        pytest.skip("shellcheck not installed")
    r = subprocess.run([sc, "-s", "sh", str(SCRIPT)], capture_output=True, text=True)
    assert r.returncode == 0, r.stdout + r.stderr


def test_script_runs_only_from_its_last_line():
    """A download cut short must run nothing: all work happens in main, called last."""
    lines = [ln for ln in SCRIPT.read_text(encoding="utf-8").splitlines() if ln.strip() and not ln.startswith("#")]
    assert lines[-1] == 'main "$@"'
    assert not [ln for ln in lines if "sudo" in ln.split("#")[0]]


def test_good_hash_installs_the_app(tmp_path, mac_release):
    write_sums(mac_release, {DMG: sha256(mac_release / DMG)})
    dest = tmp_path / "Apps"
    r = run(tmp_path, mac_release, dest)
    assert r.returncode == 0, r.stdout + r.stderr
    plist = dest / "SkyNet.app" / "Contents" / "Info.plist"
    assert plistlib.loads(plist.read_bytes())["CFBundleVersion"] == "9.9"
    assert os.access(dest / "SkyNet.app" / "Contents" / "MacOS" / "SkyNet", os.X_OK)
    assert "Checksum OK" in r.stdout
    # It says what this is before it does anything, and what it removes before removing it.
    says = [
        "unsigned preview: built and checked on GitHub's machines, not yet run on a real Mac desktop",
        "Downloading",
        "removing the download quarantine flag from",
        "Installed",
    ]
    places = [r.stdout.index(text) for text in says]
    assert places == sorted(places)
    assert not (dest / ".SkyNet.app.installing").exists()
    assert not mounted(tmp_path) and not leftovers(tmp_path)


def test_good_hash_replaces_an_older_install(tmp_path, mac_release):
    write_sums(mac_release, {DMG: sha256(mac_release / DMG).upper()})  # case of the hex does not matter
    dest = tmp_path / "Apps"
    (dest / "SkyNet.app" / "old").mkdir(parents=True)
    r = run(tmp_path, mac_release, dest)
    assert r.returncode == 0, r.stdout + r.stderr
    assert not (dest / "SkyNet.app" / "old").exists()
    assert (dest / "SkyNet.app" / "Contents" / "Info.plist").exists()


@pytest.mark.parametrize("sums", ["bad", "missing", "malformed"])
def test_bad_or_missing_hash_installs_nothing(tmp_path, mac_release, sums):
    good = sha256(mac_release / DMG)
    if sums == "bad":
        write_sums(mac_release, {DMG: good[:-1] + ("0" if good[-1] != "0" else "1")})
    elif sums == "missing":
        write_sums(mac_release, {"SkyNet-other.dmg": good})
    else:
        write_sums(mac_release, {DMG: good[:40]})
    dest = tmp_path / "Apps"
    r = run(tmp_path, mac_release, dest)
    assert r.returncode != 0
    assert "nothing was installed" in r.stderr
    assert not dest.exists() or not any(dest.iterdir())
    assert not mounted(tmp_path) and not leftovers(tmp_path)


def test_bad_hash_keeps_the_existing_install(tmp_path, mac_release):
    write_sums(mac_release, {DMG: "0" * 64})
    dest = tmp_path / "Apps"
    keep = dest / "SkyNet.app" / "keep"
    keep.mkdir(parents=True)
    r = run(tmp_path, mac_release, dest)
    assert r.returncode != 0 and "checksum mismatch" in r.stderr
    assert keep.exists() and sorted(p.name for p in dest.iterdir()) == ["SkyNet.app"]


@pytest.fixture
def fake_mac_release(tmp_path):
    """For the stand-ins of mac_system(): the DMG only has to match its checksum."""
    release = tmp_path / "release"
    release.mkdir()
    (release / DMG).write_bytes(b"fake image\n")
    write_sums(release, {DMG: sha256(release / DMG)})
    return release


def hdiutil_calls(tools: Path) -> list[str]:
    return [call.split()[0] for call in (tools / "calls").read_text(encoding="utf-8").splitlines()]


def test_macos_install_is_quiet_while_hdiutil_works(tmp_path, fake_mac_release):
    tools = mac_system(tmp_path)
    dest = tmp_path / "Apps"
    r = run(tmp_path, fake_mac_release, dest, SKYNET_OS="Darwin")
    assert r.returncode == 0, r.stdout + r.stderr
    assert (dest / "SkyNet.app" / "app").exists() and "Installed" in r.stdout
    assert r.stderr == "" and "chatter" not in r.stdout and "hdiutil" not in r.stdout
    assert hdiutil_calls(tools) == ["attach", "detach"] and not leftovers(tmp_path)


def test_an_intel_mac_is_told_why(tmp_path, fake_mac_release):
    tools = mac_system(tmp_path)
    (tools / "intel").write_text("")
    r = run(tmp_path, fake_mac_release, tmp_path / "Apps", SKYNET_OS="Darwin", SKYNET_ARCH="x86_64")
    assert r.returncode == 1
    assert "needs a Mac with Apple silicon (M1 or newer), and this one has an Intel processor" in r.stderr
    assert "nothing was installed" in r.stderr and "Downloading" not in r.stdout
    assert not (tmp_path / "Apps").exists() and not (tools / "calls").exists()


def test_apple_silicon_under_rosetta_is_no_intel_mac(tmp_path, fake_mac_release):
    mac_system(tmp_path)
    r = run(tmp_path, fake_mac_release, tmp_path / "Apps", SKYNET_OS="Darwin", SKYNET_ARCH="x86_64")
    assert r.returncode == 0, r.stderr
    assert (tmp_path / "Apps" / "SkyNet.app").exists()


def test_macos_install_says_why_the_image_did_not_open(tmp_path, fake_mac_release):
    tools = mac_system(tmp_path, attach="hdiutil: attach failed - no mountable file systems", detach="no such volume")
    dest = tmp_path / "Apps"
    r = run(tmp_path, fake_mac_release, dest, SKYNET_OS="Darwin")
    assert r.returncode == 1
    assert "attach failed - no mountable file systems" in r.stderr
    assert "hdiutil attach" in r.stderr and "exit status 16" in r.stderr
    assert r.stderr.splitlines()[-1] == f"error: could not open {DMG}"
    assert hdiutil_calls(tools).count("attach") == 1, "it must not be tried again"
    assert "detach" not in r.stderr, "nothing was mounted, so that is not worth a word"
    assert not dest.exists() and not leftovers(tmp_path)


def test_macos_install_says_why_the_image_stays_mounted(tmp_path, fake_mac_release):
    """Said, but the app is installed all the same."""
    # Exit 0 only because the stand-in's mount point is a plain folder. On a real
    # mount that stays, `rm` cannot remove the temporary folder, and the script
    # ends with status 1 after "Installed", as it did before it said why.
    tools = mac_system(tmp_path, detach="hdiutil: couldn't unmount - Resource busy")
    dest = tmp_path / "Apps"
    r = run(tmp_path, fake_mac_release, dest, SKYNET_OS="Darwin")
    assert r.returncode == 0, r.stdout + r.stderr
    assert (dest / "SkyNet.app" / "app").exists() and "Installed" in r.stdout
    assert r.stderr.count("couldn't unmount - Resource busy") == 2 and "exit status 16" in r.stderr
    assert "hdiutil detach -force" in r.stderr and "Unmounted by force" not in r.stderr
    assert hdiutil_calls(tools) == ["attach", "detach", "detach"] and not leftovers(tmp_path)


def test_macos_install_says_when_it_unmounted_by_force(tmp_path, fake_mac_release):
    tools = mac_system(tmp_path, detach="hdiutil: couldn't unmount - Resource busy")
    (tools / "force-works").write_text("", encoding="utf-8")
    r = run(tmp_path, fake_mac_release, tmp_path / "Apps", SKYNET_OS="Darwin")
    assert r.returncode == 0 and "Installed" in r.stdout, r.stdout + r.stderr
    assert hdiutil_calls(tools) == ["attach", "detach", "detach"]
    assert r.stderr.count("couldn't unmount - Resource busy") == 1
    assert r.stderr.splitlines()[-1] == "Unmounted by force."


def test_macos_install_unmounts_without_a_log_file(tmp_path, fake_mac_release):
    tools = mac_system(tmp_path)
    # After the copy a folder is where the log was, so it cannot be written.
    log_gone = 'cp -R "$1" "$2"; log="$(dirname "$(dirname "$1")")/hdiutil.log"; rm -f "$log"; mkdir "$log"'
    (tools / "ditto").write_text(f"#!/bin/sh\n{log_gone}\n", encoding="utf-8", newline="\n")
    dest = tmp_path / "Apps"
    r = run(tmp_path, fake_mac_release, dest, SKYNET_OS="Darwin")
    assert r.returncode == 0 and (dest / "SkyNet.app" / "app").exists(), r.stdout + r.stderr
    assert hdiutil_calls(tools) == ["attach", "detach"] and r.stderr == ""
    assert not leftovers(tmp_path)


def test_macos_install_says_why_a_wrong_image_stays_mounted(tmp_path, fake_mac_release):
    mac_system(tmp_path, app=False, detach="hdiutil: couldn't unmount - Resource busy")
    dest = tmp_path / "Apps"
    r = run(tmp_path, fake_mac_release, dest, SKYNET_OS="Darwin")
    assert r.returncode == 1 and f"SkyNet.app is not in {DMG}" in r.stderr
    assert "couldn't unmount - Resource busy" in r.stderr
    assert not dest.exists() and not leftovers(tmp_path)


def test_missing_release_fails(tmp_path):
    release = tmp_path / "empty"
    release.mkdir()
    dest = tmp_path / "Apps"
    r = run(tmp_path, release, dest, SKYNET_OS="Linux", SKYNET_ARCH="x86_64")
    assert r.returncode != 0 and "could not download" in r.stderr
    assert not dest.exists()


def test_linux_good_hash_installs_the_appimage(tmp_path, linux_release):
    write_sums(linux_release, {APPIMAGE: sha256(linux_release / APPIMAGE)})
    dest = tmp_path / "bin"
    r = run(tmp_path, linux_release, dest, SKYNET_OS="Linux", SKYNET_ARCH="x86_64")
    assert r.returncode == 0, r.stdout + r.stderr
    installed = dest / "skynet"
    assert installed.read_bytes() == (linux_release / APPIMAGE).read_bytes()
    assert os.access(installed, os.X_OK)
    assert not leftovers(tmp_path)
    preview = "a preview: built and checked on GitHub's machines, not yet run on a real Linux desktop"
    assert r.stdout.index(preview) < r.stdout.index("Downloading")


@pytest.mark.parametrize("glibc", ["glibc 2.39", "glibc 2.40", "glibc 2.100", "glibc 3.0"])
def test_linux_new_enough_glibc_installs(tmp_path, linux_release, glibc):
    write_sums(linux_release, {APPIMAGE: sha256(linux_release / APPIMAGE)})
    linux_system(tmp_path, glibc=glibc)
    r = run(tmp_path, linux_release, tmp_path / "bin", SKYNET_OS="Linux", SKYNET_ARCH="x86_64")
    assert r.returncode == 0, r.stdout + r.stderr


@pytest.mark.parametrize(
    "system, why",
    [
        (
            {"glibc": "glibc 2.35"},
            "needs glibc 2.39 or newer (Ubuntu 24.04 or newer, for example), and this system has 2.35",
        ),
        ({"glibc": "glibc 2.4"}, "this system has 2.4;"),
        ({"glibc": ""}, "does not report a glibc"),  # musl
        (
            {"libs": "\tlibc.so.6 (libc6,x86-64) => /lib/x86_64-linux-gnu/libc.so.6"},
            "needs the library libpipewire-0.3",
        ),
        ({"libs": ""}, "needs the library libpipewire-0.3"),
    ],
)
def test_linux_where_the_client_cannot_start_is_refused(tmp_path, linux_release, system, why):
    write_sums(linux_release, {APPIMAGE: sha256(linux_release / APPIMAGE)})
    linux_system(tmp_path, **system)
    dest = tmp_path / "bin"
    r = run(tmp_path, linux_release, dest, SKYNET_OS="Linux", SKYNET_ARCH="x86_64")
    assert r.returncode != 0 and why in r.stderr and "nothing was installed" in r.stderr
    assert "Downloading" not in r.stdout and not dest.exists() and not leftovers(tmp_path)


def test_the_quarantine_flag_is_removed_only_after_saying_so():
    """The macOS run above needs a Mac; the order in the script does not."""
    text = SCRIPT.read_text(encoding="utf-8")
    mac = text[text.index("install_macos() {") : text.index("install_linux() {")]
    steps = ["unsigned preview", 'download_checked "$DMG_NAME"', 'say "This app is unsigned', "xattr -dr"]
    places = [mac.index(step) for step in steps]
    assert places == sorted(places)


def test_linux_bad_hash_installs_nothing(tmp_path, linux_release):
    write_sums(linux_release, {APPIMAGE: "f" * 64})
    dest = tmp_path / "bin"
    r = run(tmp_path, linux_release, dest, SKYNET_OS="Linux", SKYNET_ARCH="x86_64")
    assert r.returncode != 0 and "checksum mismatch" in r.stderr
    assert not (dest / "skynet").exists() and not leftovers(tmp_path)


def test_linux_other_arch_is_refused(tmp_path, linux_release):
    r = run(tmp_path, linux_release, tmp_path / "bin", SKYNET_OS="Linux", SKYNET_ARCH="aarch64")
    assert r.returncode != 0 and "x86_64" in r.stderr


def test_windows_prints_the_setup_link(tmp_path, linux_release):
    r = run(tmp_path, linux_release, tmp_path / "x", SKYNET_OS="MINGW64_NT-10.0")
    assert r.returncode == 0
    assert linux_release.as_uri() + "/SkyNet-Setup.exe" in r.stdout
    assert linux_release.as_uri() + "/SHA256SUMS.txt" in r.stdout
    assert not (tmp_path / "x").exists()


def test_unrendered_template_refuses_to_guess_a_repo(tmp_path):
    if "{{REPO_SLUG}}" not in SCRIPT.read_text(encoding="utf-8"):
        pytest.skip("rendered copy")
    env = {"PATH": os.environ.get("PATH", ""), "HOME": str(tmp_path), "SKYNET_OS": "Linux"}
    r = subprocess.run([SH, str(SCRIPT)], env=env, capture_output=True, text=True, timeout=30)
    assert r.returncode != 0 and "unrendered template" in r.stderr
