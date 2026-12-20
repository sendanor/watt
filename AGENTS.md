# Developing WATT

Use English for code, comments, diagnostics, documentation and tests. This is a public, standalone project. Keep credentials, private material, machine-specific paths and sibling repository dependencies out of the tree.

Read [the implemented profile](README.md) before changing C0. The public [roadmap](https://watt-lang.jheusala.chatgpt.site/docs/mvp) includes future features. Keep the distinction visible in examples and diagnostics.

- Keep parsing, linking, test generation and execution separate. Preserve ordinary WAT imports verbatim. Source lookup must stay local, explicit and confined to the workspace.
- Keep generated modules deterministic. Keep test code and runner bindings out of production binaries. Document each ABI change and update the public fixtures in the same patch.
- Use safe Rust and return contextual errors for malformed input. Explain non-obvious constraints and deliberate optimizations next to the code, including what might break if they change. Measure before optimizing.
- Add an integration test through the CLI for every behavior change. Cover both acceptance and rejection. Use the same fixtures for future compiler generations.
- Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`, `cargo build --locked` and `scripts/verify.sh`. Keep Cargo.lock and direct dependency pins in sync. Regenerate and verify the offline bundle after changing dependencies.
