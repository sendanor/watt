#!/bin/sh
# Opt in to private local caches for native development commands.
set -eu

checkout=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
watt=${WATT:-"$checkout/target/debug/watt"}

if [ "${1-}" = --fresh ]; then
    shift
    export WATT_BUILD_CACHE_DIR= WATT_TEST_CACHE_DIR=
elif [ "${1-}" = build ] || [ "${1-}" = test ]; then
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
        if [ -n "$base" ] && (umask 077; mkdir -p "$base/watt-dev"); then
            export WATT_BUILD_CACHE_DIR="${WATT_BUILD_CACHE_DIR-$base/watt-dev}"
            export WATT_TEST_CACHE_DIR="${WATT_TEST_CACHE_DIR-$base/watt-dev}"
        else
            printf '%s\n' 'Development cache unavailable. Using the existing WATT cache settings.' >&2
        fi
    fi
fi

exec "$watt" "$@"
