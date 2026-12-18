#!/usr/bin/env bash
# `veylo --version` must print the version from apps/veylo/Cargo.toml and exit 0 at once, with no
# window (release scripts and the updater check rely on it).
#   tools/ci/version-check.sh <installed veylo executable>
set -euo pipefail
exe=$1
root=$(cd "$(dirname "$0")/../.." && pwd)
want=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/apps/veylo/Cargo.toml" | head -1)
out=$(mktemp)
"$exe" --version >"$out" 2>&1 &
pid=$!
for _ in $(seq 1 100); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$pid" 2>/dev/null; then
    kill "$pid"; echo "::error::'$exe --version' was still running after 10 s (it opened the app?)"; exit 1
fi
wait "$pid" && code=0 || code=$?
got=$(cat "$out")
echo "--version: $got (exit $code)"
[ "$code" = 0 ] || { echo "::error::--version exited $code"; exit 1; }
grep -qF "$want" <<<"$got" || { echo "::error::--version printed '$got', expected $want"; exit 1; }
