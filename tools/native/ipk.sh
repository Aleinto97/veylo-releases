#!/usr/bin/env bash
# Build Veylo's package for LG televisions (webOS 5 and newer), without LG's SDK: cargo-zigbuild
# (the app, feature `webos`) and tools/native/ipk.py (the package).
#
#   tools/native/ipk.sh <out-dir>     -> <out-dir>/veylo-webos.ipk
#
# The televisions run 32-bit ARM programs with the soft-float calling convention and glibc 2.28 on
# processors that all have NEON: the code uses it, only calls between functions do not. Everything
# of LG's (SDL2, the media pipeline) is the television's own, opened at run time; nothing of it is
# linked or shipped.
#
# Needs: Rust with the armv7-unknown-linux-gnueabi target, cargo-zigbuild and Zig, Python 3.
# VEYLO_CARGO / CARGO_TARGET_DIR as in tools/native/common.sh.
set -euo pipefail
. "$(dirname "$0")/common.sh"

out_dir=${1:?usage: tools/native/ipk.sh <out-dir>}
mkdir -p "$out_dir"
out_dir=$(cd "$out_dir" && pwd)
target=armv7-unknown-linux-gnueabi
glibc=2.28
work=$(mktemp -d)
trap 'rm -rf -- "${work:?}"' EXIT

flags=("${remap_flags[@]}" "-Ctarget-feature=-soft-float,+neon,+vfp4")
export CARGO_ENCODED_RUSTFLAGS
CARGO_ENCODED_RUSTFLAGS=$(encode_rustflags "${flags[@]}")
export CFLAGS_armv7_unknown_linux_gnueabi="-mfloat-abi=softfp -mfpu=neon-vfpv4"
export CXXFLAGS_armv7_unknown_linux_gnueabi="$CFLAGS_armv7_unknown_linux_gnueabi"
"${cargo_cmd[@]}" zigbuild --manifest-path "$app/Cargo.toml" --locked --release \
    --features "${VEYLO_WEBOS_FEATURES:-webos}" --bin veylo --target "$target.$glibc"
built="$target_dir/$target/release/veylo"

bundle="$work/veylo"
mkdir -p "$bundle"
cp "$app/webos/icon.png" "$app/webos/largeIcon.png" "$bundle/"
sed "s/@VERSION@/$clean_ver/" "$app/webos/appinfo.json" > "$bundle/appinfo.json"
# Debug information goes, the symbol table stays (last-panic.txt names functions), as elsewhere.
strip_tool=$(command -v llvm-strip || command -v arm-linux-gnueabi-strip || true)
[ -n "$strip_tool" ] || { echo "llvm-strip or arm-linux-gnueabi-strip is required" >&2; exit 1; }
"$strip_tool" --strip-debug -o "$bundle/veylo" "$built"
check licences copy "$bundle/licenses"

# Only the C library's own pieces may be needed at start, none newer than the television's.
dynamic=$(readelf -d "$bundle/veylo")
extra=$(sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' <<< "$dynamic" \
    | grep -Ev '^(libc|libm|libdl|libpthread|librt|libgcc_s|libutil)\.so\.[0-9]+$|^ld-linux\.so\.3$' || true)
[ -z "$extra" ] || { echo "The binary needs libraries a television may not have: $extra" >&2; exit 1; }
newest=$(readelf -V "$bundle/veylo" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)
[ "$(printf '%s\nGLIBC_%s\n' "$newest" "$glibc" | sort -V | tail -1)" = "GLIBC_$glibc" ] \
    || { echo "The binary needs $newest, newer than the television's $glibc" >&2; exit 1; }
readelf -h "$bundle/veylo" | grep -q 'soft-float ABI' \
    || { echo "The binary is not for the soft-float ABI" >&2; exit 1; }
grep -qaF "$version_marker" "$bundle/veylo" || { echo "The binary is not version $version" >&2; exit 1; }

"$py" -I "$root/tools/native/ipk.py" "$bundle" "$out_dir/veylo-webos.ipk"
