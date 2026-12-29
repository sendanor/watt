#!/bin/sh
# Cargo invokes this file again as a compiler wrapper for workspace crates.
# Avoid rebuilding or measuring the Wasmtime dependency graph.
set -eu
if [ "${WATT_COVERAGE_WRAPPER:-}" = 1 ]; then
    exec "$@" -C instrument-coverage
fi
# TODO WATT-096 Verify the accepted revision and every original test identity with fresh coverage.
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
. ./scripts/coverage-evidence.sh
coverage_evidence_begin "$@"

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
evidence_complete=1
if ! coverage_evidence_objects "$CARGO_TARGET_DIR/debug/watt" "$unit" \
    "$work/merged" "$out/rust.lcov" "$out/rust.txt" "$work/tests.log"; then
    echo 'Coverage evidence copy incomplete; the test gate continues.' >&2
    evidence_complete=0
fi
# Restore the normal binary so subsequent commands do not write raw profiles.
cargo build --locked "$@"

find src -type f -name '*.rs' -print | sort > "$work/expected"
sed -n 's|^SF:.*/src/|src/|p' "$out/rust.lcov" | sort > "$work/measured"
gate=0
diff -u "$work/expected" "$work/measured" || gate=$?
# WATT-004 Compare the full inventory and exact totals, including failure replay.
# Check exact counts. A percentage rounded to 100.00 can hide missed lines.
awk -F: '
    /^LF:/  { lines += $2 }
    /^LH:/  { hit += $2 }
    /^FNF:/ { functions += $2 }
    /^FNH:/ { called += $2 }
    END { exit !(lines && functions && lines == hit && functions == called) }
' "$out/rust.lcov" || gate=$?
# The optional receipt contains the true gate outcome, including a coverage
# miss, so an uncovered line can be investigated without losing its profile.
if [ "$evidence_complete" = 1 ]; then
    if ! coverage_evidence_finish "$gate"; then
        echo 'Coverage evidence incomplete; see the independent gate status.' >&2
    fi
fi
exit "$gate"
