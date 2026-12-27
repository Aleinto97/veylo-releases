#!/bin/sh
# Puts a downloaded Veylo.app in the place of the installed one (updater.rs starts this, then quits):
#
#   apply-macos.sh <Veylo's process> <zip> <.../Veylo.app> <version> <1: start it again, or 0>
#
# As apply-linux.sh does: unpacked on the same volume, tried, swapped by two renames, and the old
# copy goes only once the new one says that its window is up. The zip holds Veylo.app at its root.
pid="$1"; zip="$2"; app="$3"; version="$4"; restart="${5:-1}"
work=$(dirname "$zip")
stage="$(dirname "$app")/.Veylo.app.new.$$"
backup="$app.old"
trap 'rm -rf "$work" "$stage"' EXIT
# Veylo quits when it sees that somebody goes on here.
: >"$work/runs"

# Starts what is there now; it says in the file $1, if one is named, that its window is up.
start() {
    [ "$restart" = 1 ] || return 0
    if [ -n "${1:-}" ]; then open -n "$app" --args --updated "$1"; else open -n "$app"; fi
}
# (By the program itself: another one may well have its path among its words.)
runs() { ps -axww -o comm= | grep -qF "$app/Contents/MacOS/"; }
give_up() { start; exit 1; }
# Read by the copy that stays (updater.rs, `came_back`).
no_good() { printf '%s\n' "$version" >"$(dirname "$work")/not-here"; }
# The program of the bundle $1 says which version it is.
works() {
    for exe in "$1"/Contents/MacOS/*; do
        "$exe" --version >/dev/null 2>&1 </dev/null
        return $?
    done
}

i=0
while [ "$i" -lt 60 ] && kill -0 "$pid" 2>/dev/null; do
    sleep 0.5
    i=$((i + 1))
done
mkdir -p "$stage" && ditto -x -k "$zip" "$stage" || give_up
[ -d "$stage/Veylo.app" ] && [ ! -L "$stage/Veylo.app" ] || give_up
xattr -dr com.apple.quarantine "$stage/Veylo.app" 2>/dev/null
works "$stage/Veylo.app" || { no_good; give_up; }

rm -rf "$backup"
mv "$app" "$backup" || give_up
mv "$stage/Veylo.app" "$app" || { mv "$backup" "$app"; give_up; }

# Not started now, the next start clears the old copy away (`shown`).
[ "$restart" = 1 ] || exit 0
start "$work/shown"
# (`open` returns before the program is there.)
i=0 seen=
while [ "$i" -lt 120 ] && [ ! -e "$work/shown" ]; do
    if runs; then seen=1; elif [ -n "$seen" ] || [ "$i" -gt 40 ]; then break; fi
    sleep 0.5
    i=$((i + 1))
done
if [ ! -e "$work/shown" ] && ! runs; then
    no_good
    rm -rf "$app"
    mv "$backup" "$app" && start
    exit 1
fi
rm -rf "$backup"
