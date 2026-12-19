#!/usr/bin/env bash
# Colour check of the INSTALLED native app's own renderer (Linux, macOS): play the colour-bar clip
# with VEYLO_PICTURE_TEST, which has the renderer read back the frame it drew, find the six bars
# and compare each with its ideal colour. Catches a black or tinted picture, a BT.601/BT.709 or
# range mix-up, and a renderer that cannot start. No desktop screenshot tool is involved.
#
#   tools/ci/picture-test.sh <veylo executable> <out.png> [renderer] [fallback]
#
# renderer: wgpu, gl or auto (default auto = what users get on this platform).
# fallback: 0 or 1 = what the result line must say about the CPU fallback (default: not checked).
#           0 proves the picture went through the GPU renderer.
# Linux: run under xvfb-run (DISPLAY set). The result line is kept in <out.png>.txt, the app's
# output in <out>.log.
#
# VEYLO_PICTURE_CLIP=<file>: another colour-bar clip (tools/ci/clips) instead of the app's own.
# VEYLO_EXPECT_ZERO_COPY=1: pictures must have reached the screen in the decoder's own buffers
#   (the line's zero_copy counter moved); 0: none may have (the copy path was asked for).
# VEYLO_EXPECT_LOG=<text>: the app's output must contain it (the output path, a decline reason).
# The app's own switches pass through: VEYLO_VIDEO_OUTPUT, VEYLO_HDR, VEYLO_PICTURE_TEST_SCREEN,
# VEYLO_PICTURE_TEST_TOLERANCE.
set -euo pipefail
exe=$1 shot=$2 renderer=${3:-auto} fallback=${4:-}
here=$(cd "$(dirname "$0")" && pwd)
clip=${VEYLO_PICTURE_CLIP:-"$here/../../apps/veylo/assets/colour-bars.mp4"}
data=$(mktemp -d)
trap 'rm -rf "$data"' EXIT
mkdir -p "$(dirname "$shot")"
log="${shot%.png}.log"
rm -f "$shot" "$shot.txt"
if [ "$(uname -s)" != Darwin ] && [ -n "${DISPLAY:-}" ]; then unset WAYLAND_DISPLAY; fi
code=0
# The app ends the test itself (VEYLO_PICTURE_TEST_TIMEOUT, 60 s); the watchdog is for a hang.
# No `timeout` command here: macOS has none.
VEYLO_DX_DATA="$data" VEYLO_PROFILE=1 RUST_BACKTRACE=1 VEYLO_NO_DIALOG=1 VEYLO_RENDERER="$renderer" \
    VEYLO_PICTURE_TEST="$shot" "$exe" "$clip" >"$log" 2>&1 &
pid=$!
( sleep 120; kill -9 "$pid" 2>/dev/null ) >/dev/null 2>&1 &
watchdog=$!
wait "$pid" || code=$?
pkill -P "$watchdog" 2>/dev/null || true
kill "$watchdog" 2>/dev/null || true
grep -m1 '^veylo: drawing with' "$log" || true
grep -E 'CPU fallback|could not start|reopening on|^veylo: video output' "$log" || true
line=$(cat "$shot.txt" 2>/dev/null || true)
echo "${line:-"(no result line)"}"
fail() { echo "::error::Picture test ($renderer): $*"; echo "--- app output ($log)"; tail -60 "$log" || true; exit 1; }
[ "$code" = 0 ] || fail "exit code $code"
case "$line" in "Veylo picture pass "*) ;; *) fail "no pass line" ;; esac
[ -f "$data/last-panic.txt" ] && fail "the app panicked"
if [ "$renderer" != auto ]; then
    case "$line" in *" renderer=$renderer "*) ;; *) fail "another renderer drew the picture" ;; esac
fi
if [ -n "$fallback" ]; then
    case "$line" in *" fallback=$fallback "*) ;; *) fail "expected fallback=$fallback" ;; esac
fi
case "${VEYLO_EXPECT_ZERO_COPY:-}" in
    1) case "$line" in *" zero_copy=0 "*) fail "no picture went out zero-copy" ;; *" zero_copy="*) ;; *) fail "no zero_copy counter" ;; esac ;;
    0) case "$line" in *" zero_copy=0 "*) ;; *) fail "expected copied pictures (zero_copy=0)" ;; esac ;;
esac
if [ -n "${VEYLO_EXPECT_LOG:-}" ] && ! grep -qF -- "$VEYLO_EXPECT_LOG" "$log"; then
    fail "the app never logged \"$VEYLO_EXPECT_LOG\""
fi
