#!/usr/bin/env bash
# Start a headless Weston with GL rendering for the Wayland launch check, and print the
# environment to use it:   eval "$(tools/ci/weston-headless.sh)"
# The app then gets EGL on Wayland: the zero-copy presenter path, not Xvfb's GLX fallback.
# --debug exposes the screenshooter protocol that tools/ci/launch-check.sh uses.
set -euo pipefail
runtime=${XDG_RUNTIME_DIR:-}
if [ -z "$runtime" ] || [ ! -w "$runtime" ]; then runtime=$(mktemp -d); chmod 700 "$runtime"; fi
socket=wayland-ci
log="${RUNNER_TEMP:-/tmp}/weston.log"
start() {
    XDG_RUNTIME_DIR="$runtime" nohup weston --backend=headless "$@" --width=1280 --height=800 \
        --socket="$socket" --idle-time=0 --debug >"$log" 2>&1 &
    for _ in $(seq 1 50); do
        [ -S "$runtime/$socket" ] && return 0
        sleep 0.2
    done
    return 1
}
# Weston 12+ takes --renderer=gl; older ones --use-gl.
start --renderer=gl || start --use-gl || { echo "Weston did not start:" >&2; cat "$log" >&2; exit 1; }
echo "export XDG_RUNTIME_DIR='$runtime' WAYLAND_DISPLAY='$socket'; unset DISPLAY"
