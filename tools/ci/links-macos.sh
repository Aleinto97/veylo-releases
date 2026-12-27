#!/usr/bin/env bash
# veylo:// links on macOS, against the INSTALLED app: the system starts Veylo for one and hands it
# over, and hands the next one to the copy that runs. (An Apple event brings them, not an argument,
# so no unit test sees it.)
#
#   tools/ci/links-macos.sh </Applications/Veylo.app>
set -euo pipefail
app=$1
exe="$app/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"
data=$(mktemp -d) log=$(mktemp)
handed='the system handed a link over'
trap 'pkill -x "$(basename "$exe")" 2>/dev/null || true; rm -rf "$data"' EXIT
fail() { echo "::error::$*"; tail -40 "$log"; exit 1; }
wait_for() {
    for _ in $(seq 40); do
        [ "$(grep -cF "$handed" "$log" || true)" -ge "$1" ] && return 0
        sleep 1
    done
    fail "link $1 never reached Veylo"
}
link='veylo://install?url=https%3A%2F%2Fexample.invalid%2Fmanifest.json'
open -g -a "$app" --env VEYLO_DX_DATA="$data" --env VEYLO_PROFILE=1 --env VEYLO_NO_DIALOG=1 \
    --stdout "$log" --stderr "$log" "$link"
wait_for 1
open -g -a "$app" "$link"
wait_for 2
running=$(pgrep -x "$(basename "$exe")" | wc -l | tr -d ' ')
[ "$running" = 1 ] || fail "$running copies of Veylo run after two links"
[ ! -e "$data/last-panic.txt" ] || { cat "$data/last-panic.txt"; fail "Veylo panicked"; }
echo "Links: the one that started Veylo and the one while it ran both arrived"
