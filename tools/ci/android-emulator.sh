#!/usr/bin/env bash
# The x86_64 test APK on a running emulator (ci.yml, job android-emulator; inside
# reactivecircus/android-emulator-runner's script).
#
#   tools/ci/android-emulator.sh <phone|tv> <new test apk> <output folder> [previous test apk]
#
# With a previous CI-built test APK (phone): the UPDATE test first. The previous APK is installed
# and started, so it creates its store; a marker file goes into its data; then the new APK is
# installed over it with `adb install -r`, and the marker and the store must still be there.
# Then the launch check: start through the launcher entry home screens use (LAUNCHER on a phone,
# LEANBACK_LAUNCHER on a TV; both must resolve to the dev.dioxus.main.MainActivity alias), wait,
# and require: the process alive, its activity resumed, no crash-buffer entry, no
# files/last-panic.txt (the test APK is debuggable, so run-as can read it), a screenshot that
# shows a picture, and the log (tag veylo) free of panics, "Could not ..." start errors and Java
# load failures. A veylo:// link sent to the running app must not start a second process or crash
# it. TV: D-pad presses must not kill it.
set -euo pipefail
profile=$1 apk=$2 out=$3 previous=${4:-}
pkg=dev.veylo.dx alias=dev.dioxus.main.MainActivity
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
ADB=$(command -v adb)
adb() { timeout 60 "$ADB" "$@"; }
# Output is captured before grep reads it: with pipefail, `producer | grep -q` can fail on SIGPIPE.
has() { grep -q -- "$1" <<<"$2"; }
category=android.intent.category.LAUNCHER
[ "$profile" = tv ] && category=android.intent.category.LEANBACK_LAUNCHER

dump() {
    echo "--- crash buffer"; adb logcat -d -b crash | tail -80 || true
    echo "--- app log"; adb logcat -d | grep -iE "veylo|RustStdoutStderr|AndroidRuntime|libc|DEBUG|NativeActivity" | tail -200 || true
    adb shell run-as "$pkg" cat files/last-panic.txt 2>/dev/null && echo "(files/last-panic.txt above)" || true
    adb logcat -d >"$out/logcat-$profile.txt" 2>&1 || true
}
fail() { echo "::error::Android $profile: $*"; dump; exit 1; }

wait_ready() {
    local deadline=$((SECONDS + 240))
    while (( SECONDS < deadline )); do
        if [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] &&
           has 'package:' "$(adb shell pm path android 2>/dev/null || true)"; then
            return 0
        fi
        adb reconnect offline >/dev/null 2>&1 || true
        sleep 3
    done
    fail "the emulator never finished booting"
}

start_app() {
    # The launcher entry must be the alias (home-screen and TV-row shortcuts point at it).
    local resolved
    resolved=$(adb shell cmd package resolve-activity --brief -a android.intent.action.MAIN -c "$category" "$pkg" | tr -d '\r' | tail -1)
    echo "$category -> $resolved"
    [ "$resolved" = "$pkg/$alias" ] || fail "$category resolves to '$resolved', not $pkg/$alias"
    adb shell am start -W -a android.intent.action.MAIN -c "$category" -n "$pkg/$alias" | tr -d '\r'
}

check_running() {
    local what=$1 pid
    pid=$(adb shell pidof "$pkg" | tr -d '\r' || true)
    [ -n "$pid" ] || fail "$what: the app is not running"
    local resumed crash
    resumed=$(adb shell dumpsys activity activities | tr -d '\r' | grep -E 'ResumedActivity' || true)
    has "$pkg/" "$resumed" || fail "$what: no resumed activity of $pkg (${resumed:-none})"
    crash=$(adb logcat -d -b crash || true)
    if has "$pkg" "$crash"; then fail "$what: a crash-buffer entry names $pkg"; fi
    # Load failures and Java crashes of OUR process only: the system image's own apps log
    # ClassNotFoundException and the like all the time (Settings did, on the phone image).
    # A crash that killed the process is caught above (not running, crash buffer).
    local all ours bad
    all=$(adb logcat -d --pid="$pid" 2>/dev/null || true)
    bad=$(grep -E 'Unable to find native library|ClassNotFoundException|UnsatisfiedLinkError|FATAL EXCEPTION' <<<"$all" | head -5 || true)
    if [ -n "$bad" ]; then
        echo "$bad"
        fail "$what: Veylo's own log shows a load failure or a Java crash"
    fi
    # Everything the app writes is logcat tag "veylo" (stdout/stderr included).
    ours=$(adb logcat -d -s veylo:* 2>/dev/null || true)
    if grep -qE "${LOG_ERRORS:-panicked at|Could not}" <<<"$ours"; then fail "$what: Veylo logged a panic or a start error"; fi
    if adb shell run-as "$pkg" ls files/last-panic.txt >/dev/null 2>&1; then fail "$what: files/last-panic.txt exists (the Rust side panicked)"; fi
    echo "$what: running (pid $pid), resumed, no crash, no panic file"
}

