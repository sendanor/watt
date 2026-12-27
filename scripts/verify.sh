#!/bin/sh
# Cross-check C0 output against an independent assembler, validator and host.
set -eu
cd "$(dirname "$0")/.."
watt=${WATT:-target/debug/watt}
. ./scripts/scratch.sh
# TODO WATT-005 Verify case replay, named types, diagnostic spans and stable duplicate report bytes on the frozen CLI.
# TODO WATT-051 Verify the reviewed tree and rerun native and guest regressions after local integration.
watt_scratch verify
work=$watt_tmp
wat2wasm examples/hello.wat -o "$work/reference.wasm"
"$watt" build examples/hello.wat -o "$work/hello.wasm"
"$watt" build examples/bytes.watt -o "$work/bytes.wasm"
"$watt" build examples/link/src/main.watt -o "$work/link.wasm"
"$watt" build examples/square/square.watt -o "$work/release.wasm"
"$watt" test --emit-wasm examples/square/square.watt -o "$work/suite.wasm"
for name in a b bad; do
    wat2wasm "examples/square/$name.wat" -o "$work/$name.wasm"
done

# An ordinary import must survive even when it names the same file and
# function as a source import. The module must work with a host binding.
cp examples/link/lib/math.watt "$work/math.watt"
cat > "$work/mixed.watt" <<'WATT'
(module
  (import-source "math.watt" "add" (func $local (param i32 i32) (result i32)))
  (import "math.watt" "add" (func $host (param i32 i32) (result i32)))
  (func (export "local") (result i32) i32.const 5 i32.const 3 call $local)
  (func (export "main") (result i32) i32.const 5 i32.const 3 call $host))
WATT
"$watt" build --root "$work" "$work/mixed.watt" -o "$work/mixed.wasm"
sed '/import-source/d; /export "local"/d' "$work/mixed.watt" > "$work/control.wat"
"$watt" build --root "$work" "$work/control.wat" -o "$work/control.wasm"
mv "$work/math.watt" "$work/hidden"
"$watt" build --root "$work" "$work/control.wat" -o "$work/absent.wasm"
cmp "$work/control.wasm" "$work/absent.wasm"
for file in "$work"/*.wasm; do
    wasm-validate "$file"
done
node scripts/verify.cjs "$work"
