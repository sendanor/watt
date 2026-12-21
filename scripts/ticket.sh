#!/bin/sh
# Host-only provisioning. The agent gets the private disk through MCP.
set -eu
usage() {
    echo 'Usage: scripts/ticket.sh new TICKET NEW_WORKTREE | batch NEW_ROOT TICKET... | serve WORKTREE | review WORKTREE' >&2
    exit 2
}
root=$(cd "$(dirname "$0")/.." && pwd)
host=${WATT:-"$root/target/debug/watt"}
case "$host" in /*) ;; *) host=$PWD/$host ;; esac
umask 077

require_ticket() {
    case "$1" in ''|[!A-Za-z0-9]*|*[!A-Za-z0-9_-]*) usage ;; esac
    if git -C "$root" show-ref --verify --quiet "refs/heads/codex/$1"; then
        echo "Ticket branch already exists: codex/$1" >&2
        exit 1
    fi
}

prepare_host() {
    test -x "$host" || { echo 'Build the trusted host first with cargo build --locked.' >&2; exit 1; }
    base=$(git -C "$root" rev-parse --verify HEAD)
}

create_ticket() {
    git -C "$root" worktree add -b "codex/$1" -- "$2" "$base"
    mkdir -p "$2/target"
    # Build once from the pinned commit. Never clone a live agent disk,
    # use hard links or run the host from a ticket's writable files.
    if test ! -d "$seed"; then
        WATT="$host" "$2/scripts/workspace.sh" --dir "$seed"
    fi
    cp -R "$seed" "$2/target/ticket"
    printf 'Worktree: %s\nMCP disk: %s\n' "$2" "$2/target/ticket"
}

case "${1:-}" in
    new|batch)
        test "$#" -ge 3 || usage
        prepare_host
        . "$root/scripts/scratch.sh"
        watt_scratch ticket
        scratch=$watt_tmp
        seed=$scratch/template
        if test "$1" = new; then
            test "$#" -eq 3 || usage
            require_ticket "$2"
            case "$3" in /*) tree=$3 ;; *) tree=$PWD/$3 ;; esac
            test ! -e "$tree" && test ! -L "$tree" || { echo 'Choose a new worktree path.' >&2; exit 1; }
            create_ticket "$2" "$tree"
        else
            case "$2" in /*) parent=$2 ;; *) parent=$PWD/$2 ;; esac
            shift 2
            # Validate the whole request before creating any branches.
            seen=' '
            for name do
                require_ticket "$name"
                case "$seen" in *" $name "*) echo "Duplicate ticket: $name" >&2; exit 1 ;; esac
                seen="$seen$name "
            done
            mkdir "$parent"
            for name do create_ticket "$name" "$parent/$name"; done
        fi
        ;;
    serve)
        test "$#" -eq 2 || usage
        disk=$2/target/ticket
        test -f "$disk/.watt-disk" || { echo 'Missing ticket disk.' >&2; exit 1; }
        export WATT="$host"
        exec node "$root/scripts/mcp/server.cjs" --disk "$disk" --write --execute --timeout 60000
        ;;
    review)
        test "$#" -eq 2 || usage
        cd "$2"
        test -f target/ticket/.watt-disk || { echo 'Missing ticket disk.' >&2; exit 1; }
        for source in bootstrap/*.watt; do
            copy=target/ticket/files/${source##*/}
            # Older disks may predate a bootstrap tool. Report every
            # missing copy without hiding changes to the remaining tools.
            if [ ! -f "$copy" ]; then
                printf 'Missing from ticket disk: %s\n' "${source##*/}"
                continue
            fi
            git diff --no-index --no-ext-diff --no-textconv -- "$source" "$copy" || test "$?" -eq 1
        done
        ;;
    *) usage ;;
esac
