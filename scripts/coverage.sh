#!/bin/sh
# Cargo invokes this file again as a compiler wrapper for workspace crates.
# Avoid rebuilding or measuring the Wasmtime dependency graph.
set -eu
if [ "${WATT_COVERAGE_WRAPPER:-}" = 1 ]; then
    exec "$@" -C instrument-coverage
fi
# Keep each run bound to one revision and preserve evidence for every test identity.
cd "$(dirname "$0")/.."
. ./scripts/coverage-evidence.sh
jit_gate=$(coverage_jit_mode) || exit 2
four_gate=$(coverage_four_mode) || exit 2
if [ "$four_gate" = 1 ] || [ -n "${WATT_COVERAGE_SHARDS:-}" ]; then
    # Cargo has already selected its runner by the time a callback starts.
    python3 -IB scripts/coverage-shards.py --preflight-cargo
fi
PATH="$(rustc --print target-libdir)/../bin:$PATH"
command -v llvm-cov >/dev/null && command -v llvm-profdata >/dev/null || {
    echo 'Install llvm-tools-preview or matching LLVM tools on PATH.' >&2
    exit 1
}
# Use the shard dispatch clock. Diagnostics never enter Cargo JSON,
# a producer's stdout or the classifier's checked result.
coverage_phase() {
    [ -n "${WATT_COVERAGE_SHARDS:-}" ] || return 0
    python3 -IBS -c 'import sys,time; print("Coverage phase:", sys.argv[1], time.monotonic_ns(), file=sys.stderr)' "$1"
}
coverage_phase setup
# Resume/finalize only an existing exact same-run seal; never start the
# ordinary suite again for a pending case or delta review.
coverage_resume() {
    action=$1
    shift
    [ "$four_gate" = 1 ] && [ "$jit_gate" = 1 ] || exit 2
    [ "$#" -ge 3 ] || { echo 'Expected work, receipt and reviewed input.' >&2; exit 2; }
    work=$1
    coverage_evidence=$2
    shift 2
    [ -d "$work" ] && [ ! -L "$work" ] && [ -d "$coverage_evidence" ] &&
        [ ! -L "$coverage_evidence" ] || exit 2
    [ ! -e "$coverage_evidence/COMPLETE" ] && [ ! -L "$coverage_evidence/COMPLETE" ] ||
        { echo 'Coverage receipt already complete.' >&2; exit 2; }
    exec 9<"$work/.watt-test-lock"
    flock -n 9 || { echo 'Coverage run has an active lease holder.' >&2; exit 2; }
    export WATT_TEST_SCRATCH="$work"
    python3 -IB scripts/coverage-joint.py verify "$work" "$coverage_evidence"
    if [ "$action" = --resume ]; then
        [ "$#" = 2 ] || { echo 'Expected reviewed plan and its SHA-256.' >&2; exit 2; }
        if [ -f "$coverage_evidence/four-profile-spec.json" ] && [ -f "$coverage_evidence/four-profile-status.json" ]; then
            echo 'Extra test evidence already retained; review its mapping log and use --finalize, not --resume.' >&2
            exit 2
        fi
        approved=$coverage_evidence/approved-extra-plan.json
        approved_sha=$coverage_evidence/approved-extra-plan.sha256
        actual=$(sha256sum "$1")
        [ "${actual%% *}" = "$2" ] || { echo 'Reviewed plan hash differs.' >&2; exit 2; }
        if [ -e "$approved" ] || [ -e "$approved_sha" ]; then
            [ -f "$approved" ] && [ ! -L "$approved" ] && [ -f "$approved_sha" ] &&
                [ ! -L "$approved_sha" ] && [ "$(cat "$approved_sha")" = "$2" ] &&
                cmp -s "$1" "$approved" || exit 2
        else
            (umask 077; set -C; cat "$1" > "$approved"; printf '%s\n' "$2" > "$approved_sha")
        fi
        if python3 -IB scripts/coverage-extra.py "$work" "$coverage_evidence" \
                "$coverage_evidence/base-spec.json" "$approved" --reviewed-plan-sha256 "$2" --resume; then
            # Even an already reviewed mapping must have its same-run final
            # seal, not a standalone extra-run exit code.
            echo 'Exact extra profile evidence requires joint finalization.' >&2
        else
            if [ -f "$coverage_evidence/four-profile-spec.json" ] && [ -f "$coverage_evidence/four-profile-status.json" ]; then
                echo "Extra test evidence complete; inspect mapping/uncovered result: $coverage_evidence/four-profile-review.log" >&2
            else
                echo "Extra coverage failed before final mapping; exact partial evidence retained: $coverage_evidence" >&2
            fi
        fi
        exit 2
    fi
    [ "$action" = --finalize ] && [ "$#" = 1 ] || exit 2
    coverage_verifier=$PWD/scripts/coverage-joint.py
    coverage_assessment=$(python3 -IB "$coverage_verifier" finalize "$work" "$coverage_evidence" \
        --reviewed-delta-sha256 "$1")
    coverage_commit=$(git rev-parse HEAD)
    coverage_tree=$(git rev-parse 'HEAD^{tree}')
    coverage_joint_finish
    exit 0
}
# Ordinary recovery is distinct from continuing a sealed ordinary/JIT run.
# An operator cannot supply a new filter, target, tool or environment.
group_action=
case "${1:-}" in
    --resume|--finalize) coverage_resume "$@" ;;
    --group-review|--group-resume)
        [ "$four_gate" = 1 ] && [ "$#" -ge 3 ] || exit 2
        group_action=$1
        work=$2
        coverage_evidence=$3
        shift 3
        case "$group_action:$#" in
            --group-review:0) ;;
            --group-resume:1) group_sha=$1; shift ;;
            *) echo 'Expected --group-review WORK RECEIPT or --group-resume WORK RECEIPT SHA256.' >&2; exit 2 ;;
        esac
        ;;
