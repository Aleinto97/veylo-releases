#!/usr/bin/env bash
# Checks that need no build but that of our own tools (ci.yml job `lint`; runs the same on a laptop):
#   - nothing in a tracked file is somebody's own (tools/do.sh sources private)
#   - every shell script parses (bash -n / sh -n), shellcheck if present
#   - every workflow can be read and every third-party action is pinned to a full commit SHA
#   - the licence set: each name in licenses/INDEX.txt exists (licenses/ or the repo root) and is
#     not empty, and the bundled font/icon licences match the copies next to the fonts
#   - every crate of others is one that tools/licenses/crates.txt knows, with why it has to be
#   - no closure that has the lock of the interface's context asks it again
# VEYLO_CI_UNTRACKED=1 also scans files not yet added to git (local use).
set -uo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
status=0
step() { echo "== $*"; }
bad() { echo "::error::$*"; status=1; }

tools() { bash tools/do.sh "$@"; }
step "Nothing that is somebody's own"
if [ "${VEYLO_CI_UNTRACKED:-0}" = 1 ]; then tools sources private --untracked || status=1
else tools sources private || status=1; fi

listed() { { git ls-files "$@"; [ "${VEYLO_CI_UNTRACKED:-0}" = 1 ] && git ls-files --others --exclude-standard "$@"; } | sort -u; }

step "Shell scripts parse"
while IFS= read -r f; do
    [ -f "$f" ] || continue
    case "$(head -1 "$f")" in
        *bash*) bash -n "$f" || bad "$f does not parse" ;;
        *) sh -n "$f" || bad "$f does not parse" ;;
    esac
done < <(listed '*.sh')
if command -v shellcheck >/dev/null; then
    step "shellcheck (errors only) on the CI and release scripts"
    # shellcheck disable=SC2046
    shellcheck -S error $(listed 'tools/ci/*.sh' 'tools/release.sh' 'tools/native/*.sh' 'install.sh' '.github/scripts/*.sh' | while read -r f; do [ -f "$f" ] && echo "$f"; done) || bad "shellcheck found errors"
fi

step "Workflows: they can be read, and take actions by their whole hash"
tools sources workflows || status=1

step "Licence set"
if [ -f licenses/INDEX.txt ]; then
    while IFS= read -r name; do
        name=${name%%#*}; name=$(echo "$name" | tr -d '[:space:]')
        [ -n "$name" ] || continue
        if [ -s "licenses/$name" ] || [ -s "$name" ]; then :; else bad "licenses/INDEX.txt names $name, which is missing or empty"; fi
    done < licenses/INDEX.txt
    for pair in "licenses/Inter-OFL.txt apps/veylo/assets/Inter-OFL.txt" \
                "licenses/Outfit-OFL.txt apps/veylo/assets/Outfit-OFL.txt" \
                "licenses/LUCIDE-ISC.txt apps/veylo/assets/Lucide-ISC.txt"; do
        set -- $pair
        if [ -f "$1" ] && [ -f "$2" ] && ! cmp -s "$1" "$2"; then bad "$1 differs from $2"; fi
    done
else
    bad "licenses/INDEX.txt is missing"
fi

step "Crates of others"
tools sources crates || status=1

step "The interface's context is not asked inside itself"
tools sources locks || status=1

[ "$status" = 0 ] && echo "Static checks passed." || echo "Static checks FAILED."
exit "$status"
