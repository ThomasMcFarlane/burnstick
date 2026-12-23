#!/bin/bash
# Runs as root through `/bin/bash -p -c`. Arguments: <helper> <requirement> <helper args...>
#
# The app bundle is writable by the user, so its helper cannot be trusted in place.
# Copy it to a directory that only root can change, verify that copy, then run that copy.
set -eu
umask 077
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH

fail() {
  echo "Error: $1"
  exit 1
}

bundled=$1
requirement=$2
shift 2

work=$(/usr/bin/mktemp -d /private/var/root/burnstick-helper.XXXXXXXX) ||
  fail "could not create a root-owned directory for the helper"
trap '/bin/rm -rf -- "$work"' EXIT
helper=$work/burnstick

/bin/cp -X "$bundled" "$helper" || fail "could not copy the bundled helper"
/bin/chmod 0500 "$helper"
/usr/bin/codesign --verify --strict -R "=$requirement" "$helper" 2>/dev/null ||
  fail "the bundled helper is not signed by Dynacom Solutions Ltd. Reinstall Burnstick from the official release."

status=0
/usr/bin/env -i PATH="$PATH" HOME=/var/root "$helper" "$@" || status=$?
exit "$status"