esac
if [ "$four_gate" = 1 ]; then
    [ -z "${WATT_TEST_RUST_LEAF+x}${WATT_TEST_RUST_LEAF_SHA256+x}${WATT_COVERAGE_RUST_LEAF+x}" ] || {
        echo 'Joint coverage requires its own approved instrumented unit for the Rust worker.' >&2
        exit 2
    }
    [ "$jit_gate" = 1 ] && [ "$#" = 0 ] &&
        [ -n "${WATT_COVERAGE_SHARDS:-}" ] && [ -n "${WATT_COVERAGE_INVENTORY:-}" ] &&
        [ -n "${WATT_COVERAGE_INVENTORY_SHA256:-}" ] &&
        [ -n "${WATT_COVERAGE_EVIDENCE_DIR:-}" ] &&
        [ -n "${CARGO_BUILD_JOBS:-}" ] || {
        echo 'Four-mode coverage requires the reviewed unfiltered sharded inventory, explicit admitted jobs and retained evidence.' >&2
        exit 2
    }
    python3 -IB scripts/coverage-profile-regions.py --inventory-only >/dev/null
fi
export CARGO_TARGET_DIR="$PWD/target"
out="$CARGO_TARGET_DIR/coverage"
mkdir -p "$out"
# The optional executable feature is not optional evidence once its source
# is present. Ordinary coverage stays feature-off; its separate supplement
# is a mandatory second scope on the same clean revision.
if [ "$jit_gate" = 1 ]; then
    [ "$#" = 0 ] || { echo 'Private JIT coverage requires the full unfiltered, feature-off suite; set CARGO_NET_OFFLINE for offline operation.' >&2; exit 2; }
fi
if [ -n "${WATT_COVERAGE_SHARDS:-}" ] || [ "$jit_gate" = 1 ]; then umask 077; fi
. ./scripts/scratch.sh
if [ -z "$group_action" ]; then
    watt_testdir "$out/run.XXXXXXXX"
    work=$watt_tmp
