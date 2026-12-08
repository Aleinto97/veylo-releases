#!/usr/bin/env bash
# Build the Veylo app (the Flutter app, apps/veylo-flutter, over the shared Rust backend) and
# publish it as a release of the public repo, where people install it (install.sh / install.ps1)
# and installed copies find their updates (apps/veylo-dx/src/updater/release.rs).
#
#   tools/release.sh ["notes"]            build what this machine can (Android + this Linux), publish v<version>
#   VEYLO_PUBLISH=0 tools/release.sh      build only; the files stay in dist/ (or VEYLO_OUT)
#   VEYLO_TARGET=android|android-arm64|android-armv7|linux|windows|macos|sources|publish|all (default: all)
#                                         one platform (desktop ones on their own OS), the LGPL
#                                         libraries' source archive, or publish prebuilt
#                                         VEYLO_EXTRA_ASSETS (.github/workflows/release.yml)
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
# (SENTRY_AUTH_TOKEN; VEYLO_SENTRY_UPLOAD=0 skips it for a trial build), or are collected in
# VEYLO_SYMBOLS_DIR for a later upload step (CI keeps the token out of the build); the shipped
# libraries are stripped.
# Licences: every release file carries apps/veylo-flutter/assets/licenses/ (INDEX.txt lists them),
# and every release has veylo-<version>-third-party-sources.tar.gz (tools/licenses/).
# Every published file passes the privacy check below. Never settings, keys, local paths or source.
# A release is created as a draft, checked to hold every file, then published.
set -euo pipefail
REPO=${VEYLO_REPO:-Aleinto97/veylo-releases}
WIN_ASSET=veylo-windows-x64.zip
MAC_ASSET=veylo-macos-arm64.zip
APK_ASSET=veylo-android-arm64.apk
APK_ARMV7_ASSET=veylo-android-armv7.apk
publish=${VEYLO_PUBLISH:-1}
target_mode=${VEYLO_TARGET:-all}
case "$target_mode" in
    all|android|android-arm64|android-armv7|linux|windows|macos|sources|publish) ;;
    *) echo "Unknown VEYLO_TARGET: $target_mode (expected all, android, android-arm64, android-armv7, linux, windows, macos, sources or publish)" >&2; exit 1 ;;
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
SOURCES_ASSET="veylo-$version-third-party-sources.tar.gz"
licenses_src="$app/assets/licenses"
notes=${1:-"Veylo $version for Windows, macOS, Linux and Android."}
extra=()
if [ -n "${VEYLO_EXTRA_ASSETS:-}" ]; then
    for f in "$VEYLO_EXTRA_ASSETS"/*; do [ -f "$f" ] && extra+=("$f"); done
fi
if [ "$publish" = 1 ] && { [ "$target_mode" = all ] || [ "$target_mode" = publish ]; }; then
    existing_draft=$(gh release view "$tag" --repo "$REPO" --json isDraft -q .isDraft 2>/dev/null || true)
    if [ "$existing_draft" = "false" ]; then
        echo "$tag is already released: raise version in apps/veylo-flutter/pubspec.yaml first." >&2; exit 1
    elif [ "$existing_draft" = "true" ]; then
        echo "Removing stale draft release $tag before re-publishing..." >&2
        gh release delete "$tag" --repo "$REPO" --yes
    fi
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
if [ "$target_mode" != publish ] && [ "$target_mode" != sources ]; then
    [ -n "${VEYLO_FIREBASE_API_KEY:-}" ] || echo "note: no Firebase config; sign-in will be unavailable in this build" >&2
    [ -n "$VEYLO_SENTRY_DSN" ] || echo "note: no Sentry DSN; crash reporting will be inert in this build" >&2
fi

# Debug files (line tables) go to Sentry so crashes show file:line; skipped without a signed-in CLI.
# With VEYLO_SYMBOLS_DIR they are only collected there (CI uploads them in a step of its own).
upload_symbols() {
    if [ "${VEYLO_SENTRY_UPLOAD:-1}" = 0 ]; then echo "note: debug file upload skipped (VEYLO_SENTRY_UPLOAD=0)" >&2; return 0; fi
    if [ -n "${VEYLO_SYMBOLS_DIR:-}" ]; then
        local f n
        mkdir -p "$VEYLO_SYMBOLS_DIR"
        for f in "$@"; do
            n=$(find "$VEYLO_SYMBOLS_DIR" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')
            mkdir -p "$VEYLO_SYMBOLS_DIR/$n"
            cp -R "$f" "$VEYLO_SYMBOLS_DIR/$n/"
        done
        return 0
    fi
    if command -v sentry >/dev/null && { [ -n "${SENTRY_AUTH_TOKEN:-}" ] || sentry auth status >/dev/null 2>&1; }; then
        SENTRY_ORG="${SENTRY_ORG:-veylo-sza}" SENTRY_PROJECT="${SENTRY_PROJECT:-veylo-flutter}" \
            sentry debug-files upload "$@" || echo "warning: debug file upload to Sentry failed" >&2
    else
        echo "note: debug files not uploaded (sentry CLI not signed in)" >&2
    fi
}

picks() { "$py" "$root/tools/picks-ai/fetch.py" "$@"; }

# The licence set (apps/veylo-flutter/assets/licenses, listed in its INDEX.txt) is also a Flutter
# asset (the in-app licence page) and an APK asset (android/app/build.gradle.kts): bring the
# repo-root documents and the Rust crate notices up to date before anything is built.
sync_licenses() {
    local f
    for f in LICENSE PRIVACY.md THIRD_PARTY_LICENSES.md; do
        cmp -s "$root/$f" "$licenses_src/$f" || cp "$root/$f" "$licenses_src/$f"
    done
    if command -v cargo-about >/dev/null; then
        "$root/tools/licenses/rust-notices.sh" >/dev/null
    else
        echo "note: cargo-about not installed; THIRD_PARTY_RUST.html kept as committed (tools/licenses/rust-notices.sh)" >&2
    fi
    while IFS= read -r f; do
        f=${f%$'\r'}
        [ -z "$f" ] || [ -s "$licenses_src/$f" ] || { echo "Licence file $f (assets/licenses/INDEX.txt) is missing" >&2; exit 1; }
    done < "$licenses_src/INDEX.txt"
}

# Every licence file into a desktop bundle's licenses/ folder (plus any platform extras given).
licenses_into() {
    local dest="$1" f
    shift
    mkdir -p "$dest"
    while IFS= read -r f; do f=${f%$'\r'}; [ -z "$f" ] || cp "$licenses_src/$f" "$dest/"; done < "$licenses_src/INDEX.txt"
    for f in "$@"; do cp "$f" "$dest/"; done
}

# The LGPL libraries' corresponding source (tools/licenses/third-party-sources.txt): the exact
# upstream archives, verified, with the build scripts that made the prebuilt libraries.
build_sources() {
    local name="veylo-$version-third-party-sources"
    local dir="$work/sources/$name"
    mkdir -p "$dir/upstream"
    "$py" - "$root/tools/licenses/third-party-sources.txt" "$dir/upstream" "$dir/MANIFEST.txt" <<'PY'
import hashlib, os, sys, time, urllib.request
pins, dest, manifest = sys.argv[1:4]
rows = [l.split() for l in open(pins) if l.strip() and not l.startswith("#")]
with open(manifest, "w") as out:
    out.write("file  sha256  source\n")
    for name, sha, url in rows:
        path = os.path.join(dest, name)
        for attempt in range(4):
            try:
                req = urllib.request.Request(url, headers={"User-Agent": "veylo-release"})
                with urllib.request.urlopen(req, timeout=120) as r, open(path, "wb") as f:
                    while chunk := r.read(1 << 20):
                        f.write(chunk)
                break
            except OSError as e:
                if attempt == 3:
                    sys.exit(f"Couldn't download {name}: {e}")
                time.sleep(5 * (attempt + 1))
        got = hashlib.sha256(open(path, "rb").read()).hexdigest()
        if got != sha:
            sys.exit(f"{name}: SHA-256 {got}, expected {sha} (tools/licenses/third-party-sources.txt)")
        out.write(f"{name}  {sha}  {url}\n")
print(f"Third-party sources: {len(rows)} archives verified")
PY
    cp "$root/tools/licenses/SOURCES.md" "$root/tools/licenses/third-party-sources.txt" "$dir/"
    cp "$licenses_src/NATIVE-LIBRARIES.txt" "$licenses_src/COPYING.LGPLv3" "$licenses_src/COPYING.GPLv3" \
        "$licenses_src/COPYING.LGPLv2.1" "$dir/"
    tar -C "$work/sources" -czf "$stage/$SOURCES_ASSET" "$name"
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
            --build-name "$version" --build-number "$version_code" \
            --dart-define="VEYLO_RELEASE=veylo-flutter@$version"
    )
    for abi in "${abis[@]}"; do
        local out_asset="$APK_ASSET"
        [ "$abi" = armeabi-v7a ] && out_asset="$APK_ARMV7_ASSET"
        local flutter_apk="$app/build/app/outputs/flutter-apk/app-$abi-release.apk"
        [ -f "$flutter_apk" ] || { echo "Flutter produced no $flutter_apk" >&2; exit 1; }
        local built="$work/app-$abi-release.apk"
        slim_apk "$flutter_apk" "$built" "$abi"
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

# Native libraries still carrying debug sections (libflutter.so does: tens of MB) are stripped:
# their unstripped copies go to Sentry first, then the APK is rewritten with the stripped ones
# (same entry order and compression; the old signature dropped) and zipaligned, ready to sign.
slim_apk() {
    local in="$1" out="$2" abi="$3"
    local x="$work/slim-$abi"
    rm -rf "$x" && mkdir -p "$x/lib"
    "$py" - "$in" "$abi" "$x/lib" <<'PY'
import os, sys, zipfile
apk, abi, dest = sys.argv[1:4]
with zipfile.ZipFile(apk) as z:
    for n in z.namelist():
        if n.startswith(f"lib/{abi}/") and n.endswith(".so"):
            with open(os.path.join(dest, os.path.basename(n)), "wb") as f:
                f.write(z.read(n))
PY
    local so stripped=()
    for so in "$x/lib"/*.so; do
        if "$ndk_bin/llvm-readelf" -S "$so" | grep -q '\.debug_'; then
            upload_symbols "$so"
            "$ndk_bin/llvm-strip" --strip-debug "$so"
            stripped+=("$(basename "$so")")
        fi
    done
    echo "APK $abi: stripped ${stripped[*]:-nothing}"
    "$py" - "$in" "$abi" "$x/lib" "$x/unaligned.apk" <<'PY'
import os, re, sys, zipfile
src, abi, libs, dst = sys.argv[1:5]
sig = re.compile(r"META-INF/([^/]+\.(SF|RSA|DSA|EC)|MANIFEST\.MF)$")
with zipfile.ZipFile(src) as zin, zipfile.ZipFile(dst, "w") as zout:
    for info in zin.infolist():
        if sig.match(info.filename):
            continue
        data = zin.read(info.filename)
        if info.filename.startswith(f"lib/{abi}/") and info.filename.endswith(".so"):
            data = open(os.path.join(libs, os.path.basename(info.filename)), "rb").read()
        out = zipfile.ZipInfo(info.filename, info.date_time)
        out.compress_type = info.compress_type
        out.external_attr = info.external_attr
        zout.writestr(out, data, compress_type=info.compress_type)
PY
    # 16 KB page alignment for stored native libraries (Android 15+), 4 bytes for the rest.
    "$build_tools/zipalign" -f -P 16 4 "$x/unaligned.apk" "$out" 2>/dev/null \
        || "$build_tools/zipalign" -f -p 4 "$x/unaligned.apk" "$out"
    "$build_tools/zipalign" -c 4 "$out" >/dev/null
}

# The APK must carry the DX app's id and the release versionCode (so it updates DX installs) and
# this ABI's whole native stack: Flutter, the bridge, libmpv with its FFmpeg libraries (mpv-android,
# third_party/media_kit_libs_android_video) and media_kit's helper, and ONNX Runtime (Picks);
# a stripped libflutter.so; every licence (assets/licenses/); and DX's launcher component, so
# shortcuts to the DX install keep working.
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
    local manifest
    manifest=$("$build_tools/aapt2" dump xmltree --file AndroidManifest.xml "$apk")
    case "$manifest" in
        *'E: activity-alias'*'"dev.dioxus.main.MainActivity"'*) ;;
        *) echo "APK $abi: no dev.dioxus.main.MainActivity launcher alias (DX's shortcuts would break)" >&2; exit 1 ;;
    esac
    "$py" - "$apk" "$abi" "$licenses_src/INDEX.txt" <<'PY'
import sys, zipfile
apk, abi, index = sys.argv[1:4]
z = zipfile.ZipFile(apk)
names = set(z.namelist())
need = ["libflutter.so", "libapp.so", "libveylo_bridge.so", "libonnxruntime.so", "libmpv.so",
        "libmediakitandroidhelper.so", "libc++_shared.so"] + [
        f"lib{n}.so" for n in ("avcodec", "avdevice", "avfilter", "avformat", "avutil", "swresample", "swscale")]
missing = [n for n in need if f"lib/{abi}/{n}" not in names]
others = sorted({n.split("/")[1] for n in names if n.startswith("lib/") and n.count("/") >= 2} - {abi})
licences = [l.strip() for l in open(index) if l.strip()]
no_licence = [l for l in licences if f"assets/licenses/{l}" not in names]
if missing or others or no_licence:
    sys.exit(f"APK {abi}: missing {missing}, other ABIs {others}, licences missing {no_licence}")
flutter = z.getinfo(f"lib/{abi}/libflutter.so").file_size
if flutter >= 20 * 1024 * 1024:
    sys.exit(f"APK {abi}: libflutter.so is {flutter / 1048576:.1f} MB, not stripped")
print(f"APK {abi}: dev.veylo.dx with " + ", ".join(need) + f" (libflutter.so {flutter / 1048576:.1f} MB), {len(licences)} licence files")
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
    (cd "$app" && flutter build linux --release --build-name "$version" --build-number "$version_code" \
        --dart-define="VEYLO_RELEASE=veylo-flutter@$version")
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
    (cd "$app" && flutter build windows --release --build-name "$version" --build-number "$version_code" \
        --dart-define="VEYLO_RELEASE=veylo-flutter@$version")
    local win="$work/win"
    cp -r "$app/build/windows/x64/runner/Release" "$win"
    # DX's updater swaps the folder and starts veylo-dx.exe, and install.ps1's shortcuts point at it.
    mv "$win/veylo_flutter.exe" "$win/veylo-dx.exe"
    # The bridge and Flutter link the MSVC runtime dynamically: ship it (DX linked it statically),
    # from the redistributable folder of the Visual Studio that built them (VCToolsRedistDir),
    # never System32 (whatever this machine happens to have).
    local pf86 vswhere vs redist_ver crt
    pf86=$(printenv 'ProgramFiles(x86)' || echo 'C:\Program Files (x86)')
    vswhere="$(cygpath -u "$pf86")/Microsoft Visual Studio/Installer/vswhere.exe"
    vs=$("$vswhere" -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | tr -d '\r')
    [ -n "$vs" ] || { echo "No Visual Studio with the C++ tools (vswhere)" >&2; exit 1; }
    vs=$(cygpath -u "$vs")
    redist_ver=$(tr -d '[:space:]' < "$vs/VC/Auxiliary/Build/Microsoft.VCRedistVersion.default.txt")
    crt=$(find "$vs/VC/Redist/MSVC/$redist_ver/x64" -maxdepth 1 -type d -name 'Microsoft.VC*.CRT' | sort | tail -1)
    [ -n "$crt" ] || { echo "No Microsoft.VC*.CRT in $vs/VC/Redist/MSVC/$redist_ver/x64" >&2; exit 1; }
    for dll in msvcp140.dll vcruntime140.dll vcruntime140_1.dll; do cp "$crt/$dll" "$win/"; done
    echo "MSVC runtime $redist_ver from $(basename "$crt")"
    for f in veylo-dx.exe flutter_windows.dll veylo_bridge.dll libmpv-2.dll picks-ai/model.onnx; do
        [ -e "$win/$f" ] || { echo "The Windows bundle lacks $f" >&2; exit 1; }
    done
    printf '%s\n' "$version" > "$win/.veylo-bundle"
    # The Visual C++ redistributable's own licence text (tools/picks-ai/fetch.py keeps it).
    licenses_into "$win/licenses" "$root/apps/veylo-dx/picks-ai/windows-x64/Microsoft-VC-Redist-License.rtf"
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
    (cd "$app" && flutter build macos --release --build-name "$version" --build-number "$version_code" \
        --dart-define="VEYLO_RELEASE=veylo-flutter@$version")
    local built="$app/build/macos/Build/Products/Release/veylo_flutter.app"
    [ -d "$built" ] || { echo "Flutter produced no $built" >&2; exit 1; }
    # Installed as Veylo.app, where DX's updater, install.sh and this app's updater expect it.
    local bundle="$work/mac/Veylo.app"
    mkdir -p "$work/mac"
    ditto "$built" "$bundle"
    [ -f "$bundle/Contents/Frameworks/libveylo_bridge.dylib" ] && [ -f "$bundle/Contents/Resources/picks-ai/model.onnx" ] \
        || { echo "Veylo.app lacks the bridge or the Picks model" >&2; exit 1; }
    # Homebrew's libmpv and its libraries (macos/bundle-mpv.sh, an Xcode build phase).
    [ -f "$bundle/Contents/Frameworks/libmpv.2.dylib" ] && [ -d "$bundle/Contents/Resources/licenses/homebrew" ] \
        || { echo "Veylo.app lacks the bundled libmpv or its Homebrew licences" >&2; exit 1; }
    # Everything it loads travels inside it: nothing may point into Homebrew.
    local leak
    leak=$(find "$bundle/Contents" -type f \( -name '*.dylib' -o -perm -u+x \) -exec otool -L {} + 2>/dev/null | grep -E '/(opt/homebrew|usr/local)/' || true)
    [ -z "$leak" ] || { echo "Veylo.app links outside itself:" >&2; echo "$leak" >&2; exit 1; }
    # dyld refuses a library with the same LC_RPATH twice (dylibbundler's habit): none may have one.
    local dup lib
    for lib in "$bundle"/Contents/Frameworks/*.dylib; do
        dup=$(otool -l "$lib" | awk '/cmd LC_RPATH/{getline; getline; print $2}' | sort | uniq -d)
        [ -z "$dup" ] || { echo "$(basename "$lib") has a duplicate LC_RPATH ($dup): dyld won't load it" >&2; exit 1; }
    done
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
    # Unpack every archive that will be public and refuse if any of these is inside:
    # - a key from local settings.json / sync-key.json, your home path (not on CI's runners);
    # - the value of every secret named in VEYLO_PRIVACY_SECRETS that this step can see (CI
    #   passes GH_TOKEN, SENTRY_AUTH_TOKEN and the keystore password to its check);
    # - a PEM private key anywhere; someone's home folder path (/home/<user>/, /Users/<user>/,
    #   C:\Users\<user>\, except CI runners') in the files Veylo itself builds.
    # VEYLO_PRIVACY_REQUIRE_NEEDLES=1 (the publish job) fails when it has no secret to look for.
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
    if [ "${GITHUB_ACTIONS:-}" = true ]; then home=""; echo "Privacy check: CI runner, own home path not checked" >&2; fi
    "$py" - "$settings" "$sync_key" "$home" "$work/check" <<'PY'
import json, os, re, sys
settings, sync_key, home, folder = sys.argv[1:5]
needles = []
if os.path.isfile(settings):
    needles += [(v, "a key from local data") for k, v in json.load(open(settings)).items()
                if k in ("tmdb_key", "rd_key") and isinstance(v, str) and len(v) >= 8]
if os.path.isfile(sync_key):
    k = json.load(open(sync_key)).get("key")
    if isinstance(k, str) and len(k) >= 16:
        needles.append((k, "a key from local data"))
names = os.environ.get("VEYLO_PRIVACY_SECRETS", "GH_TOKEN SENTRY_AUTH_TOKEN VEYLO_KEYSTORE_PASS ANDROID_KEYSTORE_PASSWORD").split()
for n in names:
    v = os.environ.get(n, "")
    if len(v) >= 8:
        needles.append((v, f"the value of {n}"))
if home:
    needles.append((home, "your home folder path"))
print(f"Privacy check: {len(needles)} exact needles ({', '.join(sorted({w for _, w in needles})) or 'none'}), 4 patterns")
if not needles and os.environ.get("VEYLO_PRIVACY_REQUIRE_NEEDLES") == "1":
    sys.exit("Refusing to publish: the privacy check has no secret to look for (pass GH_TOKEN and the others to this step)")
# A real key, not the bare marker TLS libraries (mbedTLS in libmpv) carry to parse PEM files:
# the header must be followed by base64 key material.
private_key = re.compile(rb"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----\r?\n(?:[A-Za-z0-9+/=]{40,}\r?\n){2}")
# Home folder paths with the user's name, in UTF-8 and UTF-16 (Windows strings).
homes = [(b"/home/", b"/", {"runner"}), (b"/Users/", b"/", {"runner", "Shared"}),
         (b"C:\\Users\\", b"\\", {"runneradmin", "runner", "Public", "Default"})]
built = {"libveylo_bridge.so", "veylo_bridge.dll", "libveylo_bridge.dylib", "libapp.so", "app.so", "App",
         "veylo", "veylo-dx.exe", "veylo_flutter", ".veylo-bundle"}
text_ext = (".json", ".txt", ".md", ".plist", ".desktop", ".xml", ".html")
def home_paths(data):
    for prefix, sep, allowed in homes:
        for enc in ("utf-8", "utf-16-le"):
            p, s_ = prefix.decode().encode(enc), sep.decode().encode(enc)
            start = 0
            while (i := data.find(p, start)) >= 0:
                start = i + len(p)
                j = data.find(s_, start, start + 128 * len(s_))
                if j < 0:
                    continue
                try:
                    user = data[start:j].decode(enc)
                except UnicodeDecodeError:
                    continue
                if user and user not in allowed and re.fullmatch(r"[A-Za-z0-9._-]{1,64}", user):
                    return prefix.decode()
    return None
for dirpath, _, files in os.walk(folder):
    for name in files:
        path = os.path.join(dirpath, name)
        where = os.path.relpath(path, folder)
        data = open(path, "rb").read()
        for text, what in needles:
            if text.encode() in data or text.encode("utf-16-le") in data:
                hint = ""
                if what.startswith("your home") and name in ("libapp.so", "app.so", "App"):
                    hint = (" (Flutter keeps the absolute path of its generated plugin registrant in the Dart"
                            " snapshot: build from a checkout outside your home folder, or let release.yml build it)")
                sys.exit(f"Refusing to publish: {what} is inside {where}{hint}")
        if private_key.search(data):
            sys.exit(f"Refusing to publish: a private key is inside {where}")
        if name in built or name.endswith(text_ext):
            found = home_paths(data)
            if found:
                sys.exit(f"Refusing to publish: someone's home folder path ({found}<name>) is inside {where}")
print("Privacy check: no keys, secrets or local paths in the release files.")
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
    publish|sources) ;;
    *) sync_licenses ;;
esac

case "$target_mode" in
    sources) build_sources; single "$stage/$SOURCES_ASSET" ;;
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
        build_sources
        assets+=("$stage/$SOURCES_ASSET")
        for f in ${extra[@]+"${extra[@]}"}; do cp "$f" "$stage/"; assets+=("$stage/$(basename "$f")"); done
        ;;
    publish)
        [ "${#extra[@]}" -gt 0 ] || { echo "VEYLO_TARGET=publish requires VEYLO_EXTRA_ASSETS with built release files." >&2; exit 1; }
        assets=()
        for f in "${extra[@]}"; do cp "$f" "$stage/"; assets+=("$stage/$(basename "$f")"); done
        [ -f "$stage/$SOURCES_ASSET" ] || { echo "VEYLO_EXTRA_ASSETS lacks $SOURCES_ASSET (VEYLO_TARGET=sources)." >&2; exit 1; }
        ;;
esac

run_privacy_check "${assets[@]}"

# Publish SHA-256 checksums for every release asset so the in-app updater can verify downloads.
(cd "$stage" && printf '%s\0' "${assets[@]##*/}" | LC_ALL=C sort -z | xargs -0 sha256sum > "$stage/SHA256SUMS.txt")

