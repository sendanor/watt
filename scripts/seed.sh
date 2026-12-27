#!/bin/sh
# Build a portable source bundle. Only package the public project inputs.
set -eu
cd "$(dirname "$0")/.."
mkdir -p target
cargo vendor --locked --quiet vendor
cargo --config scripts/vendor.toml test --frozen
# TODO WATT-049 Include the Git roadmap in the offline documentation and verify the extracted locked build.
tar -czf target/watt-c0.tar.gz Cargo.toml Cargo.lock build.rs .cargo/config.toml rust-toolchain.toml LICENSE README.md AGENTS.md src tests scripts examples bootstrap docs vendor