else
    case "$work" in "$out"/run.????????) ;; *) exit 2 ;; esac
    [ "$coverage_evidence" = "$WATT_COVERAGE_EVIDENCE_DIR" ] &&
        [ -d "$work" ] && [ ! -L "$work" ] &&
        [ -f "$work/.watt-test-lock" ] && [ ! -L "$work/.watt-test-lock" ] &&
        [ ! -L "$work/.watt-test-owner" ] &&
        [ "$(cat "$work/.watt-test-owner")" = watt-sharded-retained-v1 ] || exit 2
    exec 9<"$work/.watt-test-lock"
    flock -n 9 || { echo 'Ordinary group writers still own the run.' >&2; exit 2; }
    for seal in "$coverage_evidence"/ordinary.status "$coverage_evidence/base-seal.json" "$coverage_evidence/COMPLETE" "$work/group-resume.json" "$work/group-complete.json"; do
        [ ! -e "$seal" ] && [ ! -L "$seal" ] || exit 2
    done
    coverage_commit=$(git rev-parse HEAD)
    coverage_tree=$(git rev-parse 'HEAD^{tree}')
    export TMPDIR="$work"
fi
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
if [ -n "${WATT_COVERAGE_SHARDS:-}" ] || [ "$jit_gate" = 1 ]; then
    command -v flock >/dev/null || exit 2
    if [ -z "$group_action" ]; then
        printf '%s\n' watt-sharded-retained-v1 > "$work/.watt-test-owner"
    fi
    trap 'coverage_shard_cleanup "$?"' EXIT
fi
if [ -z "$group_action" ]; then coverage_evidence_begin "$@"; fi
if [ "$jit_gate" = 1 ] && [ -z "$group_action" ]; then
    [ -n "$coverage_evidence" ] || { echo 'Private JIT coverage requires retained evidence.' >&2; exit 2; }
    python3 -IB scripts/test-coverage-jit.py
    python3 -IB scripts/test-coverage-jit-lifecycle.py
    python3 -IB scripts/coverage-jit.py --preflight "$work" "$coverage_evidence"
    if [ "$four_gate" = 1 ]; then
        python3 -IB scripts/test-coverage-profile-regions.py
        python3 -IB scripts/test-coverage-extra.py
        python3 -IB scripts/test-coverage-joint.py
        python3 -IB scripts/test-coverage-dispatch.py
        python3 -IB scripts/test-coverage-groups.py
        python3 -IB scripts/test-coverage-broker.py
        python3 -IB scripts/test-coverage-service.py
        python3 -IB scripts/test-coverage-rust-leaf.py
        python3 -IB scripts/coverage-broker.py preflight "$work" "$coverage_evidence"
        python3 -IB scripts/coverage-service.py preflight "$work" "$coverage_evidence"
        python3 -IB scripts/coverage-selfgate.py preflight "$work" "$coverage_evidence"
    fi
