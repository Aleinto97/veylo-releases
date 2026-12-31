#!/usr/bin/env bash
# Launch check for the INSTALLED native app (Linux under Xvfb or headless Weston, macOS): start it
# on a fresh temporary store, require it alive after <seconds> with no panic and none of the start
# errors, then keep a screenshot that must show a picture (not black, not one flat colour).
#
#   tools/ci/launch-check.sh <veylo executable> <screenshot.png> [seconds] [-- app args...]
#
# Linux X11: run under `xvfb-run -a -s "-screen 0 1280x800x24"` (DISPLAY set).
# Linux Wayland: WAYLAND_DISPLAY set (tools/ci/weston-headless.sh); screenshot by weston-screenshooter.
# macOS: screencapture. The app's stderr is kept next to the screenshot (<shot>.log).
# VEYLO_EXPECT_LOG=<text> also requires that line in the app's output.
# VEYLO_REQUIRE_VIDEO=1 (with a colour-bar clip as the app argument): the screenshot must show the
# bars' saturated colours, i.e. the video really reached the screen (the picture test).
set -euo pipefail
exe=$1 shot=$2 seconds=${3:-30}
shift $(( $# >= 3 ? 3 : $# ))
[ "${1:-}" = -- ] && shift
here=$(cd "$(dirname "$0")" && pwd)
data=$(mktemp -d)
mkdir -p "$(dirname "$shot")"
log="${shot%.png}.log"
pid=
cleanup() { [ -n "$pid" ] && kill "$pid" 2>/dev/null; rm -rf "$data"; }
trap cleanup EXIT
fail() { echo "::error::$*"; echo "--- app output ($log)"; tail -80 "$log" || true
         [ -f "$data/last-panic.txt" ] && { echo "--- last-panic.txt"; cat "$data/last-panic.txt"; }; exit 1; }

export VEYLO_DX_DATA="$data" VEYLO_PROFILE=1 RUST_BACKTRACE=1 VEYLO_NO_DIALOG=1
# X11 mode (DISPLAY set): keep the app off any Wayland session too, or it opens there instead
# and the X screenshot shows nothing (only matters outside CI).
if [ "$(uname -s)" != Darwin ] && [ -n "${DISPLAY:-}" ]; then unset WAYLAND_DISPLAY; fi
"$exe" "$@" >"$log" 2>&1 &
pid=$!
for ((t = 1; t <= seconds; t++)); do
    sleep 1
    kill -0 "$pid" 2>/dev/null || { wait "$pid" && code=0 || code=$?; pid=; fail "Veylo exited (code $code) after ${t}s"; }
    [ -f "$data/last-panic.txt" ] && fail "Veylo panicked after ${t}s"
done
for bad in 'panicked' 'Could not create the native GPU window' 'Could not open the Veylo store'; do
    grep -qF "$bad" "$log" && fail "Veylo logged \"$bad\""
done
if [ -n "${VEYLO_EXPECT_LOG:-}" ] && ! grep -qF "$VEYLO_EXPECT_LOG" "$log"; then
    fail "Veylo never logged \"$VEYLO_EXPECT_LOG\""
fi
grep -m1 '^veylo: drawing with' "$log" || echo "(the app did not say which renderer it draws with)"
grep -m1 -E 'Veylo profile (GL|METAL)' "$log" || echo "(no renderer line: VEYLO_PROFILE printed nothing)"
grep -E 'CPU fallback \(|could not start|reopening on' "$log" || true

case "$(uname -s)" in
    Darwin) screencapture -x "$shot" ;;
    *)
        if [ -n "${WAYLAND_DISPLAY:-}" ] && [ -z "${DISPLAY:-}" ]; then
            # weston-screenshooter writes wayland-screenshot-<time>.png into the working folder.
            (cd "$data" && timeout 20 weston-screenshooter) || fail "weston-screenshooter failed (is weston started with --debug?)"
            mv "$(ls -t "$data"/wayland-screenshot-*.png | head -1)" "$shot"
        else
            import -window root "$shot"
        fi ;;
esac
echo "Veylo ran for ${seconds}s; screenshot: $shot"
# Judge a smaller copy: the stats script is plain Python and a Retina capture is large.
small="$data/small.png"
if command -v sips >/dev/null; then sips -Z 960 "$shot" --out "$small" >/dev/null
elif command -v magick >/dev/null; then magick "$shot" -resize 960x960 PNG24:"$small"
elif command -v convert >/dev/null; then convert "$shot" -resize 960x960 PNG24:"$small"
else cp "$shot" "$small"; fi
# Without network Home is a dark page with text and no artwork: that is still the app drawing.
if ! python3 "$here/image-stats.py" "$small" --require-picture; then
    python3 "$here/image-stats.py" "$small" --require-ui >/dev/null || fail "The screenshot shows no picture"
    echo "::notice::The screenshot shows the interface without artwork (no network at that moment?)"
fi
if [ "${VEYLO_REQUIRE_VIDEO:-0}" = 1 ]; then
    # The window need not fill the screen: 5 % of it strongly coloured (the player without video
    # is near 0 %; a 1280x800 window of bars on a 4K screen measured 11 %).
    python3 "$here/image-stats.py" "$small" --require-video --min-saturated 0.05 || fail "The screenshot shows no video picture (colour bars)"
fi
