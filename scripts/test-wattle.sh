#!/bin/sh
# Exercise the launcher without creating branches in the operator's clone.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
export WATT=${WATT:-"$root/target/debug/watt"}
case "$WATT" in /*) ;; *) WATT=$PWD/$WATT ;; esac
. "$root/scripts/scratch.sh"
watt_scratch test-wattle
cd "$watt_tmp"
scratch=$PWD

git init -q base
cp -R "$root/bootstrap" "$root/examples" "$root/scripts" base/
git -C base add bootstrap examples scripts
git -C base -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm base
cd base
launcher=$PWD/scripts/wattle.sh
tree="$scratch/work one"
"$launcher" issue-123 "$tree" -- <<'COMMANDS'
cp square.watt saved.watt
exit
COMMANDS
test "$(git -C "$tree" branch --show-current)" = codex/issue-123
disk="$tree/target/ticket"
cmp "$disk/files/square.watt" "$disk/files/saved.watt"
"$launcher" issue-123 "$tree" -- test saved.watt > "$scratch/guest.log"
grep -q 'PASS test_square' "$scratch/guest.log"
if "$launcher" wrong "$tree"; then exit 1; fi
if "$launcher" invalid "$scratch/missing" --disk "$disk"; then exit 1; fi
test ! -e "$scratch/missing"

# A Git project that tracks the directory layout uses its worktree directly.
cd "$scratch"
cp -R "$disk" layout
git -C layout init -q
git -C layout add .
git -C layout -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm workspace
cd layout
tracked="$scratch/tracked worktree"
"$launcher" second "$tracked" -- cp saved.watt edited.watt
test "$(git -C "$tracked" status --porcelain -- files/edited.watt)" = '?? files/edited.watt'
test ! -e files/edited.watt
test ! -e "$tracked/target/ticket"
"$launcher" second "$tracked" --allow-ai echo --ai-command explain --     explain edited.watt --lines 2-4 --question "How does square work?" > "$scratch/explain.json"
grep -q 'How does square work?' "$scratch/explain.json"
git -C "$tracked" config user.name Fixture
git -C "$tracked" config user.email fixture@example.invalid
"$launcher" second "$tracked" --allow-git -- git add edited.watt
commit=$("$launcher" second "$tracked" --allow-git -- git commit -m 'Save the guest edit')
test "$commit" = "$(git -C "$tracked" rev-parse HEAD)"
test "$(git -C "$tracked" diff-tree --no-commit-id --name-only -r HEAD)" = files/edited.watt
echo 'PASS worktree creation, shell reuse, AI grants and Git commit'