fi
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
            if [ -n "$group_action" ]; then
                export WATT_COVERAGE_RUST_LEAF="$work"
                if [ "$group_action" = --group-review ]; then
                    python3 -IB scripts/coverage-shards.py --group-review
                else
                    python3 -IB scripts/coverage-shards.py --group-resume "$group_sha"
                fi
                return $?
            fi
            python3 scripts/coverage-shards.py --prepare || return 2
            if [ "$four_gate" = 1 ]; then
                python3 -IB scripts/coverage-joint.py cargo-targets "$work" "$coverage_evidence" || return 2
            fi
            host=$(rustc -vV | sed -n 's/^host: //p')
            [ -n "$host" ] || return 2
            runner="CARGO_TARGET_$(printf '%s' "$host" | tr '[:lower:]-' '[:upper:]_')_RUNNER"
            if printenv "$runner" >/dev/null 2>&1; then
                echo 'Sharded coverage does not replace an existing target runner.' >&2; return 2
            fi
            # Build-script instrumentation is not suite execution. Keep its
            # raw records in a separate retained directory, never in the merge.
            mkdir -m 700 "$work/build-profiles" || return 2
            wrapper=$RUSTC_WORKSPACE_WRAPPER
            if [ "$four_gate" = 1 ]; then
                export WATT_COVERAGE_RUST_LEAF="$work"
                # Isolate the ordinary CLI recipe in this Cargo fingerprint.
                # Use the same SHA-256 dependency profile as the measured
                # controller. The gate deadline includes verifying both images.
                # Repeated cold WATTLE launches spend most of their time
                # compiling guests. Optimize only the dependency that does
                # that work. Keep WATT unoptimized and retain debug checks.
                set -- --config profile.dev.package.sha2.opt-level=3 \
                    --config profile.dev.package.cranelift-codegen.opt-level=1
                wrapper=$work/ordinary-rustc
                cp scripts/coverage-ordinary.py "$wrapper" || return 2
                chmod 500 "$wrapper" || return 2
                python3 -IB scripts/coverage-shards.py --group-base || return 2
            fi
            env RUSTC_WORKSPACE_WRAPPER="$wrapper" "$runner=$PWD/scripts/coverage-shards.py --register" \
                LLVM_PROFILE_FILE="$work/build-profiles/%m-%p.profraw" \
                cargo test --locked "$@" -- --show-output ;;
    esac
}

if [ "$four_gate" = 1 ]; then export WATT_COVERAGE_GROUPS=1; fi
ordinary_tests() {
    WATT_COVERAGE_WRAPPER=1 RUSTC_WORKSPACE_WRAPPER="$PWD/scripts/coverage.sh" \
        WATT_TEST_SCRATCH="$work" LLVM_PROFILE_FILE="$work/%m-%p.profraw" CARGO_TERM_COLOR=never \
        coverage_tests "$@"
}
if [ "$group_action" = --group-review ]; then
    # Reviewing must never collect scratch, including on successful review.
    trap - EXIT
    ordinary_tests
    exit 0
fi
if [ -n "$group_action" ]; then
    log=$(mktemp "$work/resuming.XXXXXXXX")
else
    coverage_phase ordinary-cargo
    log=$work/tests.log
fi
if ! ordinary_tests "$@" > "$log" 2>&1; then
    cat "$log" >&2
    echo "Ordinary coverage failed; work=$work receipt=$coverage_evidence log=$log" >&2
    exit 1
fi
if [ -n "$group_action" ]; then
    # The initial log is part of the approval. Keep it alongside the
    # complete reconstructed output, never splice a failed log into a pass.
    ln "$work/tests.log" "$work/tests.failed.log"
    mv "$log" "$work/tests.log"
fi
coverage_phase ordinary-verify
grep '^test result:' "$work/tests.log"
for source in bootstrap/*.watt; do
    grep -F "${source##*/}: " "$work/tests.log"
done
if [ -n "${WATT_COVERAGE_SHARDS:-}" ] || [ "$jit_gate" = 1 ]; then
    # Cargo ended; reacquire on a distinct open description. Any child
    # retaining the original lease means profiles may still be changing.
    exec 9>&-
    exec 9<"$work/.watt-test-lock"
    flock -n 9 || { echo 'Coverage descendants still own the run.' >&2; exit 2; }
fi
if [ -n "${WATT_COVERAGE_SHARDS:-}" ]; then
    WATT_TEST_SCRATCH="$work" python3 scripts/coverage-shards.py --verify >> "$work/tests.log"
    unit=$(cat "$work/unit-object")
    cp "$work/reviewed-inventory.json" "$coverage_evidence/reviewed-inventory.json"
    cp "$work/shard-receipts.json" "$coverage_evidence/shard-receipts.json"
    cp "$work/build-profile-receipts.json" "$coverage_evidence/build-profile-receipts.json"
    cp -a "$work/build-profiles" "$coverage_evidence/build-profiles"
    python3 scripts/coverage-shards.py --verify-excluded "$coverage_evidence"
