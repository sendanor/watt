# Standard WAT conformance matrix

Use this matrix to choose a compiler, validation profile and host for ordinary
WebAssembly text. The [shared profile](../bootstrap/compatibility.md#shared-source-profile)
documents the accepted syntax. The [plan](../PLAN.md) tracks work that still
needs acceptance. A proposal's standardization, the ability to parse its text
and support for running it are separate questions.

The [local operator profiles](relaxed-simd-profile.md) are separate from
the ordinary CLI column. The matrix preserves the results at the stated
revision. See [current boundaries](#independent-checks-and-remaining-gaps)
for changes since then.

## Recorded probes

The snapshot is local revision `87ef23e`. The 36 probe names below come from
the [original fixture archive](wasm-features.md#reproduce-the-starting-point).
The archive uses `wat` 1.217.1 to assemble the reference modules and
`wasmparser` 0.217.1 with all features enabled to validate them.
Every reference binary returned `42` in Node 24.24.0 (V8). A **pass** in a
text column means the compiler produced Wasm and V8 returned `42`. Both
guest generations agreed on every row. The last two columns use the
independently assembled **binary** even if WATT rejects the text.

- **C0** uses the [native compiler](../src/compiler.rs) and its validator.
  **C1/C3** use the [guest parser and type checker](../bootstrap/compiler.watt)
  under WASI. A guest rejection may occur before binary validation.
- **CLI** runs the binary through `watt run`, including native validation
  before Wasmtime. A rejection here need not reach the engine.
- **Studio** calls the [Wasmi interpreter](../studio/runtime/src/lib.rs)
  directly. The recorded interpreter and all 36 input hashes match the
  snapshot. This column measures neither Studio source compilation nor
  publication. Shell and profiling checks are listed separately below.

| Probe names | C0 text | C1/C3 text | CLI | Studio |
| --- | --- | --- | --- | --- |
| `integer_bits`, `scalar_float`, `sign_extension`, `saturating`, `select` | pass | pass | pass | pass |
| `mutable_global`, `multivalue`, `call_indirect`, `bulk_table` | pass | pass | pass | pass |
| `bulk_memory`, `passive_data`, `memory_growth` | pass | pass | pass | pass |
| `simd`, `simd_csv` | pass | pass | pass | pass |
| `return_call`, `return_call_indirect` | pass | pass | pass | pass |
| `extended_const` | pass | pass | pass | pass |
| `externref`, `multi_table`, `typed_select` | pass | pass | pass | pass |
| `table_fill`, `table_get`, `table_grow`, `table_set` | pass | pass | pass | pass |
| `branch_hint`, `custom_section` | pass | pass | pass | pass |
| `multi_memory` | pass | pass | pass | pass |
| `memory64` | reject | reject | reject | pass |
| `call_ref`, `gc_array`, `gc_struct`, `i31ref` | reject | reject | reject | reject |
| `shared_memory`, `atomic_rmw` | reject | reject | reject | reject |
| `exceptions` | pass | pass | reject | reject |
| `relaxed_simd` | reject | reject | reject | reject |
| **Successful probes out of 36** | **28** | **28 each** | **27** | **28** |

At `87407e5`, C0, C1 and C3 each passed 24 cases, the CLI passed 26 and
Studio passed 28. At `6739029` the compilers and CLI gained `multi_memory`.
At `11476b2` all three compilers also preserved both metadata examples.
At `87ef23e` they also compiled the exception example. Neither change
enabled a new execution capability in the CLI or Studio.

These are selected examples. They cannot establish a conformance percentage.
For example, the CLI and Studio can execute a binary containing a hint
without acting on it. The reference check inspects the custom sections
separately. The memory64 example allocates one page. The shared-memory
rejection precedes the atomic operation, and the fixture has no second worker.

| Recorded local artifact | SHA-256 |
| --- | --- |
| C0 CLI | `7223a57d92df3dcfdb6456e96b4c248ce8059c896bcbf19ff84bc5323c2036b4` |
| C1 and Studio's compiler | `58a12773d2a2cbf08a9ac2be29740e53edcc0226874f63a107f40ff56e831b86` |
| C2, C3 and independent WASI rebuild | `fb3dbcd030653f37f224cda0055c5c9eef2cc1ee3ac4aad1080efeb2fff0d009` |
| Studio interpreter | `8e7a208c4b4b2e02419c5d979d986979c4816cf09274fd6f74c31ec5edd6dbc9` |

## Independent checks and remaining gaps

The [compatibility script](../scripts/compat.sh) keeps the scalar corpus
and feature-specific checks separate. For the legacy corpus it validates
with `--disable-reference-types`. That deliberate restriction also tests
that ordinary programs still work without the extension. It does not define
the production profile. Under [WATT-061](wasm-features.md#typed-function-references),
the [native validator](../src/compiler.rs) adds `FUNCTION_REFERENCES` to
`WASM2 | TAIL_CALL | EXTENDED_CONST | MULTI_MEMORY` for deterministic execution.
Ordinary WAT builds and checks also admit standard exceptions and
memory64, table64, GC, relaxed SIMD and Threads. The [guest](../bootstrap/README.md#supported-input)
checks its own source subset. Validate emitted bytes independently.

| Area | Independent check | Host and tooling boundary |
| --- | --- | --- |
| Core scalar, control, memory32 and bulk operations | [WAT fixtures](../examples/compat), [generated operations](../scripts/scalars.cjs), [V8 comparisons](../scripts/compat.cjs) and [negative corpus](../tests/compat-invalid.txt) | Compare imports, exports, results, side effects and traps. The pure CLI supplies no host imports. |
| Fixed-width SIMD · WATT-057 | [SIMD check](../scripts/check-simd.mjs) compares 236 operations in flat and folded WAT with WABT, including instruction bodies and memory. | [Native CLI](../tests/cli.rs), [both WATTLE disk formats](../tests/environment.rs) and [local Studio](../studio/test.mjs) use scalar entries. [Profiling](../tests/measure.rs) must skip lane and memory immediates. [Test reuse](../src/test_cache.rs) excludes vectors. |
| Tail calls · WATT-058 | [Direct and indirect calls](../scripts/check-tail-calls.mjs) with WABT `--enable-tail-call` | Deep transfers and indirect traps are tested. Studio checks sampled frames for these two forms. See WATT-061 for the separate `return_call_ref` candidate. |
| Extended constants · WATT-062 | [Initializers and offsets](../scripts/check-extended-const.mjs) with WABT `--enable-extended-const` and a disabled control | Check wrapping, immutable imported globals and instantiation traps. Studio checks the original offset and preserved output on failure. |
| Nullable references and tables · WATT-060 | [Reference checks](../scripts/check-references.mjs) enable tail calls and extended constants for the combined fixture. Disable references separately and retain the legacy segment control. | [Host tests](../tests/references.rs) distinguish table limits from syntax. Wasmtime's `gc-drc` crate feature supplies storage. The [native engine](../src/host.rs) and [profiler](../src/measure/profile.rs) keep Wasm GC disabled. Studio tests dispatch through table 1 and rejects non-scalar command arguments. |
| Hints and annotations · WATT-059, WATT-069 | [Compare original sections](../tests/branch-hints.mjs) and [instrumented offsets](../tests/profile-branch-hints.mjs) independently of execution. | The compilers preserve explicit user sections. Tests check the origin of internal policy data and reject ambiguous saved targets. Explicit removal remains open. |
| Multiple memories and memory64 · WATT-063, WATT-065 | [Select distinct memories](../scripts/check-multi-memory.mjs) and check aliasing, growth and traps. | Studio charges distinct program memories against one [program budget](resource-boundaries.md). [C0 and the guest compiler](../tests/memory64/README.md) can now emit memory64. Ordinary native execution rejects it. The local companion can run saved pure modules. Studio explicitly enables raw memory64 execution in Wasmi. The local stage also runs wide sources through the bundled compiler. |
| Typed function references · WATT-061 | [WABT and V8](../scripts/check-typed-references.mjs) compare direct, table, typed and tail calls, two null traps and four invalid modules. | [C0 and C1/C3](../bootstrap/compatibility.md#typed-function-references) support a shared subset. Native deterministic execution accepts typed calls. The selected operator profiles exclude them. [Wasmi](../studio/runtime/src/tests.rs) reports unsupported execution for valid typed input. |
| GC and relaxed SIMD · WATT-067, WATT-068 | [Execution denial controls](../tests/references/disabled.txt) include i31, struct and relaxed instructions. | Compile as data. Keep ordinary execution and profiling refusals. The private companion can select [GC](gc-native-operator.md) for a pure run or relaxed SIMD for a saved pure module. Verify [allowed lane results](../tests/unit/relaxed_simd.rs). |
| Threads and exceptions · WATT-064, WATT-066 | The [supervised Linux pair](threads.md) checks atomic communication, wake, timeout and cancellation on fixed shared memory. Exception tests must distinguish a catch, a trap and an unavailable runtime. | The compilers reject shared-memory input and [assemble standard exception handlers](../bootstrap/compatibility.md#exception-handling). Ordinary native execution and Studio reject both. The local companion can run exceptions in pure modules and saved WASI commands. |

The [Studio shell tests](../studio/test.mjs) check source builds and saved
binaries separately from the interpreter probes. The
[raw memory64 service controls](../studio/test-memory64.mjs) check wide
offset traps, mixed-width growth and aggregate byte grants. They pass
saved C1 binaries through the shell and the existing MCP source-only
compiler override. Separate source checks build and run the same fixtures
with the bundled compiler through the editor shell and MCP. They check
the saved output and disk revision after a width error and verify growth
with three and four pages. MCP still rejects direct binary paths.
Wasmi couples table64 to its memory64 flag. Separate controls cover
small raw tables and rejection of an unrepresentable maximum on wasm32.
C0 and the guest emit wide tables. The native memory64 companion still rejects table64.
The [runtime tests](../studio/runtime/src/tests.rs)
reject even an unused relaxed instruction in a target or suite.
A [source query](../bootstrap/source-tools.md)
can inspect a draft before compilation. Use `check`, `build` and actual
execution to establish the respective claims. A valid Wasm signature can
also exceed the [test interface](../bootstrap/compatibility.md#combined-tests)
or the [measurement interface](../bootstrap/measure.md).

## Why a valid SIMD module used to fail

At `441c8eb`, the seed README explicitly excluded SIMD and reference types.
The validator subtracted both from `WasmFeatures::WASM2`. The CLI test
expected a valid `v128.const i32x4 0 0 0 0` result to fail as an unsupported
C0 feature. At `bb458d0` the compatibility checks applied
`wasm-validate --disable-reference-types --disable-simd` and put that valid
module in the rejection corpus. At `960459f` the validator, CLI expectation
and corpus still had this restriction. The guest's `$type` and `$opcode`
also lacked vector support. The tests enforced the selected subset and
could pass while standard SIMD failed. The history documents the mechanism
and scope. It does not establish why the original subset was chosen.

Inspect the historical files in a full Git checkout.

```sh
git show 441c8eb:README.md
git show 441c8eb:src/compiler.rs
git show bb458d0:scripts/compat.sh
git show 960459f:tests/cli.rs
git show 960459f:tests/compat-invalid.txt
git show 960459f:bootstrap/compiler.watt
```

The stable SIMD changes included native validation and Studio configuration
at `8781908` and guest assembly at `58cab67`. See the [SIMD milestone](wasm-features.md#stable-simd-implementation)
for the later probe results.

## Prevent a profile regression

With matched compiler artifacts, WABT 1.0.41 and Node 24 on PATH, run the
focused check from the repository root.

```sh
unset WATT_BUILD_CACHE_DIR WATT_TEST_CACHE_DIR
WATT="$PWD/target/debug/watt" node scripts/check-simd.mjs --profile-only target/bootstrap/c3.wasm
```

WABT assembles without disabling any feature. Its default validator must
accept the WABT, C0 and C3 binaries. V8 and the native CLI must return
`42` for lane 3. Lane 4 is invalid for `i32x4`. All three assemblers must
reject it, and C0 and C3 must preserve the previous output. A separate
`wasm-validate --disable-simd` invocation must reject the same vector bytes
and accept the scalar control. This catches a silent reversion to a
restricted validator even when all rejection tests pass. The normal
compatibility run adds C1 and the full operation matrix.

When changing a feature, update its row and the positive and negative checks
together. Record the revision, tool versions, feature flags, commands,
artifact hashes, original diagnostics and output preservation. Use the
[archive procedure](wasm-features.md#reproduce-the-starting-point) with a
fresh compiler source and C1 for a new snapshot. Record prebuilt, source,
shell and instrumentation outcomes separately. Keep untested paths explicit.
