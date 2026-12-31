#!/usr/bin/env bash
# What builds, checks and feeds Veylo and is not in it (crates/tools): tools/do.sh <what> …
# Without a word it says what there is. VEYLO_TOOLS names one that is built already; VEYLO_CARGO and CARGO_TARGET_DIR
# as in tools/native/common.sh.
set -euo pipefail
[ -z "${VEYLO_TOOLS:-}" ] || exec "$VEYLO_TOOLS" "$@"
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
read -r -a cargo_cmd <<< "${VEYLO_CARGO:-cargo}"
# (For this machine, whatever is built beside it.)
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS CARGO_BUILD_TARGET
exec "${cargo_cmd[@]}" run --quiet --locked --profile tools --manifest-path "$root/Cargo.toml" -p veylo-tools -- "$@"