else
    unit=$(sed -n 's/^ *Running unittests src\/main.rs (\(.*\))$/\1/p' "$work/tests.log")
fi
test -f "$unit"
if [ "$four_gate" = 1 ]; then
    unset WATT_COVERAGE_RUST_LEAF WATT_COVERAGE_GROUPS
    cp -a "$work/group-records" "$coverage_evidence/"
    cp "$work"/group-*.json "$coverage_evidence/"
    if [ -n "$group_action" ]; then
        cp "$work/tests.failed.log" "$coverage_evidence/"
    fi
    cp "$work/ordinary-cli.json" "$coverage_evidence/ordinary-cli.json"
    python3 -IB scripts/coverage-rust-leaf.py "$work" "$coverage_evidence" >> "$work/tests.log"
    python3 -IB scripts/coverage-broker.py run "$work" "$coverage_evidence" >> "$work/tests.log"
else
    llvm-profdata merge -failure-mode=any -sparse "$work"/*.profraw -o "$work/merged"
fi
rust_coverage() {
    llvm-cov "$@" "$CARGO_TARGET_DIR/debug/watt" -object "$unit" -instr-profile="$work/merged" src
}
coverage_phase ordinary-report
rust_coverage report
rust_coverage export -format=lcov > "$out/rust.lcov"
rust_coverage show -show-instantiations=false > "$out/rust.txt"
evidence_complete=1
if ! coverage_evidence_objects "$CARGO_TARGET_DIR/debug/watt" "$unit" \
    "$work/merged" "$out/rust.lcov" "$out/rust.txt" "$work/tests.log"; then
    echo 'Coverage evidence copy incomplete; the test gate continues.' >&2
    evidence_complete=0
    [ -z "${WATT_COVERAGE_SHARDS:-}" ] && [ "$jit_gate" = 0 ] || exit 2
fi
# Restore the normal binary so subsequent commands do not write raw profiles.
coverage_phase ordinary-restore
cargo build --locked "$@"

find src -type f -name '*.rs' -print | LC_ALL=C sort > "$work/expected"
sed -n 's|^SF:.*/src/|src/|p' "$out/rust.lcov" | LC_ALL=C sort > "$work/measured"
gate=0
if [ "$four_gate" = 1 ]; then
    python3 -IB scripts/coverage-profile-regions.py --inventory-only | \
        python3 -c 'import json,sys; print("\n".join(json.load(sys.stdin)["scope_inventory"]["ordinary"]["mapped_sources"]))' \
        > "$work/ordinary.expected"
    diff -u "$work/ordinary.expected" "$work/measured" || gate=$?
elif [ "$jit_gate" = 1 ]; then
    # Historical JIT-only source inventory.
    grep -vxF 'src/host/test_jit_cache.rs' "$work/expected" > "$work/ordinary.expected"
    [ "$(wc -l < "$work/expected" | tr -d ' ')" = 89 ] &&
        [ "$(wc -l < "$work/ordinary.expected" | tr -d ' ')" = 88 ] || gate=2
    diff -u "$work/ordinary.expected" "$work/measured" || gate=$?
else
    diff -u "$work/expected" "$work/measured" || gate=$?
fi
# WATT-004 Compare the full inventory and exact totals, including failure replay.
# Check exact counts. A percentage rounded to 100.00 can hide missed lines.
awk -F: '
    /^LF:/  { lines += $2 }
    /^LH:/  { hit += $2 }
    /^FNF:/ { functions += $2 }
    /^FNH:/ { called += $2 }
    END { exit !(lines && functions && lines == hit && functions == called) }
