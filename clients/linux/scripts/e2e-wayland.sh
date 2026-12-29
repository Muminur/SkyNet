#!/usr/bin/env bash
# Linux end-to-end test of the shared screen on Wayland: a headless Mutter
# (GNOME's compositor) with one virtual monitor, PipeWire, xdg-desktop-portal
# and one GTK window, on a session bus of their own. Only GNOME's "share your
# screen" dialog is a stand-in, which always says yes
# (clients/linux/fixtures/portal_backend.py). Runs on Linux only (CI:
# ubuntu-24.04). No real screen, session or setting of the user is touched:
# every folder these programs write to is a temporary one.
#
# Not sway: xdg-desktop-portal-wlr 0.7.1 (Ubuntu 24.04) shares a screen only
# with a GPU device (DMA-BUF), which GitHub's machine does not have.
#
#   clients/linux/scripts/e2e-wayland.sh           the test (needs SKYNET_PYTHON)
#   clients/linux/scripts/e2e-wayland.sh --check   only start the desktop, and
#                                                  say what its portal answers
#
# Ubuntu packages:
#   sudo apt-get install -y mutter libgl1-mesa-dri xdg-desktop-portal \
#     pipewire wireplumber dbus python3-gi gir1.2-gtk-3.0 \
#     libpipewire-0.3-dev clang libclang-dev pkg-config
#
# SKYNET_PYTHON: a Python with the brain installed.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
# The fixture needs PyGObject, which the distribution's Python has.
FIXTURE_PYTHON=${FIXTURE_PYTHON:-/usr/bin/python3}
# The longest the desktop and the test may take together, without the build.
LIMIT_S=${LIMIT_S:-180}
TEST=(cargo test --locked --manifest-path "$ROOT/clients/Cargo.toml" -p skynet-linux --features pipewire --test wayland_e2e)

if [ "$(uname -s)" != "Linux" ]; then
  echo "e2e-wayland.sh runs on Linux only" >&2
  exit 2
fi

# ---------------------------------------------------------------- outside: folders, build, bus, time limit
if [ -z "${SKYNET_WAYLAND_INNER:-}" ]; then
  if [ "${1:-}" != "--check" ]; then
    [ -n "${SKYNET_PYTHON:-}" ] || { echo "set SKYNET_PYTHON to a Python with the brain (or run make e2e-wayland)" >&2; exit 2; }
    # Before the clock starts.
    "${TEST[@]}" --no-run
  fi
  # A socket's path may have 107 characters, so not below the checkout.
  RUN=$(mktemp -d /tmp/skynet-wl.XXXXXXXX)
  finish() {
    local result=$? log
    trap - EXIT
    if [ "$result" -ne 0 ]; then
      for log in "$RUN/log"/*.log; do
        [ -f "$log" ] || continue
        printf -- '---- %s (its last lines)\n' "${log##*/}" >&2
        tail -n 60 "$log" >&2
      done
    fi
    # The document portal, which the bus starts, mounts a folder here. It ends
    # with the bus, a moment later.
    for _ in $(seq 30); do
      fusermount3 -uzq "$RUN/run/doc" 2>/dev/null || true
      rm -rf --one-file-system -- "$RUN" 2>/dev/null && exit "$result"
      sleep 0.1
    done
    echo "could not remove $RUN" >&2
    exit "$result"
  }
  trap finish EXIT
  mkdir -m 700 "$RUN/run"
  mkdir "$RUN/config" "$RUN/data" "$RUN/state" "$RUN/cache" "$RUN/log" "$RUN/portals"
  # `timeout` signals its whole process group, and waits for the inner script
  # to stop its programs before the folder with their logs goes.
  env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
    SKYNET_WAYLAND_INNER="$RUN" \
    XDG_RUNTIME_DIR="$RUN/run" XDG_CONFIG_HOME="$RUN/config" XDG_DATA_HOME="$RUN/data" \
    XDG_STATE_HOME="$RUN/state" XDG_CACHE_HOME="$RUN/cache" \
    XDG_CURRENT_DESKTOP=skynet-test XDG_SESSION_TYPE=wayland \
    GSETTINGS_BACKEND=memory XDG_DESKTOP_PORTAL_DIR="$RUN/portals" \
    dbus-run-session -- timeout --kill-after=20 "$LIMIT_S" "$0" "$@"
  exit
fi

# ---------------------------------------------------------------- inside: the desktop
RUN=$SKYNET_WAYLAND_INNER
LOG="$RUN/log"
PIDS=()
cleanup() {
  local result=$? p
  trap - EXIT
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  for _ in $(seq 30); do
    kill -0 "${PIDS[@]}" 2>/dev/null || break
    sleep 0.1
  done
  for p in "${PIDS[@]}"; do kill -KILL "$p" 2>/dev/null || true; done
  exit "$result"
}
trap cleanup EXIT
trap 'echo "e2e-wayland.sh: ended by a signal or the time limit of $LIMIT_S s" >&2; exit 124' TERM INT

STARTED=""
start() { # name command...
  local name=$1
  shift
  "$@" >"$LOG/$name.log" 2>&1 &
  STARTED=$!
  PIDS+=("$STARTED")
}

