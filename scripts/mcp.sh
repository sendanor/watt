#!/bin/sh
# Exercise both MCP transports with disposable WATT disks.
set -eu
cd "$(dirname "$0")/.."
. ./scripts/scratch.sh
watt_scratch mcp-tests
# Each serial scenario can issue several separately bounded MCP requests.
# Keep the suite watchdog independent of the per-request deadline.
node --test --test-concurrency=1 --test-timeout=120000 --experimental-test-coverage \
    --test-coverage-include='scripts/mcp/*.cjs' \
    --test-coverage-lines=100 --test-coverage-functions=100 tests/mcp.cjs tests/evidence.cjs
# The architecture suite makes many serial, individually timed CLI calls.
# Its recording provider listens only on loopback.
node tests/architecture-qa.cjs
