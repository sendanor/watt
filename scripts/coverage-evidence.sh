# Optional, private evidence for one complete instrumented coverage run.
# Source this helper from coverage.sh. Never use retained evidence as a
# substitute for running tests on different source, objects or settings.
# Discover the mandatory optional source scope from the manifest and module
# declaration, not just the presence of the file that must be measured.
# A missing, symlinked or inconsistent source fails before any compiler work.
coverage_jit_mode() {
    guard=src/host/test_jit_cache.rs
    [ -f Cargo.toml ] && [ -f src/host/cache.rs ] || {
        echo 'Missing coverage feature declarations.' >&2; return 2;
    }
    feature=0
    module=0
    tracked=0
    if grep -Eq '^[[:space:]]*(test-jit-cache|"test-jit-cache")[[:space:]]*=' Cargo.toml; then feature=1; fi
    if grep -Eq '^[[:space:]]*mod[[:space:]]+test_jit_cache[[:space:]]*;' src/host/cache.rs; then module=1; fi
    if command -v git >/dev/null 2>&1 && git ls-files --error-unmatch -- "$guard" >/dev/null 2>&1; then tracked=1; fi
    if [ "$feature" = 0 ] && [ "$module" = 0 ] && [ "$tracked" = 0 ] &&
        [ ! -e "$guard" ] && [ ! -L "$guard" ]; then
        printf '%s\n' 0
        return 0
    fi
    if [ "$feature" != 1 ] || [ "$module" != 1 ] || [ ! -f "$guard" ] || [ -L "$guard" ]; then
        echo 'Incomplete private JIT coverage scope: expected Cargo feature, host module and regular guard source.' >&2
        return 2
    fi
    printf '%s\n' 1
}

coverage_four_mode() {
    # Old JIT-only revisions retain their legacy gate. Once any new scope
    # source/declaration exists or is tracked, four-mode preflight is required.
    if grep -Eq '^[[:space:]]*(native-operator-profiles|native-threads)[[:space:]]*=' Cargo.toml ||
       [ -e src/native_operator.rs ] || [ -L src/native_operator.rs ] ||
       [ -e src/thread_pair/main.rs ] || [ -L src/thread_pair/main.rs ] ||
       git ls-files --error-unmatch -- src/native_operator.rs >/dev/null 2>&1 ||
       git ls-files --error-unmatch -- src/thread_pair/main.rs >/dev/null 2>&1; then
        printf '%s\n' 1
    else
        printf '%s\n' 0
    fi
}

