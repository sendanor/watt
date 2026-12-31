#!/bin/sh
set -eu
unsupported() {
    echo 'watt requires Linux x86-64 with glibc >= 2.39. Check uname, getconf and the GNU loader.' >&2
    exit 1
}
[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || unsupported
version=$(getconf GNU_LIBC_VERSION 2>/dev/null) || unsupported
case "$version" in
    "glibc "*.*) version=${version#glibc } ;;
    *) unsupported ;;
esac
major=${version%%.*}
minor=${version#*.}
minor=${minor%%.*}
[ "$major" -gt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -ge 39 ]; } || unsupported
[ -x /lib64/ld-linux-x86-64.so.2 ] || unsupported
self=$(readlink -f "$0") || exit 1
exec "${self%/*}/../native/watt" "$@"
