#!/usr/bin/env bash
# Linux end-to-end test of the shared screen on Wayland: a headless sway
# (wlroots) with one virtual output, PipeWire, xdg-desktop-portal with its
# wlroots backend, and one GTK window, on a session bus of their own. Runs on
# Linux only (CI: ubuntu-24.04). No real screen, session or setting of the
# user is touched: every folder these programs write to is a temporary one.
#
#   clients/linux/scripts/e2e-wayland.sh           the test (needs SKYNET_PYTHON)
#   clients/linux/scripts/e2e-wayland.sh --check   only start the desktop, and
#                                                  say what its portal answers
#
# Ubuntu packages:
#   sudo apt-get install -y sway xdg-desktop-portal xdg-desktop-portal-wlr \
#     pipewire wireplumber dbus python3-gi gir1.2-gtk-3.0 \
#     libpipewire-0.3-dev clang libclang-dev pkg-config
#
# SKYNET_PYTHON: a Python with the brain installed.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
# The fixture needs PyGObject, which the distribution's Python has.
FIXTURE_PYTHON=${FIXTURE_PYTHON:-/usr/bin/python3}
# The longest the desktop and the test may take together, without the build.
LIMIT_S=180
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
  remove_folders() {
    local result=$?
    trap - EXIT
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
  trap remove_folders EXIT
  mkdir -m 700 "$RUN/run"
  mkdir "$RUN/config" "$RUN/data" "$RUN/state" "$RUN/cache" "$RUN/log"
  # `timeout` ends its whole process group: nothing outlives the limit.
  env -u DISPLAY -u WAYLAND_DISPLAY -u SWAYSOCK -u DBUS_SESSION_BUS_ADDRESS \
    SKYNET_WAYLAND_INNER="$RUN" \
    XDG_RUNTIME_DIR="$RUN/run" XDG_CONFIG_HOME="$RUN/config" XDG_DATA_HOME="$RUN/data" \
    XDG_STATE_HOME="$RUN/state" XDG_CACHE_HOME="$RUN/cache" \
    XDG_CURRENT_DESKTOP=sway XDG_SESSION_TYPE=wayland \
    timeout --kill-after=20 "$LIMIT_S" dbus-run-session -- "$0" "$@"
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
  if [ "$result" -ne 0 ]; then
    for p in "$LOG"/*.log; do
      printf -- '---- %s (its last lines)\n' "${p##*/}" >&2
      tail -n 60 "$p" >&2
    done
  fi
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
window_shown() { swaymsg -t get_tree 2>/dev/null | grep -q '"app_id": "skynet-fixture"'; }

libexec() { # name
  local d
  for d in /usr/libexec /usr/lib /usr/lib/xdg-desktop-portal; do
    [ -x "$d/$1" ] && { echo "$d/$1"; return 0; }
  done
  echo "$1 not found: see the packages at the top of e2e-wayland.sh" >&2
  return 1
}
PORTAL=$(libexec xdg-desktop-portal)
PORTAL_WLR=$(libexec xdg-desktop-portal-wlr)

mkdir "$XDG_CONFIG_HOME/xdg-desktop-portal"
printf '[preferred]\ndefault=wlr\n' >"$XDG_CONFIG_HOME/xdg-desktop-portal/portals.conf"
# No question which output to share: there is nobody to answer.
printf '[screencast]\nchooser_type=none\noutput_name=HEADLESS-1\n' >"$RUN/config/wlr"
printf 'xwayland disable\noutput HEADLESS-1 resolution 1280x800 position 0 0\ndefault_border none\n' >"$RUN/config/sway"

start sway env WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
  sway --config "$RUN/config/sway"
wait_for "sway's Wayland socket" socket 'wayland-[0-9]'
WAYLAND_DISPLAY=$(basename "$(head -n 1 "$LOG/found")")
wait_for "sway's control socket" socket 'sway-ipc.*.sock'
SWAYSOCK=$(head -n 1 "$LOG/found")
export WAYLAND_DISPLAY SWAYSOCK

start pipewire pipewire
wait_for "PipeWire's socket" socket pipewire-0
start wireplumber wireplumber
start portal-wlr "$PORTAL_WLR" --loglevel=INFO --config="$RUN/config/wlr"
wait_for "the wlroots portal backend" on_the_bus org.freedesktop.impl.portal.desktop.wlr
start portal "$PORTAL" --verbose
export SKYNET_PORTAL_PID=$STARTED
wait_for "the desktop portal" on_the_bus org.freedesktop.portal.Desktop
wait_for "its ScreenCast interface" screencast_answers

start fixture env GDK_BACKEND=wayland NO_AT_BRIDGE=1 "$FIXTURE_PYTHON" "$ROOT/clients/linux/fixtures/gtk_fixture.py" \
  "$RUN/fixture.json" --name skynet-fixture --color '#e02020'
wait_for "the test window on the virtual screen" window_shown

echo "outputs: $(swaymsg -t get_outputs --raw | tr -d ' \n' | head -c 400)"
echo "ScreenCast: version $(property org.freedesktop.portal.ScreenCast version), source types $(cat "$LOG/found")"
echo "GlobalShortcuts: $(property org.freedesktop.portal.GlobalShortcuts version 2>&1 | head -n 1)"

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
