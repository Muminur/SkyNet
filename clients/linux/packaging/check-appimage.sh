#!/usr/bin/env bash
# Prove a SkyNet AppImage works on this machine, with its own Python only:
# its version, the libraries its client needs, and two dry runs against its
# bundled brain with the scripted Demo model (no key, no network beyond
# 127.0.0.1). The first run uses the fake screen; the second captures an empty
# virtual screen (Xvfb) with the real X11 code. Nothing is clicked or typed.
#
#   clients/linux/packaging/check-appimage.sh [path/to/SkyNet.AppImage]
#                                default: .scratch/appimage/SkyNet-x86_64.AppImage
#
# Starting the file directly needs FUSE, and the second dry run needs Xvfb
# (Ubuntu: fuse3, xvfb). Without them those parts are skipped and named;
# SKYNET_REQUIRE_ALL=1 makes that a failure (CI sets it).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
IMAGE=$(readlink -f "${1:-$ROOT/.scratch/appimage/SkyNet-x86_64.AppImage}")

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
skip() {
  [ "${SKYNET_REQUIRE_ALL:-0}" != 1 ] || fail "$1"
  printf '   skipped: %s\n' "$1"
}
[ -x "$IMAGE" ] || fail "no executable AppImage at $IMAGE (run build-appimage.sh)"

mkdir -p "$ROOT/.scratch"
WORK=$(mktemp -d "$ROOT/.scratch/appimage-check.XXXXXXXX")
trap 'rm -rf -- "$WORK"' EXIT
mkdir -m 700 "$WORK/home" "$WORK/tmp"

# A clean environment and a throwaway home: no key, no settings of this user.
CLEAN=(env -i "HOME=$WORK/home" "TMPDIR=$WORK/tmp" PATH=/usr/bin:/bin)
# Without FUSE: the AppImage unpacks itself, runs, and cleans up.
UNPACKED=("${CLEAN[@]}" APPIMAGE_EXTRACT_AND_RUN=1)

listening() { (exec 3<>/dev/tcp/127.0.0.1/8765) 2>/dev/null; }

echo "== $IMAGE ($(stat -c %s "$IMAGE") bytes)"

echo "== version"
WANT="skynet $(sed -n '/^version = "/{s/^version = "\(.*\)"$/\1/p;q}' "$ROOT/pyproject.toml")"
GOT=$("${UNPACKED[@]}" "$IMAGE" --version)
echo "   unpacked:  $GOT"
[ "$GOT" = "$WANT" ] || fail "the AppImage says '$GOT', this checkout is '$WANT'"
if [ -c /dev/fuse ] && command -v fusermount3 >/dev/null; then
  GOT=$("${CLEAN[@]}" "$IMAGE" --version)
  echo "   with FUSE: $GOT"
  [ "$GOT" = "$WANT" ] || fail "started directly, the AppImage says '$GOT'"
else
  skip "starting the file directly needs /dev/fuse and fusermount3 (fuse3)"
fi

echo "== the client's libraries come from the system"
(cd "$WORK" && "${CLEAN[@]}" "$IMAGE" --appimage-extract usr/bin/skynet-linux >/dev/null)
CLIENT="$WORK/squashfs-root/usr/bin/skynet-linux"
LIBS=$(ldd "$CLIENT")
echo "$LIBS"
case "$LIBS" in *"not found"*) fail "a library the client needs is missing here" ;; esac
# docs/install.sh turns away systems older than this: the two must agree.
MIN_GLIBC=$(sed -n 's/^MIN_GLIBC=//p' "$ROOT/docs/install.sh")
[ -n "$MIN_GLIBC" ] || fail "no MIN_GLIBC in docs/install.sh"
if command -v objdump >/dev/null; then
  NEEDS=$(objdump -T "$CLIENT" | grep -o 'GLIBC_[0-9.]*' | sed 's/^GLIBC_//' | sort -Vu | tail -n 1)
  echo "   needs glibc $NEEDS, docs/install.sh asks for $MIN_GLIBC"
  [ "$(printf '%s\n' "$NEEDS" "$MIN_GLIBC" | sort -V | tail -n 1)" = "$MIN_GLIBC" ] ||
    fail "the client needs glibc $NEEDS: raise MIN_GLIBC in docs/install.sh"
else
  skip "objdump is not installed (binutils)"
fi

dry_run() { # name command...
  local name=$1
  shift
  ! listening || fail "something already listens on 127.0.0.1:8765; stop it first"
  if ! timeout 120 "$@" --text "show me a dry run" >"$WORK/$name.log" 2>&1; then
    cat "$WORK/$name.log" >&2
    fail "the $name dry run did not finish"
  fi
  sed 's/^/   /' "$WORK/$name.log"
  grep -q '^session .* with skynet/' "$WORK/$name.log" || fail "the $name dry run had no session with the brain"
  grep -q '^say: ' "$WORK/$name.log" || fail "the brain said nothing in the $name dry run"
  for _ in $(seq 50); do
    listening || return 0
    sleep 0.1
  done
  fail "the brain still runs after the $name dry run"
}
DEMO=(SKYNET_PROVIDER=fake:demo SKYNET_DECIDER=local)

echo "== dry run: bundled brain, Demo model, fake screen"
dry_run fake "${UNPACKED[@]}" "${DEMO[@]}" "$IMAGE" --fake

echo "== dry run: bundled brain, Demo model, real X11 capture of an empty virtual screen"
if command -v xvfb-run >/dev/null; then
  # shellcheck disable=SC2016 # expanded by the inner shell, which has Xvfb's DISPLAY
  dry_run x11 xvfb-run -a sh -c 'exec env -i "DISPLAY=$DISPLAY" "XAUTHORITY=$XAUTHORITY" "$@"' sh \
    "${UNPACKED[@]:2}" "${DEMO[@]}" "$IMAGE"
else
  skip "xvfb-run is not installed"
fi
echo "PASS"