# The interface must be on screen. Artwork is not required: when the emulator's network is not up
# yet, Home says "No titles available" on a dark page, and that is the app working (it happened).
screenshot() {
    local stats
    adb exec-out screencap -p >"$out/$1.png"
    stats=$(python3 "$here/image-stats.py" "$out/$1.png" --require-ui) || fail "$1: the screen shows no interface"
    echo "$stats"
    python3 "$here/image-stats.py" "$out/$1.png" --require-picture >/dev/null 2>&1 \
        || echo "::notice::Android $profile: $1 shows the interface without artwork (the emulator had no network yet)"
}

wait_ready
adb shell settings put global package_verifier_enable 0 >/dev/null 2>&1 || true
adb uninstall "$pkg" >/dev/null 2>&1 || true
adb logcat -c || true

if [ -n "$previous" ]; then
    echo "UPDATE test: previous CI build -> this build, data kept"
    r=$(adb install "$previous" 2>&1 || true); has Success "$r" || fail "the previous test APK did not install: $r"
    start_app
    sleep 20
    check_running "previous build"
    # One string: adb joins its arguments with spaces, so a redirection passed as separate
    # arguments would be done by the device's own shell (in /, as "shell"), not inside run-as.
    adb shell "run-as $pkg sh -c 'echo ci-update-marker > files/ci-update-marker'" \
        || fail "could not write a marker into the previous build's data"
    r=$(adb shell run-as "$pkg" ls files 2>&1 | tr -d '\r' || true)
    has core.sqlite3 "$r" || fail "the previous build created no files/core.sqlite3 (files: $r)"
    adb shell am force-stop "$pkg"
    r=$(adb install -r "$apk" 2>&1 || true)
    has Success "$r" || fail "adb install -r of the new APK over the previous one failed: $r"
    r=$(adb shell run-as "$pkg" cat files/ci-update-marker 2>&1 || true)
    has ci-update-marker "$r" || fail "the app's data did not survive the update"
    adb shell run-as "$pkg" ls files/core.sqlite3 >/dev/null || fail "the store did not survive the update"
    echo "UPDATE test passed: installed over the previous build, data kept"
else
    r=$(adb install "$apk" 2>&1 || true); has Success "$r" || fail "the test APK did not install: $r"
fi

adb logcat -c || true
start_app
sleep 30
check_running "launch"
screenshot "android-$profile"
if [ "$profile" = tv ]; then
    for k in 22 22 20 21; do adb shell input keyevent "$k"; sleep 1; done   # right right down left
    sleep 3
    check_running "D-pad"
    screenshot "android-$profile-dpad"
fi
# A link while running: handled by the same process (singleTask), no crash. The link is a dummy.
adb shell am start -W -a android.intent.action.VIEW \
    -d 'veylo://install?url=https%3A%2F%2Fexample.invalid%2Fmanifest.json' "$pkg" >/dev/null 2>&1 || true
sleep 5
pids=$(adb shell pidof "$pkg" | tr -d '\r' || true)
[ "$(wc -w <<<"$pids")" = 1 ] || fail "after a veylo:// link: processes '$pids' (expected exactly one)"
# The dummy add-on can't be reached, so "Could not ..." is expected here: only a panic fails.
LOG_ERRORS='panicked at' check_running "veylo:// link"
adb logcat -d >"$out/logcat-$profile.txt" 2>&1 || true
echo "Android $profile: passed"
