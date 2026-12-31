#!/usr/bin/env bash
# A scripted walk through the real UI on Linux (Xvfb + xdotool), on a small seeded store:
# every tab, a title page and back, Search, Settings, the player on the bundled clip, and a large
# download that is cancelled in the Library.
# Fails on a panic or exit, on a screen that is black or flat, on a screen that did not change when
# it should have, and on an idle screen that keeps repainting (VEYLO_PROFILE prints one line per
# 60 UI updates; an idle screen must print almost none).
#
#   tools/ci/ui-walk.sh <veylo executable> <output folder> <seed store folder> <clip.mp4>
#
# The seed store is apps/veylo/tests/fixtures/review-store (public default catalogues + one saved
# film; made and checked by apps/veylo/tests/review_store.rs). Coordinates are for a 1280x800 window at zoom 1: the tab bar at y=42, Home at x=141 (Home's
# place whichever tab is open), and from Home: Picks 249, Library 300, Settings 353, Search 1207;
# the first Library poster at (126,366); Back at (72,42); the search field at (580,124). The app agent is told about them
# (interfaces); if the layout moves, update them here.
# Env: WALK_DISPLAY (default 87: `xvfb-run` takes 99, and one that is on its way out would be taken for ours), WALK_SETTLE (seconds after each action, default 3).
set -euo pipefail
exe=$(readlink -f "$1") out=$2 seed=$3 clip=$(readlink -f "$4")
here=$(cd "$(dirname "$0")" && pwd)
display=${WALK_DISPLAY:-87} settle=${WALK_SETTLE:-3}
mkdir -p "$out"
out=$(cd "$out" && pwd)
data=$(mktemp -d)
cp -a "$seed/." "$data/"
export VEYLO_DX_DATA="$data" VEYLO_PROFILE=1 RUST_BACKTRACE=1
unset WAYLAND_DISPLAY
export DISPLAY=":$display"
log="$out/app.log"
xvfb= pid= server=
cleanup() {
    [ -n "$pid" ] && kill "$pid" 2>/dev/null
    [ -n "$server" ] && kill "$server" 2>/dev/null
    [ -n "$xvfb" ] && kill "$xvfb" 2>/dev/null
    rm -rf "$data"
}
trap cleanup EXIT
fail() {
    echo "::error::UI walk: $*"
    echo "--- app output"; tail -60 "$log" 2>/dev/null || true
    [ -f "$data/last-panic.txt" ] && { echo "--- last-panic.txt"; cat "$data/last-panic.txt"; }
    exit 1
}
if ! xdpyinfo >/dev/null 2>&1; then
    Xvfb "$DISPLAY" -screen 0 1280x800x24 -nolisten tcp >/dev/null 2>&1 &
    xvfb=$!
    for _ in $(seq 1 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.2; done
fi

win=
launch() {
    : >"$log"
    "$exe" "$@" >>"$log" 2>&1 &
    pid=$!
    win=
    for _ in $(seq 1 60); do
        win=$(xdotool search --name '^Veylo$' 2>/dev/null | tail -1 || true)
        [ -n "$win" ] && break
        alive || fail "Veylo exited before its window opened"
        sleep 0.5
    done
    [ -n "$win" ] || fail "no Veylo window after 30 s"
    xdotool windowsize "$win" 1280 800
    xdotool windowmove "$win" 0 0
    # Keys go through XTEST to the focused window (synthetic XSendEvent keys are ignored).
    xdotool windowfocus "$win" 2>/dev/null || true
}
alive() { kill -0 "$pid" 2>/dev/null; }
check_alive() {
    alive || fail "Veylo exited during: $1"
    [ -f "$data/last-panic.txt" ] && fail "Veylo panicked during: $1"
    grep -qF panicked "$log" && fail "Veylo logged a panic during: $1"
    return 0
}
tap() { xdotool mousemove --window "$win" "$1" "$2" click 1; }
park() { xdotool mousemove --window "$win" 1275 795; }
key() { xdotool windowfocus "$win" 2>/dev/null || true; xdotool key "$@"; }
typ() { xdotool windowfocus "$win" 2>/dev/null || true; xdotool type --delay 60 "$1"; }

prev=
# shot <name> [must-change]: screenshot of the window, a picture required; with must-change the
# screen must differ from the previous shot by at least 2 % of its pixels.
shot() {
    local name=$1 must_change=${2:-} full="$out/$1.png" small="$data/$1.small.png" stats changed
    sleep "$settle"
    check_alive "$name"
    import -window "$win" "$full"
    convert "$full" -resize 50% PNG24:"$small" 2>/dev/null || magick "$full" -resize 50% PNG24:"$small"
    if [ -n "$must_change" ] && [ -n "$prev" ]; then
        stats=$(python3 "$here/image-stats.py" "$small" --compare "$prev" --require-picture) \
            || fail "$name: the screen shows no picture"
        changed=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["changed"])' "$stats")
        echo "  $name: $stats"
        python3 -c 'import sys; sys.exit(0 if float(sys.argv[1]) >= 0.02 else 1)' "$changed" \
            || fail "$name: the screen did not change (changed=$changed)"
    else
        stats=$(python3 "$here/image-stats.py" "$small" --require-picture) || fail "$name: the screen shows no picture"
        echo "  $name: $stats"
    fi
    prev=$small
}
# idle <name> <seconds>: with the pointer parked and nothing playing, the UI must not keep
# repainting. One profile line = 60 UI updates; allow one (a hover fading out).
idle() {
    local name=$1 secs=$2 before after
    park
    sleep 2
    before=$(grep -c 'profile 60 UI updates' "$log" || true)
    sleep "$secs"
    after=$(grep -c 'profile 60 UI updates' "$log" || true)
    check_alive "idle $name"
    echo "  idle $name: $(( (after - before) * 60 )) UI updates in ${secs}s"
    [ $((after - before)) -le 1 ] || fail "idle $name: the screen kept repainting ($(( (after - before) * 60 )) updates in ${secs}s)"
}
home() { tap 141 42; sleep 1; }

