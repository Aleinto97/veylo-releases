#!/usr/bin/env bash
# Build the Veylo app (apps/veylo: native Rust, egui) and publish it as a release of the public repo,
# where people install it (install.sh / install.ps1) and every installed copy (this app, the Flutter
# app 0.14.x and the older Dioxus app) finds its update.
#
#   tools/release.sh ["notes"]           build what this machine can (Android + this Linux), publish v<version>
#   VEYLO_PUBLISH=0 tools/release.sh     build only; the files stay in dist/ (or VEYLO_OUT)
#   VEYLO_TARGET=<target>                one target (default: all):
#       android-arm64 | android-armv7 | android (both)    unsigned-*.apk with VEYLO_SIGN=0
#       android-x86_64-test     debuggable emulator APK for CI, signed with a throwaway key, NEVER published
#       linux-x64 | linux-arm64 | linux (this machine's)   on Linux of that architecture
#       windows-x64 | windows   on Windows (Git Bash)      macos-arm64 | macos   on an Apple Silicon Mac
#       webos                   the package for LG televisions (tools/native/ipk.sh)
#       publish                 privacy check, SHA256SUMS.txt and the release, from the prebuilt files
#                               in VEYLO_EXTRA_ASSETS (.github/workflows/release.yml)
#
# GitHub Actions runs this on every push to main that raises [package] version in apps/veylo/Cargo.toml
# (.github/workflows/release.yml); it runs the same way here. File names and installed identity never
# change (installed copies look for exactly these):
#   veylo-android-arm64.apk / veylo-android-armv7.apk   dev.veylo.dx, versionCode major*10000+minor*100+patch,
#                                                        the release key, the dev.dioxus.main.MainActivity alias
#   veylo-windows-x64.zip    veylo-dx.exe + .veylo-bundle at the root
#   veylo-macos-arm64.zip    Veylo.app (dev.veylo.dx)
#   veylo-linux-{x64,arm64}.tar.gz   veylo/veylo + veylo/.veylo-bundle
#   veylo-webos.ipk          for LG televisions, which hear of it and take it through Developer Mode
#   SHA256SUMS.txt           "# Veylo <version>" and the checksum of every file above
#   SHA256SUMS.txt.sig       its signature (OpenSSH's): the in-app updater refuses a file that is not on
#                            a list with this version and this signature
# Every package is checked before it is written (tools/native/check.py): exactly the expected files,
# the binary of this version, no libraries the package does not ship, `--version` prints the version,
# nothing over 256 MiB; and every published file passes the privacy check (no keys, secrets, local
# paths or LAN addresses). A release is created as a draft, checked to hold every file, then published.
#
# Needs: Rust (the targets you build), Python 3, bsdtar (privacy check), gh (to publish);
# Android: see tools/native/apk.sh; Linux: binutils, pkg-config and ALSA headers (libasound2-dev);
# Windows: Git Bash and MSVC; macOS: Xcode command line tools.
#   VEYLO_CARGO        the cargo command (default cargo; e.g. "flock <lock> cargo"); CARGO_TARGET_DIR honoured
#   VEYLO_MAX_GLIBC    newest glibc the Linux binary may need (default 2.39: Ubuntu 24.04, as the
#                      release runners build it; a newer host's build fails the check on purpose)
#
# Signing: every published APK is signed with Veylo's release key, never kept in the repo. Android only
# updates an installed app from an APK signed with the same key, so it must never change:
#   VEYLO_KEYSTORE            the keystore (default ~/.config/veylo/release.jks, alias "veylo")
#   VEYLO_KEYSTORE_PASS       its password, or VEYLO_KEYSTORE_PASS_FILE (default ~/.config/veylo/release.pass)
#   VEYLO_SIGN=0              leave APKs as unsigned-<asset> (CI signs them in a separate job)
# The list of checksums is signed with a key of its own, whose public half is in the app (KEY in
# apps/veylo/src/updater/signed.rs) and in the installers; every installed copy knows only this one:
#   VEYLO_LIST_KEY            the private half (default ~/.config/veylo/release-sign, "ssh-keygen -t
#                             ed25519"). On Actions a job of its own signs, and the two files come in
#                             with the prebuilt ones.
# Built in (option_env!): VEYLO_FIREBASE_API_KEY / VEYLO_FIREBASE_PROJECT / VEYLO_GOOGLE_WEB_CLIENT
# (accounts), from the environment or ~/.config/veylo/firebase.env; VEYLO_RELEASE_BUILD=1 marks a
# release build (the app offers updates only then).
set -euo pipefail
. "$(dirname "$0")/native/common.sh"
REPO=${VEYLO_REPO:-Aleinto97/veylo-releases}
WIN_ASSET=veylo-windows-x64.zip
MAC_ASSET=veylo-macos-arm64.zip
APK_ASSET=veylo-android-arm64.apk
APK_ARMV7_ASSET=veylo-android-armv7.apk
APK_TEST_ASSET=veylo-android-x86_64-test.apk
LINUX_X64_ASSET=veylo-linux-x64.tar.gz
LINUX_ARM64_ASSET=veylo-linux-arm64.tar.gz
WEBOS_ASSET=veylo-webos.ipk
RELEASE_ASSETS=("$APK_ASSET" "$APK_ARMV7_ASSET" "$WIN_ASSET" "$MAC_ASSET" "$LINUX_X64_ASSET" "$LINUX_ARM64_ASSET" "$WEBOS_ASSET")
LIST=SHA256SUMS.txt
# macOS the app (and install.sh) supports: the same floor as the Flutter release.
MIN_MACOS=15.0
publish=${VEYLO_PUBLISH:-1}
target_mode=${VEYLO_TARGET:-all}
case "$target_mode" in
    linux)
        case "$(uname -m)" in
            x86_64|amd64) target_mode=linux-x64 ;;
            aarch64|arm64) target_mode=linux-arm64 ;;
            *) echo "Unsupported Linux architecture: $(uname -m)" >&2; exit 1 ;;
        esac ;;
    windows) target_mode=windows-x64 ;;
    macos) target_mode=macos-arm64 ;;
