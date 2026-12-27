#!/bin/sh
# Puts a downloaded Veylo in the place of the installed one (updater.rs starts this, then quits):
#
#   apply-linux.sh <Veylo's process> <tarball> <install folder> <version> <1: start it again, or 0>
#
# The tarball is unpacked beside the folder, the program in it has to run here, and two renames swap
# them. The copy that was there goes only once the new one says that its window is up: if it ends
# before that, the old one returns and is started, and a note tells it why. The tarball holds one
# folder, veylo/, with the program veylo/veylo and the marker veylo/.veylo-bundle.
pid="$1"; tarball="$2"; dest="$3"; version="$4"; restart="${5:-1}"
work=$(dirname "$tarball")
stage="$(dirname "$dest")/.veylo.new.$$"
backup="$dest.old"
trap 'rm -rf "$work" "$stage"' EXIT
# Veylo quits when it sees that somebody goes on here.
: >"$work/runs"

# Starts what is in the folder now; it says in the file $1, if one is named, that its window is up.
start() {
    [ "$restart" = 1 ] || return 0
    nohup "$dest/veylo" ${1:+--updated "$1"} >/dev/null 2>&1 </dev/null &
    new=$!
}
# (One that ended is still listed, as a zombie, for as long as this script runs.)
runs() {
    state=$(sed 's/.*) //' "/proc/$1/stat" 2>/dev/null) || return 1
    [ -n "$state" ] && [ "${state%% *}" != Z ]
}
give_up() { start; exit 1; }
# Read by the copy that stays (updater.rs, `came_back`).
no_good() { printf '%s\n' "$version" >"$(dirname "$work")/not-here"; }

i=0
while [ "$i" -lt 60 ] && kill -0 "$pid" 2>/dev/null; do
    sleep 0.5
    i=$((i + 1))
done
# (tar reads "\" and ":" in the names it is given as something else.)
mkdir -p "$stage" && (cd "$stage" && tar -xzf -) <"$tarball" || give_up
[ -x "$stage/veylo/veylo" ] && [ -f "$stage/veylo/.veylo-bundle" ] || give_up
"$stage/veylo/veylo" --version >/dev/null 2>&1 </dev/null || { no_good; give_up; }

if [ -e "$backup" ]; then
    if [ -f "$backup/.veylo-bundle" ]; then rm -rf "$backup"; else backup="$dest.old.$$"; fi
fi
mv "$dest" "$backup" || give_up
mv "$stage/veylo" "$dest" || { mv "$backup" "$dest"; give_up; }

icons="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor"
if [ -d "$icons" ]; then
    mkdir -p "$icons/512x512/apps" "$icons/scalable/apps" 2>/dev/null
    cp "$dest/icons/veylo.png" "$icons/512x512/apps/veylo.png" 2>/dev/null
    cp "$dest/icons/veylo.svg" "$icons/scalable/apps/veylo.svg" 2>/dev/null
fi

# Not started now, the next start clears the old copy away (`shown`).
[ "$restart" = 1 ] || exit 0
start "$work/shown"
i=0
while [ "$i" -lt 120 ] && [ ! -e "$work/shown" ] && runs "$new"; do
    sleep 0.5
    i=$((i + 1))
done
if [ ! -e "$work/shown" ] && ! runs "$new"; then
    no_good
    rm -rf "$dest"
    mv "$backup" "$dest" && start
    exit 1
fi
rm -rf "$backup"
