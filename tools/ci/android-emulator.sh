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
# it, switching the system's Bold text must not restart it, and a change of the system's whole look,
# which does, must bring it back. TV: D-pad presses must not kill it.
#
# Then PLAYBACK, twice: the colour-bar clip with a silent sound (tools/ci/clips/bars-sound.mp4, copied
# into the app's files; Android gives the headphones' button to who played sound last) opened with the test link veylo://debug-play (honoured by debuggable
# builds only), once with video output forced to "direct" (the decoder renders into the
# SurfaceView under the window: src/android/surface.rs) and once forced to "gpu". Each time
# the screenshot must show the bars, the controls must change the screen when they come up
# (they are drawn over the picture), the app must say which output drew, and leaving the player
# must take the video layer away and bring the interface back. While it plays the film must hold
# the sound (audio focus) and the screen, and Home must pause it or make it a small window; the
# button of headphones must reach it, and paused behind another app it lets its decoder go and shows
# its picture again when it is called back.
#
# A television's updates ask nobody. Beside the APK lies `veylo-ci-next.apk`, the same as a version to
# come: a made-up release on this machine (`veylo-tools fake-release`) has it, Veylo fetches it unasked, stays as it
# is for as long as somebody has it open, and is the new version once it is left.
#
# Beside the APK may lie `player-tests`: the player's own unit tests built for this machine. Those of
# the Android decoder compile for Android alone, so they run here (phone).
set -euo pipefail
profile=$1 apk=$2 out=$3 previous=${4:-}
pkg=dev.veylo.dx alias=dev.dioxus.main.MainActivity
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
# (Built beside the APK: there is no Rust where the emulators run. What is handed on loses its right to run.)
tools=$(dirname "$apk")/veylo-tools
chmod +x "$tools"
look() { "$tools" look "$@"; }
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
    # Whatever Android said no to when Rust asked it.
    bad=$(grep -E 'Java: |What Java called: ' <<<"$all" | head -5 || true)
    if [ -n "$bad" ]; then
        echo "$bad"
        fail "$what: Android did not do what it was asked for"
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
    stats=$(look "$out/$1.png" --require-ui) || fail "$1: the screen shows no interface"
    echo "$stats"
    look "$out/$1.png" --require-picture >/dev/null 2>&1 \
        || echo "::notice::Android $profile: $1 shows the interface without artwork (the emulator had no network yet)"
}

# The layers of the app's video SurfaceView as SurfaceFlinger lists them (empty: none).
video_layers() {
    # (Another way of writing it before Android 12.)
    adb shell dumpsys SurfaceFlinger --list 2>/dev/null | tr -d '\r' | grep -aE "SurfaceView(\[| - )$pkg" || true
}

# Home, and called back once the film rests (its decoder is somebody else's meanwhile).
check_return() {
    local mode=$1 deadline shot="$out/android-$profile-play-$mode-back.png"
    has "$pkg" "$(adb shell dumpsys media_session | tr -d '\r' || true)" \
        || fail "playback ($mode): no media session (the button of headphones would start another app)"
    adb logcat -c || true
    # (By another name before Android 10.)
    if has dispatch "$(adb shell cmd media_session help 2>&1 || true)"; then adb shell cmd media_session dispatch pause || true
    else adb shell media dispatch pause || true; fi
    sleep 2
    has 'wants the film to pause' "$(adb logcat -d -s veylo:* 2>/dev/null || true)" \
        || fail "playback ($mode): the pause button of headphones did not reach the film"
    adb shell input keyevent 3
    deadline=$((SECONDS + 15))
    until has 'the film rests' "$(adb logcat -d -s veylo:* 2>/dev/null || true)"; do
        (( SECONDS < deadline )) || fail "playback ($mode): the film kept its decoder behind another app"
        sleep 1
    done
    sleep 4
    call_back
    sleep 4
    adb exec-out screencap -p >"$shot"
    look "$shot" --require-video --min-saturated 0.15 \
        || fail "playback ($mode): the picture did not come back with the app"
    echo "playback ($mode): paused by the headphones' button, rested behind another app, picture back"
}

# Brings the app to the front and waits until it has the keys.
call_back() {
    local deadline
    adb shell am start -W -a android.intent.action.MAIN -c "$category" -n "$pkg/$alias" >/dev/null 2>&1 || true
    deadline=$((SECONDS + 20))
    until has "mCurrentFocus=.*$pkg/" "$(adb shell dumpsys window 2>/dev/null | tr -d '\r' || true)"; do
        (( SECONDS < deadline )) || fail "playback: Veylo has no focus after Home and back"
        sleep 1
    done
}

