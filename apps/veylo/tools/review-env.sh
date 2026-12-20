# Source this to drive the release build on a private virtual display with an isolated store.
#   . tools/review-env.sh [display-number] [crate-dir]
# Then: start [args] · size W H · tap X Y · park X Y · key Name · typ "text" · wheel N 5|4 · snap name
# Never use pkill/killall on "veylo": other sessions may run their own instance. `start` restarts only yours.
N="${1:-97}"
APPDIR="$(cd "${2:-$(dirname "${BASH_SOURCE[0]}")/..}" && pwd)"
export DISPLAY=":$N"; unset WAYLAND_DISPLAY
# The workspace's target/ (the repository root's), which holds the release build and review runs.
TGT="$(cd "${CARGO_TARGET_DIR:-$APPDIR/../../target}" && pwd)"
SHOTS="$TGT/review/run-$N"; mkdir -p "$SHOTS"
# The owner's library is never used: a copy of a small seeded store (Cinemeta only, one saved film).
export VEYLO_DX_DATA="$SHOTS/store"
[ -d "$VEYLO_DX_DATA" ] || { mkdir -p "$VEYLO_DX_DATA"; [ -d "$TGT/review/store-seed" ] && cp -a "$TGT/review/store-seed/." "$VEYLO_DX_DATA/"; }
export VEYLO_EFFECTS=1 VEYLO_PROFILE=1     # keep the glow on llvmpipe; print UI update timings to app.log
pgrep -f "Xvfb :$N " >/dev/null || { (nohup Xvfb ":$N" -screen 0 3840x2160x24 -nolisten tcp >/dev/null 2>&1 &); sleep 1.5; }
win(){ xdotool search --name '^Veylo$' | tail -1; }
start(){ [ -f "$SHOTS/pid" ] && kill "$(cat "$SHOTS/pid")" 2>/dev/null; sleep 0.4
  (cd "$APPDIR" && exec nohup "$TGT/release/veylo" "$@" > "$SHOTS/app.log" 2>&1 & echo $! > "$SHOTS/pid"); sleep "${WAIT:-12}"; xdotool windowfocus "$(win)"; }
stop(){ [ -f "$SHOTS/pid" ] && kill "$(cat "$SHOTS/pid")" 2>/dev/null; }
size(){ xdotool windowsize "$(win)" "$1" "$2"; sleep 0.8; }
tap(){ xdotool mousemove --window "$(win)" "$1" "$2" click 1; }
park(){ xdotool mousemove --window "$(win)" "${1:-700}" "${2:-620}"; }
key(){ xdotool key --window "$(win)" "$@"; }
typ(){ xdotool type --window "$(win)" --delay 60 "$1"; }
wheel(){ xdotool click --repeat "${1:-5}" --delay 60 "${2:-5}"; }
snap(){ sleep "${2:-1}"; import -window "$(win)" "$SHOTS/$1.png"; echo "$SHOTS/$1.png"; }
