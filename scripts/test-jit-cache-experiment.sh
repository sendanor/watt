#!/bin/sh
# One bounded real fixture, not a coverage or acceptance gate.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
. ./scripts/scratch.sh
mkdir -p target
command -v flock >/dev/null || {
    echo 'The private JIT experiment requires flock for owned cleanup.' >&2
    exit 1
}
# A fresh 0700 run directory; normal exits and signals use the same
# owner-aware cleanup as the other test scripts. Never reopen an old cache.
watt_testdir "$PWD/target/jit-cache-run.XXXXXXXX"
python3 "$root/scripts/test-jit-cache-experiment.py" "$watt_tmp" "$@"