# What a film asks of Android, and Android of the film (apps/veylo/src/android/film.rs).
check_manners() {
    local focus held ours deadline
    focus=$(adb shell dumpsys audio | tr -d '\r' || true)
    grep -a -A8 'Audio Focus stack' <<<"$focus" | grep -a -q "$pkg" || fail "playback: the film did not ask for the sound"
    held=$(adb shell dumpsys power | tr -d '\r' || true)
    grep -a 'SCREEN_BRIGHT_WAKE_LOCK' <<<"$held" | grep -a -q WindowManager || fail "playback: the film does not hold the screen on"
    adb logcat -c || true
    adb shell input keyevent 3
    deadline=$((SECONDS + 12))
    while (( SECONDS < deadline )); do
        ours=$(adb logcat -d -s veylo:* 2>/dev/null || true)
        has 'wants the film to pause' "$ours" && { echo "playback: Home paused the film"; break; }
        # (Two words for it, by Android's version.)
        if adb shell dumpsys activity activities | tr -d '\r' | grep -a "$pkg" | grep -a -q -iE 'pinned|picture'; then
            echo "playback: Home made the film a small window"; break
        fi
        sleep 1
    done
    (( SECONDS < deadline )) || fail "playback: Home neither paused the film nor made it a small window"
    # Back to the film. Not at once: Android 14 gives a window called back while it still shrinks no
    # focus, and ends the app five seconds after the next key ("does not have a focused window").
    sleep 5
    call_back
    sleep 2
}

