#!/usr/bin/env bash
# Regenerate the licence notices of every Rust crate in the Flutter app's native backend:
#   tools/licenses/rust-notices.sh      (needs cargo-about: cargo install cargo-about --locked --features cli)
# Writes apps/veylo-flutter/assets/licenses/THIRD_PARTY_RUST.html, which every release carries
# (tools/release.sh) and the in-app licence page shows. Run it after changing the bridge's Cargo.lock.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
out="$root/apps/veylo-flutter/assets/licenses/THIRD_PARTY_RUST.html"
cd "$root/apps/veylo-flutter/rust"
cargo about generate --locked --fail -c "$root/tools/licenses/about.toml" "$root/tools/licenses/about.hbs" > "$out.tmp"
mv "$out.tmp" "$out"
echo "Wrote $out"
