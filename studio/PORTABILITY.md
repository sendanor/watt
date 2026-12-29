# Porting the WATT CLI to Studio

The [WATT CLI](../bootstrap/shell.watt) is shared by the virtual disk and Studio. Both run the same `watt.wasm`, `tools.wasm`, `source.wasm` and `library.wasm`. The CLI accepts commands with or without the `watt` prefix. Run `help` for current syntax. Studio uses the guest compiler, a bounded interpreter and a private source disk. The native CLI remains the reference for the features below. Each unchecked item needs a WATT implementation that runs as Wasm without a native WATT process, Node.js or a system shell.

Both shells [limit source imports](../bootstrap/mvp2.md#limit-source-imports) with `--root` for `build`, `check`, `run`, `query`, `doc`, `lint` and `fmt --write`. Build, check and run also accept private compilers. Shared guest operations include `disk create [--dir] DEST [SOURCE...]`, [`disk put [DISK] DEST SOURCE`](../bootstrap/mvp2.md#copy-a-saved-file-safely), [`disk snapshot [DISK]`](../bootstrap/mvp2.md#inspect-a-saved-disk), `disk list [DISK] [--json]`, `disk cat [DISK] FILE`, `build`, `test`, `check`, `run`, `run --disk DISK MODULE.wasm`, `test --disk DISK SUITE.wasm --target MODULE.wasm`, [`run --wasi [--root DIR | --disk DISK]`](../bootstrap/mvp2.md#run-a-wasi-command), `ls`, `cat` and `cp`. Both hosts support `pwd`, `cd`, `mkdir`, `rmdir` and the read-only library catalog with installation to the current disk. Local `exec`, Studio editor actions and provider settings depend on host permissions. The remaining work covers full native option support and moving host-specific tools into WATT.

| Task | Current boundary | Completion test |
| --- | --- | --- |
| [x] Command help and version | [Guest help](../bootstrap/shell.watt) describes shell syntax and identifies commands that still need the [native CLI](../src/help.rs). | Test `help COMMAND`, `-h`, `--help`, `--version`, `-V`, disk subcommands, spelling suggestions and the `--` separator. No child runs for help or unknown commands. |
| [x] `fmt` preview, check and save for guest programs | [WATT source tools](../bootstrap/source.watt) | Check the tracked sources with both formatters and roll back invalid edits in both hosts. |
| [x] `lint --style` | [WATT style checks](../bootstrap/source-tools.md#check-documentation-and-inline-tests) | Detect undocumented functions and missing inline tests. Run strict checks on every bootstrap tool. |
| [x] Local references and source option ordering | [WATT source tools](../bootstrap/source.watt) and [shell](../bootstrap/shell.watt) | Match native unused-local and redundant-addition diagnostics, including numeric operands and nested blocks. Test options on either side of the file. |
| [x] `doc` Markdown, task lists and `lint` tag checks | [WATT comment handling](../bootstrap/source-tools.md#read-a-function) | Compare both output formats across tracked sources. Check signatures, nested comments, source locations and strict failures in both hosts. |
| [x] JSON reports, syntax queries and `repl :doc` | [WATT snapshots](../bootstrap/source-tools.md#preview-a-precise-change) for a single file or a draft line | Compare revisions, field IDs, types, task and warning spans, symbol filters, raw output and unique flat or folded constant selectors. |
| [ ] Full `doc`, `lint` and `fmt` options | Saving, documentation and linting require guest compilation. [WATT merges external documentation](../bootstrap/source-tools.md#resolve-external-declarations-in-watt) in Markdown, task lists and JSON. | Match all C0 sources. Keep scoped validation and rollback covered. |
| [ ] `lint --duplicates` | [Shared offline report](../docs/architecture-review.md#find-repeated-code-offline) and [WATT scalar function and outer block keys](../bootstrap/mvp2.md) tested in WATTLE and Studio, including shadowed labels, aliases, distinct types, calls, globals, memory operands and selected pure source dependencies. | Handle re-exports and partially linked callers. Track skipped functions and differing literals. |
| [x] `review` and read-only MCP inspection | [WATT source tools](../bootstrap/source-tools.md#review-test-changes) for both shells, both MCP servers and local edit previews | Compare all tracked reports. Cover changes to code and rules separately, unresolved imports, invalid coverage, pinned profiles and read-only grants. |
| [ ] `review --architecture` | The shared shell selects files and parses approvals. WATTLE uses a dedicated MCP grant. Studio uses profile confirmation. Both run the [WATT review policy and per-file evidence](../docs/architecture-review.md). | Move remaining host-side dependency and evidence checks into WATT. Keep credentials, consent and quotas on the host. |
| [ ] Full `query` diagnostics, `expand` | [WATT queries](../bootstrap/source-tools.md#inspect-an-unsaved-buffer) report guest compilation errors for saved files and drafts. [Expansion](../bootstrap/source-tools.md#inspect-expansion) covers nested macros and both pipeline modes. Queries check expanded entry files and map generated errors to calls and definitions. Both commands prepare reachable source imports on a scoped snapshot. Linked token errors point to the entry import in both shells and C0. Preparation failures also identify the original entry import. Remaining native diagnostic differences need review. | Match CLI diagnostics, stable field IDs, output and source maps on the shared fixtures. |
| [ ] `patch`, `tool`, `lsp` | [WATT field patches](../bootstrap/source-tools.md#preview-a-precise-change) support checked previews, JSON and explicit writes. [WATT handle sessions](../bootstrap/source-tools.md#portable-field-sessions) run sandboxed editors on the current disk or named images and directory disks in both hosts. Editors resolve selectors with the WATT query tool. The [WATT session router](../bootstrap/source-tools.md#portable-language-server) supports framed document sync, symbols, call-target hover, formatting, queries, compiler and lint diagnostics and checked patch previews under `file:///home/`. Open dependencies override the saved virtual disk snapshot. Full option and diagnostic parity still need review. | Run edits with revision checks. Match unsaved buffer diagnostics and hover results over a message channel. |
| [ ] `prove`, `verify` | [Rust proof engine](../src/proof.rs) | Check the same evidence in a bounded guest. Fail closed on unsupported claims. |
| [x] `bench --emit-wasm` from source | [WATT workload extraction](../bootstrap/measure.md#save-a-harness-in-studio-or-the-virtual-shell) for inline and standalone benchmarks | Match C0 bytes, run C3 harnesses in Wasmtime and Node, check explicit suites, private compilers, limits, aliases and failed writes. |
| [x] Bounded `bench` execution | [WATT measurement driver](../bootstrap/measure.watt) in both shells | Check inline, independent and saved workloads, private compilers, fixture order, precise seeds and checksums, statistics, missing timing, traps and report rollback. |
| [x] Benchmark comparisons and rechecks | [WATT policy](../bootstrap/measure.watt) in both shells | Validate saved observations, root restrictions, thresholds, changed workloads and reruns. Preserve unknown timing and CPU status. |
| [x] Private Wasm counter instrumentation | [WATT binary rewriter](../bootstrap/measure.md#portable-instruction-counters) | Compare mapped counts with native reports. Check original bytes, export collisions and failed growth in offline tests. Both shells collect counters with `profile` on source and binary inputs. Test scoped source lookup and preserve the previous JSON report on failure. |
| [x] Portable pprof encoding | [WATT profile encoder](../bootstrap/measure.md#portable-pprof-encoder) | Match native bytes with and without stacks. Verify growth, function and location IDs, stack limits and independent decoding. |
| [ ] Full `bench`, `profile` | [Native measurement](../src/measure.rs) | Audit remaining report and diagnostic differences. Both shells export independently decoded profiles. The [WATT driver](../bootstrap/measure.md#profile-pass-abi) controls the pass sequence. Verify the epoch and cooperative adapters against their own timestamps, stack limits and original instruction offsets. |
| [ ] `disk`, `run` | [Native mounts](../src/disk.rs), WASI and child commands | Support scoped virtual mounts, bounded guest command execution and transactional updates. Keep host paths inaccessible. |
| [x] Inline test compilation, suite export and binary replay | The [guest compiler](../bootstrap/README.md#guest-commands) emits both modules in one call. The shell supports `test --emit-wasm` with optional `--report` and `test SUITE.wasm --target TARGET.wasm`. | Compare modules and reports with separate builds. Check failed transactions, profile isolation, and saved suites against correct and faulty targets. |
| [x] Standalone numeric suites | The guest accepts an interface and a test suite. Both shells run `test SUITE --impl TARGET` and `--target`. | Replay source and binary pairs, validate interface signatures and report spans, and reject mismatched implementations and oversized suites. |
| [x] Combined numeric cases with `--suite` | The guest links one test module from both sources. The terminal and MCP accept a separate suite path. | Compare native case names, deduplication, conflict handling and source spans. Check replay, candidate compilers and isolation. |
| [x] `test --coverage` | The [WATT compiler](../bootstrap/compatibility.md#line-coverage) instruments entry lines in a separate module. The shell and MCP can request measurement in both hosts. | Compare fresh runs and report missing lines. Check typed templates, nested branches, reserved export names and clean saved artifacts. |
| [x] Named cases, floats and expected traps | [Guest tests](../bootstrap/compatibility.md#combined-tests) use the same export spelling, argument bits and trap names as the native CLI. | Match named and unnamed merges, signed zeros, infinities, NaNs, expected and incorrect traps, coverage and saved replay. |
| [x] Coverage minimums | [Guest numeric suites](../bootstrap/compatibility.md#line-coverage) retain the strictest `@coverage` requirement across compilation and replay. | Reject malformed or duplicate minimums and binary-only replay. Check thresholds, private compilers, draft validation and transactional rollback on both hosts where applicable. |
| [x] Numeric `repl` | The [WATT shell](../bootstrap/source-tools.md#evaluate-a-line) builds a fresh typed expression for both hosts. | Check single lines, sessions, `:quit`, `:check`, all four scalar types, trapped and over-budget calls, recovery and unchanged disk contents. |
| [x] Numeric `repl` comments and quoted literals | [Shared inputs](../tests/repl.json) for C0, the guest and Studio within the single-line numeric profile | Check nested and trailing comments, escaped quoted identifiers, invalid literals, a second function and recovery on the next line. |
| [ ] `build`, `test`, `check` | Guest supports a subset of C0. | Run contract checks, generated cases, report comparisons and the remaining CLI options. |
| [x] `index` for the shared compiler profile | [WATT source index](../bootstrap/agent.md#index-saved-sources) in both shells, including private toolsets | Match native text and JSON, pinned revisions, named imports, claims and benchmark inputs. Reject partial reports. |
| [x] `explain` | [WATT shell and excerpt selector](../bootstrap/ai.md#explain-selected-lines) with host-managed provider access, loopback MCP and Studio profile consent | Exercise unfinished source, line ranges, Unicode, JSON, refused calls, pinned ports, revision checks and the one-use local allowance. |
| [x] Tested draft previews | [Shared WATT commands](../bootstrap/ai.md#preview-a-tested-program) with pinned inputs, indexed prompts and reply extraction. Both hosts run bundled WATT tools on private snapshots. | Check one-use grants, profile confirmation, original tests, independent suites, hidden imports, byte counts, rejected candidates and unchanged disk contents. |
| [x] Retry limits and resumable previews | [WATT turn protocol](../bootstrap/ai.md#retry-a-rejected-draft) with host request allowances and per-owner checkpoints | Check both disk formats, quota and credential changes, interrupted requests, stale inputs, concurrent edits, retries, exhausted limits and completed previews. |
| [ ] Full `generate`, `optimize` | [Native adapter](../src/main.rs) and [Studio host](site/worker/agent.mjs) | Move full proposal history, scripted sessions, field edits, reuse, token and cost budgets, proof, benchmark comparisons and publication into the shared WATT workflow. Match all native options. Keep credentials, network permissions and user consent on the host. |
| [x] `library` | [WATT library command](../bootstrap/library.watt) over the bundled public manifest | Compare all catalog commands with the native CLI. Install files and folders into the current mount and roll back late conflicts. |

Keep both successful and rejected cases in CLI and Studio tests. Remove the corresponding `TODO(portability)` only when the guest runs the operation end to end.

## Studio counter collection

The internal [counter adapter](site/worker/pprof.mjs) runs closed modules in the Studio interpreter. The shell supports counter collection and [pprof export](../bootstrap/measure.md#export-a-counter-profile). The [guest source map](../bootstrap/measure.md#guest-source-map) covers explicit Wasm opcodes, generated bounds checks, record accesses and immutable bindings in entry files and linked sources. The local virtual shell passes sampled stacks to the WATT driver for attribution and pprof encoding. Studio uses [cooperative sampling](../bootstrap/measure.md#studio-stack-sampling). The [shared segment fixture](../examples/compat/segments.wat) exercises active and passive entries, table initialization and indirect dispatch.

The runtime input starts with Wasm bytes followed by a UTF-8 export name. For calls without arguments use `profile(binary_size, iterations, prefix_length)`. For calls with arguments append a nonempty UTF-8 JSON array of strings and use `profile2(binary_size, iterations, prefix_length, name_size)`. Both sizes count bytes. The entire input must fit in 1 MiB. Wasmi resolves the numeric signature and the runtime uses the same pinned `wast` parser as the native CLI for [argument literals](../docs/measurement-values.md). A `() -> i32` export keeps the scalar report. All other numeric signatures return typed bit strings.

A zero prefix length disables counter collection. The counted copy uses the [driver's namespace](../bootstrap/measure.md#portable-instruction-counters). Time only `profile_run()`. Preparation and execution each return zero on success or the byte length of a JSON error on failure. After successful execution, call `profile_finish()` once to collect counters and consume the instance. Its return value is the JSON byte length. Read the bytes at `output()`. A failed run discards its state.

Prefix value 2 selects the private trace copy. Only this copy can emit `watt.tick` events. On a full batch `profile_run()` returns -1 to the Worker. Read `trace_length()` i32 events at `trace_events()` before resuming with `profile_run()`. A pause preserves the fuel budget. The Worker feeds complete batches to WATT for stack reconstruction and uses the host clock to request snapshots. A final partial batch has no pause and contributes no sample. Finish only after all iterations return. Compare every result against the unmodified program.

Each binary gets a separate instance with a two-million-unit fuel budget shared across 1 to 100 calls. Instrumentation consumes fuel too. Discard all runs on failure or mismatched return values. The [offline tests](test.mjs) exercise this boundary without exposing a new network endpoint.

## Migration goal and definition of done

Port **every Rust CLI command, subcommand and option** to WATT. Keep the Rust CLI available as the reference and an alternative. The local virtual shell and Studio must execute the same WATT implementations. Hosts provide narrowly scoped storage, execution, clocks, transport, credentials and consent. A wrapper that calls the native CLI, Node.js or a system shell does not complete a port.

The eight sections below define the open work in the table. Each requires reproducible evidence in **both** hosts. A feature can ship incrementally while its parent row remains open. Keep the tests for previously completed rows passing.

### 1. Documentation, linting and formatting

Give `doc`, `lint` and `fmt` the same inputs and behavior as the native source tools.

- [ ] Resolve `--root`, imports and `--external` documentation where supported. Match Markdown, tasks, JSON, warning order, file names, byte ranges, parameter names and strict exit status.
- [ ] Match preview, `--check` and `--write` on all tracked sources and the native acceptance and rejection fixtures. A second formatting pass must produce identical bytes. Rejected edits and previews leave the disk unchanged.
- [ ] Check nested control flow, redundant operations, unused locals, documentation and tests with the [source tool fixtures](../tests/source_tools.rs). Cover missing and malformed external files.

### 2. Source queries and expansion

Make `query` and `expand` reliable for editors and agents, including unsaved text. [Draft queries](../bootstrap/source-tools.md#inspect-an-unsaved-buffer) now use the current Studio buffer or a local stdin stream. New files compile in isolation. Drafts replacing a saved file can import saved sources within the requested root. Guest diagnostics still differ from the native compiler for some inputs.

- [ ] Compare all selectors, symbol filters, source and JSON output, diagnostics, field IDs, types, revisions and source spans with the reference. Exercise ambiguous matches, escaped names, numeric exports and invalid buffers.
- [ ] Compare nested macro expansion and both fused and `--unfused` pipelines. Check source maps against original expressions, compile both outputs and compare results and traps. Failures must point to the source that needs correction.

### 3. Editing tools and language server

Implement `patch`, `tool` and `lsp` over bounded source handles and a host message channel.

- [ ] Compare text and JSON previews with saved edits. Only an explicit write can publish a validated change. Reject stale revisions, overlapping edits, invalid selectors, malformed tool output and writes outside the grant.
- [ ] Exercise the same Wasm editing tool on a mounted disk and in Studio. Test denied imports, invalid handles, traps and resource exhaustion. Check disk bytes after every rejection.
- [ ] Replay editor sessions through both transports. Match initialization, unsaved edits, diagnostics, hover, close, shutdown and exit. Check invalid requests, message framing and isolation between sessions.

The [shared transcript](../tests/lsp.json) exercises saved imports, closed buffers, selector results, malformed edits, nested errors, typed argument failures after a non-BMP character and UTF-16 ranges. The [WATTLE test](../tests/environment.rs) and [Studio test](test.mjs) compare full saved-session replies against the native server after mapping workspace URIs. The diskless session separately checks that closing an import removes its unsaved text. The [WATT editor](../bootstrap/editor.watt) parses length headers and formats reply headers. The host bounds reads and allocations. The editor owns exact URI lookup, open text, versions, allocation and compaction. The editor converts UTF-8 byte offsets to UTF-16 positions for symbol ranges, diagnostics and formatting, and maps hover positions back to bytes. The editor supplies JSON-RPC envelopes, initialization capabilities, error codes, symbol records, whole-document edits and diagnostics with related locations and severity. The WATT source tool builds the plaintext hover result, including signatures and documentation. An isolated WATT decoder parses request structure, unescapes text, checks signed versions and unsigned positions and validates complete change batches. The editor chooses protocol errors. The WATT decoder also checks private hover replies and the editor supplies the plaintext envelope. The shared Rust adapter checks UTF-8, decodes JSON IDs, patch objects and source snapshots, maps query paths to URIs, handles patch results, inserts encoded values into editor records and writes the framed slices.

### 4. Proofs and verification

Run `prove` and `verify` in bounded WATT code. Keep claims about the source or intermediate representation separate from claims about the final binary.

- [ ] Reproduce the [proof fixtures](../tests/proof.rs) for inline and independent claims, both scopes, certificates, JSON reports and comparisons. Cross-check evidence between native and WATT tools.
- [ ] Keep unsupported, incomplete or exhausted searches unverified. Reject changed code, claims, scope and tampered evidence. Demonstrate a failing counterexample and verify that `build --require-verified` cannot publish an unverified binary.

### 5. Benchmarks and profiles

Move workload execution, comparisons and profiling into WATT. Hosts expose bounded calls, clocks and counters.

- [x] Run inline, external and saved workloads on source and binary targets. Compare fixture results, seeds, input sequences, warmups, checksums, budgets and artifact digests with [native measurements](../tests/measure.rs).
- [x] Verify sample statistics and strict limits with deterministic observations. Exercise JSON, saved reports, missing timing and rollback. See the [driver tests](../tests/guest_coverage.rs), [virtual disk tests](../tests/environment.rs) and [Studio tests](test.mjs).
- [x] Match `--root`, baselines, baseline targets, changed workloads and `--recheck`. Reject invalid reports. Never infer speedups across incomparable environments.
- [x] Exercise `profile` with selected exports, repeat counts, sampling enabled and disabled, instruction counts, stack locations and memory growth. Decode `--pprof` output with an independent reader. Check that measurement leaves the production Wasm byte-identical.

### 6. Virtual disks and execution

Complete `disk create/list/cat/put/snapshot` and `run` using virtual mounts and explicit execution permissions.

- [ ] Compare image and directory-backed disks, JSON snapshots, exact byte reads, dry runs, revision checks and persistence after restart. Verify directory navigation, nested paths and rollback on a late failure.
- [ ] Check scalar exports, WASI, shell and child arguments, streams, exit status, fuel, memory, deadlines and AI grants. Denied actions fail before affecting data or spending a grant.
- [ ] Demonstrate that two owners cannot read or modify each other's disks, toolsets, credentials or runtime state through terminal or MCP. Paths on the same authorized disk may cross directories. Never expose a host path or ambient credentials.

### 7. Build, test and check

Close compiler and runner gaps for `build`, `test` and `check`, including options handled by the proof and measurement tools.

- [ ] Compare accepted and rejected native fixtures, imports, contracts, generated cases, properties, coverage thresholds, replay, reports and comparisons. Verify independent test state and compatible saved artifacts in both directions.
- [ ] Check that output aliases, imported sources, duplicate options, invalid suites and failed verification cannot overwrite inputs or leave partial builds. Keep test code, instrumentation and private helpers out of production exports.
- [ ] Rebuild the compiler from the virtual disk and in Studio, select it for one command and as a private toolset, and verify isolation and restoration. Reproduce the C2/C3 fixed point and independent WASI rebuild.

### 8. Generation and optimization

Complete `generate` and `optimize` with the native agent's full proposal and acceptance workflow.

- [ ] Replay scripted sessions and compare proposal history, resume behavior, pinned reuse, field edits, diagnostics and reports. Test changed sources, providers, models and interrupted calls against explicit request, token and cost budgets.
- [ ] Require original and independent tests, requested proofs and comparable workloads before acceptance. Reject changed expectations, unverified claims and misleading speedups. Keep previews read-only apart from explicitly requested session records. Publish only approved changes against the expected revision.
- [ ] Exercise configured Codex, OpenAI-compatible and mock transports with synthetic responses. Confirm that credentials stay on the host, missing grants disable paid actions, and MCP access never implies provider permission.

## Final acceptance audit

- [ ] Inventory the [native CLI](../src/main.rs), [help topics](../src/help.rs), delegated parsers and actual command behavior. Compare every command, alias, option, default, combination, error, exit status and side effect against both WATT hosts. Add newly discovered gaps to this list and close them before declaring parity.
- [ ] Inspect all tracked TODO and FIXME comments and new WATT QA findings. Reproduce each issue, fix its cause and add a regression test before removing its marker. Preserve intentional parser fixtures. Recheck the latest worktree before sign-off.
- [ ] Run the [repository checks](../AGENTS.md), including formatting, strict lint and style, all Rust and Studio tests, compatibility, bootstrap, disk, environment, MCP, agent and coverage checks. Require 100% production Rust lines and functions, executable WATT lines and the mandated host line and function coverage. Record exact counts and failures.
- [ ] Update user documentation, examples, ABI descriptions, the public catalog and this checklist. Record the test or fixture proving each completed row. Commit locally, publish matching Studio changes to the existing Sites deployment, verify the live version, catalog bytes and access controls, and identify any behavior tested only locally.

## Compiler work for larger projects

These are planned features. Use standalone fixtures across the CLI, WATTLE and Studio.

- [x] Distinguish source input exhaustion from token exhaustion in [the boundary regression](../scripts/check-capacity.mjs). Report the phase, resource, units, inclusive limit and observed demand. Mark a lower bound when reading stops early. Preserve the file and byte position for editors. Reject without a trap trace or replacement of a previous output. Test 983,039 and 983,040 source bytes, 131,057 and 131,058 nop instructions in a typed function, and larger overruns.
- [ ] Link separately compiled units against memory owned by the entry module. Check named memory and global references and resolve functions from explicit definition metadata. Keep pure import-source behavior and ordinary Wasm imports intact. Test shared state, a real unreachable body, missing and conflicting definitions, identical clean and incremental builds, and final-module tests with --emit-wasm and --target. Preserve original paths and lines in diagnostics and coverage.
- [ ] Add opt-in project-wide checks for active data and named reservations such as framebuffers. Expose named active segment addresses and decoded byte lengths as compile-time values. Report both source locations and the exact intersection across units. A three-byte payload at 64 overlaps a one-byte segment at 66 only at byte 66. At 67 the segments are adjacent. Test escaped bytes, reservations and default WAT initialization order with intentional overlap.
- [ ] Give the remaining compiler arena checks resource-specific diagnostics with demand, limit and units. Attach reliable source locations where available.
- [x] Keep name lookup within the existing execution budget for 24,000 calls or global reads across 1,024 definitions. Compare the first and last names with their numeric indices in the CLI and WATTLE. Check identical bytes for the same target, result 7, duplicate rejection, shadowing and module isolation.
- [ ] Report both outcomes of each conditional separately from line coverage. Export machine-readable file, line and branch identifiers for external test hosts. Demonstrate a one-line conditional with full line coverage and an untested return edge. Verify independent tests catch a deleted guard and changed bounds.

### Compile-time readability proposals

These are design proposals from application development. Require identical production bytes and instruction order to handwritten WAT. Add no runtime memory, helpers or initialization. Use independent fixtures and keep source positions through expansion.

- [ ] Resolve a named typed literal in folded and flat constant instructions. Reject missing, duplicate and mistyped names. Do not evaluate expressions or introduce globals.
- [ ] Resolve a record field directly in a load or store offset immediate. Preserve alignment, effective-address overflow and traps. Compare the encoded memory argument to the numeric form.
- [ ] Check declared record size, field positions and widths at compile time. Reject unknown fields and mismatches with the source line and expected and actual layout. Never reposition fields to satisfy an assertion.
- [ ] Show parameter names and documented units at call sites, unambiguous record fields for offsets and expanded WAT. For an incompatible argument identify the call, argument, expected type and actual type.
- [x] Support style review and documentation tasks on unfinished source units with unresolved references via [single-file review](../bootstrap/source-tools.md#review-a-file-before-linking). Keep normal compilation diagnostics intact.
- [ ] Diagnose a nominal type mismatch across source imports with both module paths, function name, expected and actual type origins and the scalar adapter option. Evaluate explicit selection of a shared declaration by module and name. Never merge unrelated declarations by spelling. Test a valid shared unit, a wrong unit, same-name independent declarations and byte parity with a scalar implementation.

### Resource policy

- [ ] Verify host-owned command and compiler fuel and timeouts in the native CLI, WATTLE and Studio. Exercise typed builds, tests, direct WASI commands and nested private compilers. Keep the existing defaults. Reject malformed, zero and overflowing values and preserve previous outputs. Disallow guest, project and MCP overrides.
- [ ] Inventory memory and table allowances, source and token arenas, test and report storage, source tools, disk, editor, measurement and AI limits. Separate configurable policy from Wasm, storage and wire-format constraints. Test the default and both sides of each configured limit on both hosts.
