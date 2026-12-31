#!/bin/sh
# Has an LG television put a downloaded Veylo in the place of the installed one (updater.rs starts this,
# then quits):
#
#   apply-webos.sh <Veylo's process> <package> <its folder> <version> <1: start it again, or 0>
#
# The set's own installer does it, which developers' apps may ask through luna-send-pub alone. It wants
# the old one closed: put over one that runs, the set counts Veylo as open until it is switched off.
pid="$1"; package="$2"; version="$4"; restart="${5:-1}"
work=$(dirname "$package")
app="${APPID:-dev.veylo.tv}"
trap 'rm -rf "$work"' EXIT
# Veylo quits when it sees that somebody goes on here.
: >"$work/runs"
# (One word to the set, and what it answers until it is said or the time is over.)
ask() { # $1 address, $2 words, $3 what is waited for, $4 seconds
    : >"$work/said"
    (
        i=0
        while [ "$i" -lt "$4" ] && ! grep -q "$3" "$work/said"; do sleep 1; i=$((i + 1)); done
    ) | /usr/bin/luna-send-pub -i "luna://$1" "$2" >>"$work/said" 2>&1
    grep -q "$3" "$work/said"
}
i=0
while [ "$i" -lt 60 ] && [ -d "/proc/$pid" ]; do
    sleep 1
    i=$((i + 1))
done
[ -d "/proc/$pid" ] && exit 1
ask com.webos.appInstallService/dev/install \
    "{\"id\":\"com.ares.defaultName\",\"ipkUrl\":\"$package\",\"subscribe\":true}" \
    '"state" *: *"installed"\|"returnValue" *: *false\|failed' 180
grep -q '"state" *: *"installed"' "$work/said" || {
    # Read by the copy that stays (updater.rs, `came_back`).
    printf '%s\n' "$version" >"$(dirname "$work")/not-here"
}
[ "$restart" = 1 ] || exit 0
ask com.webos.applicationManager/launch "{\"id\":\"$app\"}" returnValue 10
