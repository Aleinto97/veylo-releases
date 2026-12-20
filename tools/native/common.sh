# shellcheck shell=bash
# Shared by tools/release.sh and tools/native/apk.sh (sourced, not run).
#   VEYLO_CARGO       the cargo command (default "cargo"; e.g. "flock /path/build.lock cargo")
#   CARGO_TARGET_DIR  honoured as cargo honours it (default target/, the workspace's)
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
app="$root/apps/veylo"
py=$(command -v python3 || command -v python || true)
[ -n "$py" ] || { echo "Python 3 is required" >&2; exit 1; }

# The release version: [package] version in apps/veylo/Cargo.toml, which the workspace's Cargo.lock must match
# (every build runs with --locked).
version=$(awk '/^\[package\]/{p=1; next} /^\[/{p=0} p && /^version[[:space:]]*=/{gsub(/^[^"]*"|"[^"]*$/, ""); print; exit}' "$app/Cargo.toml")
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] \
    || { echo "Couldn't read a version from $app/Cargo.toml ([package] version = \"x.y.z\"): got '$version'" >&2; exit 1; }
lock_version=$(awk '/^name = "veylo"$/{getline; gsub(/^version = "|"$/, ""); print; exit}' "$root/Cargo.lock")
[ "$lock_version" = "$version" ] || {
    echo "apps/veylo/Cargo.toml is $version but Cargo.lock says $lock_version: run tools/bump-version.sh $version" >&2; exit 1; }
clean_ver=${version%%-*}
IFS=. read -r v_major v_minor v_patch <<< "$clean_ver"
# The DX and Flutter apps' scheme, which installed copies compare against: 0.14.13 -> 1413.
version_code=$((10#$v_major * 10000 + 10#$v_minor * 100 + 10#$v_patch))
# The User-Agent string compiled into the app (backend/mod.rs): proves a binary is this version's.
version_marker="Veylo/$version (+https://github.com/Aleinto97/veylo-releases)"

read -r -a cargo_cmd <<< "${VEYLO_CARGO:-cargo}"
target_dir=${CARGO_TARGET_DIR:-$root/target}

host_os=$(uname -s)
case "$host_os" in MINGW*|MSYS*|CYGWIN*) host_os=Windows ;; esac
# No local folder names (your home path, so your user name) inside the binaries. Later prefixes win,
# so the checkout (often inside the home folder) comes last.
if [ "$host_os" = Windows ] && command -v cygpath >/dev/null; then
    remap_home=$(cygpath -w "$HOME"); remap_root=$(cygpath -w "$root")
else
    remap_home=$HOME; remap_root=$root
fi
# One flag per element: CARGO_ENCODED_RUSTFLAGS (0x1f between flags) keeps paths with spaces whole.
remap_flags=("--remap-path-prefix=$remap_home=~" "--remap-path-prefix=$remap_root=veylo")
encode_rustflags() { local IFS=$'\x1f'; printf '%s' "$*"; }

check() { "$py" -I "$root/tools/native/check.py" "$@"; }
