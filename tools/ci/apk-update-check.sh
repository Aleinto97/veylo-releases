#!/usr/bin/env bash
# Will Android install <new.apk> as an UPDATE of <published.apk>, keeping the app's data?
#   tools/ci/apk-update-check.sh <published.apk> <new.apk>
#
# Checks: same package (dev.veylo.dx); higher versionCode; minSdk not raised past the published
# one; same native ABI; the launcher alias home-screen and TV shortcuts point at
# (dev.dioxus.main.MainActivity) still exists; no sharedUserId change; 16 KB zip alignment; the
# published APK is v2/v3-signed. If <new.apk> is signed, both must carry the same certificate
# (release.yml runs this after signing). If it is unsigned (ci.yml), a copy is signed with a
# throwaway key to prove apksigner accepts it, and the certificate comparison is left to release.yml.
# Needs ANDROID_HOME with build-tools (BUILD_TOOLS_VERSION, default 36.0.0) and a JDK (keytool).
set -euo pipefail
published=$1 new=$2
bt="${ANDROID_HOME:?ANDROID_HOME}/build-tools/${BUILD_TOOLS_VERSION:-36.0.0}"
aapt2="$bt/aapt2" apksigner="$bt/apksigner" zipalign="$bt/zipalign"
fail() { echo "::error::$(basename "$new") cannot replace $(basename "$published"): $*"; exit 1; }
field() { sed -n "s/.* $2='\([^']*\)'.*/\1/p" <<<"$1" | head -1; }
badge_pub=$("$aapt2" dump badging "$published")
badge_new=$("$aapt2" dump badging "$new")
pkg_pub=$(grep '^package:' <<<"$badge_pub"); pkg_new=$(grep '^package:' <<<"$badge_new")
name_pub=$(field "$pkg_pub" name) name_new=$(field "$pkg_new" name)
code_pub=$(field "$pkg_pub" versionCode) code_new=$(field "$pkg_new" versionCode)
min_sdk() { sed -n "s/^\(min\)\{0,1\}[sS]dkVersion:'\([0-9]*\)'.*/\2/p" <<<"$1" | head -1; }
sdk_pub=$(min_sdk "$badge_pub") sdk_new=$(min_sdk "$badge_new")
abi_pub=$(sed -n 's/^native-code: //p' <<<"$badge_pub") abi_new=$(sed -n 's/^native-code: //p' <<<"$badge_new")
echo "published: $name_pub versionCode $code_pub minSdk $sdk_pub abi $abi_pub"
echo "new:       $name_new versionCode $code_new minSdk $sdk_new abi $abi_new"
[ "$name_new" = "$name_pub" ] || fail "package $name_new, installed copies are $name_pub"
[ "$name_new" = dev.veylo.dx ] || fail "package must stay dev.veylo.dx"
# Between releases the branch carries the published version (versionCode equal): ci.yml sets
# ALLOW_SAME_VERSION=1 so that is not a failure there. A lower one always is; release.yml is strict.
if [ "${ALLOW_SAME_VERSION:-0}" = 1 ] && [ "${code_new:-0}" -eq "${code_pub:-0}" ]; then
  echo "versionCode $code_new equals the published one: fine between releases (a release must raise it)"
else
  [ "${code_new:-0}" -gt "${code_pub:-0}" ] || fail "versionCode $code_new is not above the published $code_pub (Android refuses a downgrade)"
fi
[ "${sdk_new:-99}" -le "${sdk_pub:-0}" ] || fail "minSdk $sdk_new is above the published $sdk_pub: some installed devices could not update"
[ "$abi_new" = "$abi_pub" ] || fail "native ABI $abi_new differs from the published $abi_pub"
manifest_new=$("$aapt2" dump xmltree --file AndroidManifest.xml "$new")
grep -q 'dev.dioxus.main.MainActivity' <<<"$manifest_new" || fail "no dev.dioxus.main.MainActivity alias: home-screen shortcuts would break"
for f in sharedUserId; do
    a=$("$aapt2" dump xmltree --file AndroidManifest.xml "$published" | grep -c "$f" || true)
    b=$(grep -c "$f" <<<"$manifest_new" || true)
    [ "$a" = "$b" ] || fail "$f differs (Android refuses that update)"
done
"$zipalign" -c -P 16 4 "$new" >/dev/null || fail "not zip-aligned to 16 KB"

certs() { "$apksigner" verify --print-certs -v "$1" 2>/dev/null; }
schemes() { grep -E '^Verified using v[23] scheme .*: true' <<<"$1" | wc -l; }
digest() { sed -n 's/^Signer #1 certificate SHA-256 digest: //p' <<<"$1" | head -1; }
pub_v=$(certs "$published") || fail "the published APK does not verify"
[ "$(schemes "$pub_v")" -ge 1 ] || fail "the published APK has no v2/v3 signature"
pub_cert=$(digest "$pub_v")
echo "published signer SHA-256: $pub_cert"
if new_v=$(certs "$new"); then
    [ "$(schemes "$new_v")" -ge 1 ] || fail "signed without the v2/v3 scheme"
    new_cert=$(digest "$new_v")
    echo "new signer SHA-256:       $new_cert"
    [ "$new_cert" = "$pub_cert" ] || fail "signed with another certificate: Android refuses the update"
else
    work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
    keytool -genkeypair -keystore "$work/throwaway.jks" -storepass throwaway -keypass throwaway \
        -alias t -keyalg RSA -keysize 2048 -validity 1 -dname CN=ci >/dev/null 2>&1
    "$apksigner" sign --ks "$work/throwaway.jks" --ks-pass pass:throwaway --ks-key-alias t \
        --v4-signing-enabled false --out "$work/signed.apk" "$new"
    v=$(certs "$work/signed.apk") || fail "apksigner cannot sign it"
    [ "$(schemes "$v")" -ge 1 ] || fail "signing it gives no v2/v3 signature"
    echo "new APK is unsigned; it signs with v2/v3 (certificate checked in release.yml after signing)."
fi
echo "OK: $(basename "$new") installs over $(basename "$published") as an update."
