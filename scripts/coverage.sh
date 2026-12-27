#!/bin/sh
# Cargo invokes this file again as a compiler wrapper for workspace crates.
# Avoid rebuilding or measuring the Wasmtime dependency graph.
set -eu
if [ "${WATT_COVERAGE_WRAPPER:-}" = 1 ]; then
    exec "$@" -C instrument-coverage
fi

cd "$(dirname "$0")/.."
PATH="$(rustc --print target-libdir)/../bin:$PATH"
command -v llvm-cov >/dev/null && command -v llvm-profdata >/dev/null || {
    echo 'Install llvm-tools-preview or matching LLVM tools on PATH.' >&2
    exit 1
}
export CARGO_TARGET_DIR="$PWD/target"
out="$CARGO_TARGET_DIR/coverage"
mkdir -p "$out"
. ./scripts/scratch.sh
watt_testdir "$out/run.XXXXXXXX"
work=$watt_tmp

if ! WATT_COVERAGE_WRAPPER=1 RUSTC_WORKSPACE_WRAPPER="$PWD/scripts/coverage.sh" \
    WATT_TEST_SCRATCH="$work" LLVM_PROFILE_FILE="$work/%m-%p.profraw" CARGO_TERM_COLOR=never \
    cargo test --locked "$@" -- --show-output > "$work/tests.log" 2>&1
then
    cat "$work/tests.log" >&2
    exit 1
fi
grep '^test result:' "$work/tests.log"
for source in bootstrap/*.watt; do
    grep -F "${source##*/}: " "$work/tests.log"
done
unit=$(sed -n 's/^ *Running unittests src\/main.rs (\(.*\))$/\1/p' "$work/tests.log")
test -f "$unit"
llvm-profdata merge -sparse "$work"/*.profraw -o "$work/merged"
rust_coverage() {
    llvm-cov "$@" "$CARGO_TARGET_DIR/debug/watt" -object "$unit" -instr-profile="$work/merged" src
}
rust_coverage report
rust_coverage export -format=lcov > "$out/rust.lcov"
rust_coverage show -show-instantiations=false > "$out/rust.txt"
# Restore the normal binary so subsequent commands do not write raw profiles.
cargo build --locked "$@"

find src -type f -name '*.rs' -print | sort > "$work/expected"
sed -n 's|^SF:.*/src/|src/|p' "$out/rust.lcov" | sort > "$work/measured"
diff -u "$work/expected" "$work/measured"
# WATT-004 Compare the full inventory and exact totals, including failure replay.
# Check exact counts. A percentage rounded to 100.00 can hide missed lines.
awk -F: '
    /^LF:/  { lines += $2 }
    /^LH:/  { hit += $2 }
    /^FNF:/ { functions += $2 }
    /^FNH:/ { called += $2 }
    END { exit !(lines && functions && lines == hit && functions == called) }
' "$out/rust.lcov"
