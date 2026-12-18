#!/usr/bin/env bash
# Regenerate the licence notices of every Rust crate in the Veylo app (apps/veylo):
#   tools/licenses/rust-notices.sh      (needs cargo-about: cargo install cargo-about --locked --features cli)
# Writes licenses/THIRD_PARTY_RUST.html, which every release carries (tools/release.sh, listed in
# licenses/INDEX.txt). Run it after changing apps/veylo/Cargo.lock.
# VEYLO_CARGO_ABOUT overrides the command (e.g. "flock /path/build.lock cargo about").
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
out="$root/licenses/THIRD_PARTY_RUST.html"
read -r -a about <<< "${VEYLO_CARGO_ABOUT:-cargo about}"
cd "$root/apps/veylo"
"${about[@]}" generate --locked --fail -c "$root/tools/licenses/about.toml" "$root/tools/licenses/about.hbs" > "$out.tmp"
mv "$out.tmp" "$out"
echo "Wrote $out"
