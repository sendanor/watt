#!/bin/sh
# Host-only provisioning. The agent gets the private disk through MCP.
set -eu
usage() {
    echo 'Usage: scripts/ticket.sh new TICKET NEW_WORKTREE | review WORKTREE' >&2
    exit 2
}
root=$(cd "$(dirname "$0")/.." && pwd)
host=${WATT:-"$root/target/debug/watt"}
case "${1:-}" in
    new)
        test "$#" -eq 3 || usage
        case "$2" in ''|[!A-Za-z0-9]*|*[!A-Za-z0-9_-]*) usage ;; esac
        test -x "$host" || { echo 'Build the trusted host first with cargo build --locked.' >&2; exit 1; }
        case "$host" in /*) ;; *) host=$PWD/$host ;; esac
        case "$3" in /*) tree=$3 ;; *) tree=$PWD/$3 ;; esac
        test ! -e "$tree" && test ! -L "$tree" || { echo 'Choose a new worktree path.' >&2; exit 1; }
        umask 077
        git -C "$root" worktree add -b "codex/$2" -- "$tree" HEAD
        # The operator chooses a trusted base commit. Never run setup scripts
        # from a sandbox or use an agent-controlled worktree as the host.
        disk=$tree/target/ticket
        mkdir -p "$tree/target"
        WATT="$host" "$tree/scripts/workspace.sh" --dir "$disk"
        printf 'Worktree: %s\nMCP disk: %s\n' "$tree" "$disk"
        ;;
    review)
        test "$#" -eq 2 || usage
        cd "$2"
        test -f target/ticket/.watt-disk || { echo 'Missing ticket disk.' >&2; exit 1; }
        for file in compiler.watt editor.watt shell.watt source.watt tools.watt library.watt; do
            git diff --no-index --no-ext-diff --no-textconv -- "bootstrap/$file" "target/ticket/files/$file" || test "$?" -eq 1
        done
        ;;
    *) usage ;;
esac