echo "UI walk on $(basename "$exe") (store: seeded, display $DISPLAY)"
launch
# The first screen fetches catalogues and art from the network: give it time.
sleep 15
shot 01-home
idle home 8
home; tap 249 42; shot 02-picks change
home; tap 300 42; shot 03-library change
idle library 6
tap 126 366; shot 04-title change
idle title 6
tap 72 42; shot 05-back-to-library change
home; tap 353 42; shot 06-settings change
idle settings 6
home; tap 1207 42; shot 07-search change
tap 580 124; typ "arrival"
shot 08-search-typed change
key Escape
home; shot 09-home-again change
kill "$pid"; wait "$pid" 2>/dev/null || true; pid=

echo "Player on $(basename "$clip")"
launch "$clip"
sleep 4
shot 10-player
python3 "$here/image-stats.py" "$prev" --require-video >/dev/null || fail "the player shows no video frame"
grep -E 'Veylo profile (GL|METAL)' "$log" | head -1 || true
key Escape
shot 11-player-closed change
check_alive "closing the player"
kill "$pid"; wait "$pid" 2>/dev/null || true; pid=

# What asks "are you sure" has to be able to hear the answer: a large film that is still coming is
# cancelled in the Library, and nothing of it stays.
echo "A download cancelled in the Library"
python3 "$here/endless-film.py" "$data/downloads-queue.json" >"$out/film-server.log" 2>&1 &
server=$!
for _ in $(seq 1 50); do [ -s "$data/downloads-queue.json" ] && break; sleep 0.2; done
launch
here_now() { find "$data/downloads" -name '*.part' -size "${1:-+0}" 2>/dev/null | grep -q .; }
for _ in $(seq 1 60); do here_now +55M && break; sleep 0.5; done
here_now +55M || fail "the queued download did not start: $(cat "$out/film-server.log")"
home; tap 300 42; shot 12-downloading
# Cancel, and then the red one in its place.
tap 1168 283; shot 13-cancel-asked
tap 1118 283; shot 14-cancelled change
! here_now || fail "the download is still there after Cancel was pressed twice"
kill "$server" 2>/dev/null || true; server=
echo "UI walk passed: $(ls "$out"/*.png | wc -l) screenshots in $out"
