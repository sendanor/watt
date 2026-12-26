#!/bin/sh
# Use private local caches for native development commands.
set -eu

checkout=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
watt=${WATT:-"$checkout/target/debug/watt"}

owned_mode() (
    info=$(stat -L -c '%u %a' "$1" 2>/dev/null || stat -L -f '%u %Lp' "$1" 2>/dev/null) || exit 1
    [ "${info%% *}" = "$2" ] || exit 1
    mode=${info#* }
    case $mode in
        ''|*[!0-7]*) exit 1 ;;
        *) printf '%s\n' "$mode" ;;
    esac
)

private_cache() (
    umask 077
    owner=$(id -u) || exit 1
    [ -d "$1" ] || mkdir -p "$1" || exit 1
    mode=$(owned_mode "$1" "$owner") || exit 1
    [ "$((0$mode & 022))" -eq 0 ] || exit 1

    directory=$1/watt
    [ ! -L "$directory" ] || exit 1
    [ -d "$directory" ] || mkdir "$directory" 2>/dev/null || [ -d "$directory" ] || exit 1
    [ ! -L "$directory" ] || exit 1
    mode=$(owned_mode "$directory" "$owner") || exit 1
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
