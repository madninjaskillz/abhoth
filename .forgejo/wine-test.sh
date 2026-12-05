#!/usr/bin/env bash
# Cargo's runner for the x86_64-pc-windows-msvc test binaries on Forgejo (ci.yml rust-windows):
# runs one test binary under Wine with a hard time limit, then kills everything left in the
# Wine prefix. A Windows child that outlives its test (Wine does not always deliver the kill)
# would otherwise hold the output pipe open and hang the job until its timeout.
limit="${WINE_TEST_TIMEOUT:-600}"
timeout -k 30 "$limit" wine "$@"
rc=$?
[ "$rc" = 124 ] && echo "::error::wine-test: $(basename "$1") did not finish within ${limit}s; killed" >&2
wineserver -k 2>/dev/null
wineserver -w 2>/dev/null
exit "$rc"
