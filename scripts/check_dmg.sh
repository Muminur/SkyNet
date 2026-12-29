#!/bin/sh
# Prove a SkyNet.dmg works on this Mac without any outside Python:
# mount it read-only, run the app's own self-test from the mounted volume with
# a PATH that has no Homebrew, pyenv, uv or system Python, and check that the
# app started its bundled brain, picked the Demo model and finished a dry run.
#
#   scripts/check_dmg.sh [path/to/SkyNet.dmg]      default: dist/SkyNet.dmg
#
# Uses only tools every Mac has (hdiutil, codesign, plutil, grep). Writes the
# self-test output (result.json, brain.log, three onboarding PNGs) to
# a new run directory under build/dmg/check/ (SKYNET_CHECK_OUT to move it). Nothing is clicked or
# typed, no permission is asked, no key is read, the user's settings and
# history are untouched (see app/Sources/SkyNetApp/SelfTest.swift).
#
# Set by CI, so a wrong build fails instead of only being described:
#   SKYNET_EXPECT_VERSION=X.Y.Z           the app and its brain are this version
#   SKYNET_EXPECT_SIGNATURE=adhoc         no developer identity signed it
#   SKYNET_EXPECT_SIGNATURE=developer-id  SKYNET_EXPECT_TEAM=TEAMID1234 signed it, with
#                                         the hardened runtime, and Apple notarized the
#                                         app and the DMG (needs xcrun stapler)
set -eu
# Resolved (pwd -P), as dmg_brain.py resolves the paths it builds from, so a
# checkout reached through a symlink is still found by the leak check below.
ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
DMG="${1:-$ROOT/dist/SkyNet.dmg}"
OUTPUT_ROOT="${SKYNET_CHECK_OUT:-$ROOT/build/dmg/check}"
MNT="$ROOT/build/dmg/mnt"
CLEAN_PATH=/bin:/sbin

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
. "$ROOT/scripts/hdiutil.sh"
# Unset: only described. Set to anything else, also to nothing: a mistake.
EXPECT="${SKYNET_EXPECT_SIGNATURE-any}"
case "$EXPECT" in
  any|adhoc) ;;
  developer-id)
    printf '%s' "${SKYNET_EXPECT_TEAM:-}" | grep -q -E '^[A-Z0-9]{10}$' || fail "SKYNET_EXPECT_TEAM is not set, or not a team id" ;;
  *) fail "SKYNET_EXPECT_SIGNATURE is '$EXPECT', not adhoc or developer-id" ;;
esac
[ -f "$DMG" ] || fail "no DMG at $DMG (run scripts/build_dmg.sh)"
mkdir -p "$OUTPUT_ROOT" "$MNT"
OUT="$(mktemp -d "$OUTPUT_ROOT/run.XXXXXX")"
echo "== self-test output: $OUT"

echo "== mount $DMG (read-only)"
run_hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$MNT" "$DMG"
# The last one: no temporary file ($hdiutil_log is empty), so neither was run.
trap 'run_hdiutil detach "$MNT" || run_hdiutil detach -force "$MNT" || [ -n "$hdiutil_log" ] || hdiutil detach -force "$MNT" || true' EXIT INT TERM
APP="$MNT/SkyNet.app"
PY="$APP/Contents/Resources/brain/python/bin/python3"
[ -x "$PY" ] || fail "no bundled brain at $PY"
codesign --verify --strict --deep "$APP" || fail "the app's signature does not verify"
SIGNATURE="$(codesign -dvv "$APP" 2>&1 | grep -E '^(Authority|Signature)=' | head -1)"
echo "   signature intact: $SIGNATURE"
if [ "$SIGNATURE" = "Signature=adhoc" ]; then
  echo "   UNSIGNED BUILD: ad-hoc signature only, no Apple developer identity, not notarized."
  echo "   Another Mac blocks a downloaded copy until its user allows it."
