#!/usr/bin/env bash
# Decide which CI jobs a change needs (.github/workflows/ci.yml, job `changes`).
#
#   tools/ci/changes.sh <base sha or empty> <head sha>      prints name=true|false lines
#   CI_ALL=1 tools/ci/changes.sh                           everything true (schedule, release, manual)
#
# The diff is between two trees, base..head, so it needs both commits but no history in between:
# a push of ten commits is compared with the commit before the push, not just with HEAD~1 (the old
# filter's mistake with fetch-depth 2). If the base can't be fetched (new branch, force push), or
# the CI itself changed, every job runs.
set -euo pipefail
base=${1:-} head=${2:-HEAD}
outputs=(root player app package licences)
all() { for o in "${outputs[@]}"; do echo "$o=true"; done; exit 0; }
[ "${CI_ALL:-0}" = 1 ] && all
if [ -z "$base" ] || [ "$base" = 0000000000000000000000000000000000000000 ]; then
    echo "No base commit: running everything." >&2; all
fi
if ! git cat-file -e "$base^{commit}" 2>/dev/null; then
    git fetch --no-tags --quiet --depth=1 origin "$base" 2>/dev/null || true
fi
if ! git cat-file -e "$base^{commit}" 2>/dev/null; then
    echo "Base $base is not reachable (force push?): running everything." >&2; all
fi
files=$(git diff --name-only "$base" "$head")
echo "Changed files:" >&2
printf '%s\n' "$files" | sed 's/^/  /' >&2
# (Not through a pipe: grep leaves it at the first match, and a long list still being written to it
# then counts as "no", under pipefail.)
has() { grep -Eq "$1" <<< "$files"; }
# The CI itself changed: run all of it, so a broken job can't hide behind a filter.
has '^(\.github/|tools/ci/)' && all

core='crates/(core|media-proxy|http|lang|gist|base|type|ui|window|tools)/|Cargo\.(toml|lock)$|clippy\.toml$'
# The workspace's Cargo.toml and Cargo.lock decide every crate's dependencies, the player's too.
player='crates/(veylo-player|picture-check|http|base)/|Cargo\.(toml|lock)$|clippy\.toml$'
# Files the app compiles in: its own tree, the crates, and the texts it embeds (include_str!/bytes!).
app_inputs='apps/veylo/|branding/|LICENSE$|PRIVACY\.md$|THIRD_PARTY_LICENSES\.md$'
# Files that make or install a package.
packaging='tools/release\.sh$|tools/do\.sh$|tools/native/|tools/licenses/|licenses/|install\.sh$|install\.ps1$'

yes_no() { has "$1" && echo true || echo false; }
echo "root=$(yes_no "^($core)")"
echo "player=$(yes_no "^($player)")"
# App clippy/tests: anything it compiles, the player included (its API is the app's).
echo "app=$(yes_no "^($app_inputs|$core|$player)")"
# Packages, installers, launch checks, renderer colour tests, UI walk and emulators: also for a
# player change, because only the packaged app proves the picture still reaches the screen.
echo "package=$(yes_no "^($app_inputs|$core|$player|$packaging)")"
# Licence notices regenerated from Cargo.lock.
echo "licences=$(yes_no '^(Cargo\.lock|tools/licenses/|licenses/)')"
