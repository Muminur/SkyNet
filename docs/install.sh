#!/bin/sh
# Install SkyNet, the open-source voice and screen agent, in one line:
#
#   curl -fsSL https://muminur.github.io/SkyNet/install.sh | sh
#
# macOS 14+: downloads SkyNet-macOS.dmg from the latest release of
# https://github.com/Muminur/SkyNet, checks it against SHA256SUMS.txt from the same release, copies
# SkyNet.app to /Applications (or ~/Applications when /Applications is not
# writable), clears the download quarantine flag on that app only, and opens it.
# Linux: puts the AppImage in ~/.local/bin/skynet after the same check. It
# needs glibc 2.39 or newer and libpipewire-0.3, and stops without them.
# Windows: prints the link to the setup program.
#
# The macOS and Linux files are previews: built and checked on GitHub's
# machines, not yet run on a real Mac or Linux desktop. The macOS app is
# unsigned. Release 0.2.0 has only the Windows setup; where the latest release
# has no file for this system, this stops with a message: build from source
# (README).
#
# A checksum that is missing or does not match stops the script before
# anything is mounted or installed. It never uses sudo.
#
# Optional settings (environment):
#   SKYNET_INSTALL_DIR   where SkyNet.app (macOS) or skynet (Linux) goes
#   SKYNET_NO_OPEN=1     do not open the app when done
#   SKYNET_RELEASE_URL   fetch release files from here instead (mirrors, tests)
#   SKYNET_OS, SKYNET_ARCH   override uname (tests)
set -eu

REPO='Muminur/SkyNet'
DMG_NAME=SkyNet-macOS.dmg
APPIMAGE_NAME=SkyNet-linux-x86_64.AppImage
SETUP_NAME=SkyNet-Setup.exe
SUMS_NAME=SHA256SUMS.txt
# What the AppImage's client needs from the system
# (clients/linux/packaging/check-appimage.sh compares the build with this).
MIN_GLIBC=2.39

TMP=""
MNT=""
STAGE=""

say() { printf '%s\n' "$*"; }
fail() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

# hdiutil, quiet when it works. When it fails: the command, its exit status and
# what it said. (Its -quiet hides the reason of a failure too.)
run_hdiutil() {
  hdiutil_status=0
  hdiutil_log="$TMP/hdiutil.log"
  # Without a log it must still run, or the image stays mounted. (In a subshell:
  # a failed redirect on `:` can end the shell.)
  (: >"$hdiutil_log") 2>/dev/null || hdiutil_log=/dev/null
  hdiutil "$@" >"$hdiutil_log" 2>&1 || hdiutil_status=$?
  [ "$hdiutil_status" -ne 0 ] || return 0
  printf 'hdiutil %s failed, exit status %s. The command: hdiutil %s\n' "$1" "$hdiutil_status" "$*" >&2
  sed 's/^/    /' "$hdiutil_log" >&2
  return "$hdiutil_status"
}

unmount() {
  run_hdiutil detach "$MNT" \
    || { run_hdiutil detach -force "$MNT" && echo "Unmounted by force." >&2; } \
    || true
  MNT=""
}

cleanup() {
  if [ -n "$MNT" ]; then unmount; fi
  if [ -n "$STAGE" ]; then rm -rf "$STAGE"; fi
  if [ -n "$TMP" ]; then rm -rf "$TMP"; fi
}

release_base() {
  if [ -n "${SKYNET_RELEASE_URL:-}" ]; then
    BASE=${SKYNET_RELEASE_URL%/}
    return
  fi
  case "$REPO" in
    *'{{'*) fail "this is the unrendered template of the installer; use the one-liner from the README" ;;
  esac
  BASE="https://github.com/$REPO/releases/latest/download"
}

# fetch <url> <file>: HTTPS only (file:// for a local mirror), redirects HTTPS only.
fetch() {
  curl -fsSL --proto '=https,file' --proto-redir '=https' --retry 2 -o "$2" "$1" \
    || fail "could not download $1 (is there a release with this file yet? If not, build from source: https://github.com/Muminur/SkyNet)"
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    echo "none"
  fi
}

# verify <file> <name>: the file's SHA-256 must equal the line for <name> in SHA256SUMS.txt.
verify() {
  expected=$(awk -v n="$2" '{ f = $2; sub(/^\*/, "", f); if (f == n) { print tolower($1); exit } }' "$TMP/$SUMS_NAME")
  [ -n "$expected" ] || fail "$2 is not listed in $SUMS_NAME; nothing was installed"
  case "$expected" in
    *[!0-9a-f]*) fail "$SUMS_NAME has a malformed line for $2; nothing was installed" ;;
  esac
  [ "${#expected}" -eq 64 ] || fail "$SUMS_NAME has a malformed line for $2; nothing was installed"
  actual=$(sha256_of "$1")
  [ "$actual" != "none" ] || fail "need sha256sum or shasum to check the download; nothing was installed"
  [ "$actual" = "$expected" ] || fail "checksum mismatch for $2 (expected $expected, got $actual); nothing was installed"
  say "Checksum OK ($2)"
}

download_checked() {
  TMP=$(mktemp -d "${TMPDIR:-/tmp}/skynet-install.XXXXXX")
  say "Downloading $1"
  fetch "$BASE/$SUMS_NAME" "$TMP/$SUMS_NAME"
  fetch "$BASE/$1" "$TMP/$1"
  verify "$TMP/$1" "$1"
}

