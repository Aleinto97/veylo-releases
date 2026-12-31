#!/usr/bin/env bash
# Checks that need no build (ci.yml job `lint`; runs the same on a laptop):
#   - the privacy gate over every tracked file (tools/ci/privacy-gate.py)
#   - every shell script parses (bash -n / sh -n), every Python file compiles, shellcheck if present
#   - every workflow is valid YAML and every third-party action is pinned to a full commit SHA
#   - the licence set: each name in licenses/INDEX.txt exists (licenses/ or the repo root) and is
#     not empty, and the bundled font/icon licences match the copies next to the fonts
#   - every crate of others is one that tools/licenses/crates.txt knows, with why it has to be
#   - no closure that has the lock of the interface's context asks it again (tools/ci/one_lock.py)
#   - the Picks asset fetcher's own tests
# VEYLO_CI_UNTRACKED=1 also scans files not yet added to git (local use).
set -uo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
status=0
step() { echo "== $*"; }
bad() { echo "::error::$*"; status=1; }

step "Privacy gate"
if [ "${VEYLO_CI_UNTRACKED:-0}" = 1 ]; then python3 tools/ci/privacy-gate.py --untracked || status=1
else python3 tools/ci/privacy-gate.py || status=1; fi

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

step "Python compiles"
while IFS= read -r f; do
    [ -f "$f" ] || continue
    python3 -c 'import ast,sys; ast.parse(open(sys.argv[1], encoding="utf-8").read(), sys.argv[1])' "$f" || bad "$f does not compile"
done < <(listed '*.py')

step "Workflows: valid YAML, actions pinned to commit SHAs"
python3 - <<'PY' || status=1
import re, sys, glob
try:
    import yaml
except ImportError:
    yaml = None
ok = True
for path in sorted(glob.glob(".github/workflows/*.yml")):
    text = open(path, encoding="utf-8").read()
    if yaml:
        try:
            yaml.safe_load(text)
        except Exception as e:
            print(f"::error file={path}::not valid YAML: {e}"); ok = False
    for n, line in enumerate(text.splitlines(), 1):
        m = re.match(r"\s*(?:-\s*)?uses:\s*([^\s#]+)", line)
        if not m:
            continue
        ref = m.group(1)
        if ref.startswith("./"):
            continue
        if not re.fullmatch(r"[\w.-]+/[\w./-]+@[0-9a-f]{40}", ref):
            print(f"::error file={path},line={n}::action not pinned to a full commit SHA: {ref}"); ok = False
print("workflows checked" + ("" if yaml else " (PyYAML missing: YAML not parsed)"))
sys.exit(0 if ok else 1)
PY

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
python3 - <<'PY' || status=1
import re, sys
lock = open("Cargo.lock", encoding="utf-8").read().split("[[package]]")[1:]
there = {re.search(r'name = "(.*)"', p)[1] for p in lock if "source = " in p}
lines = open("tools/licenses/crates.txt", encoding="utf-8").read().splitlines()
known = {line.split(":")[0] for line in lines if line and not line.startswith("#")}
for name in sorted(there - known):
    print(f"::error file=tools/licenses/crates.txt::{name} is somebody else's and is not in the list: write it ourselves, or say why not")
for name in sorted(known - there):
    print(f"::error file=tools/licenses/crates.txt::{name} is in the list and not in Cargo.lock any more")
print(f"{len(there)} crates of others, all of them known" if there == known else "the list is not right")
sys.exit(there != known)
PY

step "The interface's context is not asked inside itself"
python3 tools/ci/one_lock.py || status=1

step "Package checks' own tests"
[ -f tools/native/test_check.py ] && { python3 -m unittest discover -s tools/native -p 'test_*.py' 2>&1 | tail -3 || status=1; }

step "The checks' own tests"
python3 -m unittest discover -s tools/ci -p 'test_*.py' 2>&1 | tail -3 || status=1

[ "$status" = 0 ] && echo "Static checks passed." || echo "Static checks FAILED."
exit "$status"
