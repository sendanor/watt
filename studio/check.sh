#!/bin/sh
# Run from the repository root after staging the Worker modules.
set -eu
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="$PWD/target/studio-runtime"
# TODO WATT-007 Verify the staged guest, runtime, worker and adapters at the same revision with independent browser checks.
manifest=studio/runtime/Cargo.toml
cargo fmt --manifest-path "$manifest" --check
cargo clippy --locked --manifest-path "$manifest" --all-targets -- -D warnings
. ./scripts/scratch.sh
watt_testdir "$CARGO_TARGET_DIR/test.XXXXXXXX"
work=$watt_tmp
WATT_COVERAGE_WRAPPER=1 RUSTC_WORKSPACE_WRAPPER="$PWD/scripts/coverage.sh" \
    LLVM_PROFILE_FILE="$work/%m-%p.profraw" CARGO_TERM_COLOR=never \
    cargo test --locked --manifest-path "$manifest" >"$work/log" 2>&1 || { cat "$work/log"; exit 1; }
cat "$work/log"
unit=$(sed -n 's/^ *Running unittests src\/lib.rs (\(.*\))$/\1/p' "$work/log")
PATH="$(rustc --print target-libdir)/../bin:$PATH"
llvm-profdata merge -sparse "$work"/*.profraw -o "$work/merged"
# LLVM may retain the relative #[path] of the shared editor bridge.
# Report every production file in this unit and require the bridge explicitly.
llvm-cov report "$unit" -instr-profile="$work/merged" --ignore-filename-regex="tests[.]rs$|^/rustc/" >"$work/report"
cat "$work/report"
llvm-cov show "$unit" -instr-profile="$work/merged" --ignore-filename-regex="tests[.]rs$|^/rustc/" | grep -E " +0[|]" || true
grep -q "editor/bridge[.]rs" "$work/report"
awk '$1=="TOTAL" && $5>0 && $6==0 && $8>0 && $9==0 {ok=1} END{exit !ok}' "$work/report"
node --test --test-isolation=none --experimental-test-coverage \
    --test-coverage-include='studio/site/worker/*.mjs' --test-coverage-lines=100 \
    --test-coverage-functions=100 studio/test.mjs