esac
case "$target_mode" in
    all|android|android-arm64|android-armv7|android-x86_64-test|linux-x64|linux-arm64|windows-x64|macos-arm64|webos|publish) ;;
    sources) echo "VEYLO_TARGET=sources is gone: the native app ships no (L)GPL libraries, so there is no source archive." >&2; exit 1 ;;
    *) echo "Unknown VEYLO_TARGET: $target_mode (all, android, android-arm64, android-armv7, android-x86_64-test, linux[-x64|-arm64], windows[-x64], macos[-arm64], webos or publish)" >&2; exit 1 ;;
esac
out_dir=${VEYLO_OUT:-$root/dist}
tag="v$version"
notes=${1:-"Veylo $version for Windows, macOS, Linux, Android and LG televisions."}
extra=() signed_list=
if [ -n "${VEYLO_EXTRA_ASSETS:-}" ]; then
    for f in "$VEYLO_EXTRA_ASSETS"/*; do
        case "$(basename "$f")" in
            "$LIST") signed_list=$f ;;
            "$LIST.sig") ;;
            *) [ -f "$f" ] && extra+=("$f") ;;
        esac
    done
fi
if [ "$publish" = 1 ] && { [ "$target_mode" = all ] || [ "$target_mode" = publish ]; }; then
    existing_draft=$(gh release view "$tag" --repo "$REPO" --json isDraft -q .isDraft 2>/dev/null || true)
    if [ "$existing_draft" = "false" ]; then
        echo "$tag is already released: raise [package] version in apps/veylo/Cargo.toml first (tools/bump-version.sh)." >&2; exit 1
    elif [ "$existing_draft" = "true" ]; then
        echo "Removing stale draft release $tag before re-publishing..." >&2
        gh release delete "$tag" --repo "$REPO" --yes
    fi
fi

work=$(mktemp -d)
stage="$work/stage"
trap 'rm -rf -- "${work:?}"' EXIT
mkdir -p "$stage" "$out_dir"

# Accounts are compiled in from the owner's local config when the environment doesn't carry them
# (CI passes secrets); without it the build just has no Account section. Never printed.
if [ -z "${VEYLO_FIREBASE_API_KEY:-}" ] && [ -r "$HOME/.config/veylo/firebase.env" ]; then
    set -a; . "$HOME/.config/veylo/firebase.env"; set +a
fi
export VEYLO_RELEASE_BUILD=1
if [ "$target_mode" != publish ]; then
    [ -n "${VEYLO_FIREBASE_API_KEY:-}" ] || echo "note: no Firebase config; sign-in will be unavailable in this build" >&2
fi

picks() { "$py" "$root/tools/picks-ai/fetch.py" "$@" >/dev/null; }

# Picks files into <dest> (model beside, runtime in runtime/), straight from apps/veylo/picks-ai
# (not build.rs's copy in target/, which a cached build may have skipped).
picks_into() {   # $1 dest, $2 picks target, $3 runtime files...
    local dest=$1 target=$2 f
    shift 2
    mkdir -p "$dest/runtime"
    for f in model.onnx tokenizer.json LICENSE NOTICE; do cp "$app/picks-ai/model/$f" "$dest/$f"; done
    for f in "$@"; do cp "$app/picks-ai/$target/$f" "$dest/runtime/$f"; done
}
picks_expected() {   # $1 prefix, $2 runtime files...
    local prefix=$1 f
    shift
    for f in model.onnx tokenizer.json LICENSE NOTICE; do echo "$prefix/$f"; done
    for f in "$@"; do echo "$prefix/runtime/$f"; done
}
licences_expected() {   # $1 prefix
    local n list
    IFS=, read -r -a list <<< "$(check licences names)"
    for n in "${list[@]}"; do echo "$1/$n"; done
}
cargo_app() {   # [extra rustflags...] -- cargo args...
    local flags=("${remap_flags[@]}")
    while [ "$1" != -- ]; do flags+=("$1"); shift; done
    shift
    (cd "$app" && unset RUSTFLAGS && CARGO_ENCODED_RUSTFLAGS=$(encode_rustflags "${flags[@]}") "${cargo_cmd[@]}" "$@")
}
# Bash 3.2 (macOS's /bin/bash) has no mapfile: lines_into <array name> < <(command).
lines_into() { local line; eval "$1=()"; while IFS= read -r line; do eval "$1+=(\"\$line\")"; done; }
strip_debug() {   # $1 in, $2 out
    if command -v strip >/dev/null; then strip --strip-debug -o "$2" "$1"; else objcopy --strip-debug "$1" "$2"; fi
}

# --- Linux ---------------------------------------------------------------------------------------
# veylo/{veylo, .veylo-bundle, icons/, picks-ai/, licenses/}: install.sh and the in-app updater
# take exactly this folder.
build_linux() {   # $1 x64|arm64
    local arch=$1 machine picks_target asset
    machine=$(uname -m)
    case "$arch" in
        x64) asset=$LINUX_X64_ASSET; picks_target=linux-x64; [[ "$machine" =~ ^(x86_64|amd64)$ ]] || { echo "Build linux-x64 on an x86_64 Linux machine." >&2; exit 1; } ;;
        arm64) asset=$LINUX_ARM64_ASSET; picks_target=linux-aarch64; [[ "$machine" =~ ^(aarch64|arm64)$ ]] || { echo "Build linux-arm64 on an ARM64 Linux machine." >&2; exit 1; } ;;
    esac
    [ "$host_os" = Linux ] || { echo "Build Linux packages on Linux." >&2; exit 1; }
    picks "$picks_target"
    cargo_app -- build --release --locked --bin veylo
    local bin="$target_dir/release/veylo"
    local bundle="$work/linux/veylo"
    rm -rf "$work/linux"
    mkdir -p "$bundle/icons"
    strip_debug "$bin" "$bundle/veylo"
    chmod 755 "$bundle/veylo"
    printf '%s\n' "$version" > "$bundle/.veylo-bundle"
    cp "$root/branding/veylo-icon.png" "$bundle/icons/veylo.png"
    cp "$root/branding/veylo-icon.svg" "$bundle/icons/veylo.svg"
    local runtime=(libonnxruntime.so LICENSE ThirdPartyNotices.txt)
    picks_into "$bundle/picks-ai" "$picks_target" "${runtime[@]}"
    check licences copy "$bundle/licenses"
    lines_into expected < <(printf '%s\n' veylo .veylo-bundle icons/veylo.png icons/veylo.svg
        picks_expected picks-ai "${runtime[@]}"; licences_expected licenses)
    check tree "$bundle" "${expected[@]}"
    check elf "$bundle/veylo" --no-debug --max-glibc "${VEYLO_MAX_GLIBC:-2.39}" --contains "$version_marker" \
        --needed libc.so.6,libm.so.6,libgcc_s.so.1,libasound.so.2,libdl.so.2,libpthread.so.0,librt.so.1,ld-linux-x86-64.so.2,ld-linux-aarch64.so.1
    check run-version "$bundle/veylo" "$version"
    tar -C "$work/linux" -czf "$stage/$asset" veylo
    # One top-level folder, veylo/, nothing beside it.
    tar -tzf "$stage/$asset" | awk -F/ '$1 != "veylo" {bad=1} END {exit bad}' \
        || { echo "$asset holds files outside veylo/" >&2; exit 1; }
    built_assets=("$stage/$asset")
}

# --- Windows -------------------------------------------------------------------------------------
# veylo-dx.exe (the name every installed copy restarts and every shortcut points at) and .veylo-bundle
# at the root; the C runtime is linked in, so only ONNX Runtime's own copy rides in picks-ai/runtime/.
build_windows() {
    [ "$host_os" = Windows ] || { echo "Build the Windows package on Windows (Git Bash)." >&2; exit 1; }
    picks windows-x64
    # CARGO_ENCODED_RUSTFLAGS replaces apps/veylo/.cargo/config.toml's flags: keep the static CRT here.
    cargo_app -C target-feature=+crt-static -- build --release --locked --bin veylo
    local rel="$target_dir/release"
    local win="$work/win"
    rm -rf "$win"
    mkdir -p "$win"
    cp "$rel/veylo.exe" "$win/veylo-dx.exe"
    printf '%s\n' "$version" > "$win/.veylo-bundle"
    local runtime=(onnxruntime.dll msvcp140.dll msvcp140_1.dll vcruntime140.dll vcruntime140_1.dll
        Microsoft-VC-Redist-License.rtf LICENSE ThirdPartyNotices.txt)
    picks_into "$win/picks-ai" windows-x64 "${runtime[@]}"
    check licences copy "$win/licenses"
    lines_into expected < <(printf '%s\n' veylo-dx.exe .veylo-bundle
        picks_expected picks-ai "${runtime[@]}"; licences_expected licenses)
    check tree "$win" "${expected[@]}"
    # Load-time imports: only what every Windows has (no VC++ runtime, no Media Foundation, which
    # N editions lack, no codec or GL libraries); the player opens those at run time.
    # d3dcompiler_47.dll is allowed: the Direct3D 12 renderer imports it and Windows 10/11 ship it.
    check pe "$win/veylo-dx.exe" --gui --contains "$version_marker" \
        --deny-import 'vcruntime.*\.dll,msvcp.*\.dll,api-ms-win-crt-.*\.dll,ucrtbase\.dll,mfplat\.dll,mf\.dll,mfreadwrite\.dll,onnxruntime\.dll,libegl\.dll,libglesv2\.dll,av(codec|format|util).*\.dll,libmpv.*\.dll'
    check run-version "$win/veylo-dx.exe" "$version"
    "$py" - "$win" "$stage/$WIN_ASSET" <<'PY'
import os, sys, zipfile
src, dst = sys.argv[1:3]
with zipfile.ZipFile(dst, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for dirpath, dirs, files in os.walk(src):
        dirs.sort()
        for name in sorted(files):
            path = os.path.join(dirpath, name)
            z.write(path, os.path.relpath(path, src).replace(os.sep, "/"))
PY
    built_assets=("$stage/$WIN_ASSET")
}

# --- macOS ---------------------------------------------------------------------------------------
# Veylo.app (dev.veylo.dx) at the zip root, signed ad hoc after its last change.
build_macos() {
    [ "$host_os" = Darwin ] && [ "$(uname -m)" = arm64 ] || { echo "Build the macOS app on an Apple Silicon Mac." >&2; exit 1; }
    picks macos-arm64
    MACOSX_DEPLOYMENT_TARGET=$MIN_MACOS cargo_app -- build --release --locked --bin veylo
    local bin="$target_dir/release/veylo"
    local bundle="$work/mac/Veylo.app"
    rm -rf "$work/mac"
    local c="$bundle/Contents"
    mkdir -p "$c/MacOS" "$c/Resources"
    cp "$bin" "$c/MacOS/veylo"
    chmod 755 "$c/MacOS/veylo"
    sed -e "s/@VERSION@/$version/g" -e "s/@MIN_MACOS@/$MIN_MACOS/g" "$app/macos/Info.plist" > "$c/Info.plist"
    plutil -lint "$c/Info.plist" >/dev/null
    "$py" - "$c/Info.plist" "$version" <<'PY'
import plistlib, sys
p = plistlib.load(open(sys.argv[1], "rb"))
want = {"CFBundleIdentifier": "dev.veylo.dx", "CFBundleExecutable": "veylo", "CFBundleName": "Veylo",
        "CFBundleShortVersionString": sys.argv[2], "CFBundlePackageType": "APPL"}
bad = {k: p.get(k) for k, v in want.items() if p.get(k) != v}
schemes = {s for t in p.get("CFBundleURLTypes", []) for s in t.get("CFBundleURLSchemes", [])}
if bad or not {"stremio", "veylo"} <= schemes or "@" in plistlib.dumps(p).decode():
    sys.exit(f"Info.plist is wrong: {bad}, URL schemes {sorted(schemes)}")
PY
    local iconset="$work/veylo.iconset" size
    mkdir -p "$iconset"
    for size in 16 32 128 256 512; do
        sips -z $size $size "$root/branding/veylo-icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
        sips -z $((size * 2)) $((size * 2)) "$root/branding/veylo-icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns "$iconset" -o "$c/Resources/veylo.icns"
    local runtime=(libonnxruntime.dylib LICENSE ThirdPartyNotices.txt)
    picks_into "$c/Resources/picks-ai" macos-arm64 "${runtime[@]}"
    # ONNX Runtime is opened by path (picks_ai.rs): its own install name only has to be valid.
    install_name_tool -id @loader_path/libonnxruntime.dylib "$c/Resources/picks-ai/runtime/libonnxruntime.dylib"
    check licences copy "$c/Resources/licenses"
    lines_into expected < <(printf '%s\n' Contents/Info.plist Contents/MacOS/veylo Contents/Resources/veylo.icns
        picks_expected Contents/Resources/picks-ai "${runtime[@]}"; licences_expected Contents/Resources/licenses)
    check tree "$bundle" "${expected[@]}"
    # Nothing it loads may live outside the system (Homebrew is not on other Macs).
    local leak
    leak=$(otool -L "$c/MacOS/veylo" | tail -n +2 | awk '{print $1}' | grep -Ev '^(/usr/lib/|/System/Library/)' || true)
    [ -z "$leak" ] || { echo "veylo links outside the system: $leak" >&2; exit 1; }
    local minos
    minos=$(otool -l "$c/MacOS/veylo" | awk '/LC_BUILD_VERSION/{f=1} f && $1=="minos"{print $2; exit}')
    "$py" -c 'import sys; a,b=(tuple(int(x) for x in v.split(".")) for v in sys.argv[1:3]); sys.exit(a > b)' "${minos:-99}" "$MIN_MACOS" \
        || { echo "veylo needs macOS ${minos:-?}, above the $MIN_MACOS the app promises" >&2; exit 1; }
    grep -qF "$version_marker" "$c/MacOS/veylo" || { echo "Contents/MacOS/veylo is not the $version binary" >&2; exit 1; }
    # Ad hoc signatures (Apple Silicon runs only signed code): the library first, then the bundle.
    # No hardened runtime: library validation would refuse the ad hoc ONNX Runtime.
    # Microsoft's own timestamped signature goes first: replacing it in place compares the
    # runner's clock with that timestamp and fails on a few minutes of skew.
    codesign --remove-signature "$c/Resources/picks-ai/runtime/libonnxruntime.dylib"
    codesign --force --sign - "$c/Resources/picks-ai/runtime/libonnxruntime.dylib"
    codesign --force --sign - "$bundle"
    codesign --verify --deep --strict "$bundle"
    check run-version "$c/MacOS/veylo" "$version"
    ditto -c -k --sequesterRsrc --keepParent "$bundle" "$stage/$MAC_ASSET"
    "$py" - "$stage/$MAC_ASSET" <<'PY'
import sys, zipfile
names = zipfile.ZipFile(sys.argv[1]).namelist()
bad = [n for n in names if not n.startswith("Veylo.app/")]
if bad or "Veylo.app/Contents/MacOS/veylo" not in names:
    sys.exit(f"{sys.argv[1]}: entries outside Veylo.app/ {bad[:5]}, or no Contents/MacOS/veylo")
PY
    built_assets=("$stage/$MAC_ASSET")
}

# --- Android -------------------------------------------------------------------------------------
android_tools() {
    local sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
    local bt="$sdk/build-tools/${BUILD_TOOLS_VERSION:-}"
    [ -n "${BUILD_TOOLS_VERSION:-}" ] || bt=$(find "$sdk/build-tools" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | tail -1)
    apksigner="$bt/apksigner"; zipalign="$bt/zipalign"
    [ -x "$apksigner" ] && [ -x "$zipalign" ] || { echo "No apksigner/zipalign in $bt (ANDROID_HOME, BUILD_TOOLS_VERSION)" >&2; exit 1; }
}
setup_keystore() {
    keystore=${VEYLO_KEYSTORE:-$HOME/.config/veylo/release.jks}
    [ -f "$keystore" ] || { echo "No release key at $keystore (VEYLO_KEYSTORE): without it the APK can't update installed copies." >&2; exit 1; }
    pass_file="$work/keystore.pass"
    ( umask 077
      if [ -n "${VEYLO_KEYSTORE_PASS:-}" ]; then printf '%s' "$VEYLO_KEYSTORE_PASS" > "$pass_file"
      else cp "${VEYLO_KEYSTORE_PASS_FILE:-$HOME/.config/veylo/release.pass}" "$pass_file"; fi )
}
sign_apk() {   # $1 unsigned, $2 out, $3 keystore, $4 alias, $5 password file
    # PKCS12: the key's password is the keystore's. v4 off: it would need a .idsig beside the APK.
    "$apksigner" sign --ks "$3" --ks-key-alias "$4" --ks-pass "file:$5" --v4-signing-enabled false --out "$2" "$1"
    "$apksigner" verify --print-certs "$2" | grep 'SHA-256' | sed "s/^/$(basename "$2") /"
    "$zipalign" -c -P 16 4 "$2" >/dev/null || { echo "$(basename "$2"): signing broke the 16 KB alignment" >&2; exit 1; }
    [ ! -e "$2.idsig" ] || { echo "apksigner wrote a v4 signature file" >&2; exit 1; }
    check signed-apk "$2"
}
build_android() {   # variants: arm64 armv7 x86_64-test
    android_tools
    local v asset
    rm -rf "$work/apk"
    "$root/tools/native/apk.sh" "$work/apk" "$@"
    built_assets=()
    for v in "$@"; do
        case "$v" in
            arm64) asset=$APK_ASSET ;;
            armv7) asset=$APK_ARMV7_ASSET ;;
            x86_64-test) asset=$APK_TEST_ASSET ;;
        esac
        if [ "$v" = x86_64-test ]; then
            # Never the release key: the emulator only needs some signature.
            ( umask 077; printf '%s' "veylo-ci-test" > "$work/test.pass" )
            [ -f "$work/test.jks" ] || keytool -genkeypair -keystore "$work/test.jks" -storetype PKCS12 -alias test \
                -keyalg RSA -keysize 2048 -validity 3650 -dname "CN=Veylo CI test key" \
                -storepass "veylo-ci-test" -keypass "veylo-ci-test" >/dev/null 2>&1
            sign_apk "$work/apk/unsigned-$asset" "$stage/$asset" "$work/test.jks" test "$work/test.pass"
        elif [ "${VEYLO_SIGN:-1}" = 0 ]; then
            cp "$work/apk/unsigned-$asset" "$stage/unsigned-$asset"
            asset="unsigned-$asset"
        else
            sign_apk "$work/apk/unsigned-$asset" "$stage/$asset" "$keystore" veylo "$pass_file"
        fi
        built_assets+=("$stage/$asset")
    done
}

run_privacy_check() {
    command -v bsdtar >/dev/null || { echo "The privacy check needs bsdtar (libarchive-tools)" >&2; exit 1; }
    rm -rf "$work/check"
    mkdir -p "$work/check"
    local f name
    for f in "$@"; do
        name=$(basename "$f")
        mkdir -p "$work/check/$name"
        bsdtar -xf "$f" -C "$work/check/$name"
        # (An .ipk holds two archives.)
        for inner in "$work/check/$name"/{control,data}.tar.gz; do
            if [ -f "$inner" ]; then
                mkdir "${inner%.tar.gz}"
                bsdtar -xf "$inner" -C "${inner%.tar.gz}"
                rm "$inner"
            fi
        done
    done
    # Your own e-mail address, looked for too when you build here (never on CI).
    if [ "${GITHUB_ACTIONS:-}" != true ] && [ -z "${VEYLO_PRIVACY_NEEDLES:-}" ]; then
        VEYLO_PRIVACY_NEEDLES=$(git -C "$root" config user.email 2>/dev/null || true)
        export VEYLO_PRIVACY_NEEDLES
    fi
    check privacy "$work/check"
    check size "$@"
}

# One target (a release.yml job): checked here when bsdtar is around (the publish job checks every
# file again before anything goes out).
single() {
    if command -v bsdtar >/dev/null; then run_privacy_check "$@"; else echo "note: no bsdtar; the publish step runs the privacy check" >&2; fi
    for f in "$@"; do cp "$f" "$out_dir/"; echo "Built $(basename "$f") ($version, versionCode $version_code): $out_dir/$(basename "$f")"; done
    exit 0
}

# Every licence file must be there before anything is built.
check licences names >/dev/null

case "$target_mode" in
    android|android-arm64|android-armv7)
        if [ "${VEYLO_SIGN:-1}" != 0 ]; then setup_keystore; fi
        case "$target_mode" in
            android) build_android arm64 armv7 ;;
            android-arm64) build_android arm64 ;;
            android-armv7) build_android armv7 ;;
        esac
        single "${built_assets[@]}" ;;
    android-x86_64-test) build_android x86_64-test; single "${built_assets[@]}" ;;
    linux-x64) build_linux x64; single "${built_assets[@]}" ;;
    linux-arm64) build_linux arm64; single "${built_assets[@]}" ;;
    windows-x64) build_windows; single "${built_assets[@]}" ;;
    macos-arm64) build_macos; single "${built_assets[@]}" ;;
    webos) "$root/tools/native/ipk.sh" "$stage"; single "$stage/$WEBOS_ASSET" ;;
    all)
        # Android and this Linux here; the others, built on their own systems, come in through
        # VEYLO_EXTRA_ASSETS.
        setup_keystore
        build_android arm64 armv7
        assets=("${built_assets[@]}")
        if [ "$host_os" = Linux ]; then
            case "$(uname -m)" in x86_64|amd64) build_linux x64 ;; *) build_linux arm64 ;; esac
            assets+=("${built_assets[@]}")
        fi
        for f in ${extra[@]+"${extra[@]}"}; do cp "$f" "$stage/"; assets+=("$stage/$(basename "$f")"); done
        ;;
    publish)
        [ "${#extra[@]}" -gt 0 ] || { echo "VEYLO_TARGET=publish requires VEYLO_EXTRA_ASSETS with built release files." >&2; exit 1; }
        assets=()
        for f in "${extra[@]}"; do cp "$f" "$stage/"; assets+=("$stage/$(basename "$f")"); done
        ;;
esac

# Exactly the release files: every platform, nothing unsigned, no test build.
names=()
for f in "${assets[@]}"; do names+=("$(basename "$f")"); done
for a in "${RELEASE_ASSETS[@]}"; do
    printf '%s\n' "${names[@]}" | grep -qxF "$a" || { echo "Refusing to publish: $a is missing" >&2; exit 1; }
done
for n in "${names[@]}"; do
    printf '%s\n' "${RELEASE_ASSETS[@]}" | grep -qxF "$n" || { echo "Refusing to publish: $n is not a release file" >&2; exit 1; }
done
check signed-apk "$stage/$APK_ASSET" "$stage/$APK_ARMV7_ASSET"
run_privacy_check "${assets[@]}"

# The version and the SHA-256 of every release file: the in-app updater and the installers verify
# downloads with it. (release.yml, job sign-list, writes the same; a signature is for these very bytes.)
list="$stage/$LIST"
(echo "# Veylo $version"; cd "$stage"; printf '%s\0' "${assets[@]##*/}" | LC_ALL=C sort -z | xargs -0 sha256sum) > "$list"
[ "$(wc -l < "$list")" -eq $((${#RELEASE_ASSETS[@]} + 1)) ] || { echo "$LIST is incomplete" >&2; exit 1; }
list_key=${VEYLO_LIST_KEY:-$HOME/.config/veylo/release-sign}
if [ -n "$signed_list" ]; then
    cmp "$signed_list" "$list" >&2 || { echo "Refusing to publish: the signed $LIST is not the one of these files" >&2; exit 1; }
    cp "$signed_list.sig" "$list.sig"
elif [ -r "$list_key" ]; then
    ssh-keygen -q -Y sign -f "$list_key" -n veylo-release "$list"
fi
files=("${assets[@]}" "$list")
if [ -f "$list.sig" ]; then
    # With the key that the installed copies have.
    echo "veylo ssh-ed25519 $(sed -n 's/^pub const KEY: &str = "\(.*\)";$/\1/p' "$app/src/updater/signed.rs")" > "$work/signers"
    ssh-keygen -q -Y verify -f "$work/signers" -I veylo -n veylo-release -s "$list.sig" < "$list" \
        || { echo "Refusing to publish: no installed copy would accept this signature" >&2; exit 1; }
    files+=("$list.sig")
elif [ "$publish" = 1 ]; then
    echo "Refusing to publish: $LIST is not signed, and no installed copy would take the update (VEYLO_LIST_KEY)" >&2; exit 1
else
    echo "note: $LIST is not signed (no VEYLO_LIST_KEY)" >&2
fi

cp "${files[@]}" "$out_dir/"
if [ "$publish" != 1 ]; then echo "Built $tag (not published): $out_dir"; exit 0; fi
# Tag the exact commit that was built (GITHUB_SHA on Actions, else local HEAD). A draft first:
# nobody (installers, in-app updates) sees the release until every file is up there.
target_sha=${GITHUB_SHA:-$(git -C "$root" rev-parse HEAD)}
gh release create "$tag" "${files[@]}" --repo "$REPO" --target "$target_sha" \
    --title "Veylo $version" --notes "$notes" --draft
uploaded=$(gh release view "$tag" --repo "$REPO" --json assets --jq '.assets[] | "\(.name) \(.size)"')
for f in "${files[@]}"; do
    want="$(basename "$f") $(wc -c < "$f" | tr -d ' ')"
    grep -qxF "$want" <<< "$uploaded" || {
        echo "The draft release $tag lacks $want (left as a draft; fix and publish it, or delete it)" >&2; exit 1; }
done
if [[ "$version" == *-* ]]; then
    gh release edit "$tag" --repo "$REPO" --draft=false --prerelease
    echo "Published pre-release $tag (Android versionCode $version_code): installed copies don't see it."
else
    # The latest is the highest version, not the last to come out: a run that waited long for a
    # machine, or was started again, must not put its version above a newer one.
    highest=$({ gh release list --repo "$REPO" --exclude-drafts --exclude-pre-releases --json tagName --jq '.[].tagName'; echo "$tag"; } | sort -V | tail -1)
    if [ "$highest" = "$tag" ]; then
        gh release edit "$tag" --repo "$REPO" --draft=false --latest
        echo "Published $tag (Android versionCode $version_code): installs and in-app updates now get it."
    else
        gh release edit "$tag" --repo "$REPO" --draft=false --latest=false
        echo "Published $tag; $highest stays the latest."
    fi
fi
