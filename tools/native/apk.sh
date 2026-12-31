#!/usr/bin/env bash
# Build Veylo's Android APKs without Gradle: cargo (libveylo.so), javac + d8 (classes.dex), aapt2
# (manifest, resources, licences), zipalign (16 KB pages). The APKs come out UNSIGNED:
# tools/release.sh (or release.yml's sign-android job) signs them with the release key.
#
#   tools/native/apk.sh <out-dir> arm64|armv7|x86_64-test|x86_64-next...
#     arm64        -> <out-dir>/unsigned-veylo-android-arm64.apk   (phones, tablets, 64-bit TVs)
#     armv7        -> <out-dir>/unsigned-veylo-android-armv7.apk   (32-bit Android TVs)
#     x86_64-test  -> <out-dir>/unsigned-veylo-android-x86_64-test.apk: debuggable, for the CI
#                     emulator only, never published
#     x86_64-next  -> <out-dir>/unsigned-veylo-android-x86_64-next.apk: the same again as a version
#                     to come, which the emulator's television updates itself to
#
# Inputs (apps/veylo/android/): AndroidManifest.xml with @VERSION_CODE@, @VERSION_NAME@ and
# @DEBUGGABLE@; res/ (aapt2 compile); java/**/*.java (plain Java against android.jar: no AndroidX,
# no Kotlin).
# Needs: Rust with the aarch64-linux-android / thumbv7neon-linux-androideabi / x86_64-linux-android
# targets (the second is ARMv7 with the vector unit, which every television with Android 8 has and
# the NDK's own compiler takes for granted: without it pictures are worked out one number at a
# time), JDK 17 (javac, jar), and an Android SDK (ANDROID_HOME) with
#   build-tools  BUILD_TOOLS_VERSION (default: the newest installed; release.yml installs 36.0.0)
#   platforms    ANDROID_PLATFORM    (default: the newest installed android-NN, at least 34)
#   NDK          ANDROID_NDK_HOME, else ndk/NDK_VERSION, else the newest installed
# VEYLO_CARGO / CARGO_TARGET_DIR as in tools/native/common.sh.
# Every APK is checked before it is written (tools/native/check.py apk): identity, launcher alias,
# permissions, TV entry, link filters, exactly one ABI, stored and 16 KB aligned libveylo.so, no
# libraries it does not ship, licences, and the classes the Rust side calls.
set -euo pipefail
. "$(dirname "$0")/common.sh"

out_dir=${1:?usage: tools/native/apk.sh <out-dir> arm64|armv7|x86_64-test...}
shift
[ "$#" -gt 0 ] || { echo "usage: tools/native/apk.sh <out-dir> arm64|armv7|x86_64-test..." >&2; exit 1; }
for v in "$@"; do
    case "$v" in arm64|armv7|x86_64-test|x86_64-next) ;; *) echo "Unknown APK variant $v (arm64, armv7, x86_64-test, x86_64-next)" >&2; exit 1 ;; esac
done
mkdir -p "$out_dir"
out_dir=$(cd "$out_dir" && pwd)

sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
[ -n "$sdk" ] && [ -d "$sdk" ] || { echo "Set ANDROID_HOME to an Android SDK" >&2; exit 1; }
newest() { find "$1" -mindepth 1 -maxdepth 1 -type d -print 2>/dev/null | sort -V | tail -1; }
bt="$sdk/build-tools/${BUILD_TOOLS_VERSION:-}"
[ -n "${BUILD_TOOLS_VERSION:-}" ] || bt=$(newest "$sdk/build-tools")
platform="$sdk/platforms/${ANDROID_PLATFORM:-}"
[ -n "${ANDROID_PLATFORM:-}" ] || platform=$(newest "$sdk/platforms")
android_jar="$platform/android.jar"
ndk=${ANDROID_NDK_HOME:-}
if [ -z "$ndk" ]; then
    if [ -n "${NDK_VERSION:-}" ]; then ndk="$sdk/ndk/$NDK_VERSION"; else ndk=$(newest "$sdk/ndk"); fi
fi
ndk_bin=$(find "$ndk/toolchains/llvm/prebuilt" -mindepth 2 -maxdepth 2 -type d -name bin 2>/dev/null | head -1)
for tool in "$bt/aapt2" "$bt/d8" "$bt/zipalign" "$android_jar" "$ndk_bin/llvm-strip" "$ndk_bin/llvm-ar"; do
    [ -e "$tool" ] || { echo "Missing $tool (Android SDK/NDK: see the header of $0)" >&2; exit 1; }
