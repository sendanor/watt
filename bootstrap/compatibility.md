# MVP 3 compiler compatibility

**Compiler checks passed at `f6e7f329`.** C0, C1 and C3 accept shared memory
and all 67 Threads instructions. Building and validating an artifact
does not authorize execution, create a worker or enable a spawn ABI.
See the [compiler checks](../docs/compiler-capability-audit.md#required-corpus).

The Rust seed compiler (C0) and the self-hosted compiler (C3) pass the [MVP 3 roadmap checks](https://wattlang.site/docs/mvp) for the fixtures below. They agree on accepted and rejected inputs, imports, results, traps and test outcomes. The checks cover a specific WAT profile. They do not prove full WAT conformance.

The [numeric REPL](source-tools.md#evaluate-a-line) accepts flat and folded instructions in the shared profile. The native CLI, virtual shell and Studio distinguish `value`, `type`, `diagnostic`, `trap` and `budget` records. Message wording and the instruction cost of a loop can differ between Wasmtime and Wasmi. Tests check the result category, numeric type and value. The [shared REPL cases](../tests/repl.json) cover line and nested block comments, quoted locals, escapes, malformed tokens and recovery. The separate `:doc MODULE` command accepts a one-line module with comments and quoted exports.

The [source tools](source-tools.md) compare `query`, `doc --format json` and `lint --format json` snapshots with the native versions across tracked files. Each tracked source also gets a [review report](source-tools.md#review-test-changes) from both implementations. The comparison includes the implementation digest, the raw declarations and their owners. The guest can inspect syntax before compilation. Run `check FILE` separately to test the guest compiler’s acceptance. External documentation, configurable roots and the complete native set of compiler diagnostics remain outside this comparison.

The [source index](agent.md#index-saved-sources) uses the same revision, symbols, tasks and rules as `query` and `review`. The repository check compares the combined JSON report for all bootstrap programs against the native CLI. The shell tests also compare text output, source imports, pins and an independent suite. Files must compile with the selected guest compiler to appear in a checked report.

Both shells support [tested draft previews](ai.md#preview-a-tested-program) with `generate`, `optimize`, optional `--suite` and repeatable `--use FILE[@SHA256]`. They run the same WATT parser, indexer, prompt builder, reply extraction and compiler. The original optimization suite is compiled before the request. The host runs the suites on disposable instances. Both hosts use the [WATT retry protocol](ai.md#retry-a-rejected-draft) with a compact JSON checkpoint. The native authoring adapter has a different session schema with full attempt history, proof and timed comparisons.

The WATT shells and the local [MCP explanation tool](mcp.md#explain-code-without-compiling-it) share the WATT excerpt selector. The input can contain syntax errors. LF, CRLF and bare CR each count as one line break. A trailing line break starts a final empty line. Line numbers are positive decimals without leading zeroes. The shell and native CLI reject repeated explanation options.

An inclusive `--lines` range preserves [the original line endings between selected lines](../scripts/check-explain-lines.mjs). At the end of the last selected line, the excerpt omits a bare CR or LF. For compatibility, it keeps the CR of a CRLF pair. Omitting `--lines` selects the entire file.

## Reproduce the comparison

Build C0, then run these checks from the repository root with WABT 1.0.41 and Node.js 24 on PATH. The [offline build](seed.md#verify-and-rebuild) uses the same scripts after vendoring.

```sh
cargo build --locked
cargo test --locked
scripts/bootstrap.sh
scripts/compat.sh
scripts/environment.sh
```

- The CLI tests check successful compilation, invalid syntax, type mismatches, bad imports and preservation of existing output on compilation errors.
- The bootstrap check rebuilds the compiler through C3, compares C2 and C3 byte for byte and repeats the last rebuild in Node's WASI host. It checks passing and failing implementations across generations.
- The compatibility check rebuilds C3 with an empty guest tool search path. C0, C3 and WABT compile the same nine [WAT files](../examples/compat) and one [generated module](../scripts/scalars.cjs). WABT validates the binaries with reference types disabled. Node runs 151 scalar checks and compares results, memory, initialization, table calls and traps.
- Node runs C3 independently and compares its output byte for byte with C3 running under Wasmtime. C0, C3 and WABT must reject the same [35 invalid modules](../tests/compat-invalid.txt) during compilation or validation.
- For WATT inputs, Node checks import bindings, re-exports, report contents and SHA-256 digests. It runs each compiler's suites against both compilers' outputs.
- The environment check repeats the guest rebuild and shell tests on an image and a Git-backed directory. It compares numeric REPL records byte for byte with the native CLI and exercises report generation on both disks and after both restarts.

## Shared source profile

The native CLI and guest compiler support [assertions](types.md#assertions), including the entry module setting `(runtime-assertions off)`.
Constant conditions emit no instructions. A function's dynamic condition
lowers to an ordinary Wasm conditional trap by default. With the setting off,
eligible dynamic checks emit no instructions and remain subject to type
validation.

The [C0 validator](seed.md#c0-profile) enables direct and indirect tail calls and [extended constant expressions](#extended-constant-expressions) alongside WebAssembly 2.0. Use explicit function signatures. The following forms work in both compilers.

| Area | Supported input |
| --- | --- |
| [Text](../examples/compat/text.wat) | One named or anonymous UTF-8 module. Line and nested block comments. A line comment ends at LF, CR, CRLF or EOF. Outside comments and strings, token whitespace consists of space, tab, LF and CR. Quoted strings support common escapes, hex bytes and Unicode escapes such as `\u{41}`. Quoted identifiers such as `$"item count"` must decode to nonempty UTF-8. Plain and quoted spellings of the same name resolve to one binding. Import and export names require UTF-8. Data can contain arbitrary bytes. |
| [Functions](../examples/compat/multivalue.wat) | Numeric types `i32`, `i64`, `f32` and `f64`. Named or numeric type uses and inline signatures. Grouped or repeated parameters, results and locals. Declare each named parameter or local separately. Forward calls and multiple results. |
| [Bindings](../examples/compat/native.wat) | Standalone or inline native imports of functions, globals, memory and tables. Put imports before definitions. Inline and separate exports, aliases and re-exports. One optional start function with no arguments or results. Local imports bind functions or check signatures. |
| [Control](../examples/compat/control.wat) | Flat and folded `block`, `loop` and `if` with parameters, results and type uses. Named and numeric labels, `br`, `br_if`, `br_table`, `return`, `unreachable`, `nop`, `drop` and untyped `select`. For references, annotate the result, as in `select (result funcref)`. Loop branches take inputs. Block and function branches take results. Unreachable code follows Wasm stack polymorphism rules. |
| [Tail calls](../tests/tail-calls.watt.txt) | Use `return_call` with a function identifier or index and `return_call_indirect` with the same table and signature operands as `call_indirect`. Both accept flat and folded WAT. The callee must supply the caller's full result sequence in order, even in unreachable code. The transfer discards the current frame. |
| [Numbers](../examples/compat/floats.wat) | Scalar arithmetic, comparisons, conversions, reinterpretation, sign extension and saturating truncation. Decimal and hexadecimal literals, separators, exponents, infinities and NaNs with optional payload. The guest rounds to nearest with ties to even. Limit floating literals to 768 mantissa digits and exponent magnitudes to 4096. |
| [Fixed-width SIMD](../tests/simd.watt.txt) | Standard `v128` parameters, results, locals, globals and block types. Use the same flat or folded instructions as WAT. All six constant shapes, lane indices, shuffles, memory operations and vector arithmetic use standard immediates. |
| [State](../tests/extended-const.wat.txt) | Mutable and immutable numeric, vector or reference globals. Initialize with a constant or a previously declared immutable global of a compatible type. Integer initializers also accept extended constant expressions. Up to 100 memory declarations across both widths and 100 `funcref` or `externref` tables under the pinned validator, each with a minimum and optional maximum. Execution has separate [host limits](seed.md#c0-profile). Active data and element offsets use the address type of the selected memory or table, respectively. |
| [GC](../tests/gc/README.md) | Compile recursive groups, subtypes, structs, arrays, i31 references, tests and casts. Imported function types retain their recursion group identity even when their visible parameters and results match. The default interpreter rejects GC execution. |
| [Relaxed SIMD](../tests/relaxed-simd/README.md) | Compile the 20 standard operations with one, two or three `v128` inputs and one `v128` result. Flat and folded forms use the same subopcodes, 0x100 through 0x113. The default runtime rejects these modules. |
| [Memory](../examples/compat/bulk.wat) | Scalar loads and stores, optional `offset=N` then `align=N`, size, growth, copy, fill, `memory.init` and `data.drop`. Active and passive data segments, optional names and inline `(memory (data ...))`. Select a [memory](../tests/multi-memory/README.md) by name or number. Omitting a selector still means memory zero. In `memory.copy` the destination selector precedes the source. |
| [Table](../examples/compat/segments.wat) | Active, passive and declarative segments with function indices or reference expressions. Inline `(table funcref (elem ...))`, `table.init`, `table.copy` and `elem.drop`. Indirect calls use a `funcref` table with a type use or inline signature. See [reference types and tables](#reference-types-and-tables). |
| [Tests](../examples/compat/report.watt) | Place tests after the function's inline exports, type use, parameters and results, before the first instruction. Local declarations may precede or follow a test. Use numeric arguments with one numeric result or an [expected trap](../examples/contracts/numbers.watt). The lexicographically first export names the binding. Both compilers validate library tests. Only entry tests appear in the separate Wasm suite and JSON report. |
| [Standalone tests](../examples/agent/checks.watt) | Declare an `interface` with named functions followed by one named `test-suite` targeting it. Use `(test $add (args 2 3) (expect 5))`. Every declared function must match a target export, including functions without cases. Both test and benchmark interfaces require numeric parameters and results even for unused members. |

Use a scalar wrapper to pass test inputs and observe vector results. Standalone test interfaces accept scalar types only, even for an unused member. Both C0 and the guest compiler accept vector parameters and results on functions measured by a [fixed v2 benchmark](measure.md#repeat-a-fixed-input-in-the-native-cli). An unknown annotation between vector lanes counts as whitespace in either source compiler. The native profile command and local WATTLE accept [vector arguments](../docs/measurement-values.md). Scalar programs remain usable on hosts without SIMD. A module that uses vectors requires host support.

The [tail-call check](../scripts/check-tail-calls.mjs) compares WABT, C0, C1 and C3 on recursion, multiple results and malformed calls. An out-of-bounds, uninitialized or incompatible table entry traps at runtime. The usual fuel limits apply. See the [typed call rules](#typed-function-references) for `return_call_ref`.

The [SIMD check](../scripts/check-simd.mjs) compares the code and execution of all 236 fixed-width instructions with WABT in both forms. It checks end-of-memory traps and malformed inputs, including lane bounds and over-aligned accesses. The [acceptance procedure](../docs/wasm-features.md) describes the separate corpus checks.

The [guest limits](README.md#limits-and-host-boundary) bound input size, nesting and signature length. Components remain outside the shared profile.

The [private GC operator](../docs/gc-native-operator.md) can run a saved `.wasm` module or, on Linux with procfs, compile and run a local `.wat` or `.watt` graph in memory. It supports recursive groups, structs, arrays, i31 values and casts. The selected export must have type `() -> i32`. The operator publishes no build output. The build target is independent of this operator. Ordinary native execution, WATTLE and WATT Studio retain their runtime restrictions.

For [memory64](../tests/memory64/README.md), use an explicit declaration such as `(memory $wide i64 1 2)`. C0 and the guest compiler encode wide addresses, offsets, size and growth. A mixed-width `memory.copy` uses each memory's address type and an i32 length. The guest still requires memory32 for inline data abbreviations and lexical borrows. Ordinary native execution rejects wide modules. The [local operator profile](../docs/relaxed-simd-profile.md#memory64-operator-profile) accepts a saved pure module with wide memory and no wide tables.

The compilers recognize `@custom` and `@metadata.code.branch_hint`. Other well-formed [WAT annotations](https://webassembly.github.io/spec/core/text/lexical.html#annotations) act as whitespace, including between instructions and their operands. Write `(@note "text")` with no gap after the opening parenthesis. A quoted annotation ID must decode to a UTF-8 name. Balance nested forms and close all comments and strings. Code, declarations and directives inside ignored annotations have no effect. An explicit `@custom "name"` section keeps its payload.

The native CLI and WATTLE shell accept [`build --strip-custom`](../docs/cli.md#omit-custom-sections-from-one-build) for one production output. The host checks the complete result before omitting all custom sections. Direct compiler invocations continue to preserve those sections.

The guest compiler accepts explicit module-level [`@custom` declarations](../tests/custom-sections.wat.txt). Names are UTF-8. Payloads are arbitrary byte strings. Place a record before the first section, before or after a named section present in the source module, or after the last section (the default). Records at the same placement retain source order. The linker contributes records once per runtime dependency before those of its importer. Generated analysis trailers follow user sections. Generated suites keep their own metadata. Linking preserves opaque payload bytes without adjusting embedded offsets. The disposable `target` command rejects a user `watt.tests.v1` section because its coverage policy would be ambiguous. Ordinary builds keep the user section.

For a [branch hint](../tests/branch-hints.wat.txt), write `(@metadata.code.branch_hint "\01")` immediately before a likely taken `if` or `br_if`, or use `"\00"` for unlikely taken. Alternatively, supply one `@custom "metadata.code.branch_hint"` section before code. Its function indices include local imports. Its offsets start at the first byte of the locals vector in that compiler's unlinked function body. Prefer instruction annotations when encoders lay out the same WAT differently. The guest updates indices and offsets when linking and when emitting coverage probes. Malformed records stop compilation before publication. Profiling remaps hints in its [private instrumented copies](../tests/branch-hints.md).

### Reference types and tables

C0 and the guest compiler support nullable `funcref` and `externref` in ordinary WAT signatures, globals, locals and blocks. Use `ref.null func` or `ref.null extern` for null and `ref.is_null` to test it. A body can use `ref.func` for a function declared by an export, a global initializer or an element segment in the same module. Use a plain Wasm signature at the guest's indirect call boundary.

The [dispatch example](../tests/references/dispatch.wat) selects a table by name or number. Omitting the index selects table zero. `table.copy` takes the destination before the source. Its destination must accept the source element type. In C0, `table.get` and `table.size` require `table.read` in a declared effect bound. `table.set`, `table.grow` and `table.fill` require `table.write`. Indirect calls still account for every possible callee. A declared effect grants no host access.

For [table64](../tests/memory64/README.md#table64-build-targets), use `(table $wide i64 1 4 funcref)`. Omit the width or use `i32` for an ordinary table. Imported tables and inline element lists follow the same rule. Table indices on the operand stack, sizes, growth deltas, fill lengths and indirect call operands use the selected table's width. A mixed-width `table.copy` uses each table's width for its own offset and i32 for its length. With two wide tables the length is i64. In `table.init` only the destination offset can be wide. Source offsets and lengths within the element segment remain i32.

Use the [reference fixtures](../docs/wasm-features.md#reference-types-and-tables) to compare both compilers with WABT. The [native engine test](../tests/unit/cache.rs) and independent V8 check pass an opaque object through two tables and a global. Only the test embeddings supply objects. Keep command inputs and test interfaces scalar.

### Typed function references

In the
[shared example](../tests/typed-references/calls.wat.txt), `$Step` names a
function type. Push the arguments, then the function reference. Both
`call_ref $Step` and `return_call_ref $Step` accept `(ref $Step)` and
`(ref null $Step)`. Either traps on null. A plain `funcref` lacks the
required signature. The tail form replaces the current frame. The callee
must supply all the caller's results in order. A non-null result can
satisfy a nullable result of the same type.

Use [`br_on_null` or `br_on_non_null`](../tests/typed-references/branches.wat.txt)
to handle null explicitly. The first leaves the non-null reference on
fall-through. The second passes it to the target on the taken branch.
`ref.as_non_null` traps on null and preserves the reference's heap type.

For [`br_table`](../scripts/check-c1-typed-covariance.mjs), every target
including the default must accept the same incoming arguments. On an
unreachable path, C0 accepts a missing operand for targets expecting
`funcref` and `externref`. C1 and C3 reject that combination unless a
target, possibly the default, also expects a typed reference such as
`(ref null $Step)` or `(ref func)` in **that same position**. A typed
reference in another position does not qualify. The guest requires
identical scalar types in corresponding positions. All compilers still
check known operands against every target, even after `unreachable`.

Initialize a non-nullable local before reading it. In a global or element
initializer, `ref.null $Step` and an immutable imported global of type
`(ref $Step)` can supply a `funcref`. An untyped `ref.null func` cannot
supply `(ref null $Step)`. A defined table with non-nullable elements
needs an initializer, as in the
[table and global example](../tests/typed-references/profile.wat.txt).
Keep the command entry scalar.

For C1 and C3, declare a referenced function type before using it inside
another type declaration. Each module resolves names and numbers locally.
[Source imports](#local-bindings) compare signatures including nullability,
even when the two modules assign different indices. A type-only import
adds no executable binding. Libraries still cannot supply state or native
imports. Keep WATT records and distinct types behind functions with
explicit Wasm signatures. A typed call cannot manufacture a nominal value
from its scalar representation.

For a guest module with concrete references and a raw
`metadata.code.branch_hint` section, place native imports before
`import-source` function bindings. The [guest check](../scripts/check-c1-typed-raw-hints.mjs)
rejects the reverse order when mapping concrete types to unlinked offsets.
Prefer instruction annotations. See the [host and validation boundaries](../docs/wasm-features.md#typed-function-references)
before selecting an execution environment.

### Extended constant expressions

Use `add`, `sub` and `mul` on `i32` or `i64` operands of one width. The expression must leave exactly one result of the declared type. Arithmetic wraps at that width. The host evaluates the emitted instructions at instantiation. Only immutable imported globals can supply values through `global.get`.

```wat
(module
  (import "state" "base" (global $base i32))
  (global (export "next") i32 global.get $base i32.const 1 i32.add)
  (memory 1)
  (data (i32.add (global.get $base) (i32.const 1)) "*"))
```

With a base of `-1` the byte goes to address zero. A base of `65535` produces an out-of-bounds offset and instantiation fails. Use an explicit `(offset ...)` for a flat instruction sequence or a single folded instruction as above. The [compatibility check](../scripts/check-extended-const.mjs) compares C0, C1 and C3 with WABT using `--enable-extended-const`, checks that ordinary literals work without that flag and verifies [rejections](../tests/extended-const-invalid.txt) without replacing the previous output.

## Exception handling

C0 and the guest compilers C1 and C3 can encode standard `tag`, `throw`,
`try_table`, `exnref` and `throw_ref` in ordinary WAT. The
[handler example](../tests/exceptions.wat.txt) uses all four clause kinds.
Each clause targets an enclosing label, before the new `try_table` label
comes into scope. A matching `catch` delivers the tag parameters.
`catch_ref` adds an exception reference after them. `catch_all` delivers
nothing and `catch_all_ref` delivers just the reference. Throwing a null
reference traps. The legacy `try`, `catch`, `delegate` and `rethrow`
instructions remain disabled.

A tag has parameters and no results. Its identity is distinct even from
a second tag with an identical signature. Only the entry can define or
import tags. Ordinary tag imports stay in the binary. The
[index example](../tests/exceptions-indices.wat.txt) re-exports an imported
tag and uses a separate local tag with two parameters. C1 and C3 share
4,096 signature slots between explicit function type declarations and tag
payloads. Function declarations have their own 4,096 slots. Tags do not
take a visible type index or function index.

The [metadata example](../tests/exceptions-metadata.wat.txt) places custom
sections around a defined tag and hints a branch inside a handler scope.
The tag section follows memory and precedes globals. An imported tag adds
a signature and an import, so by itself it cannot anchor `(before tag)`
or `(after tag)`.

Use native `build` and `check` for ordinary WAT or invoke a guest compiler's
`build` via WASI. Ordinary `watt run` rejects a valid exception module
before invocation, even when the selected function uses only scalar
instructions. A failed launch cannot satisfy a trap expectation. Paths that
require an executable module still reject these outputs, including native
typed compilation. WATT Studio's pinned Wasmi interpreter cannot run them.
The [local exception profile](../docs/relaxed-simd-profile.md#standard-exception-operator-profile-watt-066)
can run a pure module or a saved WASI command without filesystem preopens.

With WABT 1.0.41 (including `wasm-objdump`) and Node.js 24, the [independent check](../scripts/check-exceptions.mjs)
validates compiler output and runs it separately in V8. It checks tag
identity, payloads, forwarding, uncaught exceptions, traps and invalid
handlers. Node is a test dependency only. Run from the repository root
with a matching CLI and bootstrap compilers.

```sh
WATT="$PWD/target/debug/watt" node --no-experimental-wasm-legacy-eh scripts/check-exceptions.mjs --native-compile
WATT="$PWD/target/debug/watt" node --no-experimental-wasm-legacy-eh scripts/check-exceptions.mjs --guest-compile target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

## Combined tests

`test main.watt --suite checks.watt` runs the entry's inline cases followed by the independent suite. The entry may have no inline cases. An external suite may just declare required bindings if the entry already has tests. Use `check checks.watt` to validate such a declaration on its own. Emitting or running a suite requires at least one case. When emitting a combined suite, the compiler checks the core signature of every declared member against the implementation's exports before writing outputs. This includes members without cases. Extraction does not instantiate the implementation or run any cases. Unnamed cases match by target name and argument bits, including equivalent integer patterns such as `-1` and `0xffff_ffff` for i32. Identical expectations across files produce one test. Conflicting expectations or repeated unnamed cases in one file stop compilation. The diagnostic lists both files and byte offsets.

Name an inline case with `(test $zero (args 8 0) (expect (trap integer-divide-by-zero)))`. An independent case names the target first, as in `(test $div $zero (args 8 0) (expect (trap integer-divide-by-zero)))`. Both export `test_div@zero`. Case labels and standalone test bindings use decoded WAT identifiers. For example, `$zero` and `$"z\65ro"` name the same case. Labels are local to the target. Different labels may use the same arguments. A repeated label in one file is an error. Across files, the inputs and expected value or trap must agree for a shared label.

Use `i32`, `i64`, `f32` or `f64` for each argument and the single result. Floating-point comparisons distinguish signed zero and accept any NaN when the expectation is NaN. A trap case calls the target and returns zero if it returns normally. The runner matches the actual trap against the export's entry in the `traps` map of `watt.tests.v1`. A different trap or exhausted fuel stops execution. See [supported trap names](contracts.md#compare-results-and-revisions).

Each file numbers its own tests per target, counting named cases too. If a distinct external case would reuse an inline export, its name becomes `test_case_` followed by the native case digest. A collision with an existing export is an error. When saving both inputs in one suite, the guest report gives a file and file-relative span for every case.

The 512-byte limit applies to the complete UTF-8 test export, including `test_`, escaped names and any ordinal. Importing a library checks its test names and case identities within that file. Its tests consume none of the entry's case allowance.

## Line coverage

Use `test entry.watt --coverage` in the shell. Add `--suite checks.watt` to include external cases. To reuse a saved suite, run `test cases.wasm --target entry.watt --coverage`. Measurement requires implementation source and a test run. A saved target or `--emit-wasm` alone cannot provide one.

A standalone line comment such as `;; @coverage lines >= 90%` requests measurement automatically. Write one per file, with an integer from 0 to 100. Even 0 requires a measurement. The strictest minimum across the entry, external suite and implementation wins. The compiler also validates directives in source dependencies. A dependency's minimum applies when you test it as an entry. Both runners compare `covered * 100 >= minimum * total` without rounding. See the [clamp example](contracts.md#enforce-line-coverage-offline).

The guest records the minimum in the report and in a `watt.tests.v1` custom section before hashing the suite. For example, a suite with only a line requirement uses `{"effects":{},"traps":{},"samples":{},"minimum":90}`. Saved suites must declare each trap, effect binding and generated sample once. Trap entries must name existing test functions and supported traps. Studio rejects duplicate sections, malformed values and unsupported metadata. A temporary `target` build preserves the implementation's own minimum for independent tests. Ordinary production builds add neither test metadata nor probes.

In C0, an explicit `@custom "watt.tests.v1"` in an implementation remains user data. Normal execution ignores it. Source tests use the source coverage directive. For a saved target, the native test command cannot tell a user section from a disposable coverage policy and requires the source instead. To consume a saved suite's policy, the command checks that the supplied suite exports only `test_` functions of type `() -> i32`, imports only functions from `target` and contains one well-formed policy referring to those bindings. A collision stops the affected test operation before any report is written.

The WATT compiler's `cover` command adds a mutable i32 flag for each executable entry line. Folded instructions keep their original lines. For example, a `record.get` counts only after its address operand completes. A return inside that operand skips the load. Generic specializations share the lines of their template. Imported libraries need their own test runs. A line with several operations counts once. Comments, tests and bare block, loop, else and end markers do not add probes.

Flags follow user globals. Their export names start with `__watt_coverage_` and end with the decimal line number. If user exports already occupy the namespace, the compiler adds the fewest `x` characters needed after `__watt`. It checks decoded names. Numeric source indices still address only user globals. The compiler tracks one line per token in the unused report arena and indexes flags by line in the binary arena until assembly. The limit is 16,384 probes, subject to the section size limits.

Each case runs on fresh instances of the original and measured programs. Results must agree before the host combines the hits. The native CLI rejects the run if the production and measured builds read different source snapshots. The summary shows how many lines ran and lists any missing line numbers. `PASS coverage` without a minimum means the measurement succeeded. A failing case still fails the test run. Use a trusted compiler to evaluate a change. A modified compiler controls both builds.

## Host test extensions

The [native CLI](contracts.md) also supports contracts, generated cases and report comparisons. Both compilers reserve `@` for explicit test labels and `#` for ordinals. Both compilers escape literal `%`, `@` and `#` in target names as `%25`, `%40` and `%23` in test exports. In labels, only `%` and `@` need escaping. Extraction rejects unsupported test forms. Both inline and standalone suites allow 1,024 tests by default (`WATT_TEST_CASES` on the host) with export names up to 512 bytes. In standalone reports the implementation digest covers zero bytes because the implementation is chosen at execution time. The compatibility script runs one host-generated suite against two C3 builds and requires the faulty one to fail.

## Proof checking

The [MVP 7 checker](proof.md) runs in the Rust CLI. C3 still compiles the shared WAT profile. The compatibility script builds the same identity function with C3 and WABT and checks each final artifact against the same external contract. Certificates bind to the exact bytes produced by each assembler.

The virtual shell and Studio use the same WATT measurement driver. Check the fixture results, workload and harness digests, seed and checksums across hosts. A given target can have different runtime costs in Wasmtime and Wasmi. Compare timings only within the same environment. Both shells [compare baselines and recheck saved samples](measure.md#recheck-or-compare-in-either-shell). Both shells produce [profiles](measure.md#portable-instruction-counters) and pprof files. Wasmtime samples the original binary at epoch interrupts. Studio samples a private trace copy at interpreter pauses. Compare deterministic counts across hosts and interpret sampled stacks within their own environment.

C3 provides a separate [mapped build](measure.md#guest-source-map) for source profiles. C0 collects locations internally. Both shells keep maps out of production binaries and report original byte offsets. Binary profiles keep offsets without inferring a source path.

C0 and C3 both support [benchmark extraction](measure.md#save-a-harness-in-studio-or-the-virtual-shell). The compatibility script compares inline and standalone harnesses from both compilers byte for byte, then runs the C3 harnesses against a C3 target in Wasmtime and Node. Node checks additional arguments, verifies the profile result and hashes the production binary. Builds before and after profiling must match byte for byte.

The [MVP 9 agent](agent.md) can generate a source re-export from a pinned local library. After the scripted draft passes independent tests, the compatibility check rebuilds it with C0 and C3 using an empty tool search path. Both modules must validate, import nothing and agree on addition, including signed i32 overflow.

## Typed WATT

The CLI and C3 share the [MVP 4 checker](types.md). It checks semantic types and structural interfaces before emitting Wasm. It specializes generic functions and records, checks lexical memory views and lowers immutable sequences to private locals. The [examples](../examples/types) use these extensions.

The [field memory immediate](types.md#access-a-record) uses the declared record layout. The compatibility check compares full modules with the same record declaration and literal offsets, then tests aligned and unaligned accesses and memory32 address overflow. Raw WAT keeps its numeric memory immediates.

A [fixed external record](types.md#fixed-external-records) declares its size and field offsets explicitly. The same check compares a sparse 512-byte record with an equivalent natural layout and rejects invalid placement before emission.

The compatibility script compares typed suites, executes both builds under Node and checks memory bytes, offsets, traps, specialization reuse and immutable values. C3 must diagnose each [invalid typed input](../tests/types-invalid.txt) without replacing the existing output. CLI tests check the same failures and compare an erased identity function with its plain WAT equivalent byte for byte.

## Local bindings

The [module model](https://wattlang.site/docs/modules) separates local source lookup from runtime imports. The shared type-only form below is a project convention. It checks a named function export and introduces a local WAT function type.

```watt
(module
  (import-source "library.watt" "inc" (type $step (func (param i32) (result i32))))
  (func $double (export "double") (type $step)
    local.get 0 i32.const 2 i32.mul))
```

Both compilers check the library, including the exact parameter and result types. This edge contributes no runtime function, import or export. [type-only.watt](../examples/compat/type-only.watt) checks a re-export. [linked-pair.watt](../examples/compat/linked-pair.watt) also links a function that returns two values. A type-only check can read a file again when another edge links its code.

[bindings.watt](../examples/compat/bindings.watt) uses the same module and item strings for two different bindings. The `import-source` function resolves through [reexport.watt](../examples/compat/reexport.watt) to the local increment function. The ordinary `import` stays in the binary. The test host supplies a doubling function for it. With input 3 the two bindings return 4 and 6.

## Guest reports

The guest test command accepts either `--report FILE` for the complete report or `--cases FILE` for its JSON `tests` array alone. Both extract the same suite and preserve the same spans. The latter omits artifact digests and report metadata. It cannot serve as comparison evidence. The native typed build uses the array to check case identities even when only production Wasm is requested.

After the bootstrap check, run the following in a fresh workspace.

```sh
watt=target/debug/watt
work=$(mktemp -d target/reports.XXXXXXXX)
cp examples/compat/*.watt "$work/"
"$watt" run --wasi --root "$work" target/bootstrap/c3.wasm -- test --emit-wasm type-only.watt -o tests.wasm --module main.wasm --report tests.json
"$watt" test "$work/tests.wasm" --target "$work/main.wasm"
cat "$work/tests.json"
```

The guest writes `generator` as `watt-guest/1`. Its `id` holds the Wasm export. Named cases also set `export` so their names survive import into the native CLI. For other cases the CLI derives a stable ID from the target and inputs. A trap case sets `expect` to `null` and records the name in `trap`. Reports encode f32 bits as unsigned integers and f64 bits as signed 64-bit integers. Use a lossless JSON reader for 64-bit values. Each digest covers the bytes produced by that compiler. Different valid Wasm encodings can yield different hashes. Use C0 for `--compare`. The shell accepts `test SRC OUT SUITE REPORT` to build both artifacts and the report in one compiler invocation, then run the suite. The compatibility checks compare all three outputs byte for byte with separate compilation and extraction.

## Source tools

The [MVP 5 tools](source-tools.md) include a WATT macro and pipeline expander in the virtual shell and Studio. Both hosts check the expanded module with the guest compiler. The guest emits source maps for fused and staged pipelines and annotates generated helper errors when a compiler byte location is available. C0 expands macro calls and pipelines before compilation. Give C3 the output of `watt expand` for these forms. Both compilers accept ordinary documentation comments and can build [a WATT source editor](../examples/source/edit.watt).

The compatibility script builds the expanded macro and both pipeline variants with C0 and C3. It also removes the inline test lines from the fixtures and assembles those programs with WABT. All three builds must return the same values. A C3-built editor then changes one operand in a copy of [main.wat](../examples/source/main.wat). WABT assembles the result and the host checks that it returns 4.

## Guest import identities

Run `bound SOURCE -o COPY.wasm` in the guest compiler on a snapshot
containing only selected sources. Validate the output as Wasm before
reading the final custom section. The bytes preceding that section match
a normal build. The analysis copy never replaces the production module.

The custom section name is `watt.bind.v1`. Its payload holds zero or more
records in entry declaration order, followed by a four-byte trailer.
All integers are little-endian u32. A record contains the zero-based byte
offset of the opening parenthesis of the entry's `import-source`, the
zero-based function ordinal among definitions in the linked library,
the UTF-8 byte length of its normalized workspace path and the path bytes.
The trailer counts the entire section payload including the one-byte
name length, the 12-byte name and the trailer itself.

Compare the path and ordinal together within one immutable selection.
Export aliases of one definition share both. Two definitions with the same
body retain separate ordinals. Type-only imports and re-exports of functions
from earlier dependencies supply no record. Treat missing evidence as
unresolved. Invalid signatures, impure dependencies and cycles fail during
linking. See `scripts/check-library-bindings.mjs` for executable examples.
