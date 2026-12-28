#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
. "$root/scripts/scratch.sh"
watt_scratch coverage-evidence-test
scratch=$watt_tmp
mkdir "$scratch/repo"
cd "$scratch/repo"
git init -q
git config user.name Coverage
git config user.email coverage@example.invalid
printf '%s\n' lock > Cargo.lock
git add Cargo.lock
git commit -qm fixture
. "$root/scripts/coverage-evidence.sh"
# Fake only tool version commands: no actual coverage gate can be produced
# by this script. Test the exact artifact preservation and manifest plumbing.
rustc() { echo rustc-version-fixture; }
cargo() { echo cargo-version-fixture; }
llvm-cov() { echo llvm-cov-version-fixture; }
llvm-profdata() { echo llvm-profdata-version-fixture; }
for file in watt unit merged lcov text log; do
    printf '%s\n' "fixture-$file" > "$scratch/$file"
done
preserve() {
    coverage_evidence_objects "$scratch/watt" "$scratch/unit" "$scratch/merged" \
        "$scratch/lcov" "$scratch/text" "$scratch/log"
}
unset WATT_COVERAGE_EVIDENCE_DIR
coverage_evidence_begin
preserve
coverage_evidence_finish 0
test -z "$coverage_evidence"
# A preexisting directory or symlink must never be reused.
mkdir "$scratch/existing"
ln -s "$scratch/existing" "$scratch/link"
for path in relative "$scratch/existing" "$scratch/link"; do
    WATT_COVERAGE_EVIDENCE_DIR="$path"
    if coverage_evidence_begin 2>/dev/null; then exit 1; fi
done
test -z "$(ls -A "$scratch/existing")"
# Verify a dirty tree is rejected before creating a destination.
printf changed >> Cargo.lock
WATT_COVERAGE_EVIDENCE_DIR="$scratch/dirty"
if coverage_evidence_begin 2>/dev/null; then exit 1; fi
test ! -e "$scratch/dirty"
git restore Cargo.lock
git update-index --assume-unchanged Cargo.lock
WATT_COVERAGE_EVIDENCE_DIR="$scratch/assumed"
if coverage_evidence_begin 2>/dev/null; then exit 1; fi
test ! -e "$scratch/assumed"
git update-index --no-assume-unchanged Cargo.lock
# Both actual gate results receive their own immutable identity; the caller
# may diagnose a missed line without replaying the measured test run.
for status in 0 1; do
    WATT_COVERAGE_EVIDENCE_DIR="$scratch/receipt-$status"
    coverage_evidence_begin --locked
    preserve
    coverage_evidence_finish "$status"
    (
        cd "$coverage_evidence"
        test "$(cat COMPLETE)" = watt-coverage-evidence-v1
        test "$(cat outcome.txt)" = "coverage_gate_exit=$status"
        grep -qx "commit=$(git -C "$scratch/repo" rev-parse HEAD)" identity.txt
        grep -qx "tree=$(git -C "$scratch/repo" rev-parse 'HEAD^{tree}')" identity.txt
        sha256sum --quiet -c SHA256SUMS
        (cd "$scratch/repo" && sha256sum --quiet -c "$coverage_evidence/source.sha256")
        cmp "$scratch/watt" watt.instrumented
        cmp "$scratch/unit" unit.instrumented
        cmp "$scratch/merged" summary.profdata
        cmp "$scratch/lcov" rust.lcov
        cmp "$scratch/text" rust.txt
        cmp "$scratch/log" tests.log
    )
done
# No completed receipt when an artifact is missing or source changed.
WATT_COVERAGE_EVIDENCE_DIR="$scratch/incomplete"
coverage_evidence_begin
if coverage_evidence_objects "$scratch/missing" "$scratch/unit" "$scratch/merged" \
    "$scratch/lcov" "$scratch/text" "$scratch/log" 2>/dev/null; then exit 1; fi
if coverage_evidence_finish 0 2>/dev/null; then exit 1; fi
test ! -e "$scratch/incomplete/COMPLETE"
WATT_COVERAGE_EVIDENCE_DIR="$scratch/changed"
coverage_evidence_begin
preserve
printf changed >> Cargo.lock
if coverage_evidence_finish 0 2>/dev/null; then exit 1; fi
test ! -e "$scratch/changed/COMPLETE"
git restore Cargo.lock
# A change to retained evidence must fail verification.
printf changed >> "$scratch/receipt-0/summary.profdata"
if (cd "$scratch/receipt-0" && sha256sum --quiet -c SHA256SUMS) >/dev/null 2>&1; then exit 1; fi
echo 'PASS opt-in coverage evidence and failure isolation'
