#!/usr/bin/env bash
# Set Veylo's release version: [package] version in apps/veylo/Cargo.toml and the matching entry in
# Cargo.lock (the workspace's), and the app's line in licenses/THIRD_PARTY_RUST.html (CI compares
# that page with Cargo.lock), in one step. A push to main that raises it publishes a release
# (.github/workflows/release.yml). Nothing else holds the version: the app reads CARGO_PKG_VERSION,
# and the Android versionCode (major*10000 + minor*100 + patch) and the macOS Info.plist are derived
# from it at package time (tools/native/).
# Usage: tools/bump-version.sh 0.15.0          (a version with a suffix, 0.15.0-rc1, is a pre-release)
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
bash "$root/tools/do.sh" bump "${1:?which version?}"
# Prove it: the same parse tools/release.sh and release.yml use.
(. "$root/tools/native/common.sh"; [ "$version" = "$1" ] && echo "Android versionCode $version_code")