wait_for() { # what command...: up to 15 s, while the program started last runs
  local what=$1 end=$((SECONDS + 15))
  shift
  until "$@"; do
    if ! kill -0 "$STARTED" 2>/dev/null; then
      echo "FAIL: $what: the program ended" >&2
      exit 1
    fi
    if [ "$SECONDS" -ge "$end" ]; then
      echo "FAIL: $what: not there after 15 s" >&2
      exit 1
    fi
    sleep 0.1
  done
  echo "ok: $what"
}

socket() { compgen -G "$XDG_RUNTIME_DIR/$1" >"$LOG/found"; }
on_the_bus() {
  dbus-send --session --print-reply=literal --reply-timeout=2000 --dest=org.freedesktop.DBus \
    /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner "string:$1" 2>/dev/null | grep -q true
}
property() { # interface name
  dbus-send --session --print-reply=literal --reply-timeout=5000 --dest=org.freedesktop.portal.Desktop \
    /org/freedesktop/portal/desktop org.freedesktop.DBus.Properties.Get "string:$1" "string:$2"
}
screencast_answers() { property org.freedesktop.portal.ScreenCast AvailableSourceTypes >"$LOG/found" 2>"$LOG/portal-call.log"; }

libexec() { # name
  local d
  for d in /usr/libexec /usr/lib /usr/lib/xdg-desktop-portal; do
    [ -x "$d/$1" ] && { echo "$d/$1"; return 0; }
  done
  echo "$1 not found: see the packages at the top of e2e-wayland.sh" >&2
  return 1
}
PORTAL=$(libexec xdg-desktop-portal)

BACKEND=org.freedesktop.impl.portal.desktop.skynet_test
printf '[portal]\nDBusName=%s\nInterfaces=org.freedesktop.impl.portal.ScreenCast\nUseIn=skynet-test\n' "$BACKEND" \
  >"$XDG_DESKTOP_PORTAL_DIR/skynet.portal"
printf '[preferred]\ndefault=skynet\n' >"$XDG_DESKTOP_PORTAL_DIR/portals.conf"

# WirePlumber links the streams. It must leave this machine's sound cards,
# Bluetooth and cameras alone: the first two files are for 0.4, the last for 0.5.
mkdir -p "$XDG_CONFIG_HOME"/wireplumber/{main.lua.d,bluetooth.lua.d,wireplumber.conf.d}
printf '%s_monitor.enabled = false\n' alsa v4l2 libcamera \
  >"$XDG_CONFIG_HOME/wireplumber/main.lua.d/51-no-hardware.lua"
printf '%s_monitor.enabled = false\n' bluez bluez_midi \
  >"$XDG_CONFIG_HOME/wireplumber/bluetooth.lua.d/51-no-hardware.lua"
printf 'wireplumber.profiles = { main = { %s } }\n' \
  "hardware.audio = disabled, hardware.bluetooth = disabled, hardware.video-capture = disabled" \
  >"$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d/no-hardware.conf"

start pipewire pipewire
wait_for "PipeWire's socket" socket pipewire-0
start wireplumber wireplumber
export WAYLAND_DISPLAY=wayland-skynet
start mutter env LIBGL_ALWAYS_SOFTWARE=1 mutter --headless --wayland --no-x11 \
  --virtual-monitor 1280x800 --wayland-display "$WAYLAND_DISPLAY"
wait_for "Mutter's Wayland socket" socket "$WAYLAND_DISPLAY"
wait_for "Mutter's screen recorder" on_the_bus org.gnome.Mutter.ScreenCast
start portal-backend "$FIXTURE_PYTHON" -u "$ROOT/clients/linux/fixtures/portal_backend.py"
wait_for "the stand-in for the dialog" on_the_bus "$BACKEND"
start portal "$PORTAL" --verbose
export SKYNET_PORTAL_PID=$STARTED
wait_for "the desktop portal" on_the_bus org.freedesktop.portal.Desktop
wait_for "its ScreenCast interface" screencast_answers

start fixture env GDK_BACKEND=wayland NO_AT_BRIDGE=1 "$FIXTURE_PYTHON" "$ROOT/clients/linux/fixtures/gtk_fixture.py" \
  "$RUN/fixture.json" --name skynet-fixture --color '#ffffff'
wait_for "the test window" test -s "$RUN/fixture.json"

echo "ScreenCast: version $(property org.freedesktop.portal.ScreenCast version), source types $(cat "$LOG/found")"

if [ "${1:-}" = "--check" ]; then
  # Every program is still there a moment later.
  sleep 2
  for p in "${PIDS[@]}"; do kill -0 "$p" 2>/dev/null || { echo "FAIL: a program ended early" >&2; exit 1; }; done
  echo "the Wayland desktop started"
  exit 0
fi

# ---------------------------------------------------------------- the test
export SKYNET_WAYLAND_E2E=1 SKYNET_WAYLAND_SCRATCH="$RUN"
"${TEST[@]}" -- --nocapture 2>&1 | tee "$RUN/test.txt"
# The test ran, and did not skip itself.
grep -q '^test result: ok. 1 passed; 0 failed; 0 ignored' "$RUN/test.txt" && ! grep -q '^skipped' "$RUN/test.txt" \
  || { echo "FAIL: the Wayland test did not run" >&2; exit 1; }
