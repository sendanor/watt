#!/bin/sh
# Use C0, the latest fixed point and WABT on the very same WAT files.
set -eu
cd "$(dirname "$0")/.."
watt=${WATT:-target/debug/watt}
mkdir -p target
work=$(mktemp -d target/compat.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
cp examples/compat/* bootstrap/compiler.watt "$work/"
guest() {
    module=$1
    shift
    PATH=/nonexistent "$watt" run --wasi --root "$work" "$work/$module.wasm" -- "$@"
}
"$watt" build "$work/compiler.watt" -o "$work/c1.wasm"
guest c1 build compiler.watt -o c2.wasm
guest c2 build compiler.watt -o c3.wasm
cmp "$work/c2.wasm" "$work/c3.wasm"
for src in "$work"/*.wat "$work"/*.watt; do
    file=${src##*/}
    name=${file%.*}
    if [ "$name" = compiler ]; then continue; fi
    case "$file" in
        *.wat) wat2wasm "$src" -o "$work/ref-$name.wasm" ;;
    esac
    "$watt" build "$src" -o "$work/c0-$name.wasm"
    guest c3 build "$file" -o "c3-$name.wasm"
done
for name in aliases bindings report type-only; do
    "$watt" test --emit-wasm "$work/$name.watt" -o "$work/c0-$name-tests.wasm" --report "$work/c0-$name.json"
    guest c3 test --emit-wasm "$name.watt" -o "c3-$name-tests.wasm" --report "c3-$name.json"
done
for file in "$work"/*.wasm; do wasm-validate "$file"; done
node scripts/compat.cjs "$work"