fi
if [ "$EXPECT" = adhoc ] && [ "$SIGNATURE" != "Signature=adhoc" ]; then
  fail "expected an ad-hoc signature, found: $SIGNATURE"
fi
echo "   runtime flags: $(codesign -dv "$APP" 2>&1 | grep -o 'flags=[^ ]*' | head -1)"
if VERDICT="$(spctl --assess --type execute --verbose=2 "$APP" 2>&1)"; then
  if [ "$SIGNATURE" = "Signature=adhoc" ]; then
    echo "   Gatekeeper: accepted on this machine only, whose checks are off or relaxed; other Macs block it"
  else
    echo "   Gatekeeper: accepted"
  fi
else
  echo "   Gatekeeper: not accepted (expected for an ad-hoc or un-notarized build)"
fi
printf '%s\n' "$VERDICT" | sed 's/^/   spctl: /'
# Programs inside an archive are not looked at below, so say which there are.
find "$APP" -type f \( -name '*.a' -o -name '*.whl' -o -name '*.egg' -o -name '*.zip' -o -name '*.jar' -o -name '*.tar' \
  -o -name '*.tgz' -o -name '*.gz' -o -name '*.bz2' -o -name '*.xz' -o -name '*.zst' -o -name '*.7z' -o -name '*.dmg' -o -name '*.pkg' \) \
  | sort > "$OUT/archives"
if [ -s "$OUT/archives" ]; then
  echo "   NOT CHECKED: $(grep -c . "$OUT/archives") archives in the app; nobody looked inside for programs:"
  while IFS= read -r f; do echo "      ${f#"$APP"/}"; done < "$OUT/archives"
else
  echo "   no archives in the app"
fi
if [ "$EXPECT" = developer-id ]; then
  has() { printf '%s\n' "$1" | grep -q -E "$2"; }
  # Gatekeeper's answer for the app or the DMG. Its status is documented; when it
  # is off it accepts everything and says so, which proves nothing.
  gatekeeper() { # what, its answer
    case "$(spctl --status 2>&1 || true)" in
      "assessments enabled")
        has "$2" ': accepted$' && has "$2" '^source=Notarized Developer ID$' || fail "Gatekeeper does not accept $1 as notarized" ;;
      "assessments disabled")
        has "$2" ': accepted$' && has "$2" '^override=security disabled$' || fail "Gatekeeper is off here, and its answer for $1 is not one we know"
        echo "   NOT CHECKED: Gatekeeper is off on this machine, so its word on $1 says nothing. Apple's ticket is checked next." ;;
      *) fail "cannot tell whether Gatekeeper is on" ;;
    esac
  }
  has "$SIGNATURE" "^Authority=Developer ID Application: .* \\($SKYNET_EXPECT_TEAM\\)\$" || fail "the app is not signed with a Developer ID of $SKYNET_EXPECT_TEAM"
  # "Developer ID Application of this team", by Apple's word: the team's name in a
  # signature alone proves nothing, any self-made certificate can carry it. The
  # app's updater asks for the same (UpdateInstall.swift).
  RULE="anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = \"$SKYNET_EXPECT_TEAM\""
  signed_by_us() { # what, file
    codesign --verify --strict -R="$RULE" "$2" || fail "the signature of $1 does not verify as one of $SKYNET_EXPECT_TEAM"
    DETAILS="$(codesign -dvv "$2" 2>&1 || true)"
    has "$DETAILS" "^TeamIdentifier=$SKYNET_EXPECT_TEAM\$" || fail "the team of $1 is not $SKYNET_EXPECT_TEAM"
    has "$DETAILS" '^Timestamp=' || fail "the signature of $1 has no secure timestamp"
  }
  hardened() { has "$DETAILS" 'flags=[^ ]*[(,]runtime[,)]' || fail "$1 is signed without the hardened runtime"; }
  signed_by_us "the app" "$APP"
  hardened "the app"
  # Every program and library inside, also those of the bundled Python: --deep
  # above does not look everywhere, and says nothing about whose they are.
  # A name with a line end would be read as two files, and neither is there.
  [ -z "$(LC_ALL=C find "$APP" -name '*[[:cntrl:]]*' | head -1)" ] || fail "a file in the app has control characters in its name"
  find "$APP" -type f > "$OUT/files"
  COUNT=0
  while IFS= read -r f; do
    [ -r "$f" ] || fail "cannot read ${f#"$APP"/}"
    # By its first bytes, with the list that the build signs by.
    MAGIC="$(od -An -tx1 -N4 "$f" | tr -d ' ')"
    [ -n "$MAGIC" ] && tr -d '\r' < "$ROOT/scripts/macho_magic.txt" | grep -q -x -F -e "$MAGIC" || continue
    COUNT=$((COUNT + 1))
    signed_by_us "${f#"$APP"/}" "$f"
    # What is not surely a library counts as a program.
    case "$(file -b "$f")" in *executable*) hardened "${f#"$APP"/}" ;; *library*|*bundle*) ;; *) hardened "${f#"$APP"/}" ;; esac
  done < "$OUT/files"
  [ "$COUNT" -gt 1 ] || fail "found $COUNT programs and libraries in the app: there must be more"
  echo "   $COUNT programs and libraries, each signed by $SKYNET_EXPECT_TEAM with a timestamp"
  gatekeeper "the app" "$VERDICT"
  xcrun stapler validate "$APP" || fail "the app has no notarization ticket"
  signed_by_us "the DMG" "$DMG"
  VERDICT="$(spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG" 2>&1 || true)"
  printf '%s\n' "$VERDICT" | sed 's/^/   spctl: /'
  gatekeeper "the DMG" "$VERDICT"
  xcrun stapler validate "$DMG" || fail "the DMG has no notarization ticket"
  echo "   Developer ID of $SKYNET_EXPECT_TEAM, hardened runtime, notarized: the app and the DMG"