install_macos() {
  ver=$(sw_vers -productVersion 2>/dev/null || echo 0)
  major=${ver%%.*}
  [ "$major" -ge 14 ] 2>/dev/null || fail "SkyNet needs macOS 14 or newer (this Mac has $ver)."
  # Under Rosetta an Apple silicon Mac says x86_64 too; hw.optional.arm64 does not.
  arch=${SKYNET_ARCH:-$(uname -m)}
  [ "$arch" = arm64 ] || [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ] \
    || fail "SkyNet for macOS needs a Mac with Apple silicon (M1 or newer), and this one has an Intel processor; nothing was installed"
  command -v hdiutil >/dev/null 2>&1 || fail "hdiutil not found"
  say "SkyNet for macOS is an unsigned preview: built and checked on GitHub's machines, not yet run on a real Mac desktop. Apple has not checked it."

  if [ -n "${SKYNET_INSTALL_DIR:-}" ]; then
    DEST=$SKYNET_INSTALL_DIR
  elif [ -w /Applications ]; then
    DEST=/Applications
  else
    DEST="$HOME/Applications"
    say "/Applications is not writable for this user, installing to $DEST"
  fi

  download_checked "$DMG_NAME"

  MNT="$TMP/mnt"
  mkdir "$MNT"
  run_hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$MNT" "$TMP/$DMG_NAME" || {
    unmount 2>/dev/null # there is nothing to unmount, as a rule
    fail "could not open $DMG_NAME"
  }
  [ -d "$MNT/SkyNet.app" ] || fail "SkyNet.app is not in $DMG_NAME"

  mkdir -p "$DEST" || fail "cannot create $DEST"
  [ -w "$DEST" ] || fail "cannot write to $DEST"
  STAGE="$DEST/.SkyNet.app.installing"
  rm -rf "$STAGE"
  ditto "$MNT/SkyNet.app" "$STAGE" || fail "could not copy SkyNet.app to $DEST"
  unmount

  if [ -e "$DEST/SkyNet.app" ]; then
    rm -rf "$DEST/SkyNet.app" || fail "could not replace $DEST/SkyNet.app"
  fi
  mv "$STAGE" "$DEST/SkyNet.app" || fail "could not move SkyNet.app into $DEST"
  STAGE=""
  # Only this app, and only after its checksum matched.
  say "This app is unsigned, so macOS would block it: removing the download quarantine flag from $DEST/SkyNet.app"
  xattr -dr com.apple.quarantine "$DEST/SkyNet.app" 2>/dev/null || true
  say "Installed $DEST/SkyNet.app"

  if pgrep -x SkyNet >/dev/null 2>&1; then
    say "SkyNet is running: quit it from the menu bar and open it again to use this version."
  fi
  if [ "${SKYNET_NO_OPEN:-0}" != 1 ]; then
    open "$DEST/SkyNet.app" || say "Open it from $DEST."
  fi
}

# Stop before downloading a client that cannot start here.
check_linux_libraries() {
  glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '$1 == "glibc" { print $2 }') || glibc=""
  [ -n "$glibc" ] || fail "SkyNet needs glibc $MIN_GLIBC or newer, and this system does not report a glibc; nothing was installed"
  awk -v have="$glibc" -v want="$MIN_GLIBC" 'BEGIN {
    split(have, h, "."); split(want, w, ".")
    exit !(h[1] + 0 > w[1] + 0 || (h[1] + 0 == w[1] + 0 && h[2] + 0 >= w[2] + 0))
  }' || fail "SkyNet needs glibc $MIN_GLIBC or newer (Ubuntu 24.04 or newer, for example), and this system has $glibc; nothing was installed"
  # ldconfig is often outside a user's PATH.
  libs=$(env PATH="$PATH:/usr/sbin:/sbin" ldconfig -p 2>/dev/null) || libs=""
  case "$libs" in
    *libpipewire-0.3.so.0*) ;;
    *) fail "SkyNet needs the library libpipewire-0.3, which was not found (package libpipewire-0.3-0t64 on Ubuntu, pipewire-libs on Fedora); nothing was installed" ;;
  esac
}

install_linux() {
  arch=${SKYNET_ARCH:-$(uname -m)}
  case "$arch" in
    x86_64 | amd64) ;;
    *) fail "the Linux build is for x86_64; this machine is $arch" ;;
  esac
  DEST=${SKYNET_INSTALL_DIR:-"$HOME/.local/bin"}
  say "SkyNet for Linux is a preview: built and checked on GitHub's machines, not yet run on a real Linux desktop."
  check_linux_libraries

  download_checked "$APPIMAGE_NAME"

  mkdir -p "$DEST" || fail "cannot create $DEST"
  chmod 755 "$TMP/$APPIMAGE_NAME"
  mv "$TMP/$APPIMAGE_NAME" "$DEST/skynet" || fail "could not write $DEST/skynet"
  say "Installed $DEST/skynet"
  case ":$PATH:" in
    *":$DEST:"*) say "Run: skynet" ;;
    *) say "Run: $DEST/skynet (or add $DEST to your PATH)" ;;
  esac
}

main() {
  trap cleanup EXIT
  trap 'exit 130' INT TERM
  command -v curl >/dev/null 2>&1 || fail "curl not found"
  release_base
  os=${SKYNET_OS:-$(uname -s)}
  case "$os" in
    Darwin | darwin) install_macos ;;
    Linux | linux) install_linux ;;
    MINGW* | MSYS* | CYGWIN* | Windows* | windows)
      say "On Windows, download and run the setup (not signed yet):"
      say "  $BASE/$SETUP_NAME"
      say "Check it against $BASE/$SUMS_NAME"
      ;;
    *) fail "no SkyNet build for $os" ;;
  esac
}

# Everything runs from here, so a download cut short by the network runs nothing.
main "$@"
