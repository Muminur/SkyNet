# shellcheck shell=sh
# hdiutil for build_dmg.sh, check_dmg.sh and app/scripts/e2e_update.sh, which
# source this file. Quiet when it works. When it fails: the command, its exit
# status and what it said, on stderr. (Never `hdiutil -quiet`: that hides the
# reason of a failure too.)

run_hdiutil() {  # verb and arguments
  # A file, not $(...): hdiutil's helper process can outlive it and would keep
  # a pipe open, and this script waiting.
  hdiutil_status=1
  hdiutil_busy=0
  hdiutil_log="$(mktemp "${TMPDIR:-/tmp}/skynet-hdiutil.XXXXXX")" || {
    echo "hdiutil $1 was not run: no temporary file in ${TMPDIR:-/tmp}" >&2
    return 1
  }
  hdiutil_status=0
  hdiutil "$@" >"$hdiutil_log" 2>&1 || hdiutil_status=$?
  if [ "$hdiutil_status" != 0 ]; then
    if grep -q "Resource busy" "$hdiutil_log"; then hdiutil_busy=1; fi
    printf 'hdiutil %s failed, exit status %s. The command: hdiutil %s\n' "$1" "$hdiutil_status" "$*" >&2
    if [ -s "$hdiutil_log" ]; then
      sed 's/^/    /' "$hdiutil_log" >&2
    else
      echo "    (hdiutil printed nothing)" >&2
    fi
  fi
  rm -f "$hdiutil_log"
  return "$hdiutil_status"
}

# `hdiutil create` on a hosted macOS runner can fail with "Resource busy" and
# work a moment later: that, and nothing else, is tried again. Never do this
# for `verify`: a failed verify means a broken image.
create_image() {  # image, then the other arguments of `hdiutil create`
  image="$1"
  shift
  try=1
  until run_hdiutil create "$@" "$image"; do
    rm -f "$image" # half-written
    echo "    (try $try of 3)" >&2
    if [ "$hdiutil_busy" = 0 ] || [ "$try" = 3 ]; then return "$hdiutil_status"; fi
    try=$((try + 1))
    sleep 10
  done
}