cp "${assets[@]}" "$stage/SHA256SUMS.txt" "$out_dir/"
if [ "$publish" != 1 ]; then echo "Built $tag (not published): $out_dir"; exit 0; fi
# Tag the exact commit that was built (GITHUB_SHA on Actions, else local HEAD). A draft first:
# nobody (installers, in-app updates) sees the release until every file is up there.
target_sha=${GITHUB_SHA:-$(git -C "$root" rev-parse HEAD)}
gh release create "$tag" "${assets[@]}" "$stage/SHA256SUMS.txt" --repo "$REPO" --target "$target_sha" \
    --title "Veylo $version" --notes "$notes" --draft
uploaded=$(gh release view "$tag" --repo "$REPO" --json assets --jq '.assets[] | "\(.name) \(.size)"')
for f in "${assets[@]}" "$stage/SHA256SUMS.txt"; do
    want="$(basename "$f") $(wc -c < "$f" | tr -d ' ')"
    grep -qxF "$want" <<< "$uploaded" || {
        echo "The draft release $tag lacks $want (left as a draft; fix and publish it, or delete it)" >&2; exit 1; }
done
if [[ "$version" == *-* ]]; then
    gh release edit "$tag" --repo "$REPO" --draft=false --prerelease
    echo "Published pre-release $tag (Android versionCode $version_code)."
else
    gh release edit "$tag" --repo "$REPO" --draft=false --latest
    echo "Published $tag (Android versionCode $version_code): installs and in-app updates now get it."
fi
