#!/usr/bin/env bash
# The updater, end to end, on the INSTALLED Linux or macOS copy: a local fake "latest release" one
# patch version up (the same package with a new .veylo-bundle / Info.plist version) is served by
# tools/ci/fake-release.py; `veylo --update-now` must find it, download it, check its SHA-256 and
# apply it in place, the way the Update button does.
#
#   tools/ci/update-e2e.sh <installed executable> <release asset the package came from>
#
# Needs the app's test hook (VEYLO_UPDATE_FEED, loopback only, and --update-now). Until the app has
# it, the check says so and passes.
set -euo pipefail
exe=$(readlink -f "$1") asset=$(readlink -f "$2")
here=$(cd "$(dirname "$0")" && pwd)
if ! grep -qa VEYLO_UPDATE_FEED "$exe"; then
    echo "::notice::The app has no VEYLO_UPDATE_FEED hook yet: updater end-to-end test skipped."
    exit 0
fi
work=$(mktemp -d)
server=
cleanup() { [ -n "$server" ] && kill "$server" 2>/dev/null; rm -rf "$work"; }
trap cleanup EXIT
name=$(basename "$asset")
case "$(uname -s)" in
    Darwin)
        app=$(cd "$(dirname "$exe")/../.." && pwd)          # .../Veylo.app
        plist="$app/Contents/Info.plist"
        current=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")
        installed_version() { /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist"; } ;;
    *)
        dir=$(dirname "$exe")
        current=$(tr -d '[:space:]' <"$dir/.veylo-bundle")
        installed_version() { tr -d '[:space:]' <"$dir/.veylo-bundle"; } ;;
esac
IFS=. read -r major minor patch <<<"${current%%-*}"
next="$major.$minor.$((patch + 1))"
echo "Installed $current; serving a fake v$next"

# The same package, one patch version up.
mkdir -p "$work/pkg" "$work/serve"
case "$name" in
    *.tar.gz)
        tar -xzf "$asset" -C "$work/pkg"
        echo "$next" >"$work/pkg/veylo/.veylo-bundle"
        tar -czf "$work/serve/$name" -C "$work/pkg" veylo ;;
    *.zip)
        (cd "$work/pkg" && ditto -x -k "$asset" .)
        /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $next" "$work/pkg/Veylo.app/Contents/Info.plist"
        codesign --force --deep --sign - "$work/pkg/Veylo.app"
        (cd "$work/pkg" && ditto -c -k --keepParent Veylo.app "$work/serve/$name") ;;
    *) echo "::error::unknown asset type $name"; exit 1 ;;
esac

python3 "$here/fake-release.py" --tag "v$next" "$work/serve/$name" >"$work/server.out" 2>"$work/server.log" &
server=$!
for _ in $(seq 1 50); do grep -q '^port=' "$work/server.out" 2>/dev/null && break; sleep 0.1; done
port=$(sed -n 's/^port=//p' "$work/server.out")
[ -n "$port" ] || { echo "::error::fake release server did not start"; cat "$work/server.log"; exit 1; }

mkdir -p "$work/data"
set +e
VEYLO_UPDATE_FEED="http://127.0.0.1:$port" VEYLO_DX_DATA="$work/data" "$exe" --update-now >"$work/update.log" 2>&1 &
upid=$!
for _ in $(seq 1 120); do kill -0 "$upid" 2>/dev/null || break; sleep 1; done
kill -0 "$upid" 2>/dev/null && { kill "$upid"; echo "::error::--update-now still running after 120 s"; cat "$work/update.log"; exit 1; }
wait "$upid"; code=$?
set -e
cat "$work/update.log"
echo "--- fake release server"; cat "$work/server.log"
[ "$code" = 0 ] || { echo "::error::--update-now exited $code"; exit 1; }
grep -q "update: applying $next" "$work/update.log" || { echo "::error::--update-now did not apply v$next"; exit 1; }
# The apply script runs after the app exits, then relaunches it.
for _ in $(seq 1 60); do [ "$(installed_version)" = "$next" ] && break; sleep 1; done
[ "$(installed_version)" = "$next" ] || { echo "::error::the installed copy is still $(installed_version), not $next"; exit 1; }
"$here/version-check.sh" "$exe" >/dev/null 2>&1 || "$exe" --version >/dev/null || { echo "::error::the updated copy does not run"; exit 1; }
# Close the copy the apply script relaunched (ours only: matched by its full path).
pkill -f "^$exe" 2>/dev/null || true
echo "Updater end-to-end: $current -> $next applied in place."
