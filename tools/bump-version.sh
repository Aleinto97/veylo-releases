#!/usr/bin/env bash
# Set Veylo's release version: [package] version in apps/veylo/Cargo.toml and the matching entry in
# apps/veylo/Cargo.lock, in one step. A push to main that raises it publishes a release
# (.github/workflows/release.yml). Nothing else holds the version: the app reads CARGO_PKG_VERSION,
# and the Android versionCode (major*10000 + minor*100 + patch) and the macOS Info.plist are derived
# from it at package time (tools/native/).
# Usage: tools/bump-version.sh 0.15.0          (a version with a suffix, 0.15.0-rc1, is a pre-release)
set -euo pipefail

ver=${1:-}
if [[ ! "$ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "Usage: $0 <semver> (e.g. 0.15.0)" >&2
  exit 1
fi
IFS=. read -r major minor patch <<< "${ver%%-*}"
if [ "$((10#$minor))" -gt 99 ] || [ "$((10#$patch))" -gt 99 ]; then
  echo "Minor and patch must stay below 100: the Android versionCode is major*10000 + minor*100 + patch." >&2
  exit 1
fi

root=$(cd "$(dirname "$0")/.." && pwd)
cargo_toml="$root/apps/veylo/Cargo.toml"
cargo_lock="$root/apps/veylo/Cargo.lock"

# Direct rewrites (no temporary files): only the [package] version line, and only the lock entry of
# the veylo package itself, so no dependency is touched and no network is needed.
python3 - "$ver" "$cargo_toml" "$cargo_lock" <<'PYEOF'
import re, sys
ver, cargo_toml, cargo_lock = sys.argv[1:4]

with open(cargo_toml, encoding="utf-8") as f:
    src = f.read()
m = re.search(r'^\[package\]\s*$(.*?)(?=^\[|\Z)', src, flags=re.M | re.S)
assert m, f"No [package] table in {cargo_toml}"
body, n = re.subn(r'^(version\s*=\s*")([^"]+)(")', rf'\g<1>{ver}\g<3>', m.group(1), count=1, flags=re.M)
assert n == 1, f"No version in the [package] table of {cargo_toml}"
with open(cargo_toml, "w", encoding="utf-8") as f:
    f.write(src[:m.start(1)] + body + src[m.end(1):])

with open(cargo_lock, encoding="utf-8") as f:
    lock = f.read()
lock, n = re.subn(r'(\[\[package\]\]\nname = "veylo"\nversion = ")([^"]+)(")', rf'\g<1>{ver}\g<3>', lock, count=1)
assert n == 1, f"No veylo package in {cargo_lock}"
with open(cargo_lock, "w", encoding="utf-8") as f:
    f.write(lock)
PYEOF

# Prove it: the same parse tools/release.sh and release.yml use.
(. "$root/tools/native/common.sh"; [ "$version" = "$ver" ] && echo "Bumped Veylo to $ver (apps/veylo/Cargo.toml, Cargo.lock; Android versionCode $version_code).")
