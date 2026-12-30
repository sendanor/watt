# WebAssembly feature acceptance

Read the [shared profile](../bootstrap/compatibility.md) for what works today.
The [standard WAT matrix](wat-conformance.md) separates text compilation,
binary validation, runtime results and tooling gaps for each feature.
The [plan](../PLAN.md) orders accepted work. WATT-057 covers the low-level
[WebAssembly text instructions](https://webassembly.github.io/spec/core/text/instructions.html)
for fixed-width SIMD only. Keep the existing scalar ABI for command invocations
and the ability to build scalar modules for hosts without vectors. A program
can exercise vectors internally and expose a scalar test entry. Syntax sugar
and application optimizations require separate design and approval.

## Profiles and order

Use the [finished proposals](https://github.com/WebAssembly/proposals/blob/main/finished-proposals.md)
to pin the text and binary rules for each capability. Specify enabled features
per compiler, command, interpreter and instrumentation path. Exercise a disabled
profile explicitly. Never infer permission from a runtime accepting bytes.
Keep the default deterministic. Separate relaxed SIMD, optional GC and
experimental or nonstandard extensions from it. Check the
[proposal stage](https://github.com/WebAssembly/proposals) when reviewing
threads. A shared buffer alone cannot establish synchronization or isolation.

After vectors, generalize measurement signatures before comparing workloads
with multiple inputs. Establish host budgets before adding memory features.
Tail calls can use existing tables. Branch hints need instruction offsets
and a narrowly defined annotation path before general metadata retention.
Reference types precede typed calls and GC. Memory indices precede mixed
address widths. The [Linux pair](threads.md) grants one fixed shared allocation
to two supervised workers. No feature grants a new import, tool permission or implicit runtime.
Changes to syntax, policy and ABI require a decision before implementation.

## Profile decisions of 28 December 2026

These decisions define acceptance criteria. The baseline and the fixed-width
SIMD revision below do not implement the other profiles.

- **WATT-059 and WATT-069.** Preserve standard branch hints and valid user
  `@custom` sections by default. Keep opaque section payloads byte for byte
  in their legal order. A rewrite must validate and relocate known hint
  offsets. A malformed known hint must produce a precise diagnostic without
  publishing partial results. Ordinary execution may ignore custom data.
  Never execute or interpret unknown payloads. Byte preservation alone
  cannot establish that an unknown offset still has its original meaning.
  Removing user metadata requires an explicit setting.
  A user section named `watt.tests.v1` follows the same preservation
  rule. Its name confers no authority. A tool that needs internal metadata
  must establish the artifact's origin and the intended role. If those
  cannot be distinguished from an opaque user section, reject only that
  operation, identify the conflict and keep the previous output intact.
  Ordinary compilation and execution must preserve the user's data and
  must never interpret it based on its name.
- **WATT-060.** On Wasmtime 25.0.3 the crate feature `gc` may supply the
  representation for `externref`. Keep the GC proposal and typed function
  references disabled in both the module validator and the execution
  engines until their own gates pass. Exercise null and non-null host
  values without adding imports to the default host.
- **WATT-063 and WATT-070.** Where an operator specifies a public program
  memory budget, include every distinct linear memory once even if it is
  imported under multiple names. Track initial allocation and successful
  growth with checked arithmetic. A failed operation must not consume
  additional budget. Keep the host's test driver on a separate grant.
  A further per-memory ceiling requires an explicit operator setting and
  evidence of need. Keep module maxima and address checks. A local host
  adds no default restriction below the true supported maximum.
- **WATT-066.** Establish standard assembly, validation and rejection first.
  A valid module may require an unavailable execution capability. Report
  that distinction before invocation. Propose compatible engine versions
  and test both hosts independently before enabling execution. Do not
  fall back to another engine or turn an uncaught exception into a trap.

## Exception execution review

At `87ef23e` the [compiler comparison](../bootstrap/compatibility.md#exception-handling)
covers four modules, seven invalid inputs and the distinction between an
unavailable launch and a trap. The [36 probes](wat-conformance.md) record
the compiler and host results separately. That comparison used Wasmtime
and `wasmtime-wasi` 25.0.3 for native execution and Wasmi 0.46.0 for Studio.

The [WATT-142 migration](../CHANGELOG.md) [pins both native crates](../Cargo.toml#L53) to
[48.0.12](https://github.com/bytecodealliance/wasmtime/releases/tag/v48.0.12)
on the [48 LTS line](https://docs.wasmtime.dev/stability-release.html#version-support).
At migration the native execution profile enabled `WASM2` plus tail
calls, extended constants and multiple memories. It disabled branch
hinting and kept fuel accounting enabled. See the [typed function reference profile](#typed-function-references)
for the current change to those checks. [Build validation](../src/compiler.rs)
can still accept standard exceptions.
The [engine configuration](https://github.com/bytecodealliance/wasmtime/blob/v48.0.12/crates/wasmtime/src/config.rs#L2642-L2644)
requires GC infrastructure for exception references. Its presence does
not enable exception execution. The migration checks covered WASI Preview 1
imports, resource limit callbacks, deadlines and fuel.

The [Wasmi support table](https://github.com/wasmi-labs/wasmi#webassembly-features)
and [tracking issue](https://github.com/wasmi-labs/wasmi/issues/1137)
still list exception handling as planned. The [2.0.6 configuration](https://docs.rs/wasmi/2.0.6/wasmi/struct.Config.html)
offers no exception switch. Keep Studio on its pinned interpreter pending
a supported version. Do not substitute the reference engine.

The [operator companion](relaxed-simd-profile.md#standard-exception-operator-profile-watt-066)
uses a fresh store for the selected operation. The tests distinguish caught
and uncaught exceptions, ordinary traps and Preview 1 exits. With Node.js
24, WABT 1.0.41 and a matching local Studio stage, check the ordinary hosts
from the repository root.

```sh
WATT="$PWD/target/debug/watt" node --no-experimental-wasm-legacy-eh studio/check-exception-hosts.mjs "$STAGE" both
```

The Studio shell tests saved binaries. The Studio MCP run tool accepts
source paths. Both paths retain the interpreter's execution restrictions.

Before enabling another host, reproduce tag identity, payload order, catches,
forwarding and uncaught exceptions, including a catch around an out-of-bounds
load that must still trap. Check failure before invocation for unsupported
profiles, original stack locations, saved artifacts, replay, isolation
and recovery. Review lockfiles, offline builds and scalar compatibility.
Require independent QA on the exact candidate and both host results.

## Reproduce the starting point

At `960459f30c523e0fc8b1767647c26ab9ec044175177df1ff018a45ae82bfe96b`,
use the two original test archives below. Check the SHA-256 of each archive
and run `sha256sum --quiet -c SHA256SUMS` inside each extracted directory.
Keep the inputs immutable. Use a fresh copy for each candidate.

| Archive | Bytes | SHA-256 |
| --- | ---: | --- |
| `watt-wasm-feature-checks-960459f.zip` | 318323 | `b6ce30af0f9f8510914658dd85bcdf23407302d5c06669e625d4af6ac487d113` |
| `watt-simd-csv-experiment.zip` | 1296572 | `b61d7ce054a62158b819591db6540747f839e98c2d13487dc3605087487daeb2` |

For the 36 probes, set `WATT` to an absolute path to the matching CLI and
`STUDIO_RUNTIME` to the freshly verified local interpreter. Use Node 24.24.0
and unset both WATT cache directories. The original guest is included.

```sh
WATT="${WATT:?}" node probe.mjs verify
node studio-probe.mjs "${STUDIO_RUNTIME:?}" reference
```

| Path | Observed successes | What was exercised |
| --- | ---: | --- |
| V8 | 36 | Each reference binary returned 42. The two metadata sections were inspected. |
| C0, C1, C3 | 12 each | Text build followed by invocation in V8. The guest rebuild also checked C2 against C3. |
| Native CLI | 14 | Invocation of prebuilt binaries, including the two metadata cases. |
| Local Studio interpreter | 26 | Direct execution without the shell, UI or a deployment. |
| Archived Studio experiment | 29 | Enabling `wasmi/simd` alone also accepted the relaxed probe. |

These selected cases isolate gaps. They do not measure general conformance.
The native validator disables SIMD and reference types at this revision.
The linker discards custom sections. The local program limiter accepts 128
pages and denies 129 and 160. Its 8 MiB limit differs from the Studio tool
limit and the native 16 MiB default at `960459f`. The current native
host [makes the two size limits optional](resource-boundaries.md). A one-page memory64 probe demonstrates
address width only. The atomic probe uses one thread.

## Measurement arguments and reports

These are the accepted WATT-033 and WATT-034 requirements. The existing
measurement commands and v1 reports keep their current behavior. Check the
[implementation plan](../PLAN.md) before relying on the following extensions.

- Match benchmark `(args ...)` and `(expect ...)` lists to the parameter
  and result types of the selected export, in order. Use the same value
  rules for repeated profile arguments such as `--arg 42 --arg -1`.
- Infer scalar types from the signature. A vector takes one WAT constant
  such as `--arg '(v128.const i32x4 1 2 3 4)'`. Reject invalid types, arity
  and lane values before timing begins.
- For new signatures, use a separate v2 report with ordered parameter and
  result types. Record each argument and each result of each iteration as
  a fixed-width hexadecimal bit string. Preserve i64 and v128 bits, signed
  zero and NaN payloads. Compare the original and instrumented outputs
  before publishing a report. Retain the scalar v1 fixtures unchanged.

## Stable SIMD implementation

Revision `afc29ac` supports standard `v128` and the fixed-width `0xfd` instruction set.
At the SIMD milestone C0 validated with the WebAssembly 2.0 feature set minus reference types.
The self-hosted compiler uses the same vector type in flat and folded WAT.
WATT Studio explicitly disables relaxed instructions when enabling SIMD in
the interpreter. The test cache excludes modules that use vectors. Profile
instrumentation skips lane and memory immediates, constants and shuffles
when counting instruction sites. Memory effect declarations cover vector
loads and stores, including partial transfers.

The same 36 probes gave 14 successful builds each for C0, C1 and C3,
16 successful calls from precompiled modules in the CLI and 28 in the local
Studio interpreter. Only `simd` and `simd_csv` changed from rejected to accepted.
The profile limits and the other 34 outcomes were unchanged. This is a
local result. It does not describe the deployed service.

## Direct and indirect tail calls

The shared profile adds `return_call` and `return_call_indirect`. C0 enables
the tail-call feature in its binary validator. The guest checks argument
and result types before it emits either instruction. A caller can use an
existing table, with the same permissions and runtime checks as an ordinary
indirect call. The test cache retains its narrower feature set.

After a fresh bootstrap, run the focused check with Node 24 and WABT
with `--enable-tail-call` support.

```sh
WATT="$PWD/target/debug/watt" node scripts/check-tail-calls.mjs target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

The check executes both 20,000-step loops, verifies the caller's test labels
and checks that rejected input leaves the last good binary intact. The CLI
tests cover traps, fuel and effects. The Studio test samples the ordinary
caller across both loops. See [trace events](../bootstrap/measure.md) for
the difference between a transfer and a suspended call.

## SIMD acceptance procedure

1. Compare flat and folded WAT with WABT and an independent Wasm validator.
   Check every stable opcode and immediate form, signatures, lane widths,
   bit patterns, shuffle selectors, signed and unsigned boundaries, NaNs,
   offsets, alignment, end-of-memory traps and out-of-range values. Compare
   spec-permitted floating results without relying on a particular NaN payload.
2. Run plain and typed builds through C0 and the C1 and C3 guests. Compare
   emitted instruction streams and results. Require independent WASI rebuilds
   and byte-identical C2 and C3. Rebuild both guest inputs in a working copy
   before collecting `WATT="${WATT:?}" node probe.mjs run candidate.json`.
   Inspect all 36 rows and diagnostics. Verify stable vectors work and
   relaxed operations remain disabled, including in prebuilt Studio binaries.
3. Exercise check, lint, source queries, inline and separate tests, the
   virtual shell on both disk formats, and Studio. Check vector memory effects,
   addresses, source maps and the private profiling copy. Include denied
   effects, invalid lanes and types, truncated encodings, fuel exhaustion,
   rollback and unchanged scalar outputs. Test the pinned library and
   bundled library at the existing snapshot and installation boundaries.
4. In the CSV archive run the original checks below. For each new compiler
   substitute freshly assembled outputs in a separate copy of the test
   harness. Retain every comparison and original expected value. Compare
   WABT disassemblies of all 19 round-trip functions with `compare.py`,
   resolving type indices to signatures. Keep both the handwritten scanner
   and the full round trip. No CSV-specific instructions or imports are needed.

```sh
node --no-warnings experiment.mjs verify
node --no-warnings check-c1.mjs
```

The 59,085 byte cases and seven large inputs include 46,869 expected
rejections. Compare the full unsigned i64 result of `strict_fast` on every
input. The archived five-instruction guest patch covers only the experiment.
The original timing difference is within run variation. Correctness and
performance require separate evidence.

Record exact commits, lockfiles, commands, profiles, tool versions, fixture
and artifact digests, rejected cases and retained outputs. Independent QA
checks those records and the exact candidate before integration. Keep the
[full checks](../bootstrap/seed.md#verify-and-rebuild) and release approvals.

## Reference types and tables

WATT-060 covers nullable function and external references in ordinary WAT.
The `gc-drc` feature of Wasmtime 48.0.12 supplies storage for `externref`.
The [disabled controls](../tests/references/disabled.txt) cover i31, a
struct and relaxed SIMD. Build each artifact and verify the ordinary execution and
profiling refusals. Typed calls have [separate fixtures](#typed-function-references).

Run the [reference check](../scripts/check-references.mjs) from the project
root with WABT and Node 24. Use `--reference-only` for the independent
reference. Add C0 with `--native` and an absolute path to the matching CLI.
Supply the matching C1 and C3 binaries to
run the same fixtures through both guests, C0 and WABT. The independent
reference check alone does not establish compiler acceptance.

```sh
node scripts/check-references.mjs --reference-only
WATT="${WATT:?}" node scripts/check-references.mjs --native
WATT="${WATT:?}" node scripts/check-references.mjs target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

Compare module imports and exports, table contents, indirect calls and
traps in V8. The [tail transfer](../tests/references/transfer.wat) selects
table 1 by index and by name. Its active element offset uses an extended
constant expression. The callee returns one SIMD lane as a scalar.
Check an opaque object by identity across two tables. Require
the pure host to reject imports. Every [invalid input](../tests/references/invalid.txt)
must leave the previous output intact. With reference types disabled, the
legacy [bulk table example](../examples/compat/segments.wat) must still
validate. The [CLI tests](../tests/references.rs) exercise linked references
to guarded functions, table effects and native store limits. The
[measurement tests](../tests/guest_coverage.rs) check both profiling copies
and exercise a padded two-byte table index in the trace copy. The same
file checks guest source maps and linked declarations. An import used only
to check a type must add no runtime element segment. Two aliases of a
single library function still need separate local declarations for `ref.func`.

## Typed function references

The [native validator](../src/compiler.rs), [command engine](../src/host.rs)
and [profiler](../src/measure/profile.rs) enable `FUNCTION_REFERENCES` for
deterministic execution. Keep fuel enabled. The
[raw engine checks](../tests/unit/engine_profile.rs) exercise typed calls
and retain the GC, relaxed SIMD, memory64, threads and exception refusals.
Source compilation can admit standard exceptions and memory64 separately
from execution. No [operator profile](relaxed-simd-profile.md) combines
typed calls with relaxed SIMD, exceptions or memory64. No new import,
command argument type or public GC grant follows from this work.
The private [GC operator](gc-native-operator.md) runs closed modules with
typed references. On Linux it can compile an explicitly selected local
source graph in memory for that run. Ordinary validation is unchanged.

The [Studio interpreter](../studio/runtime/src/lib.rs) uses Wasmi 0.46.0.
After a load failure it reports unsupported typed function references
only if the bytes validate with that feature and fail without it under
the same other settings. [Malformed input](../studio/runtime/src/tests.rs)
keeps its validation error. No alternative engine runs the module.

Use the [shared fixtures](../tests/typed-references/README.md#combined-source-checks)
to compare C0 and C1/C3. Verify both null traps, signature mismatches,
undeclared targets, conservative effects, deep tail transfers and fuel.
Compare source and binary counters and check the suspended callers in
the trace separately. See the [native stack sample](../tests/typed-references/README.md#sample-a-typed-tail-transfer)
and the [WATT-058 and WATT-061 receipts](../CHANGELOG.md).
