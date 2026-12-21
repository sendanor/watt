#!/bin/sh
# Exercise real worktrees without adding branches to the operator's clone.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
export WATT=${WATT:-"$root/target/debug/watt"}
case "$WATT" in /*) ;; *) WATT=$PWD/$WATT ;; esac
. "$root/scripts/scratch.sh"
watt_scratch test-ticket
scratch=$watt_tmp
cd "$scratch"
# Interrupt an actual workspace setup after its child writes Wasm.
# The setup must clean its own seed without touching another caller's file.
mkdir "temp files"
printf 'keep' > "temp files/keep.wasm"
cat > interrupt <<'HOST'
#!/bin/sh
set -eu
printf 'partial' > "$TMPDIR/partial.wasm"
kill -TERM "$PPID"
HOST
chmod +x interrupt
status=0
TMPDIR="$PWD/temp files" WATT="$PWD/interrupt" "$root/scripts/workspace.sh" --dir aborted || status=$?
test "$status" = 143
test "$(ls -A 'temp files')" = keep.wasm
test "$(cat 'temp files/keep.wasm')" = keep
echo 'PASS interrupted workspace cleanup'
git init -q base
cp -R "$root/bootstrap" "$root/examples" "$root/scripts" base/
git -C base add bootstrap examples scripts
git -C base -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm base
ticket=base/scripts/ticket.sh
if "$ticket" new '../wrong' bad; then exit 1; fi
if "$ticket" new existing base; then exit 1; fi
if "$ticket" batch invalid valid ../bad; then exit 1; fi
if "$ticket" batch duplicate valid valid; then exit 1; fi
if "$ticket" batch base valid; then exit 1; fi
if "$ticket" serve base; then exit 1; fi
test ! -e invalid && test ! -e duplicate
"$ticket" new single "work one"
if "$ticket" batch conflict valid single; then exit 1; fi
test ! -e conflict
"$ticket" batch "work group" w1 w2
one="work group/w1"
two="work group/w2"
test "$(git -C "$two" branch --show-current)" = codex/w2
test "$(git -C "$one" rev-parse HEAD)" = "$(git -C "$two" rev-parse HEAD)"
disk="$one/target/ticket"
node "$root/scripts/test-ticket.mjs" "$ticket" "$one" "$two"
for source in "$one"/bootstrap/*.watt; do
    cmp "$source" "$disk/files/${source##*/}"
done
test -s "$disk/files/measure.wasm"
echo ';; local measurement change' >> "$disk/files/measure.watt"
"$ticket" review "$one" | grep '^+;; local measurement change'
cmp "$two"/bootstrap/measure.watt "$two"/target/ticket/files/measure.watt
mv "$disk/files/measure.watt" "$scratch/measure.watt"
"$ticket" review "$one" | grep '^Missing from ticket disk: measure.watt$'
mv "$scratch/measure.watt" "$disk/files/measure.watt"
echo ';; ticket one only' >> "$disk/files/compiler.watt"
"$ticket" review "$one" | grep '^+;; ticket one only'
test -z "$("$ticket" review "$two")"
cmp "$one/bootstrap/compiler.watt" "$two"/target/ticket/files/compiler.watt
"$WATT" run --shell --disk "$disk" watt.wasm -- <<'COMMANDS'
build compiler.watt candidate.wasm
--compiler candidate.wasm build compiler.watt rebuilt.wasm
--compiler candidate.wasm test square.watt
COMMANDS
cmp "$disk/files/candidate.wasm" "$disk/files/rebuilt.wasm"
test ! -e "$two"/target/ticket/files/candidate.wasm
echo 'PASS isolated ticket worktrees and fixed point'
