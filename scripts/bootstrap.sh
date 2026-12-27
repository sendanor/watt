#!/bin/sh
# Rebuild from source with no native tools available to the guest.
set -eu
cd "$(dirname "$0")/.."
watt=${WATT:-target/debug/watt}
mkdir -p target
. ./scripts/scratch.sh
# TODO WATT-006 Compare both compiler generations, independent WASI output and private rebuilds from the same sources.
watt_testdir target/bootstrap.XXXXXXXX
work=$watt_tmp
cp bootstrap/compiler.watt examples/hello.wat examples/hello-wasi.wat examples/bytes.watt examples/square/* "$work/"
printf '%s\n' '(module (func (result i32) i64.const 42))' > "$work/type-error.watt"
printf '%s\n' '(module (func (call $missing)))' > "$work/undefined.watt"
printf '%s\n' '(module (func (test (args) (expect 1))))' > "$work/private.watt"
printf '%s\n' '(module (func (result i32)' > "$work/syntax.watt"

cat > "$work/quoted.wat" <<'WAT'
(module (func (export "main") (result i32) (local $"count (;)" i32)
  i32.const 42 local.set $"count\20(;)" local.get $"count (;)"))
WAT
printf '%s\n' '(module (func (local $x i32) (local $"\78" i32)))' > "$work/duplicate.watt"

guest() {
    compiler=$1
    shift
    PATH=/nonexistent "$watt" run --wasi --root "$work" "$work/$compiler.wasm" -- "$@"
}

"$watt" build "$work/compiler.watt" -o "$work/c1.wasm"
guest c1 build compiler.watt -o c2.wasm
guest c2 build compiler.watt -o c3.wasm
cmp "$work/c2.wasm" "$work/c3.wasm"
echo "PASS C2 and C3 are byte-identical"

# Invoke the same source fixtures through C0 and each WASI compiler.
build() {
    if [ "$stage" = c0 ]; then
        "$watt" build "$work/$1" -o "$work/$2"
    else
        guest "$stage" build "$1" -o "$2"
    fi
}
suite() {
    if [ "$stage" = c0 ]; then
        "$watt" test --emit-wasm "$work/$1.watt" -o "$work/$stage-$1-suite.wasm"
    else
        guest "$stage" test --emit-wasm "$1.watt" -o "$stage-$1-suite.wasm"
    fi
}
for stage in c0 c1 c2 c3; do
    for name in hello hello-wasi a b bad quoted; do
        build "$name.wat" "$stage-$name.wasm"
    done
    for name in square bytes; do
        build "$name.watt" "$stage-$name.wasm"
        suite "$name"
        "$watt" test "$work/c0-$name-suite.wasm" --target "$work/$stage-$name.wasm"
    done
    test "$("$watt" run "$work/$stage-hello.wasm")" = 42
    test "$("$watt" run --wasi "$work/$stage-hello-wasi.wasm")" = "Hello world!"
    test "$("$watt" run "$work/$stage-quoted.wasm")" = 42
    for invalid in type-error undefined private syntax duplicate; do
        status=0
        build "$invalid.watt" rejected.wasm 2>"$work/diagnostic" || status=$?
        test "$status" = 2 && test -s "$work/diagnostic" && test ! -e "$work/rejected.wasm" || {
            echo "FAIL $stage did not reject $invalid correctly" >&2
            exit 1
        }
    done
    echo "PASS $stage shared fixtures"
done
for file in "$work"/*.wasm; do wasm-validate "$file"; done
node scripts/bootstrap.cjs "$work"
mkdir -p target/bootstrap
cp "$work/c1.wasm" "$work/c2.wasm" "$work/c3.wasm" target/bootstrap/
