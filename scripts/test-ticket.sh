#!/bin/sh
# Exercise real worktrees without adding branches to the operator's clone.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
export WATT=${WATT:-"$root/target/debug/watt"}
case "$WATT" in /*) ;; *) WATT=$PWD/$WATT ;; esac
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cd "$scratch"
git init -q base
cp -R "$root/bootstrap" "$root/examples" "$root/scripts" base/
git -C base add bootstrap examples scripts
git -C base -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm base
ticket=base/scripts/ticket.sh
if "$ticket" new '../wrong' bad; then exit 1; fi
if "$ticket" new existing base; then exit 1; fi
"$ticket" new w1 "work one"
"$ticket" new w2 two
test "$(git -C two branch --show-current)" = codex/w2
disk='work one/target/ticket'
echo ';; ticket one only' >> "$disk/files/compiler.watt"
"$ticket" review "work one" | grep '^+;; ticket one only'
test -z "$("$ticket" review two)"
cmp "work one/bootstrap/compiler.watt" two/target/ticket/files/compiler.watt
"$WATT" run --shell --disk "$disk" watt.wasm -- <<'COMMANDS'
build compiler.watt candidate.wasm
--compiler candidate.wasm build compiler.watt rebuilt.wasm
--compiler candidate.wasm test square.watt
COMMANDS
cmp "$disk/files/candidate.wasm" "$disk/files/rebuilt.wasm"
test ! -e two/target/ticket/files/candidate.wasm
echo 'PASS isolated ticket worktrees and fixed point'