fi
VERSION="$(plutil -extract CFBundleShortVersionString raw -o - "$APP/Contents/Info.plist")"
BRAIN_VERSION="$(env -i HOME="$HOME" PATH="$CLEAN_PATH" "$PY" -I -B -m skynet.cli --version)" || fail "the bundled brain does not start"
ARCHS="$(lipo -archs "$APP/Contents/MacOS/SkyNet")"
echo "   version: app $VERSION, brain $BRAIN_VERSION, for macOS $(plutil -extract LSMinimumSystemVersion raw -o - "$APP/Contents/Info.plist") or newer, $ARCHS"
[ "$VERSION" = "${SKYNET_EXPECT_VERSION:-$VERSION}" ] || fail "the app is $VERSION, expected $SKYNET_EXPECT_VERSION"
[ "$ARCHS" = arm64 ] || fail "the app is built for $ARCHS, expected arm64"
[ "$BRAIN_VERSION" = "skynet $VERSION" ] || fail "the app is $VERSION and its brain says $BRAIN_VERSION"

echo "== no build paths inside the app (the build root anywhere, the home folder in our files)"
[ -n "${HOME:-}" ] || fail "HOME is not set"
HOME_P="$(cd "$HOME" && pwd -P)"
LEAKS="$(grep -r -l -a -F -e "$ROOT" "$APP" 2>/dev/null | head -5 || true)"
[ -z "$LEAKS" ] || fail "the build root inside the app (strip or rebuild): $LEAKS"
# The home folder is checked in the files we build, as dmg_brain.py does: not
# in the bundled runtime's prebuilt PyPI wheels, built on their makers'
# machines (on GitHub's macOS runners every build has the same home folder,
# theirs and ours). The brain's own package and dist-info inside it are checked on
# their own, and must be there. find -prune: grep's --exclude-dir matches
# folder names anywhere, not this one path.
RUNTIME="$APP/Contents/Resources/brain/python"
OWN_PKG=""
OWN_DIST=""
for d in "$RUNTIME"/lib/python3*/site-packages/skynet; do [ -d "$d" ] && OWN_PKG="$d"; done
for d in "$RUNTIME"/lib/python3*/site-packages/skynet-*.dist-info; do [ -d "$d" ] && OWN_DIST="$d"; done
[ -n "$OWN_PKG" ] || fail "no brain package (site-packages/skynet) inside the app"
[ -n "$OWN_DIST" ] || fail "no skynet dist-info in the app's site-packages"
LEAKS="$({
  find "$APP" -path "$RUNTIME" -prune -o -type f -exec grep -l -a -F -e "$HOME" -e "$HOME_P" {} +
  grep -r -l -a -F -e "$HOME" -e "$HOME_P" "$OWN_PKG" "$OWN_DIST"
} 2>/dev/null | head -5 || true)"
[ -z "$LEAKS" ] || fail "the home folder inside our own files (strip or rebuild): $LEAKS"
echo "   none"

