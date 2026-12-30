# WATT implementation plan

**29 December 2026.** Fixed-width SIMD, reference types, extended constant expressions and the independent WAT conformance checks are integrated locally through `e313383`. Branch hints and multiple memories passed their joint review at `0d1ab7e`. The remaining work proceeds in dependency order. Integrate each independently verified candidate against the current development branch when ready. An active item can include research or a test fixture without implementing the feature. Packaging and release keep their independent gates. The [changelog](CHANGELOG.md) records verified results. The [backlog](BACKLOG.md) holds proposals awaiting a decision.

Keep accepted work in priority order with one stable ID per item and a matching TODO at its source. After local integration and independent QA, move the entry to the changelog with its revision and evidence and close the TODO.

**Active** identifies work under way. **Open** is approved and awaiting its turn. **Deferred** waits for an explicit dependency or authorization.

The [implemented milestones](bootstrap/milestones.md) describe the supported profile. The [portability guide](studio/PORTABILITY.md) records detailed host contracts. Use the same WATT shell on disk and in WATT Studio. Keep deterministic WAT behavior, ordinary imports, explicit local bindings and test-free production modules. Prefer existing functions, modules, macros and shared contracts. Require a demonstrated reusable need, design history and source-owner agreement before extending the language.

**Definition of done (DoD).** The WATT maintainer records the revision, command, fixture, artifact digests and outcome. Independent QA checks valid and rejected cases, original locations and preserved outputs where applicable. For a port, compare the native CLI (C0) with WATTLE on disk and in Studio using the same inputs. A native subprocess cannot complete a guest port. Verify each feature and its changed dependencies on an exact revision. Run the complete [fresh checks](bootstrap/seed.md#verify-and-rebuild), [Studio checks](studio/README.md) and 100% coverage on the final combined candidate. Use the [worker rules](docs/build-tools.md) for admission and isolation. A limited check never closes a wider gate. Reproduce historical tests at their stated revision.

WATT-033 and WATT-034 have representation checks at `075430b`. Use the [approved value and report rules](docs/wasm-features.md#measurement-arguments-and-reports) for native and guest measurements. The isolated schema and fixtures cover value representation only. The driver must validate the actual export, host profile, work grant and iteration count even for zero-byte tuples. Preserve the v1 generator and binary format byte for byte. Test typed argument vectors and zero, single and multiple numeric results, including exact i64, floating-point, signed zero, NaN and v128 bits. Prepare inputs and result storage outside the timed interval.

The [profile decisions of 28 December](docs/wasm-features.md#profile-decisions-of-28-december-2026) define the required behavior. Reference fixtures for WATT-059, WATT-063 and WATT-066 establish expected behavior separately from host support. The [local native companion](docs/relaxed-simd-profile.md) offers separate opt-in profiles for exceptions, relaxed SIMD, memory64 and [GC](docs/gc-native-operator.md). Ordinary execution, WATTLE and Studio keep their deterministic profiles. Test reference identity and aggregate memory accounting separately from multiple-memory syntax.

Keep shared validator, compiler, host, measurement and Studio changes in separate worktrees. Reconcile each feature profile explicitly. Queue resource-intensive builds and use one exact acceptance record per source, fixture and configuration. Separate targeted QA from release approval. A changed input invalidates the affected evidence. A dashboard entry or an isolated probe does not establish host support.

**Every WebAssembly item below** inherits this DoD. Add valid, invalid and scalar regression fixtures and update the profile, examples and test instructions. Compare C0, C1 and self-hosted C3 on the same text and prebuilt binaries, including diagnostics, CLI and guest tests and actual Studio behavior. Record unsupported host paths explicitly. Pin the source commit, tools, profiles, commands and input and output hashes for independent QA. Check deterministic C2/C3 and independent WASI rebuilds. Preserve all [existing gates](AGENTS.md). Confirm architecture, syntax and policy choices with the owner before implementation. The [feature checks](docs/wasm-features.md) distinguish measured behavior from these targets.

**Compiler DoD.** Apply the [stage-by-stage completion record](docs/compiler-capability-audit.md#completion-record) to each WebAssembly feature. Record the compiler and artifact separately from each host grant. Keep missing or unverified compiler routes open even when a host passes its execution checks.

## Acceptance queue

Each checkbox covers one decision or testable outcome. A verified delivery has a revision in the [changelog](CHANGELOG.md). The original scopes below retain every acceptance condition and do not add more tasks. The [WATT-096 receipt](CHANGELOG.md) covers the original integrated production revision. Changed implementations need their own proof. Package verification and release authorization stay separate.

- [ ] **WATT-157 · Separate C0 target validation from execution** (Active) · [TODO](src/compiler.rs#L196) · [A–B](docs/compiler-capability-audit.md#delivery-order) · **DoD** Pin the corpus. Accept valid shared memory and atomics in ordinary and typed build products, linked output, binary check and cache hits. Verify mixed widths, effect contracts, malformed neighbors and unchanged runtime denials. Coordinate typed fixtures with WATT-158.
- [ ] **WATT-158 · Encode shared memory and atomic instructions in the guest** (Open) · [TODO](src/host.rs#L621) · [C](docs/compiler-capability-audit.md#delivery-order) · **DoD** Compare all 67 instructions in both syntaxes, imports, indices, source links, stack types, bounds, original diagnostics and independent binary validation across C0, C1 and C3. Preserve C2/C3 identity and independent WASI rebuilds.
- [ ] **WATT-159 · Decode Threads in tools without running targets** (Open) · [TODO](src/measure/profile.rs#L517) · [D](docs/compiler-capability-audit.md#delivery-order) · **DoD** Verify descriptor and instruction boundaries, following instructions, original bytes, metadata, checked and source-only tools and suite emission. Keep execution and unsupported transforms fail-closed.
- [ ] **WATT-160 · Verify compiler independence across user entry points** (Open) · [TODO](tests/native-thread-pair/verify.rs#L194) · [E–F](docs/compiler-capability-audit.md#delivery-order) · **DoD** After WATT-157 through WATT-159, prove CLI, WATTLE, Studio, both MCP adapters and service behavior on one revision. Preserve prior outputs on rejection, all runtime grants, scalar bytes and proof boundaries. WATT-064 remains evidence for supervised execution only.
- [ ] **WATT-050 · Verify an authorized release** (Deferred) · [TODO](studio/stage.mjs#L14) · **DoD** For the selected scope, require [WATT-001 through WATT-007 and WATT-048](CHANGELOG.md#freeze-integration-and-regression-checks), [platform results](.github/workflows/validate-platforms.yml), WATT-049 and independent release approval. Only with separate authorization may the release owner deploy to the existing installation. Verify the live version, module and catalog digests, audience, private data isolation and browser smoke tests. Record any discrepancy.

## Original acceptance scopes

At the split from `f28465d`, the original queue contained WATT-033, WATT-034 and WATT-057 through WATT-070. WATT-057, WATT-059, WATT-060, WATT-062 and WATT-063 met all their original conditions. WATT-033, WATT-034, WATT-058, WATT-061 and WATT-064 through WATT-070 still required proof or implementation. Child deliveries do not increase that historical count. WATT-056 and WATT-071 through WATT-076 are outside the sixteen.

All sixteen original scopes have passed their individual acceptance checks. WATT-096 confirmed WATT-034 and WATT-069. WATT-141 completed WATT-033. WATT-065 verified mixed memory widths and byte grants. WATT-066 and WATT-068 verified explicitly selected native operation and the other hosts’ refusal paths. WATT-064 verified the supervised Linux pair, including cancellation and denials on other hosts. WATT-058 and WATT-061 verified typed calls and tail transfers with fuel enabled. WATT-070 verified memory accounting and measured the capacity and cost boundaries. WATT-067 verified explicit GC source compilation and execution by the authorized native operator. Worker, package and joint release checks remain separate.

### Scope WATT-033 · Benchmark signatures and parity

Tasks WATT-138, WATT-139, WATT-140 and WATT-141. All four are verified. The [shared replay](CHANGELOG.md) covers native, WATTLE and Studio. The fixed v2 driver repeats the same ordered arguments on every iteration and checks every output bit. Retain the v1 random generator and reports. Varying v2 arguments are outside this scope.

**DoD** Validate ordered WAT constants in `(args ...)` and `(expect ...)` against the real export before timing. Measure a checked (i32, i32) → i64 workload, reject wrong arity, types and out-of-range values before timing and preserve (i32) → i32 behavior. Match inline, external and saved [cases](tests/measure.rs), checksums, baseline selection, strict rechecks, status, rollback and [budgets](scripts/check-resource-settings.mjs). Report unavailable clocks and incomparable samples explicitly.

### Scope WATT-056 · Repeated guest startup

Tasks WATT-077, WATT-078, WATT-079, WATT-080, WATT-081, WATT-082, WATT-083, WATT-097. WATT-096 completed the original startup acceptance. The separate opt-in experiment passed at `5dac3c3` with its cleanup launcher verified at `2424645`.

**DoD** Separate CLI launch, engine and module compilation, instantiation, execution and I/O for the same [36-session test](tests/environment.rs#L4474) and the two isolated [editor instances](src/host/loader/editor/protocol.rs#L497). At `9dd9b06` the test took 157 s. Preserve every standalone positive, denial, trap, interruption, recovery, transcript and disk assertion, fresh stores, imports, memory, deadlines and fuel. Measure elapsed and CPU time, RSS, calls and I/O before and after. Require identical outcomes and complete test inventories, full Rust and guest coverage and independent review.

### Scope WATT-034 · Profile signatures and parity

Tasks WATT-084, WATT-085, WATT-086, WATT-098, WATT-135, WATT-099. WATT-098, WATT-099 and WATT-135 are integrated. WATT-096 completed the shared verification. Keep wast 217.0.1 confined to Studio measurement operands.

**DoD** Reuse WATT-033 value rules for repeated `--arg` operands. Check typed v2 results bit for bit across passes. Profile (i32, i32) → i64 and retain () → i32. Reject incompatible signatures before invocation. Resolve [profile_guest](src/host/loader/benchmark.rs) orchestration with an approved portable driver and explicit sampling capabilities. [Replay](scripts/check-profile-output.mjs) with sampling on and off, failed growth and exhausted budgets. Compare results, counts, stacks, original offsets, bounds and independently decoded pprof. Preserve production bytes and both prior reports on failure.

### Scope WATT-069 · Custom annotation syntax

Tasks WATT-087, WATT-088. WATT-096 completed the shared verification. Explicit stripping applies only to fully validated production output.

**DoD** Generalize WATT-059. Parse standard WAT annotations and handle unknown names per spec. Preserve valid user @custom sections by default with exact opaque bytes and legal ordering. Test explicit removal separately. Reject malformed nesting and lengths. Compare bytes, offsets, debug and private section treatment, and unchanged execution of unannotated programs.

### Scope WATT-071 · Find SIMD opportunities

Tasks WATT-089, WATT-090, WATT-091, WATT-092, WATT-100, WATT-130. The rule and text checks are integrated. WATT-096 completed the shared verification.

**DoD** Offer opt-in, non-blocking lint hints in the CLI, WATTLE and Studio using shared source analysis. Include a stable code, exact original span, rationale, suggested standard instruction and preconditions in text and JSON. Prioritize independent scalar arithmetic, adjacent stores, array loops and byte scans across i8/i16/i32/i64/f32/f64. Check dependencies, aliasing, overlap, bounds, tails, effects, traps, modular arithmetic, NaNs, signed zero and order. Omit unproved rewrites. Exercise valid and unsafe loops, reductions, calls, traps, existing vectors, UTF-8 positions and unchanged default and strict results. Compare a real scalar and vector example with identical inputs and validation. Report measured cost separately from correctness. No edits, automatic vectorization or relaxed instructions.

### Scope WATT-073 · Document and audit a single lint false positive

Tasks WATT-093, WATT-131. The independent eleven-rule comparison is integrated. WATT-096 completed the shared verification.

**DoD** Add a standard-WAT `@lint-ignore` comment with one exact allowed advisory rule, mandatory reason and next-token binding. Report original directive and suppressed finding spans and stale/invalid/ambiguous directives separately, only when that rule ran. Preserve compiler validation, diagnostics, strict and coverage status, formatting, output bytes and default/no-directive shapes. Verify all eleven allowlisted valid and rejected cases, duplicate groups, strings/nested comments, Unicode/CRLF, moved targets, compiler failures, ordinary strict warnings and no-opt-in behavior; compare native CLI, WATTLE and Studio using the shared source tool under fresh independent QA. Verify the integrated `SIMD_BYTE_EQUAL` and `SIMD_ENDIAN32_BLOCK` matchers and full loop span tests; add no unimplemented rule. Retain all original gates and current exact coverage.

### Scope WATT-074 · Independent local Studio host

Tasks WATT-094, WATT-095, WATT-132, WATT-133, WATT-134. WATT-096 verified the interpreter-based host. [WATT-133](CHANGELOG.md) verified the local native option at `07fa0d1`. The WATT-064 Linux pair grant does not authorize shared memory in Studio. Local Studio uses Wasmi by default. The [operator option](studio/local/README.md) selects the supervised adapter for eligible runs.

**DoD** Run Studio and MCP locally from a clean setup without cloud accounts or bindings. Reuse the UI, shell, server logic, D1-compatible migrations and transactional revision checks with persistent SQLite. Default to loopback, authenticate a local owner independently of Sites headers and enforce MCP scopes and revocation. Test create, save, files, restart, failed batches, conflict rollback, isolation, denied network and file access, cancellation and build/check/run/test parity through real UI and MCP calls. Verify pinned artifacts and retain the existing Sites behavior. Require a separately validated Wasmtime adapter and WATT-064 gate before allowing fixed shared memory. Document commands, pins, results and independent QA.