# play_clip <direct|gpu>: see the header.
play_clip() {
    local mode=$1 ours line size w h layers n
    adb shell setprop debug.veylo.video_output "$mode"
    adb logcat -c || true
    adb shell am start -W -a android.intent.action.VIEW -d "veylo://debug-play?url=$clip_link" "$pkg" >/dev/null 2>&1 || true
    sleep 14
    check_running "playback ($mode)"
    ours=$(adb logcat -d -s veylo:* 2>/dev/null || true)
    line=$(grep -a 'Veylo profile video output=' <<<"$ours" | tail -1 || true)
    echo "${line:-(no video output line)}"
    grep -a 'Veylo playback ' <<<"$ours" | tail -1 || true
    has "video output=$mode " "$line" || fail "playback ($mode): the app did not report output=$mode"
    # The controls hid themselves by now: the picture alone.
    adb exec-out screencap -p >"$out/android-$profile-play-$mode.png"
    look "$out/android-$profile-play-$mode.png" --require-video \
        || fail "playback ($mode): the screenshot does not show the colour bars"
    layers=$(video_layers)
    if [ "$mode" = direct ]; then
        has '(BLAST)' "$layers" || echo "::notice::Android $profile: no BLAST layer name for the video SurfaceView (older SurfaceFlinger naming)"
        [ -n "$layers" ] || fail "playback (direct): SurfaceFlinger lists no SurfaceView of $pkg"
        grep -a -q 'direct_shown=[1-9]' <<<"$ours" || fail "playback (direct): no picture was released to the display layer"
    fi
    # Wake the controls (a tap; on a TV a D-pad press, which only shows them): drawn over the picture.
    if [ "$profile" = tv ]; then
        adb shell input keyevent 20
    else
        size=$(adb shell wm size | tr -d '\r' | grep -oE '[0-9]+x[0-9]+' | tail -1)
        w=${size%x*} h=${size#*x}
        adb shell input tap $((w / 2)) $((h / 3))
    fi
    sleep 1
    adb exec-out screencap -p >"$out/android-$profile-play-$mode-hud.png"
    # The bars fill only a quarter of a portrait phone, and the controls cover part of them.
    look "$out/android-$profile-play-$mode-hud.png" --require-video --min-saturated 0.15 \
        || fail "playback ($mode): with the controls up the colour bars are gone"
    look "$out/android-$profile-play-$mode-hud.png" \
        --compare "$out/android-$profile-play-$mode.png" --min-changed 0.01 \
        || fail "playback ($mode): the controls did not show over the picture"
    [ "$mode" = direct ] || check_manners
    check_return "$mode"
    # Leave the player: the video layer goes, the interface is back.
    for n in 1 2 3; do
        adb shell input keyevent 4
        sleep 3
        [ -z "$(video_layers)" ] && break
    done
    [ -z "$(video_layers)" ] || fail "playback ($mode): the video layer is still there after leaving the player"
    check_running "after playback ($mode)"
    screenshot "android-$profile-after-$mode"
    if look "$out/android-$profile-after-$mode.png" --require-video >/dev/null 2>&1; then
        fail "playback ($mode): the colour bars are still on screen after leaving the player"
    fi
    echo "playback ($mode): picture shown, controls over it, layer gone after leaving"
}

version_there() { adb shell dumpsys package "$pkg" | tr -d '\r' | sed -n 's/^ *versionName=//p' | head -1; }
check_update() {
    local next=$1 work before port key deadline
    work=$(mktemp -d)
    cp "$next" "$work/veylo-android-x86_64-test.apk"
    "$tools" fake-release --tag v99.0.0 "$work/veylo-android-x86_64-test.apk" >"$work/said" 2>"$work/log" &
    server=$!
    trap 'kill "$server" 2>/dev/null || true' EXIT
    for _ in $(seq 1 100); do grep -q '^port=' "$work/said" 2>/dev/null && break; sleep 0.1; done
    port=$(sed -n 's/^port=//p' "$work/said") key=$(sed -n 's/^key=//p' "$work/said")
    [ -n "$port" ] && [ -n "$key" ] || fail "update: the made-up release is not served"
    adb reverse "tcp:$port" "tcp:$port" >/dev/null
    adb shell setprop debug.veylo_update_feed "http://127.0.0.1:$port"
    adb shell setprop debug.veylo_update_key "$key"
    # As somebody allowed it once, for the first update.
    adb shell appops set "$pkg" REQUEST_INSTALL_PACKAGES allow
    adb shell am force-stop "$pkg"
    adb logcat -c || true
    before=$(version_there)
    start_app
    deadline=$((SECONDS + 90))
    until has '99.0.0 goes in once Veylo is left' "$(adb logcat -d -s veylo:* 2>/dev/null || true)"; do
        (( SECONDS < deadline )) || { cat "$work/log"; fail "update: Veylo did not fetch it by itself"; }
        sleep 2
    done
    sleep 5
    check_running "update: while somebody has Veylo open"
    [ "$(version_there)" = "$before" ] || fail "update: it went in while Veylo was open"
    adb shell input keyevent 3
    deadline=$((SECONDS + 90))
    until [ "$(version_there)" = 99.0.0 ]; do
        (( SECONDS < deadline )) || { adb shell dumpsys activity activities | grep -a ResumedActivity; fail "update: it did not go in after Veylo was left"; }
        sleep 2
    done
    adb exec-out screencap -p >"$out/android-$profile-updated.png"
    adb logcat -b crash -c || true
    start_app
    sleep 8
    check_running "update: the new version"
    adb shell setprop debug.veylo_update_feed '""'
    kill "$server" 2>/dev/null || true
    rm -rf "$work"
    echo "update: $before fetched 99.0.0 by itself, and was replaced once it was left"
}

wait_ready
if [ -s "$(dirname "$apk")/player-tests" ] && [ "$profile" = phone ]; then
    echo "The player's own tests of the Android decoder"
    adb push "$(dirname "$apk")/player-tests" /data/local/tmp/player-tests >/dev/null
    adb shell chmod 755 /data/local/tmp/player-tests
    r=$(timeout 300 "$ADB" shell "cd /data/local/tmp && HOME=/data/local/tmp TMPDIR=/data/local/tmp ./player-tests hwdec:: 2>&1; echo exit \$?" | tr -d '\r' || true)
    tail -30 <<<"$r"
    has 'exit 0' "$r" || fail "the player's tests of the Android decoder failed"
    adb shell rm -f /data/local/tmp/player-tests
fi
# Profile lines in logcat (which output draws, pictures shown): read when the app starts.
adb shell setprop debug.veylo.profile 1
adb shell settings put global package_verifier_enable 0 >/dev/null 2>&1 || true
# The phone's one-time "Viewing full screen" cling (immersive mode) takes the screen and the Back
# key the first time the player hides the bars: mark it seen, as on any device used before.
adb shell settings put secure immersive_mode_confirmations confirmed >/dev/null 2>&1 || true
# A system app's "isn't responding" dialog (the emulator's Pixel Launcher, busy while the app
# installs) covered the playing picture twice: crash and ANR dialogs are hidden on this test device.
adb shell settings put global hide_error_dialogs 1 >/dev/null 2>&1 || true
adb uninstall "$pkg" >/dev/null 2>&1 || true
adb logcat -c || true

if [ -n "$previous" ]; then
    echo "UPDATE test: previous CI build -> this build, data kept"
    r=$(adb install "$previous" 2>&1 || true); has Success "$r" || fail "the previous test APK did not install: $r"
    start_app
    sleep 20
    # The phone image still switches its theme overlays just after its first boot. Android then
    # destroys the activity whatever the manifest says, and Veylo ends with it.
    # The published build is only here to leave its data behind: it may be started once more. The
    # new build below gets no second try.
    if [ -z "$(adb shell pidof "$pkg" | tr -d '\r' || true)" ]; then
        echo "::notice::Android $profile: the previous build closed while the emulator settled; started again"
        start_app
        sleep 20
    fi
    check_running "previous build"
    # One string: adb joins its arguments with spaces, so a redirection passed as separate
    # arguments would be done by the device's own shell (in /, as "shell"), not inside run-as.
    adb shell "run-as $pkg sh -c 'echo ci-update-marker > files/ci-update-marker'" \
        || fail "could not write a marker into the previous build's data"
    r=$(adb shell run-as "$pkg" ls files 2>&1 | tr -d '\r' || true)
    # (0.35 and before kept their store with SQLite; the new build makes its own of that.)
    has core.store "$r" || has core.sqlite3 "$r" || fail "the previous build created no store (files: $r)"
    store=core.store; has core.store "$r" || store=core.sqlite3
    adb shell am force-stop "$pkg"
    r=$(adb install -r "$apk" 2>&1 || true)
    has Success "$r" || fail "adb install -r of the new APK over the previous one failed: $r"
    r=$(adb shell run-as "$pkg" cat files/ci-update-marker 2>&1 || true)
    has ci-update-marker "$r" || fail "the app's data did not survive the update"
    r=$(adb shell run-as "$pkg" ls "files/$store" 2>&1 | tr -d '\r' || true)
    [ "$r" = "files/$store" ] || fail "the store did not survive the update: $r"
    echo "UPDATE test passed: installed over the previous build, data kept"
else
    r=$(adb install "$apk" 2>&1 || true); has Success "$r" || fail "the test APK did not install: $r"
fi

adb logcat -c || true
start_app
sleep 30
check_running "launch"
r=$(adb shell run-as "$pkg" ls files 2>&1 | tr -d '\r' || true)
has core.store "$r" || fail "this build made no store (files: $r)"
screenshot "android-$profile"
if [ "$profile" = tv ]; then
    for k in 22 22 20 21; do adb shell input keyevent "$k"; sleep 1; done   # right right down left
    sleep 3
    check_running "D-pad"
    screenshot "android-$profile-dpad"
fi
# Playback through both video outputs (before the add-on link below, whose dialog stays open).
adb push "$here/clips/bars-sound.mp4" /data/local/tmp/veylo-ci-bars.mp4 >/dev/null
adb shell "run-as $pkg cp /data/local/tmp/veylo-ci-bars.mp4 files/ci-bars.mp4" \
    || fail "could not copy the test clip into the app's files"
data_dir=$(adb shell "run-as $pkg pwd" | tr -d '\r')
clip_link=$data_dir/files/ci-bars.mp4
clip_link=${clip_link//\//%2F}
play_clip direct
play_clip gpu
adb shell setprop debug.veylo.video_output '""'
# A link while running: handled by the same process (singleTask), no crash. The link is a dummy.
adb shell am start -W -a android.intent.action.VIEW \
    -d 'veylo://install?url=https%3A%2F%2Fexample.invalid%2Fmanifest.json' "$pkg" >/dev/null 2>&1 || true
sleep 5
pids=$(adb shell pidof "$pkg" | tr -d '\r' || true)
[ "$(wc -w <<<"$pids")" = 1 ] || fail "after a veylo:// link: processes '$pids' (expected exactly one)"
# The dummy add-on can't be reached, so "Could not ..." is expected here: only a panic fails.
LOG_ERRORS='panicked at' check_running "veylo:// link"
# The system's Bold text switched while Veylo runs: a change its manifest names, so the same process
# goes on. (Nothing happens before Android 12, which has no such setting.)
adb shell settings put secure font_weight_adjustment 300 >/dev/null 2>&1 || true
sleep 5
bold=$(adb shell pidof "$pkg" | tr -d '\r' || true)
adb shell settings delete secure font_weight_adjustment >/dev/null 2>&1 || true
[ "$bold" = "$pids" ] || fail "switching Bold text restarted Veylo (process $pids, then '${bold:-none}')"
LOG_ERRORS='panicked at' check_running "Bold text switched"
# The system's own look changed while Veylo runs, as a new wallpaper does: no manifest can name that,
# Android destroys the activity and Veylo ends with it. It must come back by itself.
look=com.android.internal.display.cutout.emulation.corner
if has "$look" "$(adb shell cmd overlay list 2>/dev/null | tr -d '\r' || true)"; then
    adb shell cmd overlay enable "$look"
    sleep 15
    again=$(adb shell pidof "$pkg" | tr -d '\r' || true)
    echo "the system's look changed: process $pids, then '${again:-none}'"
    LOG_ERRORS='panicked at' check_running "the system's look changed"
    adb shell cmd overlay disable "$look" || true
else
    echo "::notice::Android $profile: no overlay to change the system's look with; not tested"
fi
next=$(dirname "$apk")/veylo-ci-next.apk
if [ "$profile" = tv ] && [ -s "$next" ]; then check_update "$next"; fi
adb logcat -d >"$out/logcat-$profile.txt" 2>&1 || true
echo "Android $profile: passed"