echo "== no outside Python on the self-test PATH ($CLEAN_PATH)"
if env -i PATH="$CLEAN_PATH" /bin/sh -c 'command -v python3 || command -v python || command -v uv' >/dev/null; then
  fail "a Python or uv is reachable on $CLEAN_PATH"
fi
echo "   none"

echo "== SkyNet --self-test (onboarding > Demo model > disclosure > dry run)"
START=$(date +%s)
env -i HOME="$HOME" USER="${USER:-}" LOGNAME="${LOGNAME:-}" PATH="$CLEAN_PATH" \
  "$APP/Contents/MacOS/SkyNet" --self-test "$OUT" >"$OUT/self-test.out" 2>"$OUT/self-test.err" || true
END=$(date +%s)
[ -f "$OUT/result.json" ] || { cat "$OUT/self-test.err" >&2; fail "the self-test wrote no result"; }

field() { plutil -extract "$1" raw -o - "$OUT/result.json" 2>/dev/null || echo ""; }
OK="$(field ok)"
GATE="$(field disclosure_gate_held)"
DEMO="$(field demo)"
PROVIDER="$(field provider_spec)"
EXE="$(field brain_executable)"
BUNDLED="$(field brain_bundled)"
LINE="$(grep -m1 '^brain python:' "$OUT/brain.log" || true)"
echo "   provider:  $PROVIDER"
echo "   disclosure: dry run asked before accepting it held at the gate (no brain, no session, no frame): $GATE"
echo "   brain:     $EXE (bundled=$BUNDLED)"
echo "   brain log: $LINE"
echo "   dry run:   $DEMO, $(field planned_steps) steps planned in $(field seconds) s (self-test total $((END - START)) s)"
echo "   said:      $(field said)"

# The brain reports sys.executable as it was launched, which can differ from
# PY by a symlinked folder on the way (/var and /private/var, a symlinked
# checkout). Compare folders resolved on both sides; the file name is kept.
resolve() {
  d="$(dirname -- "$1")"
  if [ -d "$d" ]; then printf '%s/%s\n' "$(cd "$d" && pwd -P)" "$(basename -- "$1")"; else printf '%s\n' "$1"; fi
}
PY_R="$(resolve "$PY")"
LOGGED="${LINE#brain python: }"
LOGGED="${LOGGED%% (Python *}"

[ "$PROVIDER" = "fake:demo" ] || fail "onboarding did not reach the Demo model"
[ "$GATE" = "true" ] || fail "something connected before the disclosure was accepted"
[ "$BUNDLED" = "true" ] && [ "$(resolve "$EXE")" = "$PY_R" ] || fail "the app did not start its bundled brain"
case "$LINE" in
  "brain python: "*" (Python "*", bundled in SkyNet.app)") ;;
  *) fail "the brain's startup log does not name the bundled interpreter" ;;
esac
[ "$(resolve "$LOGGED")" = "$PY_R" ] || fail "the brain's startup log names another interpreter: $LOGGED"
[ "$OK" = "true" ] && [ "$DEMO" = "done" ] || fail "the dry run did not finish: $DEMO"
echo "PASS ($OUT)"
