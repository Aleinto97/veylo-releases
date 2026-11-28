#!/usr/bin/env bash
# Build the Veylo app (the Flutter app, apps/veylo-flutter, over the shared Rust backend) and
# publish it as a release of the public repo, where people install it (install.sh / install.ps1)
# and installed copies find their updates (apps/veylo-dx/src/updater/release.rs).
#
#   tools/release.sh ["notes"]            build what this machine can (Android + this Linux), publish v<version>
#   VEYLO_PUBLISH=0 tools/release.sh      build only; the files stay in dist/ (or VEYLO_OUT)
#   VEYLO_TARGET=android|android-arm64|android-armv7|linux|windows|macos|publish|all (default: all)
#                                         one platform (desktop ones on their own OS), or publish
#                                         prebuilt VEYLO_EXTRA_ASSETS (.github/workflows/release.yml)
#
# GitHub Actions runs this on every push to main that raises `version` in apps/veylo-flutter/pubspec.yaml
# (.github/workflows/release.yml); it runs the same way here. Release files keep the names the DX
# app published, so DX's own updater installs this app as its next update.
# Needs: Flutter (FLUTTER_VERSION in release.yml) and Rust; Android: the SDK (build-tools, platform 36),
# NDK 28, the aarch64-linux-android / armv7-linux-androideabi targets and JDK 17; Linux: GTK 3 and
# libmpv development files; Windows: Git Bash and Python; macOS: Xcode. bsdtar and gh to publish.
#
# Signing: every APK is signed with Veylo's release key, never kept in the repo. Android only
# updates an installed app from an APK signed with the same key, so it must never change:
#   VEYLO_KEYSTORE            the keystore (default ~/.config/veylo/release.jks, alias "veylo")
#   VEYLO_KEYSTORE_PASS       its password, or VEYLO_KEYSTORE_PASS_FILE (default ~/.config/veylo/release.pass)
#   VEYLO_SIGN=0              leave APKs as unsigned-<asset> (CI signs them in a separate step)
# Built in: VEYLO_FIREBASE_API_KEY / VEYLO_FIREBASE_PROJECT / VEYLO_GOOGLE_WEB_CLIENT (accounts) and
# VEYLO_SENTRY_DSN (opt-in crash reports), from the environment or ~/.config/veylo/{firebase.env,sentry-dsn}.
# Debug files go to Sentry (org veylo-sza, project veylo-flutter) when the `sentry` CLI is signed in
# (SENTRY_AUTH_TOKEN; VEYLO_SENTRY_UPLOAD=0 skips it for a trial build); the shipped libraries are stripped.
# Every published file passes the privacy check below. Never settings, keys, local paths or source.
set -euo pipefail
REPO=${VEYLO_REPO:-Aleinto97/veylo-releases}
WIN_ASSET=veylo-windows-x64.zip
MAC_ASSET=veylo-macos-arm64.zip
APK_ASSET=veylo-android-arm64.apk
APK_ARMV7_ASSET=veylo-android-armv7.apk
publish=${VEYLO_PUBLISH:-1}
target_mode=${VEYLO_TARGET:-all}
case "$target_mode" in
    all|android|android-arm64|android-armv7|linux|windows|macos|publish) ;;
    *) echo "Unknown VEYLO_TARGET: $target_mode (expected all, android, android-arm64, android-armv7, linux, windows, macos or publish)" >&2; exit 1 ;;
esac
root=$(cd "$(dirname "$0")/.." && pwd)
app="$root/apps/veylo-flutter"
bridge="$app/rust"
out_dir=${VEYLO_OUT:-$root/dist}
version=$(sed -n 's/^version:[[:space:]]*\([0-9][^+[:space:]]*\).*/\1/p' "$app/pubspec.yaml" | head -1)
[ -n "$version" ] || { echo "Couldn't read version from $app/pubspec.yaml" >&2; exit 1; }
bridge_version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$bridge/Cargo.toml" | head -1)
[ "$bridge_version" = "$version" ] || {
    echo "apps/veylo-flutter/pubspec.yaml is $version but apps/veylo-flutter/rust/Cargo.toml is $bridge_version: make them equal." >&2; exit 1; }