done
api=$(basename "$platform"); api=${api#android-}
[[ "$api" =~ ^[0-9]+$ ]] && [ "$api" -ge 34 ] \
    || { echo "The platform must be API 34 or newer (what Rust asks of Android for): got $platform" >&2; exit 1; }
command -v javac >/dev/null && command -v jar >/dev/null || { echo "javac and jar (JDK 17) are required" >&2; exit 1; }
echo "APK tools: $(basename "$bt") build-tools, android-$api, NDK $(basename "$ndk")"

# Every part of Android that Rust names is there, and since when it says (a wrong name shows only when it is asked for).
(cd "$root" && "${cargo_cmd[@]}" run --quiet --locked -p veylo-tools -- \
    android-names "$platform/data/api-versions.xml" "$app/src" "$root/crates")

work=$(mktemp -d)
trap 'rm -rf -- "${work:?}"' EXIT

# --- Once: Java -> classes.dex ---------------------------------------------------------------
java_src="$app/android/java"
mapfile -t java_files < <(find "$java_src" -name '*.java' -type f 2>/dev/null | sort)
[ "${#java_files[@]}" -gt 0 ] || { echo "No Java sources under $java_src" >&2; exit 1; }
mkdir -p "$work/classes" "$work/dex"
javac -encoding UTF-8 --release 11 -Xlint:all -classpath "$android_jar" -d "$work/classes" "${java_files[@]}"
# Every class javac made must reach classes.dex: Rust and Android load them by name, and a missing one only shows at
# run time.
classes=()
while IFS= read -r f; do rel=${f#"$work/classes"/}; classes+=(--class "${rel%.class}"); done \
    < <(find "$work/classes" -name '*.class' -type f | sort)
[ "${#classes[@]}" -ge "${#java_files[@]}" ] || { echo "javac made fewer classes than there are sources" >&2; exit 1; }
jar --create --file "$work/classes.jar" -C "$work/classes" .
"$bt/d8" --release --min-api 26 --lib "$android_jar" --output "$work/dex" "$work/classes.jar"
[ -s "$work/dex/classes.dex" ] && [ ! -e "$work/dex/classes2.dex" ] \
    || { echo "d8 made no classes.dex (or more than one)" >&2; exit 1; }

# --- Once: resources ---------------------------------------------------------------------------
[ -d "$app/android/res" ] || { echo "No $app/android/res" >&2; exit 1; }
"$bt/aapt2" compile --dir "$app/android/res" -o "$work/res.zip"

# Licences: every file of licenses/INDEX.txt.
mkdir -p "$work/assets/licenses"
check licences copy "$work/assets/licenses"
licence_list=$(check licences names)

# Manifest -> base APK (manifest, resources.arsc, res/, assets/) for release or debuggable builds.
link_base() {   # $1 release|test
    local kind=$1 debuggable=""
    [ "$kind" = test ] && debuggable='android:debuggable="true"'
    sed -e "s/@VERSION_CODE@/$version_code/g" -e "s/@VERSION_NAME@/$version/g" -e "s/@DEBUGGABLE@/$debuggable/g" \
        "$app/android/AndroidManifest.xml" > "$work/AndroidManifest-$kind.xml"
    if grep -n '@[A-Z_]*@' "$work/AndroidManifest-$kind.xml" >&2; then
        echo "AndroidManifest.xml has a placeholder apk.sh doesn't fill" >&2; exit 1
    fi
    "$bt/aapt2" link -o "$work/base-$kind.apk" -I "$android_jar" --manifest "$work/AndroidManifest-$kind.xml" \
        -A "$work/assets" "$work/res.zip"
}

# --- Per ABI: libveylo.so --------------------------------------------------------------------
build_so() {   # $1 rust target, $2 clang prefix, $3 release|test; prints the built library's path
    local t=$1 cc="$ndk_bin/${2}26-clang" kind=$3 env_t up
    env_t=${t//-/_}
    up=$(printf '%s' "$env_t" | tr '[:lower:]' '[:upper:]')
    [ -x "$cc" ] || { echo "Missing NDK compiler $cc" >&2; exit 1; }
    (
        cd "$app"
        unset RUSTFLAGS
        # The emulator build is no release: it never offers updates.
        [ "$kind" = test ] && unset VEYLO_RELEASE_BUILD
        export "CC_$env_t=$cc" "AR_$env_t=$ndk_bin/llvm-ar" "CARGO_TARGET_${up}_LINKER=$cc"
        # 16 KB ELF segments (Android 15+ devices with 16 KB pages), whatever the NDK's default.
        CARGO_ENCODED_RUSTFLAGS=$(encode_rustflags "${remap_flags[@]}" -C link-arg=-Wl,-z,max-page-size=16384)
        export CARGO_ENCODED_RUSTFLAGS
        "${cargo_cmd[@]}" rustc --release --locked --lib --crate-type cdylib --target "$t" >&2
    )
    printf '%s\n' "$target_dir/$t/release/libveylo.so"
}

assemble() {   # $1 variant, $2 abi, $3 rust target, $4 clang prefix, $5 asset name, $6 release|test
    local variant=$1 abi=$2 t=$3 clang=$4 asset=$5 kind=$6 so
    so=$(build_so "$t" "$clang" "$kind")
    [ -f "$so" ] || { echo "cargo made no $so" >&2; exit 1; }
    "$ndk_bin/llvm-strip" --strip-debug -o "$work/libveylo-$abi.so" "$so"
    [ -f "$work/base-$kind.apk" ] || link_base "$kind"
    "$py" - "$work/base-$kind.apk" "$work/dex/classes.dex" "$work/libveylo-$abi.so" "$abi" "$work/unaligned-$abi.apk" <<'PY'
import sys, zipfile
base, dex, so, abi, out = sys.argv[1:6]
with zipfile.ZipFile(base) as zin, zipfile.ZipFile(out, "w") as z:
    for info in zin.infolist():
        if info.filename in ("classes.dex",) or info.filename.startswith("lib/"):
            sys.exit(f"aapt2's base APK already holds {info.filename}")
        z.writestr(info, zin.read(info.filename), compress_type=info.compress_type)
    z.write(dex, "classes.dex", compress_type=zipfile.ZIP_DEFLATED)
    # Stored: extractNativeLibs=false maps it straight from the APK.
    z.write(so, f"lib/{abi}/libveylo.so", compress_type=zipfile.ZIP_STORED)
PY
    local apk="$work/unsigned-$asset"
    "$bt/zipalign" -f -P 16 4 "$work/unaligned-$abi.apk" "$apk"
    "$bt/zipalign" -c -P 16 4 "$apk" >/dev/null || { echo "$asset: zipalign check failed" >&2; exit 1; }
    "$bt/aapt2" dump badging "$apk" > "$work/badging-$abi.txt"
    "$bt/aapt2" dump xmltree --file AndroidManifest.xml "$apk" > "$work/xmltree-$abi.txt"
    local dbg=()
    [ "$kind" = test ] && dbg=(--debuggable)
    if ! check apk "$apk" --abi "$abi" --version "$version" --code "$version_code" \
        --badging "$work/badging-$abi.txt" --xmltree "$work/xmltree-$abi.txt" --licences "$licence_list" \
        --contains "$version_marker" "${classes[@]}" ${dbg[@]+"${dbg[@]}"}; then
        # What aapt2 read from the APK, to see why (no secrets in either).
        echo "--- aapt2 dump badging" >&2; cat "$work/badging-$abi.txt" >&2
        echo "--- aapt2 dump xmltree AndroidManifest.xml" >&2; cat "$work/xmltree-$abi.txt" >&2
        exit 1
    fi
    mv "$apk" "$out_dir/unsigned-$asset"
    echo "Built $out_dir/unsigned-$asset ($version, versionCode $version_code, unsigned)"
}

for v in "$@"; do
    case "$v" in
        arm64) assemble arm64 arm64-v8a aarch64-linux-android aarch64-linux-android veylo-android-arm64.apk release ;;
        armv7) assemble armv7 armeabi-v7a thumbv7neon-linux-androideabi armv7a-linux-androideabi veylo-android-armv7.apk release ;;
        x86_64-test) assemble x86_64-test x86_64 x86_64-linux-android x86_64-linux-android veylo-android-x86_64-test.apk test ;;
        x86_64-next)
            rm -f "$work/base-test.apk"
            (
                version=99.0.0 version_code=$((version_code + 1))
                assemble x86_64-next x86_64 x86_64-linux-android x86_64-linux-android veylo-android-x86_64-next.apk test
            )
            rm -f "$work/base-test.apk" ;;
    esac
done
