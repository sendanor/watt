# Developing WATT

Use English for code, comments, diagnostics, documentation and tests. This is a public, standalone project. Keep credentials, private material, machine-specific paths and sibling repository dependencies out of the tree.

Before writing or reviewing WATT, follow [Writing clear WATT](docs/writing-watt.md). Select the intended compiler generation first. Use named bindings, typed representations and small functions to make invariants visible. Document memory ownership and ABI boundaries. Run `watt fmt FILE --check` and `watt lint FILE --strict` on changed WATT programs, then test them with their actual compiler and host.

Read [the implemented profile](bootstrap/seed.md) before changing C0. Keep the [README](README.md) current for people trying WATT. Verify commands and describe planned features separately. Read [the bootstrap profile](bootstrap/README.md) before changing the guest compiler or command host. Read the [types and memory guide](bootstrap/types.md) before changing semantic checks or layout. The public [roadmap](https://wattlang.site/docs/mvp) includes future features. Keep the distinction visible in examples and diagnostics.

- Keep parsing, linking, test generation and execution separate. Preserve ordinary WAT imports verbatim. Source lookup must stay local, explicit and confined to the workspace.
- Keep generated modules deterministic. Keep test code and runner bindings out of production binaries. Document each ABI change and update the public fixtures in the same patch.
- Use safe Rust and return contextual errors for malformed input. Explain non-obvious constraints and deliberate optimizations next to the code, including what might break if they change. Measure before optimizing.
- Add an integration test through the CLI for every behavior change. Cover both acceptance and rejection. Use the same fixtures for future compiler generations. Update the [compatibility guide](bootstrap/compatibility.md) when the shared profile changes.
- Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`, `cargo build --locked`, `scripts/verify.sh` and `scripts/bootstrap.sh`. Keep the C2/C3 byte comparison and independent WASI rebuild passing. Keep Cargo.lock and direct dependency pins in sync. Regenerate and verify the offline bundle after changing dependencies.
- Run `scripts/compat.sh`, `scripts/disk.sh`, `scripts/environment.sh` and `scripts/coverage.sh`. Keep production Rust lines and functions and executable WATT lines in the compiler, shell and tools at 100% coverage. For the [MCP server](bootstrap/mcp.md), run `scripts/mcp.sh` with Node.js 24 and maintain 100% server line and function coverage. Document disk format and capability changes in [the MVP 2 environment guide](bootstrap/mvp2.md).
- Run `scripts/agent.sh` with Node.js 24 for the [optional authoring adapter](bootstrap/agent.md). Keep line and function coverage at 100%. Use scripted responses for tests. Keep live credentials and project sources out of external calls during verification.
- When work is complete, stage and commit all changes for the task locally. Check the working tree after committing.
