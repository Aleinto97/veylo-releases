#!/usr/bin/env bash
# Bump Veylo's release version across pubspec.yaml, apps/veylo-flutter/rust/Cargo.toml,
# and apps/veylo-flutter/rust/Cargo.lock in one atomic step so CI and release.yml stay in sync.
# Usage: tools/bump-version.sh 0.14.10
set -euo pipefail

ver=${1:-}
if [[ ! "$ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "Usage: $0 <semver> (e.g. 0.14.10)" >&2
  exit 1
fi

root=$(cd "$(dirname "$0")/.." && pwd)
pubspec="$root/apps/veylo-flutter/pubspec.yaml"
cargo_toml="$root/apps/veylo-flutter/rust/Cargo.toml"

python3 - "$ver" "$pubspec" "$cargo_toml" <<'PYEOF'
import re, sys
ver, pubspec, cargo_toml = sys.argv[1:4]

with open(pubspec, "r", encoding="utf-8") as f:
    src = f.read()
out, n = re.subn(r"^(version:\s*)([^\s+]+)(\+\d+)?", rf"\g<1>{ver}\g<3>", src, count=1, flags=re.M)
assert n == 1, f"Could not update version in {pubspec}"
with open(pubspec, "w", encoding="utf-8") as f:
    f.write(out)

with open(cargo_toml, "r", encoding="utf-8") as f:
    src = f.read()
out, n = re.subn(r'^(version\s*=\s*")([^"]+)(")', rf'\g<1>{ver}\g<3>', src, count=1, flags=re.M)
assert n == 1, f"Could not update version in {cargo_toml}"
with open(cargo_toml, "w", encoding="utf-8") as f:
    f.write(out)
PYEOF

(cd "$root/apps/veylo-flutter/rust" && cargo update -p veylo_bridge --offline)
echo "Bumped Veylo to $ver (pubspec.yaml, rust/Cargo.toml, rust/Cargo.lock)."
