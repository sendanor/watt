# Source once from a command that owns its EXIT trap. Each invocation gets
# a private directory, including child tools that honor TMPDIR. Never sweep
# a shared directory by age or name.
# Only call with a template owned by this invocation. Keep the trap path
# separate from the caller's work variable and stable across directory changes.
watt_workdir() {
    # A caller may test the function in an if, where set -e is ineffective.
    # Never turn an empty result into the current directory or arm its trap.
    case "$1" in *XXXXXXXX) ;; *) return 1 ;; esac
    watt_created=$(mktemp -d "$1") || return 1
    case "$watt_created" in "${1%XXXXXXXX}"????????) ;; *) return 1 ;; esac
    [ -d "$watt_created" ] && [ ! -L "$watt_created" ] || return 1
    case "$watt_created" in
        /*) watt_tmp=$watt_created ;;
        *)  watt_tmp=$PWD/$watt_created ;;
    esac
    trap 'rm -rf "$watt_tmp"' EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
}

# Only repository-local tests use this recovery path. After a hard stop
# the kernel releases descriptor 9 when the last inheriting process exits.
# Never infer ownership from a name, timestamp or PID alone. Platforms
# without flock retain normal EXIT and signal cleanup.
watt_testdir() {
    watt_workdir "$1" || return 1
    # Keep compiler and Node scratch under the same per-run cleanup trap.
    export TMPDIR="$watt_tmp"
    command -v flock >/dev/null 2>&1 || return 0
    exec 9>"$watt_tmp/.watt-test-lock"
    flock -n 9 || return 1
    # Publish ownership only after the lock is held. A concurrent test
    # can see the directory before publication but cannot collect it.
    printf '%s\n' watt-test-v1 > "$watt_tmp/.watt-test-owner" || return 1
    for watt_old in "${watt_tmp%????????}"????????; do
        [ "$watt_old" != "$watt_tmp" ] || continue
        [ -d "$watt_old" ] && [ ! -L "$watt_old" ] || continue
        [ -f "$watt_old/.watt-test-owner" ] && [ ! -L "$watt_old/.watt-test-owner" ] || continue
        [ -f "$watt_old/.watt-test-lock" ] && [ ! -L "$watt_old/.watt-test-lock" ] || continue
        (
            flock -n 8 || exit 0
            [ "$(cat "$watt_old/.watt-test-owner")" = watt-test-v1 ] || exit 0
            rm -rf "$watt_old"
        ) 8<"$watt_old/.watt-test-lock" || continue
    done
}

watt_scratch() {
    watt_tmp_base=$(CDPATH= cd -- "${TMPDIR:-/tmp}" && pwd -P) || return 1
    watt_workdir "$watt_tmp_base/watt-$1.XXXXXXXX" || return 1
    export TMPDIR="$watt_tmp"
}
