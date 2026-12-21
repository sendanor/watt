#!/bin/sh
# Create a development disk from the guest sources and a trusted seed.
set -eu
usage() {
    echo 'Usage: scripts/workspace.sh [--dir] NEW_DISK' >&2
    exit 2
}
case "$#" in
    1) disk=$1 ;;
    2) test "$1" = --dir || usage; disk=$2 ;;
    *) usage ;;
esac
test "$disk" != --dir || usage
root=$(cd "$(dirname "$0")/.." && pwd)
watt=${WATT:-"$root/target/debug/watt"}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [ -n "${WATT_SEED:-}" ]; then
    cp "$WATT_SEED" "$work/seed.wasm"
else
    "$watt" build --root "$root" "$root/bootstrap/compiler.watt" -o "$work/seed.wasm"
fi
"$watt" disk create "$@" "$work/seed.wasm" "$root/bootstrap/compiler.watt" \
    "$root/bootstrap/editor.watt" "$root/bootstrap/library.watt" "$root/bootstrap/shell.watt" "$root/bootstrap/tools.watt" "$root/bootstrap/source.watt" "$root/examples/hello-wasi.wat" \
    "$root/examples/square/square.watt" "$root/examples/square/bad.wat"
"$watt" disk put "$disk" src/main.watt "$root/examples/link/src/main.watt"
"$watt" disk put "$disk" lib/math.watt "$root/examples/link/lib/math.watt"
build() {
    PATH=/nonexistent "$watt" run --wasi --disk "$disk" "$1" -- build "$2" -o "$3"
}
build seed.wasm compiler.watt c2.wasm
build c2.wasm compiler.watt compiler.wasm
for name in c2 compiler; do
    "$watt" disk cat "$disk" "$name.wasm" > "$work/$name.wasm"
done
cmp "$work/c2.wasm" "$work/compiler.wasm"
build compiler.wasm editor.watt editor.wasm
build compiler.wasm shell.watt shell.wasm
build compiler.wasm tools.watt tools.wasm
build compiler.wasm source.watt source.wasm
build compiler.wasm library.watt library.wasm
# The CLI and the interactive shell are the same guest, including its parser.
"$watt" disk cat "$disk" shell.wasm > "$work/watt.wasm"
"$watt" disk put "$disk" watt.wasm "$work/watt.wasm"
