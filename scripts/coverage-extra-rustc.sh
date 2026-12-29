#!/bin/sh
# Workspace compiler wrapper for isolated optional native coverage only.
set -eu
[ "${WATT_COVERAGE_EXTRA_WRAPPER:-}" = 1 ] || {
    echo 'Extra coverage wrapper requires explicit runner scope.' >&2
    exit 2
}
exec "$@" -C instrument-coverage --cfg watt_coverage --check-cfg 'cfg(watt_coverage)'
