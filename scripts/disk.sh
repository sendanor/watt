#!/bin/sh
# The seed compiler and sources are the only files supplied to the guest.
set -eu
cd "$(dirname "$0")/.."
watt=${WATT:-target/debug/watt}
mkdir -p target
. ./scripts/scratch.sh
watt_testdir target/disk.XXXXXXXX
work=$watt_tmp
img=$work/workspace.wdisk
"$watt" build bootstrap/compiler.watt -o "$work/c1.wasm"
"$watt" disk create "$img" "$work/c1.wasm" bootstrap/compiler.watt \
    examples/hello-wasi.wat examples/hello.wat examples/square/square.watt

guest() {
    module=$1
    shift
    PATH=/nonexistent "$watt" run --wasi --disk "$img" "$module" -- "$@"
}
guest c1.wasm build compiler.watt -o c2.wasm
guest c2.wasm build compiler.watt -o c3.wasm
for generation in c2 c3; do
    "$watt" disk cat "$img" "$generation.wasm" > "$work/$generation.wasm"
    wasm-validate "$work/$generation.wasm"
done
cmp "$work/c2.wasm" "$work/c3.wasm"

# Each invocation starts a new process. Move the image to a different
# directory before repeating the builds to rule out hidden side files.
exercise() {
    guest c3.wasm build hello.wat -o hello.wasm
    test "$("$watt" run --disk "$img" hello.wasm)" = 42
    guest c3.wasm build hello-wasi.wat -o 'hello world.wasm'
    test "$(guest '/home/hello world.wasm')" = 'Hello world!'
    guest c3.wasm build square.watt -o square.wasm
    guest c3.wasm test --emit-wasm square.watt -o suite.wasm
    "$watt" test --disk "$img" suite.wasm --target square.wasm
}
exercise
mkdir "$work/restart"
cp "$img" "$work/restart/reopened.wdisk"
img=$work/restart/reopened.wdisk
exercise
cmp "$work/workspace.wdisk" "$img"
echo "PASS disk self-rebuild, execution, test extraction and restart"
