#!/usr/bin/env bash
# Open one local WATTLE shell per Git worktree.
set -euo pipefail

usage() {
    printf '%s\n' 'Usage: scripts/wattle.sh TICKET WORKTREE [--allow-git] [--allow-ai PROVIDER --ai-command COMMAND [--ai-requests N]] [-- GUEST_ARGS...]'
}

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    usage
    exit 0
fi

bad_usage() {
    usage >&2
    exit 2
}

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

[[ $# -ge 2 && $1 =~ ^[a-zA-Z0-9][a-zA-Z0-9_-]*$ && -n $2 ]] || bad_usage
branch=codex/$1
case "$2" in /*) tree=$2 ;; *) tree=$PWD/$2 ;; esac
shift 2
options=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --) shift; break ;;
        --allow-git) options+=("$1"); shift ;;
        --allow-ai|--ai-command|--ai-requests)
            [[ $# -ge 2 && -n $2 && $2 != --* ]] || bad_usage
            options+=("$1" "$2")
            shift 2 ;;
        *) bad_usage ;;
    esac
done

root=$(cd "$(dirname "$0")/.." && pwd -P)
host=${WATT:-"$root/target/debug/watt"}
case "$host" in /*) ;; *) host=$PWD/$host ;; esac
[[ -x $host && ! -d $host ]] || fail 'Build the trusted host first with cargo build --locked, or set WATT to its executable path.'
common=$(git rev-parse --path-format=absolute --git-common-dir)
toolchain_common=$(git -C "$root" rev-parse --path-format=absolute --git-common-dir)
head=$(git rev-parse --verify HEAD)
# Ordinary WATT checkouts use the same private workspace as ticket.sh.
# Other projects can put their directory disk directly in the worktree.
if [[ ! -e $tree && ! -L $tree ]]; then
    if git show-ref --verify --quiet "refs/heads/$branch"; then
        start=$branch
    else
        start=$head
    fi
    if [[ $common != "$toolchain_common" ]] &&
        ! git cat-file -e "$start:.watt-disk" 2>/dev/null; then
        fail 'The project branch needs a WATTLE directory layout with .watt-disk and files/.'
    fi
    if [[ $start == "$branch" ]]; then
        git worktree add -- "$tree" "$branch" >&2
    else
        git worktree add -b "$branch" -- "$tree" "$head" >&2
    fi
fi
[[ -d $tree && ! -L $tree ]] || fail 'Expected a Git worktree directory.'
tree=$(cd "$tree" && pwd -P)
[[ $(git -C "$tree" rev-parse --show-toplevel) == "$tree" &&
   $(git -C "$tree" rev-parse --path-format=absolute --git-common-dir) == "$common" &&
   $(git -C "$tree" branch --show-current) == "$branch" ]] ||
    fail "Expected worktree $tree on $branch in the current repository."

if [[ -f $tree/.watt-disk ]]; then
    disk=$tree
else
    [[ $common == "$toolchain_common" ]] || fail 'The worktree needs a WATTLE directory layout with .watt-disk and files/.'
    disk=$tree/target/ticket
    if [[ ! -f $disk/.watt-disk ]]; then
        command -v python3 >/dev/null || fail 'Install Python 3 to publish a new ticket workspace.'
        [[ ! -e $disk && ! -L $disk ]] || fail "Incomplete workspace at $disk."
        (
            umask 077
            mkdir -p "$tree/target"
            # One setup owns this directory. The cleanup trap also handles
            # an interrupted seed build without publishing a partial disk.
            . "$root/scripts/scratch.sh"
            watt_workdir "$tree/target/.ticket.XXXXXXXX"
            WATT="$host" "$tree/scripts/workspace.sh" --dir "$watt_tmp/disk" >&2
            # Rename without moving into an existing disk if two launches race.
            python3 -c 'import os, sys; os.rename(sys.argv[1], sys.argv[2])' "$watt_tmp/disk" "$disk"
        )
    fi
fi

[[ -f $disk/files/watt.wasm ]] || fail "Missing WATTLE shell at $disk/files/watt.wasm."
exec "$host" run --shell --disk "$disk" "${options[@]}" watt.wasm -- "$@"
