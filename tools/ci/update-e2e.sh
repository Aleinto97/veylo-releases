#!/usr/bin/env bash
# The updater, end to end, on the INSTALLED Linux or macOS copy: local fake "latest releases" served
# by a made-up release (tools/do.sh fake-release), which `veylo --update-now` finds, downloads, checks (signature and
# SHA-256) and puts in place the way the Update button does. Two of them:
#
#   1. the same package one patch version up: it must be in place, running, and the old copy gone;
#   2. one more version up whose program starts and ends at once: the copy before it must be back,
#      and know why.
#
#   tools/ci/update-e2e.sh <installed executable> <release asset the package came from>
#
# Needs a display (Linux: under xvfb-run): an update counts once the new copy has shown its window.
set -euo pipefail
unset WAYLAND_DISPLAY   # (xvfb-run's display is the one meant, also on somebody's desktop)
exe=$(readlink -f "$1") asset=$(readlink -f "$2")
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
data="$work/data" name=$(basename "$asset")
mkdir -p "$data"
server=
fail() { echo "::error::$*"; exit 1; }
cleanup() {
    [ -n "$server" ] && kill "$server" 2>/dev/null
    # The copy the apply script started (ours only: matched by its full path).
    pkill -f "^$exe" 2>/dev/null
    rm -rf "$work"
}
trap cleanup EXIT
case "$(uname -s)" in
    Darwin)
        dest=$(cd "$(dirname "$exe")/../.." && pwd)          # .../Veylo.app
        plist="$dest/Contents/Info.plist"
        version_in() { /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist" 2>/dev/null || true; } ;;
    *)
        dest=$(dirname "$exe")
        version_in() { tr -d '[:space:]' <"$dest/.veylo-bundle" 2>/dev/null || true; } ;;
esac
first=$(version_in)
IFS=. read -r major minor patch <<<"${first%%-*}"

# The package as version $1; with $2 = broken, one whose program prints that version and does no more.
make_package() {
    local pkg="$work/pkg-$1" serve="$work/serve-$1" program
    rm -rf "$pkg" "$serve"
    mkdir -p "$pkg" "$serve"
    case "$name" in
        *.tar.gz)
            tar -xzf "$asset" -C "$pkg"
            echo "$1" >"$pkg/veylo/.veylo-bundle"
            program="$pkg/veylo/veylo" ;;
        *.zip)
            ditto -x -k "$asset" "$pkg"
            /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $1" "$pkg/Veylo.app/Contents/Info.plist"
            program="$pkg/Veylo.app/Contents/MacOS/$(basename "$exe")" ;;
        *) fail "unknown asset type $name" ;;
    esac
    if [ "$2" = broken ]; then
        printf '#!/bin/sh\n[ "$1" = --version ] && echo "veylo %s" && exit 0\nexit 1\n' "$1" >"$program"
        chmod +x "$program"
    fi
    case "$name" in
        *.tar.gz) tar -czf "$serve/$name" -C "$pkg" veylo ;;
        *.zip)
            codesign --force --deep --sign - "$pkg/Veylo.app"
            ditto -c -k --keepParent "$pkg/Veylo.app" "$serve/$name" ;;
    esac
    rm -rf "$pkg"
}

# Serves version $1 and has the installed copy update itself to it.
update_to() {
    : >"$work/server.out"
    bash "$here/../do.sh" fake-release --tag "v$1" "$work/serve-$1/$name" >"$work/server.out" 2>"$work/server.log" &
    server=$!
    for _ in $(seq 1 100); do grep -q '^port=' "$work/server.out" 2>/dev/null && break; sleep 0.1; done
    local port key code=0 upid
    port=$(sed -n 's/^port=//p' "$work/server.out") key=$(sed -n 's/^key=//p' "$work/server.out")
    [ -n "$port" ] && [ -n "$key" ] || { cat "$work/server.log"; fail "the fake release server did not start"; }
    VEYLO_UPDATE_FEED="http://127.0.0.1:$port" VEYLO_UPDATE_KEY="$key" VEYLO_DX_DATA="$data" VEYLO_NO_DIALOG=1 \
        "$exe" --update-now >"$work/update.log" 2>&1 &
    upid=$!
    for _ in $(seq 1 120); do kill -0 "$upid" 2>/dev/null || break; sleep 1; done
    if kill -0 "$upid" 2>/dev/null; then
        kill "$upid"; cat "$work/update.log"; fail "--update-now was still running after 120 s"
    fi
    wait "$upid" || code=$?
    cat "$work/update.log"
    echo "--- fake release server"; cat "$work/server.log"
    kill "$server" 2>/dev/null; server=
    [ "$code" = 0 ] || fail "--update-now exited $code"
    grep -q "update: applying $1" "$work/update.log" || fail "--update-now did not apply v$1"
}
# Until the script that takes over after Veylo is through: it takes its folder with it.
applied() {
    for _ in $(seq 1 180); do
        [ -z "$(ls -d "$data"/updates/veylo-* 2>/dev/null)" ] && return
        sleep 1
    done
    ls -la "$data/updates"; fail "the apply script did not end"
}
# (On macOS a program is started without waiting for it.)
running() {
    for _ in $(seq 1 40); do
        pgrep -f "^$exe" >/dev/null && return
        sleep 0.5
    done
    return 1
}

second="$major.$minor.$((patch + 1))" third="$major.$minor.$((patch + 2))"
echo "== $first -> $second, a good one"
make_package "$second" good
update_to "$second"
applied
[ "$(version_in)" = "$second" ] || fail "the installed copy is $(version_in), not $second"
[ ! -e "$dest.old" ] || fail "the old copy is still there"
[ ! -e "$data/updates/not-here" ] || fail "the new copy did not start here"
running || fail "the updated copy is not running"
"$exe" --version >/dev/null || fail "the updated copy does not run"
pkill -f "^$exe"; sleep 2

echo "== $second -> $third, which ends as soon as it starts"
make_package "$third" broken
update_to "$third"
applied
[ "$(version_in)" = "$second" ] || fail "after a copy that does not start, $(version_in) is there and not $second"
running || fail "the copy that came back is not running"
# (The one that came back reads the note, and says it in the window.)
[ ! -e "$dest.old" ] || fail "a second copy was left beside it"
echo "Updater end to end: $first -> $second in place, $third taken back."
