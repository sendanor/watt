#!/bin/sh
# Use private local caches for native development commands.
set -eu

watt=${WATT:-}
if [ -z "$watt" ]; then
    case $0 in
        */*) script_dir=${0%/*} ;;
        *) script_dir=. ;;
    esac
    checkout=$(CDPATH= cd -- "$script_dir/.." && pwd)
    watt=$checkout/target/debug/watt
fi

stat_modes() {
    stat -L -c '%u %a' "$@" 2>/dev/null || stat -L -f '%u %Lp' "$@" 2>/dev/null
}

# Called inside private_cache's subshell. Return the validated mode there.
owned_mode() {
    [ "${1%% *}" = "$2" ] || return 1
    mode=${1#* }
    case $mode in
        ''|*[!0-7]*) return 1 ;;
    esac
}

private_cache() (
    umask 077
    owner=$(id -u) || exit 1
    [ -d "$1" ] || mkdir -p "$1" || exit 1
    directory=$1/watt
    [ ! -L "$directory" ] || exit 1
    if [ ! -d "$directory" ]; then
        info=$(stat_modes "$1") || exit 1
        owned_mode "$info" "$owner" || exit 1
        [ "$((0$mode & 022))" -eq 0 ] || exit 1
        mkdir "$directory" 2>/dev/null || [ -d "$directory" ] || exit 1
    fi

    # Check both existing directories in one stat invocation on warm runs.
    info=$(stat_modes "$1" "$directory") || exit 1
    newline='
'
    case $info in *"$newline"*) ;; *) exit 1 ;; esac
    owned_mode "${info%%"$newline"*}" "$owner" || exit 1
    [ "$((0$mode & 022))" -eq 0 ] || exit 1
    owned_mode "${info#*"$newline"}" "$owner" || exit 1
    [ -d "$directory" ] && [ ! -L "$directory" ] || exit 1
    [ "$((0$mode & 0777))" -eq "$((0700))" ]
)

if [ "${1-}" = --fresh ]; then
    shift
    export WATT_BUILD_CACHE_DIR= WATT_TEST_CACHE_DIR=
elif [ "${1-}" = build ] || [ "${1-}" = test ]; then
    for argument do
        case $argument in
            --no-cache|--coverage|--emit-wasm|--report|--compare|--require-verified|--claims|--certificate|--scope|--json)
                exec "$watt" "$@"
                ;;
        esac
    done
    if [ "${WATT_BUILD_CACHE_DIR+x}" != x ] || [ "${WATT_TEST_CACHE_DIR+x}" != x ]; then
        base=
        case ${XDG_CACHE_HOME-} in
            /*) base=$XDG_CACHE_HOME ;;
            *)
                case ${HOME-} in
                    /*) base=$HOME/.cache ;;
                esac
                ;;
        esac
        if [ -n "$base" ] && private_cache "$base"; then
            export WATT_BUILD_CACHE_DIR="${WATT_BUILD_CACHE_DIR-$base/watt}"
            export WATT_TEST_CACHE_DIR="${WATT_TEST_CACHE_DIR-$base/watt}"
        else
            printf '%s\n' 'Development cache unavailable or not private. Using the existing WATT cache settings.' >&2
        fi
    fi
fi

exec "$watt" "$@"
