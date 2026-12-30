#!/bin/sh
# WATT-049: package only exact committed public inputs; verify the archive
# in an independent empty directory with frozen dependencies before replacing it.
set -eu
cd "$(dirname "$0")/.."

# The manifest audit alone does not run the offline distribution gate.
exec python3 -IB scripts/seed-package.py "$@"