tag="v$version"
notes=${1:-"Veylo $version for Windows, macOS, Linux and Android."}
extra=()
if [ -n "${VEYLO_EXTRA_ASSETS:-}" ]; then
    for f in "$VEYLO_EXTRA_ASSETS"/*; do [ -f "$f" ] && extra+=("$f"); done
fi
if [ "$publish" = 1 ] && { [ "$target_mode" = all ] || [ "$target_mode" = publish ]; } && gh release view "$tag" --repo "$REPO" >/dev/null 2>&1; then
    echo "$tag is already released: raise version in apps/veylo-flutter/pubspec.yaml first." >&2; exit 1
fi
clean_ver=${version%%-*}
IFS=. read -r major minor patch <<< "$clean_ver"
# The DX app's scheme (android/app/build.gradle.kts computes the same): 0.14.0 -> 1400.
version_code=$((10#${major:-0} * 10000 + 10#${minor:-0} * 100 + 10#${patch:-0}))

work=$(mktemp -d)
stage="$work/stage"
trap 'rm -rf -- "${work:?}"' EXIT
mkdir -p "$stage" "$out_dir"
host_os=$(uname -s)
case "$host_os" in MINGW*|MSYS*|CYGWIN*) host_os=Windows ;; esac
py=$(command -v python3 || command -v python)
# No local folder names (your home path, so your username) inside the binaries.
if [ "$host_os" = Windows ] && command -v cygpath >/dev/null; then
    remap="--remap-path-prefix=$(cygpath -w "$HOME")=~ --remap-path-prefix=$(cygpath -w "$root")=veylo"
else
    remap="--remap-path-prefix=$HOME=~ --remap-path-prefix=$root=veylo"
fi

# Accounts and crash reports are compiled into the bridge from the owner's local config when the
# environment doesn't carry them (CI passes secrets); without them the build just lacks those.
if [ -z "${VEYLO_FIREBASE_API_KEY:-}" ] && [ -r "$HOME/.config/veylo/firebase.env" ]; then
    set -a; . "$HOME/.config/veylo/firebase.env"; set +a
fi
if [ -z "${VEYLO_SENTRY_DSN:-}" ] && [ -r "$HOME/.config/veylo/sentry-dsn" ]; then
    VEYLO_SENTRY_DSN=$(tr -d '[:space:]' < "$HOME/.config/veylo/sentry-dsn")
fi
export VEYLO_SENTRY_DSN=${VEYLO_SENTRY_DSN:-}
if [ "$target_mode" != publish ]; then
    [ -n "${VEYLO_FIREBASE_API_KEY:-}" ] || echo "note: no Firebase config; sign-in will be unavailable in this build" >&2
    [ -n "$VEYLO_SENTRY_DSN" ] || echo "note: no Sentry DSN; crash reporting will be inert in this build" >&2
fi

# Debug files (line tables) go to Sentry so crashes show file:line; skipped without a signed-in CLI.
upload_symbols() {
    if [ "${VEYLO_SENTRY_UPLOAD:-1}" = 0 ]; then echo "note: debug file upload skipped (VEYLO_SENTRY_UPLOAD=0)" >&2; return 0; fi
    if command -v sentry >/dev/null && { [ -n "${SENTRY_AUTH_TOKEN:-}" ] || sentry auth status >/dev/null 2>&1; }; then
        SENTRY_ORG="${SENTRY_ORG:-veylo-sza}" SENTRY_PROJECT="${SENTRY_PROJECT:-veylo-flutter}" \
            sentry debug-files upload "$@" || echo "warning: debug file upload to Sentry failed" >&2
    else
        echo "note: debug files not uploaded (sentry CLI not signed in)" >&2
    fi
}

picks() { "$py" "$root/tools/picks-ai/fetch.py" "$@"; }

licenses_into() {
    mkdir -p "$1"
    cp "$root/LICENSE" "$root/PRIVACY.md" "$root/THIRD_PARTY_LICENSES.md" "$1/"
    # Outfit and Inter, the app's fonts.
    cp "$root/apps/veylo-dx/assets/fonts/OFL.txt" "$1/OFL-fonts.txt"
}

setup_keystore() {
    keystore=${VEYLO_KEYSTORE:-$HOME/.config/veylo/release.jks}
    [ -f "$keystore" ] || { echo "No release key at $keystore (VEYLO_KEYSTORE): without it the APK can't update installed copies." >&2; exit 1; }
    pass_file="$work/keystore.pass"
    ( umask 077
      if [ -n "${VEYLO_KEYSTORE_PASS:-}" ]; then printf '%s' "$VEYLO_KEYSTORE_PASS" > "$pass_file"
      else cp "${VEYLO_KEYSTORE_PASS_FILE:-$HOME/.config/veylo/release.pass}" "$pass_file"; fi )
}

setup_android_env() {
    export ANDROID_HOME=${ANDROID_HOME:-$HOME/Android/Sdk}
    if [ -z "${JAVA_HOME:-}" ] && [ -d "$HOME/Android/jdk17" ]; then export JAVA_HOME=$HOME/Android/jdk17; fi
    if [ -z "${ANDROID_NDK_HOME:-}" ]; then
        # ARM64 Linux hosts use a shim over the NDK (README); elsewhere the newest NDK in the SDK.
        if [ -d "$HOME/Android/host-tools/ndk-shim" ]; then export ANDROID_NDK_HOME=$HOME/Android/host-tools/ndk-shim
        else ANDROID_NDK_HOME=$(ls -d "$ANDROID_HOME"/ndk/* | sort -V | tail -1); export ANDROID_NDK_HOME; fi
    fi
    # ARM64 hosts run Gradle's (and build-tools') x86 aapt2 under qemu (README).
    if [ -d "$HOME/Android/host-tools/x86_64-root" ]; then export QEMU_LD_PREFIX=${QEMU_LD_PREFIX:-$HOME/Android/host-tools/x86_64-root}; fi
    ndk_bin=$(ls -d "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin | head -1)
    build_tools=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
}

# The Rust bridge for one Android ABI, into the jniLibs Gradle packs (the unstripped one -> Sentry).
build_android_bridge() {
    local rust_target="$1" abi="$2" clang="$3"
    local env_target=${rust_target//-/_}
    local upper
    upper=$(printf '%s' "$env_target" | tr '[:lower:]' '[:upper:]')
    (
        cd "$bridge"
        export "CC_$env_target=$ndk_bin/$clang" "AR_$env_target=$ndk_bin/llvm-ar" \
            "CARGO_TARGET_${upper}_LINKER=$ndk_bin/$clang"
        RUSTFLAGS="$remap" cargo build --release --locked --target "$rust_target"
    )
    local so="$bridge/target/$rust_target/release/libveylo_bridge.so"
    upload_symbols "$so"
    mkdir -p "$app/android/app/src/main/jniLibs/$abi"
    "$ndk_bin/llvm-strip" --strip-debug -o "$app/android/app/src/main/jniLibs/$abi/libveylo_bridge.so" "$so"
}

# The release APKs in one Gradle run: --split-per-abi keeps each APK to its own ABI, and
# android/app/build.gradle.kts gives every one the release versionCode.
build_android() {
    local platforms=() abis=()
    for abi in "$@"; do
        case "$abi" in
            arm64-v8a) build_android_bridge aarch64-linux-android arm64-v8a aarch64-linux-android24-clang; platforms+=(android-arm64) ;;
            armeabi-v7a) build_android_bridge armv7-linux-androideabi armeabi-v7a armv7a-linux-androideabi24-clang; platforms+=(android-arm) ;;
            *) echo "Unknown ABI $abi" >&2; exit 1 ;;
        esac
        abis+=("$abi")
    done
    picks android-arm64 android-armv7 android-x86_64
    (
        cd "$app"
        # A registrant generated by another Flutter version breaks the Java compile; flutter writes it again.
        rm -f android/app/src/main/java/io/flutter/plugins/GeneratedPluginRegistrant.java
        flutter build apk --release --split-per-abi --target-platform "$(IFS=,; echo "${platforms[*]}")" \
            --build-name "$version" --build-number "$version_code"
    )
    for abi in "${abis[@]}"; do
        local out_asset="$APK_ASSET"
        [ "$abi" = armeabi-v7a ] && out_asset="$APK_ARMV7_ASSET"
        local built="$app/build/app/outputs/flutter-apk/app-$abi-release.apk"
        [ -f "$built" ] || { echo "Flutter produced no $built" >&2; exit 1; }
        check_apk "$built" "$abi"
        if [ "${VEYLO_SIGN:-1}" = "0" ]; then
            cp "$built" "$stage/unsigned-$out_asset"
            continue
        fi
        # (PKCS12: the key's password is the keystore's. Passing the same file twice would make apksigner read a second line.)
        "$build_tools/apksigner" sign --ks "$keystore" --ks-key-alias veylo --ks-pass "file:$pass_file" \
            --v4-signing-enabled false --out "$stage/$out_asset" "$built"
        "$build_tools/apksigner" verify --print-certs "$stage/$out_asset" | grep 'SHA-256' | sed "s/^/APK ($abi) /"
    done
}

# The APK must carry the DX app's id and the release versionCode (so it updates DX installs) and
# this ABI's whole native stack: Flutter, the bridge, libmpv (media_kit) and ONNX Runtime (Picks).
check_apk() {
    local apk="$1" abi="$2"
    local badging
    # (Not `| head -1`: under pipefail aapt2's SIGPIPE would fail the build.)
    badging=$("$build_tools/aapt2" dump badging "$apk")
    badging=${badging%%$'\n'*}
    case "$badging" in
        *"name='dev.veylo.dx'"*"versionCode='$version_code'"*"versionName='$version'"*) ;;
        *) echo "Unexpected APK identity ($abi): $badging" >&2; exit 1 ;;
    esac
    "$py" - "$apk" "$abi" <<'PY'
import sys, zipfile
apk, abi = sys.argv[1:3]
names = set(zipfile.ZipFile(apk).namelist())
need = ["libflutter.so", "libapp.so", "libveylo_bridge.so", "libmpv.so", "libonnxruntime.so"]
missing = [n for n in need if f"lib/{abi}/{n}" not in names]
others = sorted({n.split("/")[1] for n in names if n.startswith("lib/") and n.count("/") >= 2} - {abi})
if missing or others:
    sys.exit(f"APK {abi}: missing {missing}, other ABIs {others}")
print(f"APK {abi}: dev.veylo.dx with " + ", ".join(need))
PY
}

build_linux() {
    local picks_target flutter_arch
    case "$(uname -m)" in
        x86_64|amd64) linux_asset=veylo-linux-x64.tar.gz; picks_target=linux-x64; flutter_arch=x64 ;;
        aarch64|arm64) linux_asset=veylo-linux-arm64.tar.gz; picks_target=linux-aarch64; flutter_arch=arm64 ;;
        *) echo "Unsupported Linux architecture: $(uname -m)" >&2; exit 1 ;;
    esac
    picks "$picks_target"
    (cd "$bridge" && RUSTFLAGS="$remap" cargo build --release --locked)
    upload_symbols "$bridge/target/release/libveylo_bridge.so"
    (cd "$app" && flutter build linux --release --build-name "$version" --build-number "$version_code")
    local bundle="$work/linux/veylo"
    mkdir -p "$work/linux"
    cp -a "$app/build/linux/$flutter_arch/release/bundle" "$bundle"
    # install.sh, DX's updater and this app's updater all run <bundle>/veylo.
    mv "$bundle/veylo_flutter" "$bundle/veylo"
    [ -f "$bundle/lib/libveylo_bridge.so" ] && [ -f "$bundle/picks-ai/model.onnx" ] \
        || { echo "The Linux bundle lacks the bridge or the Picks model" >&2; exit 1; }
    objcopy --strip-debug "$bundle/lib/libveylo_bridge.so"
    printf '%s\n' "$version" > "$bundle/.veylo-bundle"
    mkdir -p "$bundle/icons"
    cp "$root/branding/veylo-icon.png" "$bundle/icons/veylo.png"
    cp "$root/branding/veylo-icon.svg" "$bundle/icons/veylo.svg"
    licenses_into "$bundle/licenses"
    tar -C "$work/linux" -czf "$stage/$linux_asset" veylo
}

build_windows() {
    picks windows-x64
    (cd "$bridge" && RUSTFLAGS="$remap" cargo build --release --locked)
    local rel="$bridge/target/release"
    local syms=("$rel/veylo_bridge.dll")
    [ -f "$rel/veylo_bridge.pdb" ] && syms+=("$rel/veylo_bridge.pdb")
    upload_symbols "${syms[@]}"
    (cd "$app" && flutter build windows --release --build-name "$version" --build-number "$version_code")
    local win="$work/win"
    cp -r "$app/build/windows/x64/runner/Release" "$win"
    # DX's updater swaps the folder and starts veylo-dx.exe, and install.ps1's shortcuts point at it.
    mv "$win/veylo_flutter.exe" "$win/veylo-dx.exe"
    # The bridge and Flutter link the MSVC runtime dynamically: ship it (DX linked it statically).
    local sys32
    sys32="$(cygpath -u "${SYSTEMROOT:-C:\\Windows}")/System32"
    for dll in msvcp140.dll vcruntime140.dll vcruntime140_1.dll; do cp "$sys32/$dll" "$win/"; done
    for f in veylo-dx.exe flutter_windows.dll veylo_bridge.dll libmpv-2.dll picks-ai/model.onnx; do
        [ -e "$win/$f" ] || { echo "The Windows bundle lacks $f" >&2; exit 1; }
    done
    printf '%s\n' "$version" > "$win/.veylo-bundle"
    licenses_into "$win/licenses"
    "$py" - "$win" "$stage/$WIN_ASSET" <<'PY'
import os, sys, zipfile
src, dst = sys.argv[1:3]
with zipfile.ZipFile(dst, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for dirpath, _, files in os.walk(src):
        for name in sorted(files):
            path = os.path.join(dirpath, name)
            z.write(path, os.path.relpath(path, src).replace(os.sep, "/"))
PY
}

build_macos() {
    [ "$(uname -m)" = arm64 ] || { echo "Build the macOS app on an Apple Silicon Mac." >&2; exit 1; }
    picks macos-arm64
    (cd "$bridge" && RUSTFLAGS="$remap" cargo build --release --locked)
    local lib="$bridge/target/release/libveylo_bridge.dylib"
    dsymutil "$lib" -o "$work/libveylo_bridge.dylib.dSYM"
    upload_symbols "$lib" "$work/libveylo_bridge.dylib.dSYM"
    (cd "$app" && flutter build macos --release --build-name "$version" --build-number "$version_code")
    local built="$app/build/macos/Build/Products/Release/veylo_flutter.app"
    [ -d "$built" ] || { echo "Flutter produced no $built" >&2; exit 1; }
    # Installed as Veylo.app, where DX's updater, install.sh and this app's updater expect it.
    local bundle="$work/mac/Veylo.app"
    mkdir -p "$work/mac"
    ditto "$built" "$bundle"
    [ -f "$bundle/Contents/Frameworks/libveylo_bridge.dylib" ] && [ -f "$bundle/Contents/Resources/picks-ai/model.onnx" ] \
        || { echo "Veylo.app lacks the bridge or the Picks model" >&2; exit 1; }
    # Everything it loads travels inside it: nothing may point into Homebrew.
    local leak
    leak=$(find "$bundle/Contents" -type f \( -name '*.dylib' -o -perm -u+x \) -exec otool -L {} + 2>/dev/null | grep -E '/(opt/homebrew|usr/local)/' || true)
    [ -z "$leak" ] || { echo "Veylo.app links outside itself:" >&2; echo "$leak" >&2; exit 1; }
    # The menu bar and Finder say Veylo.
    local plist="$bundle/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleName Veylo" "$plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleDisplayName Veylo" "$plist" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleDisplayName string Veylo" "$plist"
    licenses_into "$bundle/Contents/Resources/licenses"
    # Info.plist and the licences changed the sealed bundle: sign it again, ad hoc like Flutter's own
    # build, keeping its entitlements (macos/Runner/Release.entitlements); the frameworks keep theirs.
    codesign --force --sign - --preserve-metadata=entitlements,flags,runtime "$bundle"
    codesign --verify --deep --strict "$bundle"
    ditto -c -k --sequesterRsrc --keepParent "$bundle" "$stage/$MAC_ASSET"
}

run_privacy_check() {
    # Unpack every archive that will be public and refuse if a key from settings.json or your home path is inside.
    mkdir -p "$work/check"
    for f in "$@"; do
        local name
        name=$(basename "$f")
        mkdir -p "$work/check/$name"
        bsdtar -xf "$f" -C "$work/check/$name"
    done
    local settings="${XDG_DATA_HOME:-$HOME/.local/share}/veylo-dx/settings.json"
    local sync_key="${XDG_DATA_HOME:-$HOME/.local/share}/veylo-dx/sync-key.json"
    # On GitHub's runners the home folder (/home/runner) is nobody's: Flutter's AOT snapshot keeps the
    # absolute path of its generated .dart_tool/flutter_build/dart_plugin_registrant.dart, which
    # sits under it there. Keys are still looked for everywhere.
    local home="$HOME"
    if [ "${GITHUB_ACTIONS:-}" = true ]; then home=""; echo "Privacy check: CI runner, home path not checked" >&2; fi
    "$py" - "$settings" "$sync_key" "$home" "$work/check" <<'PY'
import json, os, sys
settings, sync_key, home, folder = sys.argv[1:5]
values = []
if os.path.isfile(settings):
    values.extend(v for k, v in json.load(open(settings)).items() if k in ("tmdb_key", "rd_key") and isinstance(v, str) and len(v) >= 8)
if os.path.isfile(sync_key):
    k = json.load(open(sync_key)).get("key")
    if isinstance(k, str) and len(k) >= 16:
        values.append(k)
needles = [(v, "a key from local data") for v in values] + ([(home, "your home folder path")] if home else [])
for dirpath, _, files in os.walk(folder):
    for name in files:
        data = open(os.path.join(dirpath, name), "rb").read()
        for text, what in needles:
            if text.encode() in data or text.encode("utf-16-le") in data:
                where = os.path.relpath(os.path.join(dirpath, name), folder)
                hint = ""
                if what.startswith("your home") and os.path.basename(where) in ("libapp.so", "app.so", "App"):
                    hint = (" (Flutter keeps the absolute path of its generated plugin registrant in the Dart"
                            " snapshot: build from a checkout outside your home folder, or let release.yml build it)")
                sys.exit(f"Refusing to publish: {what} is inside {where}{hint}")
print("Privacy check: no keys or local paths in the release files.")
PY
}

# One platform (a release.yml job): checked here when bsdtar is around (the publish job checks
# every file again before anything goes out).
single() {
    if command -v bsdtar >/dev/null; then run_privacy_check "$@"; else echo "note: no bsdtar; the publish step runs the privacy check" >&2; fi
    for f in "$@"; do cp "$f" "$out_dir/"; echo "Built $(basename "$f") ($version, versionCode $version_code): $out_dir/$(basename "$f")"; done
    exit 0
}
apk_name() { if [ "${VEYLO_SIGN:-1}" = "0" ]; then echo "unsigned-$1"; else echo "$1"; fi; }

case "$target_mode" in
    android|android-arm64|android-armv7)
        if [ "${VEYLO_SIGN:-1}" != "0" ]; then setup_keystore; fi
        setup_android_env
        case "$target_mode" in
            android) build_android arm64-v8a armeabi-v7a; single "$stage/$(apk_name "$APK_ASSET")" "$stage/$(apk_name "$APK_ARMV7_ASSET")" ;;
            android-arm64) build_android arm64-v8a; single "$stage/$(apk_name "$APK_ASSET")" ;;
            android-armv7) build_android armeabi-v7a; single "$stage/$(apk_name "$APK_ARMV7_ASSET")" ;;
        esac
        ;;
    linux) build_linux; single "$stage/$linux_asset" ;;
    windows) build_windows; single "$stage/$WIN_ASSET" ;;
    macos) build_macos; single "$stage/$MAC_ASSET" ;;
    all)
        # Android and this Linux here; Windows and macOS, built on their own systems, come in
        # through VEYLO_EXTRA_ASSETS.
        setup_keystore
        setup_android_env
        build_android arm64-v8a armeabi-v7a
        assets=("$stage/$APK_ASSET" "$stage/$APK_ARMV7_ASSET")
        if [ "$host_os" = Linux ]; then build_linux; assets+=("$stage/$linux_asset"); fi
        for f in ${extra[@]+"${extra[@]}"}; do cp "$f" "$stage/"; assets+=("$stage/$(basename "$f")"); done
        ;;
    publish)
        [ "${#extra[@]}" -gt 0 ] || { echo "VEYLO_TARGET=publish requires VEYLO_EXTRA_ASSETS with built release files." >&2; exit 1; }
        assets=()
        for f in "${extra[@]}"; do cp "$f" "$stage/"; assets+=("$stage/$(basename "$f")"); done
        ;;
esac

run_privacy_check "${assets[@]}"

# Publish SHA-256 checksums for every release asset so the in-app updater can verify downloads.
(cd "$stage" && printf '%s\0' "${assets[@]##*/}" | LC_ALL=C sort -z | xargs -0 sha256sum > "$stage/SHA256SUMS.txt")

cp "${assets[@]}" "$stage/SHA256SUMS.txt" "$out_dir/"
if [ "$publish" != 1 ]; then echo "Built $tag (not published): $out_dir"; exit 0; fi
# Tag the exact commit that was built (GITHUB_SHA on Actions, else local HEAD).
target_sha=${GITHUB_SHA:-$(git -C "$root" rev-parse HEAD)}
gh release create "$tag" "${assets[@]}" "$stage/SHA256SUMS.txt" --repo "$REPO" --target "$target_sha" --title "Veylo $version" --notes "$notes"
echo "Published $tag (Android versionCode $version_code): installs and in-app updates now get it."
