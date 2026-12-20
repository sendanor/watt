#!/bin/sh
# Exercise both MCP transports with disposable WATT disks.
set -eu
cd "$(dirname "$0")/.."
node --test --test-timeout=30000 --experimental-test-coverage \
    --test-coverage-include='scripts/mcp/*.cjs' \
    --test-coverage-lines=100 --test-coverage-functions=100 tests/mcp.cjs