coverage_evidence_begin() {
    coverage_evidence=
    requested=${WATT_COVERAGE_EVIDENCE_DIR:-}
    [ -n "$requested" ] || return 0
    case "$requested" in
        /*) ;;
        *) echo "WATT_COVERAGE_EVIDENCE_DIR must be absolute" >&2; return 1 ;;
    esac
    # Require an exact tracked source identity; ordinary coverage on a dirty
    # tree is unaffected. Check before spending time running the test gate.
    coverage_commit=$(git rev-parse HEAD) || return 1
    coverage_tree=$(git rev-parse 'HEAD^{tree}') || return 1
    coverage_git_status=$(git status --porcelain --untracked-files=all) || return 1
    [ -z "$coverage_git_status" ] || {
        echo 'Retaining coverage evidence requires a clean tracked checkout.' >&2
        return 1
    }
    # Do not let assume-unchanged or sparse index entries conceal changes
    # or missing worktree files from the clean status check.
    index_flags=$(git ls-files -v) || return 1
    if printf '%s\n' "$index_flags" | grep -qv '^H '; then
        echo 'Retaining coverage evidence requires ordinary tracked files.' >&2
        return 1
    fi
    command -v sha256sum >/dev/null || {
        echo 'Retaining coverage evidence requires sha256sum.' >&2
        return 1
    }
    # Reserve an exact, previously nonexistent directory; never overwrite
    # a named receipt or follow an existing destination symlink.
    mkdir -m 700 "$requested" || return 1
    coverage_evidence=$requested
    (
        umask 077
        git ls-files -z > "$coverage_evidence/source-files.nul" &&
        xargs -0 sha256sum < "$coverage_evidence/source-files.nul" \
            > "$coverage_evidence/source.sha256" || exit 1
        {
            printf 'commit=%s\ntree=%s\n' "$coverage_commit" "$coverage_tree"
            printf 'lock_sha256='
            lock_digest=$(sha256sum Cargo.lock) || exit 1
            printf '%s\n' "${lock_digest%% *}"
            printf 'cargo_arguments_sha256='
            # The argument digest fixes the invocation without retaining
            # possibly private Cargo configuration values or paths.
            argument_digest=$(printf '%s\0' "$@" | sha256sum) || exit 1
            printf '%s\n' "${argument_digest%% *}"
            rustc -vV &&
            cargo -V &&
            llvm-cov --version &&
            llvm-profdata --version
        } > "$coverage_evidence/identity.txt"
    ) || return 1
    # Reject a nonignored destination inside the checkout now, not after
    # a long gate; it would break the source identity check.
    coverage_git_status=$(git status --porcelain --untracked-files=all) || return 1
    [ -z "$coverage_git_status" ] || {
        echo 'Coverage evidence destination must not dirty the checkout.' >&2
        return 1
    }
}

# Preserve the actual objects before cargo restores the ordinary CLI.
# The files are retained only when explicitly selected; no raw profiles or
# temporary project directories escape the normal scratch cleanup.
coverage_evidence_objects() {
    [ -n "$coverage_evidence" ] || return 0
    (
        umask 077
        cp "$1" "$coverage_evidence/watt.instrumented" &&
        cp "$2" "$coverage_evidence/unit.instrumented" &&
        cp "$3" "$coverage_evidence/summary.profdata" &&
        cp "$4" "$coverage_evidence/rust.lcov" &&
        cp "$5" "$coverage_evidence/rust.txt" &&
        cp "$6" "$coverage_evidence/tests.log"
    )
}

coverage_verify_publication() {
    python3 -IB "$coverage_verifier" verify-publication "$work" "$coverage_evidence" \
        --assessment-sha256 "$coverage_assessment" 9<&8
}

coverage_evidence_finish() {
    [ -n "$coverage_evidence" ] || return 0
    # Never label a receipt complete if the source changed while measuring.
    commit=$(git rev-parse HEAD) || return 1
    tree=$(git rev-parse 'HEAD^{tree}') || return 1
    coverage_git_status=$(git status --porcelain --untracked-files=all) || return 1
    if [ "$commit" != "$coverage_commit" ] ||
       [ "$tree" != "$coverage_tree" ] ||
       [ -n "$coverage_git_status" ] ||
       ! sha256sum --quiet -c "$coverage_evidence/source.sha256"; then
        echo 'Coverage evidence source changed during the run.' >&2
        return 1
    fi
    (
        umask 077
        cd "$coverage_evidence" || exit 1
        [ ! -e COMPLETE ] && [ ! -L COMPLETE ] || exit 1
        joint_status=$1
        printf 'coverage_gate_exit=%s\n' "$joint_status" > outcome.txt || exit 1
        set --
        if [ -n "${WATT_COVERAGE_SHARDS:-}" ] || [ "${four_gate:-0}" = 1 ]; then
            set -- reviewed-inventory.json shard-receipts.json build-profile-receipts.json
            for profile in build-profiles/*.profraw; do
                [ -f "$profile" ] || continue
                [ ! -L "$profile" ] || exit 1
                set -- "$@" "$profile"
            done
        fi
        if [ "${jit_gate:-0}" = 1 ]; then
            set -- "$@" ordinary.status jit.status
            if [ "$joint_status" = 0 ]; then
                [ "$(cat ordinary.status)" = 0 ] && [ "$(cat jit.status)" = 0 ] &&
                    [ "$(cat jit.measured)" = src/host/test_jit_cache.rs ] &&
                    (cd jit && sha256sum --quiet -c SHA256SUMS) || exit 1
                set -- "$@" jit.measured jit/SHA256SUMS
            fi
        fi
        if [ "${four_gate:-0}" = 1 ]; then
            # A pending or failed extra gate must never become COMPLETE.
            [ "$joint_status" = 0 ] && [ -f four-profile-final.json ] &&
                [ -f base-seal.json ] && [ -f four-profile-spec.json ] || exit 1
            set -- "$@" group-*.json group-records/*.json
            if [ -e group-resume.json ]; then set -- "$@" tests.failed.log; fi
            set -- "$@" base-seal.json base-spec.json jit-cli-joint.profdata \
                approved-extra-plan.json approved-extra-plan.sha256 four-profile-spec.json \
                four-profile-review.log four-profile-status.json four-profile-final.json \
                extra-operator/SHA256SUMS extra-threads/SHA256SUMS broker/SHA256SUMS rust-leaf/SHA256SUMS \
                ordinary-cli.json selfgate/SHA256SUMS service/SHA256SUMS
        fi
        sha256sum identity.txt source-files.nul source.sha256 watt.instrumented unit.instrumented \
            summary.profdata rust.lcov rust.txt tests.log outcome.txt "$@" > SHA256SUMS &&
        sha256sum --quiet -c SHA256SUMS || exit 1
        # Readers must never see a short marker or a replaced receipt.
        marker=$(mktemp .complete.XXXXXXXX) || exit 1
        printf '%s\n' watt-coverage-evidence-v1 > "$marker" || exit 1
        if [ "${four_gate:-0}" = 1 ]; then
            coverage_verify_publication || exit 1
        fi
        ln -T "$marker" COMPLETE || exit 1
        rm -f "$marker" || echo 'Warning: retained temporary coverage marker.' >&2 || :
    )
}

# Run in the original shell. A subshell would keep the old descriptor alive
# and make a surviving producer indistinguishable from our own caller.
coverage_joint_finish() {
    exec 8<"$work/.watt-test-lock"
    [ /proc/self/fd/8 -ef /proc/self/fd/9 ] || return 2
    exec 9>&-
    flock -n 8 || { echo 'Coverage descendant still owns the run.' >&2; return 2; }
    [ -d "$work" ] && [ ! -L "$work" ] &&
        [ /proc/self/fd/8 -ef "$work/.watt-test-lock" ] &&
        [ ! -L "$work/.watt-test-owner" ] &&
        [ "$(cat "$work/.watt-test-owner")" = watt-sharded-retained-v1 ] || return 2
    coverage_evidence_finish 0 || return 2
    # COMPLETE commits the verified outcome. Keep this lease through
    # collection and never invalidate a committed verdict on a cleanup error.
    rm -rf "$work" || echo "Warning: coverage passed but scratch cleanup failed: $work" >&2 || :
}
