# Porting the WATT CLI to Studio

The [WATT CLI](../bootstrap/shell.watt) is shared by the virtual disk and Studio. Both run the same `watt.wasm`, `tools.wasm`, `source.wasm` and `library.wasm`. The CLI accepts commands with or without the `watt` prefix. Run `help` for current syntax. Studio uses the guest compiler, a bounded interpreter and a private source disk. The native CLI remains the reference for the features below. Each unchecked item needs a WATT implementation that runs as Wasm without a native WATT process, Node.js or a system shell.

Shared guest operations include `build`, `test`, `check`, `run`, `ls`, `cat` and `cp`. Both hosts support `pwd`, `cd`, `mkdir`, `rmdir` and the read-only library catalog with installation to the current disk. Local WASI child execution, Studio editor actions and provider settings depend on host permissions. The remaining work covers full native option support and moving host-specific tools into WATT.

| Task | Current boundary | Completion test |
| --- | --- | --- |
| [x] Command help and version | [Guest help](../bootstrap/shell.watt) describes shell syntax and identifies commands that still need the [native CLI](../src/help.rs). | Test `help COMMAND`, `-h`, `--help`, `--version`, `-V`, disk subcommands, spelling suggestions and the `--` separator. No child runs for help or unknown commands. |
| [x] `fmt` preview, check and save for guest programs | [WATT source tools](../bootstrap/source.watt) | Check the tracked sources with both formatters and roll back invalid edits in both hosts. |
| [x] `lint --style` | [WATT style checks](../bootstrap/source-tools.md#check-documentation-and-inline-tests) | Detect undocumented functions and missing inline tests. Run strict checks on every bootstrap tool. |
| [x] Local references and source option ordering | [WATT source tools](../bootstrap/source.watt) and [shell](../bootstrap/shell.watt) | Match native unused-local and redundant-addition diagnostics, including numeric operands and nested blocks. Test options on either side of the file. |
| [x] `doc` Markdown, task lists and `lint` tag checks | [WATT comment handling](../bootstrap/source-tools.md#read-a-function) | Compare both output formats across tracked sources. Check signatures, nested comments, source locations and strict failures in both hosts. |
| [ ] Full `doc`, `lint` and `fmt` options | Saving, documentation and linting require guest compilation. | Match external docs, `--json`, `--format json`, `--root` and all C0 sources. |
| [ ] `query`, `review`, `expand` | [Rust source tools](../src/source/tools.rs) | Match CLI diagnostics, stable field IDs, output and source maps on the shared fixtures. |
| [ ] `patch`, `tool`, `lsp` | Native editing, tool handles and language server transport | Run edits with revision checks. Match unsaved buffer diagnostics and hover results over a message channel. |
| [ ] `prove`, `verify` | [Rust proof engine](../src/proof.rs) | Check the same evidence in a bounded guest. Fail closed on unsupported claims. |
| [ ] `bench`, `profile` | [Native measurement](../src/measure.rs) | Use explicit clock and counter capabilities. Match workload reports and export pprof. |
| [ ] `disk`, `run` | [Native mounts](../src/disk.rs), WASI and child commands | Support scoped virtual mounts, bounded guest command execution and transactional updates. Keep host paths inaccessible. |
| [x] Inline test compilation, suite export and binary replay | The [guest compiler](../bootstrap/README.md#guest-commands) emits both modules in one call. The shell supports `test --emit-wasm` with optional `--report` and `test SUITE.wasm --target TARGET.wasm`. | Compare modules and reports with separate builds. Check failed transactions, profile isolation, and saved suites against correct and faulty targets. |
| [x] Standalone integer suites | The guest accepts an interface and a test suite. Both shells run `test SUITE --impl TARGET` and `--target`. | Replay source and binary pairs, validate interface signatures and report spans, and reject mismatched implementations and oversized suites. |
| [x] Combined integer cases with `--suite` | The guest links one test module from both sources. The terminal and MCP accept a separate suite path. | Compare native case names, deduplication, conflict handling and source spans. Check replay, candidate compilers and isolation. |
| [ ] `build`, `test`, `check`, `repl` | Guest supports a subset of C0 and Studio evaluates a single i32 expression | Run coverage, contract checks, named and generated cases, trap and float expectations, report comparisons and the remaining CLI options. Match value types and trap diagnostics. |
| [ ] `index`, `explain`, `generate`, `optimize` | [Native adapter](../src/main.rs) and [Studio host](site/worker/agent.mjs) | Share a WATT authoring loop, semantic index and performance measurements. Keep credentials, network permissions and user consent on the host. |
| [x] `library` | [WATT library command](../bootstrap/library.watt) over the bundled public manifest | Compare all catalog commands with the native CLI. Install files and folders into the current mount and roll back late conflicts. |

Keep both successful and rejected cases in CLI and Studio tests. Remove the corresponding `TODO(portability)` only when the guest runs the operation end to end.
