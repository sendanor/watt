#!/bin/sh
# Cargo invokes this file again as a compiler wrapper for workspace crates.
# Avoid rebuilding or measuring the Wasmtime dependency graph.
set -eu
if [ "${WATT_COVERAGE_WRAPPER:-}" = 1 ]; then
    exec "$@" -C instrument-coverage
fi
# Keep each run bound to one revision and preserve evidence for every test identity.
cd "$(dirname "$0")/.."
PATH="$(rustc --print target-libdir)/../bin:$PATH"
command -v llvm-cov >/dev/null && command -v llvm-profdata >/dev/null || {
    echo 'Install llvm-tools-preview or matching LLVM tools on PATH.' >&2
    exit 1
}
export CARGO_TARGET_DIR="$PWD/target"
out="$CARGO_TARGET_DIR/coverage"
mkdir -p "$out"
if [ -n "${WATT_COVERAGE_SHARDS:-}" ]; then umask 077; fi
. ./scripts/scratch.sh
watt_testdir "$out/run.XXXXXXXX"
work=$watt_tmp
# Retain failed or abandoned sharded evidence; generic scratch recovery
# deliberately does not collect the distinct sharded marker. Only a successful
# exact gate with no remaining lease holder can collect its own directory.
coverage_shard_cleanup() {
    status=$1
    exec 9>&-
    [ "$status" = 0 ] || return 0
    [ -d "$work" ] && [ ! -L "$work" ] || return 0
    (
        flock -n 8 || exit 0
        [ "$(cat "$work/.watt-test-owner")" = watt-sharded-retained-v1 ] || exit 0
        rm -rf "$work"
    ) 8<"$work/.watt-test-lock" || :
}
if [ -n "${WATT_COVERAGE_SHARDS:-}" ]; then
    command -v flock >/dev/null || exit 2
    printf '%s\n' watt-sharded-retained-v1 > "$work/.watt-test-owner"
    trap 'coverage_shard_cleanup "$?"' EXIT
fi
. ./scripts/coverage-evidence.sh
coverage_evidence_begin "$@"
if [ -n "${WATT_COVERAGE_SHARDS:-}" ]; then
    [ -n "$coverage_evidence" ] || { echo 'Sharded coverage requires retained evidence.' >&2; exit 2; }
fi

# Opt-in pilot: Cargo selects and builds the suite once and supplies its
# normal test runtime environment to the host runner.
coverage_tests() {
    case "${WATT_COVERAGE_SHARDS:-}" in
        '') cargo test --locked "$@" -- --show-output ;;
        * )
            [ "$#" = 0 ] || { echo 'Sharded coverage requires the unfiltered native suite.' >&2; return 2; }
            [ -z "${CARGO_BUILD_TARGET:-}" ] || { echo 'Sharded coverage requires the host target.' >&2; return 2; }
            [ "${RUST_TEST_THREADS:-}" = 1 ] && [ "${RAYON_NUM_THREADS:-}" = 1 ] || {
                echo 'Sharded coverage requires serial compiler and thread limits.' >&2; return 2;
            }
            case "$PWD" in *[[:space:]]*) echo 'Sharded coverage requires a checkout path without whitespace.' >&2; return 2;; esac
            python3 scripts/coverage-shards.py --prepare || return 2
            host=$(rustc -vV | sed -n 's/^host: //p')
            [ -n "$host" ] || return 2
            runner="CARGO_TARGET_$(printf '%s' "$host" | tr '[:lower:]-' '[:upper:]_')_RUNNER"
            if printenv "$runner" >/dev/null 2>&1; then
                echo 'Sharded coverage does not replace an existing target runner.' >&2; return 2
            fi
            env "$runner=$PWD/scripts/coverage-shards.py" cargo test --locked -- --show-output ;;
    esac
}

if ! WATT_COVERAGE_WRAPPER=1 RUSTC_WORKSPACE_WRAPPER="$PWD/scripts/coverage.sh" \
    WATT_TEST_SCRATCH="$work" LLVM_PROFILE_FILE="$work/%m-%p.profraw" CARGO_TERM_COLOR=never \
    coverage_tests "$@" > "$work/tests.log" 2>&1
then
    cat "$work/tests.log" >&2
    exit 1
fi
grep '^test result:' "$work/tests.log"
for source in bootstrap/*.watt; do
    grep -F "${source##*/}: " "$work/tests.log"
done
if [ -n "${WATT_COVERAGE_SHARDS:-}" ]; then
    # Cargo ended; reacquire on a distinct open description. Any child
    # retaining the original lease means profiles may still be changing.
    exec 9>&-
    exec 9<"$work/.watt-test-lock"
    flock -n 9 || { echo 'Sharded coverage descendants still own the run.' >&2; exit 2; }
    WATT_TEST_SCRATCH="$work" python3 scripts/coverage-shards.py --verify >> "$work/tests.log"
    unit=$(cat "$work/unit-object")
    cp "$work/reviewed-inventory.json" "$coverage_evidence/reviewed-inventory.json"
    cp "$work/shard-receipts.json" "$coverage_evidence/shard-receipts.json"
else
    unit=$(sed -n 's/^ *Running unittests src\/main.rs (\(.*\))$/\1/p' "$work/tests.log")
fi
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
    [ -z "${WATT_COVERAGE_SHARDS:-}" ] || exit 2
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
        [ -z "${WATT_COVERAGE_SHARDS:-}" ] || exit 2
    fi
fi
exit "$gate"