' "$out/rust.lcov" || gate=$?
if [ "$jit_gate" = 1 ]; then
    printf '%s\n' "$gate" > "$coverage_evidence/ordinary.status"
    if [ "$gate" = 0 ]; then
        coverage_phase jit-setup
        if python3 -IB scripts/coverage-jit.py "$work" "$coverage_evidence"; then
            # The supplement must prove exactly the one absent source and
            # record its independently verified object/profile manifest.
            if [ -f "$work/jit.measured" ] &&
                [ "$(cat "$work/jit.measured")" = 'src/host/test_jit_cache.rs' ] &&
                (cat "$work/measured" "$work/jit.measured" | LC_ALL=C sort > "$work/joint.measured") &&
                { [ "$four_gate" = 1 ] || diff -u "$work/expected" "$work/joint.measured"; } &&
                cp "$work/jit.measured" "$coverage_evidence/jit.measured" &&
                (cd "$coverage_evidence/jit" && sha256sum --quiet -c SHA256SUMS); then
                printf '%s\n' 0 > "$coverage_evidence/jit.status"
            else
                gate=2
                printf '%s\n' "$gate" > "$coverage_evidence/jit.status"
            fi
        else
            gate=$?
            printf '%s\n' "$gate" > "$coverage_evidence/jit.status"
        fi
        # Any descendant that outlives the supplement holds the original
        # lease and prevents a clean joint verdict or scratch deletion.
        exec 9>&-
        exec 9<"$work/.watt-test-lock"
        if ! flock -n 9; then
            echo 'Private JIT coverage descendants still own the run.' >&2
            gate=2
            printf '%s\n' "$gate" > "$coverage_evidence/jit.status"
        fi
    else
        printf '%s\n' not-run > "$coverage_evidence/jit.status"
    fi
fi
if [ "$four_gate" = 1 ]; then
    [ "$gate" = 0 ] || { echo "Ordinary/JIT coverage failed; evidence retained: $coverage_evidence" >&2; exit "$gate"; }
    export WATT_TEST_SCRATCH="$work"
    coverage_phase seal-base
    python3 -IB scripts/coverage-joint.py seal "$work" "$coverage_evidence" \
        --inventory-sha "$WATT_COVERAGE_INVENTORY_SHA256" --shards "$WATT_COVERAGE_SHARDS"
    # Mandatory extra scope discovery. It does not execute any test case,
    # and preserves exact objects for the subsequent independently reviewed
    # plan. Both normal and pending paths exit nonzero before COMPLETE.
    set -- "$work" "$coverage_evidence" "$coverage_evidence/base-spec.json" --discover-only
    if [ -n "${WATT_COVERAGE_OPERATOR_WARM_TARGET:-}" ]; then
        set -- "$@" --operator-warm-target "$WATT_COVERAGE_OPERATOR_WARM_TARGET"
    fi
    if [ -n "${WATT_COVERAGE_THREADS_WARM_TARGET:-}" ]; then
        set -- "$@" --threads-warm-target "$WATT_COVERAGE_THREADS_WARM_TARGET"
    fi
    if python3 -IB scripts/coverage-extra.py "$@"; then
        echo 'Unexpected discovery success; joint coverage still pending.' >&2
    fi
    if [ -f "$work/extra-review-plan.json" ]; then
        echo "Four-mode coverage pending exact case review; work=$work receipt=$coverage_evidence" >&2
    else
        echo "Four-mode artifact discovery failed; exact partial evidence retained: work=$work receipt=$coverage_evidence" >&2
    fi
    exit 2
fi
# The receipt records the actual joint outcome, including a coverage miss.
# Neither an ordinary-only pass nor a missing feature receipt can pass.
if [ "$evidence_complete" = 1 ]; then
    if ! coverage_evidence_finish "$gate"; then
        echo 'Coverage evidence incomplete; see the independent gate status.' >&2
        [ -z "${WATT_COVERAGE_SHARDS:-}" ] && [ "$jit_gate" = 0 ] || exit 2
    fi
fi
exit "$gate"
