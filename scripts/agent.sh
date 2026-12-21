#!/bin/sh
# Exercise the adapter with synthetic provider responses. No API key required.
set -eu
cd "$(dirname "$0")/.."
. ./scripts/scratch.sh
watt_scratch agent-tests
node --test --test-concurrency=1 --test-timeout=30000 --experimental-test-coverage \
    --test-coverage-include='scripts/agent.cjs' --test-coverage-include='scripts/ai.cjs' \
    --test-coverage-lines=100 --test-coverage-functions=100 tests/agent.cjs tests/ai.cjs
