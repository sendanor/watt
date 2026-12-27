# What this checkout supports

In a full Git checkout, see the [implementation plan](../PLAN.md) for remaining work and the [changelog](../CHANGELOG.md) for verified results. The [public roadmap](https://wattlang.site/docs/mvp) describes a sequence of milestones. The table below describes the local commands and the checks that exercise them. C0 is the Rust seed and CLI. C1 through C3 are successive builds of the [compiler written in WATT](compiler.watt). The browser Playground can use a different pinned version.

| MVP | What you can do | Reproduce the check from the repository root |
| --- | --- | --- |
| [1 · Bootstrap](README.md) | Build C1, C2 and C3. C2 and C3 match byte for byte. An independent WASI host reproduces C3. All 16 compiler pairs detect a faulty square function. | `scripts/bootstrap.sh` |
| [2 · Workspace](mvp2.md) | Rebuild and run the compiler, shell and tools offline. Restart from an image and from a Git-backed directory. | `scripts/disk.sh` and `scripts/environment.sh` |
| [3 · Compatibility](compatibility.md) | Check supported WAT, source links, imports, re-exports, traps, memory and test artifacts against independent tools. | `scripts/compat.sh` and `scripts/verify.sh` |
| [4 · Types and memory](types.md) | Check distinct types, structural interfaces, generic specialization, records, borrowed ranges and immutable values. | `scripts/compat.sh` and `cargo test --locked --test cli` |
| [5 · Source tools](source-tools.md) | Generate docs, format, lint, query and patch source. Run the REPL, editor protocol, macros, pipelines and guest editing tools. | `cargo test --locked --test source_tools` |
| [6 · Contracts](contracts.md) | Merge inline and external cases, replay generated failures, compare stable case IDs and check traps, numeric results, effects and exact coverage limits. | `cargo test --locked --test contracts` |
| [6.1 · Sandbox MCP](mcp.md) | Read and repair a linked project, preview policy and workload changes, retrieve Wasm and reject stale or unauthorized writes. | `scripts/mcp.sh` |
| [7 · Proofs](proof.md) | Verify a bounded i32 claim, reject stale evidence and reproduce a counterexample. A verified build requires final Wasm evidence. | `cargo test --locked --test proof` |
| [8 · Measurements](measure.md) | Compare equivalent work, distinguish time limits from gains and map runtime samples, instruction counts and memory growth to source. | `cargo test --locked --test measure` and optionally `scripts/pprof.sh` |

The [seed compiler](seed.md) provides the MVP 0 build and test workflow. The [MVP 9 agent](agent.md) can generate and optimize code. The optional [host text adapter](ai.md) and [MCP explanations](mcp.md#explain-code-without-compiling-it) use separate explicit grants.

## Where the limits matter

- C0 and C3 implement the [shared WAT profile](compatibility.md#shared-source-profile) and use the same typed checker. Full WAT conformance remains outside that profile.
- Expand macros and pipelines before giving them to C3. Use C0 for contracts and generated cases. Both C0 and C3 can [extract benchmark suites](measure.md#save-a-harness-in-studio-or-the-virtual-shell).
- Line coverage measures the entry source. Check each library as an entry. C0 rejects coverage when a typed build requires an expanded entry. For profiling, the [guest source map](measure.md#guest-source-map) attributes specializations to their template bodies. Raw Wasm inputs bypass map extraction.
- The proof checker returns `unknown` outside its [initial profile](proof.md#limits-of-the-initial-profile). CPU sampling can miss short runs. Linear memory growth alone cannot measure allocation counts or live bytes. These measurements stay unavailable without allocator instrumentation.
- The [MVP 9 agent](agent.md) is optional. Its tests use scripted model responses. Accepted source builds offline without an agent or a model credential.

See the [build and verification guide](seed.md#verify-and-rebuild) for prerequisites, vendored builds and exact coverage checks. Go is optional. It provides a second reader for the pprof export.
