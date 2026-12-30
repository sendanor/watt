# Compiler capability audit

**30 December 2026 · WATT-157 through WATT-160 · historical findings.** This is a source review of `dd29455e`.
All project line numbers refer to that revision. Use
`git show dd29455e:src/compiler.rs | nl -ba` for example. Dependency line
numbers refer to the packages pinned by its lockfile. No new compiler or
runtime result is claimed here.

The first useful regression is already in the tree. The [pair source](../tests/native-thread-pair/pair.wat.txt)
imports a shared page and uses wait, notify and compare-exchange.
`tests/native-thread-pair/verify.rs:215–234` **requires ordinary build to
fail**. Lines 194–202 independently check runtime denial. Change the build
expectation, keep the denial and move the preserved-output check to malformed
source. [WATT-064](threads.md) proved a supervised runner for prebuilt bytes.
Its results remain valid within that scope.

## Baseline and classification

Use [Core 3.0](https://webassembly.github.io/spec/core/) and the
[finished proposal list](https://github.com/WebAssembly/proposals/blob/main/finished-proposals.md)
for standardized text, binary and validation behavior. The [proposal tracker](https://github.com/WebAssembly/proposals#phase-4---standardize-the-feature-wg)
places [Threads](https://github.com/WebAssembly/threads/blob/main/proposals/threads/Overview.md)
in Phase 4. This work explicitly targets its shared linear memory and atomic
instructions. Shared-everything threads, a spawn ABI, components, custom page
sizes and other draft extensions have no grant in this task. Legacy EH syntax
is outside the standard EH target. Keep embedding APIs separate from Core.

The [seed guide](../bootstrap/seed.md#build-c0), [shared profile](../bootstrap/compatibility.md)
and [PLAN](../PLAN.md) describe different scopes. The historical table in
`docs/wat-conformance.md:16–51` measures `87ef23e` and uses independent
binaries for engine probes. A text pass in that table also required V8
execution. Split those two observations in its successor.

| Feature | Ordinary compilation at the audit pin | Execution boundary and source evidence |
| --- | --- | --- |
| Shared memory and atomics | **Missing.** C0's allowlist omits THREADS. Guest limits emit only 0/1/4/5 and the instruction dispatcher has no atomic family. | `src/compiler.rs:76–102,197–242`, `bootstrap/compiler.watt:4631–4645,4716–4829,4913–4990`. The Linux pair has its own validator and fixed interface in `src/thread_pair/engine.rs:81–138`, `src/thread_pair/main.rs:97–132`. |
| Relaxed SIMD | **Missing from ordinary source builds** despite standardized encodings. Fixed SIMD has a separate encoder and 236-operation comparison. | Private operator accepts saved bytes. See `docs/relaxed-simd-profile.md:49–60`, `src/compiler.rs:85–96`, `bootstrap/compiler.watt:1597–1699`, `scripts/check-simd.mjs:85–133,301–309`. Keep scalar determinism and runtime denial. |
| GC and aggregate references | **Partial, private.** Guest ordinary type entries cover function types and earlier concrete targets. No general rec/sub/struct/array/i31 input. The private fixture substitutes compiler source. | `bootstrap/compiler.watt:1525–1571,3288–3294,6823–6833`, `tests/gc/guest-source.mjs:40–63`. Native private GC can compile and run a closed graph in memory, with no ordinary artifact output. See `src/compiler.rs:1822–1897`, `src/host/gc_profile.rs:24–59`, `bootstrap/compatibility.md:67–69`. |
| Typed function references and tail calls | **Supported subset.** Nullable widening, concrete calls, return calls, branch and type identity need distinct witnesses. Check block parameters below. | `bootstrap/compiler.watt:3803–3834,4537–4557`, `src/host.rs:69–91`. Studio's interpreter explicitly diagnoses typed references in `studio/runtime/src/lib.rs:876–895`. |
| Exception handling | **Partial.** Plain build supports tags, try_table, throw and throw_ref. Typed output and scoped builds can still fail runtime validation. Check catch subtyping below. | `bootstrap/compiler.watt:4308–4316,4367–4391,5493–5524`, `src/compiler.rs:85–100,201–206`. The private EH profile does not inherit typed calls. A mixed target can be buildable without a permitted engine. |
| Multiple memories and memory64 | **Partial.** Default zero, explicit indices, mixed widths, wide offsets, grow and copy exist. Guest inline data abbreviations and lexical borrows require memory32. Explicit i32 needs a differential probe. | `bootstrap/compiler.watt:4411–4418,4623–4645,4682–4702,4960–4990`, `bootstrap/compatibility.md:71`. C0 retries validation on a real wide declaration. Native ordinary execution remains narrower. |
| Memory64 — table64 | **Excluded.** Track wide table indices separately from memory addresses under WATT-163. | A valid memory64 build provides no evidence for table64 or its execution. |
| Tables and reference types | **Partial.** Multiple ordinary tables, funcref/externref, typed select, active/passive/declarative segments and bulk operations are in scope. Imported and defined table64 are explicitly blocked even with memory64. | `bootstrap/compatibility.md:54–58`, `bootstrap/compiler.watt:5032–5048`, `src/compiler.rs:110–129,157–193,219–254`. Compare Studio raw table64 controls in `studio/test-memory64.mjs:119–132`. A store's allocation limit is distinct from a declaration limit. |
| Numeric, multivalue, extended constants, fixed SIMD, bulk, annotations | **Implemented within bounds.** Guest limits include 768 mantissa digits, exponent magnitude 4096 and 126 combined signature slots. Inline scalar cases constrain the test ABI. | `bootstrap/compiler.watt:1069–1166,1311–1315,1385–1392,5222–5324,5420–5447`, `bootstrap/compatibility.md:58–73,204–206`. Check imported immutable globals, integer add/sub/mul, custom sections, branch hints and ignored annotations independently of host features. |

## Where target validation leaks into execution policy

1. **Native input.** `src/main.rs:523–578` protects destinations and routes verified builds separately. Source check recognizes suites, otherwise snapshots the graph. Binary check uses build validation. Plain WAT passes through `src/source.rs:779–795,843–869,993–996`, graph validation at `src/compiler.rs:1222–1243` and final validation at 811–812. WAT parsing alone cannot establish support. The build validator at 201–202 starts from a runtime mask. Split target features from engine allowlists. At 140–153 the fallback assumes every other build-only success is EH. Diagnose actual features or give a precise unsupported-profile error. Preserve original validation errors for malformed inputs.
2. **Linking.** `src/compiler.rs:245–255,1105–1167,1219–1279,1320–1345,1618–1770` preserves canonical function identity. Exercise confined import-source traversal, cycles, type-only edges, function index remapping and entry-only exports. Keep ordinary imports verbatim. Only the entry may own memory, initialization or host imports. Do not reset the canonical type context after publishing type IDs. Compare imported and defined memory indices through relocation. Check guest rebasing at `bootstrap/compiler.watt:5526–5546,7066–7078,7095–7101,7132–7141` against the native graph.
3. **Typed dispatch and cache.** A typed dependency can redirect the graph at `src/compiler.rs:763–781,860–888`. The private guest produces bytes, then `src/host.rs:812–838` calls `validate`, which selects deterministic execution at `src/compiler.rs:104–106`. The typed production cache hit at 667–672 uses it too. Pass the intended operation explicitly. Use artifact validation for production outputs and cache hits, retain the execution checks where code runs. Bind the build profile to cache identity (`src/build_cache.rs:128–183`). Check cold, warm, changed graph, corrupt item, no-cache, verify-cache, strip-custom, verified builds and interleave fallback (`src/compiler/interleave.rs:300–319`).
4. **Guest generations.** `build.rs:8–15` embeds assembled compiler/tool sources. `scripts/bootstrap.sh:29–42,50–75` separately builds C1 with C0, C2 with C1 and C3 with C2. Exercise each compiler on the target corpus. Rebuilding the compiler itself says nothing about whether it accepts the target. Preserve C2/C3 byte identity and the independent WASI rebuild.
5. **WATTLE.** Trace `bootstrap/shell.watt:162–190,972,2034–2048` into `src/host/loader.rs:1137–1160,1254–1365`. The special output path at 392–409 uses the broader check only for an unrooted built-in strip build. Compare normal, rooted, stripped and candidate outputs. Validate the compiler itself as executable under today's restrictions. Validate its production output as data. Keep private disk isolation and commit-on-success (`src/host.rs:611–615`).
6. **Studio and MCP.** Terminal staging is in `studio/site/worker/shell.mjs:275–334,798–843`. MCP returns bytes via `studio/site/worker/disk.mjs:418–445,577–617`. Candidate output passes through `interpreted_module` in `studio/runtime/src/candidate.rs:649–657`. Separate product validation from Wasmi module preparation, preserving candidate limits and scope. Check Studio's own parser pin (`studio/runtime/Cargo.toml:14–15`). Local Node MCP uses the native CLI or a private WATTLE disk (`scripts/mcp/workspace.cjs:115–124,255–300`). Check both adapters with the same revision and bytes. Never add a second shell.
7. **Build service.** `src/build_jobs.rs:135–149` and `src/build_jobs/snapshot.rs:215–220` both call build validation. A valid stored target can still be ineligible for saved Test. Check the original suite/target identities, ABI and execution refusal before instantiation. Preserve the sealed compiler, cleared environment, no-cache build and reservation lifecycle (`src/build_jobs/generation_supervisor/build.rs:983–1035`, `src/build_jobs/durable_queue/worker.rs:890–930`).

## Tools and downstream consumers

| Consumer | Source boundary and required observation |
| --- | --- |
| Effect contracts | `src/source/effects.rs:47–105,111–135,151–154,198–205` models ordinary reads and writes. The wildcard drops unrecognized operators. Only GC currently has a proposal guard. On enabling Threads, fail closed for declared bounds until synchronization is modeled, including a linked callee. Load reads, store writes and RMW does both. Wait, notify and fence cannot silently become pure. Guest stack typing in `bootstrap/compiler.watt:4073–4165` is a different check. Preserve assertion side effects. |
| Source tools | `src/source/tools.rs:656–664,768–800,884–890,1039–1052,1066–1118` separates checked lint/doc, source-only views, format preview, write and JSON query. Inspect compile_error and spans as well as status. Mirror the distinction at `bootstrap/shell.watt:1202–1204,1336–1395`. Shared input can be valid while SIMD advice is inapplicable (`bootstrap/source.watt:1441–1479`). Review old negative oracles in `tests/source_tools.rs:3805,4954–4959` and `tests/guest_coverage.rs:2739`. |
| Suite generation | `src/suite/command.rs:105–127,301–319` inspects exports with a default validator on external emission. Exercise memory64 and EH there separately. Test production artifact, emitted suite, binding and actual execution as four results. Preserve runtime and cache acceptance checks in `src/host.rs:430–449` and `src/suite/artifact.rs:49–50`. No test code or runner bindings in production. |
| Measurement and coverage | `bootstrap/measure.watt:425–444,454–459,467–523,1014–1028` assumes a validated closed module. The width mask excludes shared flags, the operand walker lacks FE and FB, excludes relaxed FD subcodes and lacks full EH immediates. Trace tag sections and imports separately. Review 814–825 before admitting recursive groups, since a type entry can introduce multiple members. `src/compiler.rs:453–478,488–531`, `src/measure/profile.rs:67,434,517–518` guard executable paths. Require safe decoding or an explicit unsupported-analysis error before rewriting. Preserve fuel, sampling, count and execution gates. |
| Flags and proof | `Cargo.toml:10–38,50–64` selects companions and pinned frontends. `src/main.rs:308–312,335–337,401–453,539–548` distinguishes optimization, run profiles and proof. The earlier duplicate argument guard at `src/main.rs:282–287` rejects a repeated selector before assignment. Keep the CLI regression. No runtime flag should be needed to produce valid target bytes. Preserve existing certificate rules. |

## Delivery order

Estimates are engineering days of effort, excluding resource queues, release
gates and unrelated proposal work. These are independently reviewable parts
of [the compiler work](../PLAN.md#acceptance-queue). The design targets the standard spelling and
existing permissions. Resolve any new grammar, ABI or capability decision
before implementation.

| Order | Work and exit condition | Effort |
| --- | --- | --- |
| A · WATT-157 | Pin the reference assembler, independent validator, feature set, opcode list and fixture hashes. Reproduce old denials at the real CLI and guest boundaries. Separate validation failure from unavailable execution. | 0.5–1 |
| B · WATT-157 after A | Native build validation, all source edges, typed and cached products, effect guard and diagnostics. Pass the binary and linking cases below with runtime features disabled and enabled separately. | 1–2 |
| C · WATT-158 after A, parallel with B | Guest shared descriptors, operand and control stack checks, folded and flat emission, explicit address widths and index resolution. Run through C1, C2 and C3. | 2–4 |
| D · WATT-159 after A, parallel with B/C | Decode shared descriptors and FE immediates in the measurement walker. Prove instruction boundaries and unchanged input. Check lint, doc, formatter, query and suite emission on the same fixtures. | 1–2 |
| E · WATT-160 after B/C | WATTLE, Studio, local MCP, Studio MCP and build service product checks. Prove routing, preserved outputs and denied execution. No new grants. | 1–2 |
| F · WATT-160 after B–E | Independent validation, compatibility guide, seed and thread docs, scalar regression, self-hosting and review of changed branches on one candidate. Only then schedule the applicable full gates. | 1–2 |

### Parallel implementation checkpoint

The six initial work areas share one corpus. Their effort estimates above
are not elapsed time. The native validator and effects checks feed typed,
cache and link checks. Guest descriptors feed the encoder and stack checker.
The measurement decoder and source and suite adapters can proceed alongside
both. Use one matching native build for the CLI and bootstrap chain. Rebuild
C1, then C2 and C3, compare bytes and check the independent WASI rebuild.
Confirm runtime denials separately on each host. Keep each evidence set
bound to its own sources, binary, entry point and inputs.

The local WABT-assembled guest passed both spellings of all 67 instructions
and preserved the previous output on ten malformed modules. This is early
compiler evidence only. Two memory64 page-limit artifacts accepted by
WABT failed V8 validation. Record engine limits separately. The C0 and
bootstrap matrix, mixed-width raw binaries, effects, denial and hosted
integration still need checks against matching builds.

### Separate findings and dependencies

**Decision update, 30 December 2026.** WATT-161, WATT-162 and WATT-163 are approved compilation targets. The estimates and exclusions below describe the audit baseline. See the [acceptance queue](../PLAN.md#acceptance-queue) for implementation status. Execution grants remain unchanged.

- **WATT-161–163.** Ordinary GC, relaxed SIMD and table64 are standard
  target questions beyond the approved Threads change. Keep scope decisions
  separate from execution grants. Budget an initial 4–8 hours for GC and
  2–4 hours each for SIMD and table width after the target policy is agreed.
  Also check the narrow spelling independently. WABT 1.0.41 accepted
  `(module (table i32 1 funcref))` while the draft guest rejected it at
  byte 15. Explicit i32 memory succeeded. Correcting a narrow spelling
  does not require table64 execution.
- **WATT-164.** Use the same build validator for typed EH and memory64.
  Check cold and warm cache results and the link boundary after WATT-157.
  Allow 1–2 hours for focused verification.
- **WATT-165.** Both earlier C1 and C3 images emitted invalid modules for
  six reference cases each. Pass the enclosing control token as the
  producer of block parameters to `$scope` at all four callers. The first
  body instruction must not refine a parameter after a dropped `ref.func`.
  Preserve the folded, nop, tail and valid narrowing controls.
- **WATT-166.** Both images refused two valid widening catches each.
  After exact arity checks, use elementwise `$value-matches` with the
  destination as expected type and the tag payload as actual type.
  Check the exception reference suffix independently. Preserve exact
  prefix comparisons elsewhere. Six independent binary controls include
  invalid reverse conversions.

Allow 1–2 hours per guest fix before review. Their design and fixtures
can proceed independently of WATT-157. Sequence edits to the same guest
source and run `scripts/check-guest-reference-boundaries.mjs` with
matching C0, C1 and C3. The earlier guest reproductions establish defects,
not completion of these tasks.

### Required corpus

- **Descriptors.** Defined, standalone imported and inline imported memories, named and numeric exports, explicit and implicit i32, i64, zero minimum and equal limits. Preserve a required maximum on every shared declaration. Use flags 3 and 7 for standard pages. Check minimum ≤ maximum, 65,536 and 2^48 page bounds respectively and the existing 100-memory limit. Reject missing maximum, reversed or oversized limits, illegal flags and out-of-range indices and duplicate identifiers. Keep the borrow minimum and the wide sentinel independent from sharing (`bootstrap/compiler.watt:4631–4635,4913–4940,4960–4990`). Document slot ownership and bounds before adding state.
- **Instructions.** Independently enumerate the [Threads binary table](https://github.com/WebAssembly/threads/blob/main/proposals/threads/Overview.md) against `wast 217.0.1 src/core/expr.rs:785–859` and `wasmparser 0.217.1 src/lib.rs:428–494`. Require exactly 67 distinct instructions in both syntaxes. FE 00–03 cover notify, wait32, wait64 and fence. FE 10–4e cover seven width variants each of load, store, add, sub, and, or, xor, exchange and compare-exchange. Use the guest dispatcher at `bootstrap/compiler.watt:1735–1755,4705–4739` and memory typing at 4149–4172. Use one reviewed descriptor per opcode for stack operands, result, accessed bytes and immediate. Reject holes, malformed LEBs, invalid narrow forms, wrong order/arity and wrong stack results. Fence is FE 03 00 with no memory required. Check timeout i64, notify count i32, wait expected value i32/i64 and return i32. Test compare-exchange with distinct expected and replacement values.
- **Addressing.** Follow [memory64](https://github.com/WebAssembly/memory64/blob/main/proposals/memory64/Overview.md) and [multiple memories](https://github.com/WebAssembly/multi-memory/blob/main/proposals/multi-memory/Overview.md). Cover index zero and nonzero, both declaration orders, import before definition, named and numeric references, and a wide memory alongside a narrow one. Check bit 6 and the index before the unsigned offset. Address operands follow the selected memory. WAT alignment in bytes must equal the natural **access** width, encoded as its log2. Reject smaller, larger and non-power-of-two values. For example i64.atomic.load8_u requires alignment 1. Do not statically reject an otherwise valid operation for a dynamic trap. Atomics on unshared memory are valid module input. Unshared wait, misaligned effective addresses and out-of-bounds accesses have runtime semantics.
- **Pinned validator boundary.** In wasmparser 0.217.1, `src/binary_reader.rs:325–348` switches offset decoding globally. Compare `src/validator/operators.rs:878–890,899–906`. The shared helper checks alignment and memory index without the ordinary helper's memory32 offset guard. Explicitly enforce selected-memory width on source **and** supplied binary paths, including cache and linked output. Require 2^32−1 accepted and 2^32 rejected on memory32, 2^32 and 2^64−1 valid on memory64 and overflow rejected. Test both index orders. This is a static risk before enabling the proposal.
- **Composition.** Compare a plain entry, a typed alias in the entry, a typed dependency, an ordinary imported memory and an import-source function edge. Preserve path-like ordinary imports, address types, ABI, export identity and original UTF-8 positions. Include shared declarations without atomics, atomic operations without shared declarations, comments, strings and identifiers containing the same words. Use valid scalar controls and a following sentinel instruction when decoding each immediate. Check trap and synchronization barriers under opt-in interleaving. Reject unsupported contracts without silently dropping operations.
- **No execution.** Compile a valid module with a trapping start and one with unresolved host imports. Validate the bytes without creating an instance. Confirm zero target callbacks, host bindings or worker launches. The selected compiler can run under its existing limits. Attempt run, test, profile and benchmark separately only on bounded denial fixtures. Keep saved-pair, quota, cancellation, private-disk, output and capability controls. No implicit selection of the Linux pair.

### First entry-point checks after the resource reservation ends

In a fresh private workspace, copy the existing pair source to `pair.wat`
and use an absolute path to the matching CLI. The following is a planned
check, not a result.

```sh
"$WATT" check pair.wat
"$WATT" build --no-cache pair.wat -o pair.wasm
"$WATT" check pair.wasm
```

Independently decode and validate the resulting bytes before any execution
probe. Require the ordinary `run pair.wasm --invoke send` to refuse the
feature before resolving the import. Repeat build over a previous output
with malformed alignment and verify its original digest. Include a closed
module so missing imports cannot explain a denial. Use the same input via
the guest build vector in `scripts/bootstrap.sh:23–42`, the shared shell,
Studio's actual editor/terminal and both MCP build operations. Where an
adapter accepts only source, verify the artifact through its returned bytes.
Record unsupported routes and do not simulate a UI pass with an adapter test.

## Independent review and separate follow-ups

Development and independent QA agreed on the ordinary mask, missing guest
encodings, typed/cache routing, effect guard and FE decoder. The development
review also located the old build-denial oracle and the separate suite and
shell checks. QA traced the mixed-offset check, candidate validation and
saved-pair admission. A second source comparison confirmed those call sites. The independent review rated the possible block-parameter error P1. We prioritize its small denial control as P0 because a false acceptance could produce an invalid module.
The two draft WAT corpora contain the same 67 names as the pinned parser,
with matching subopcode and width entries in the review list. That check
establishes inventory only. Execution of these fixtures is pending.

Keep the following investigations separate from the approved Threads work.
These estimates cover **first reproduction and scoping** only. Make a
separate decision for each profile expansion.

| Priority | Investigation and proposed exit test | Effort |
| --- | --- | --- |
| P0 | **Typed references.** `bootstrap/compiler.watt:3806–3813,4210–4215` associates block parameters with a token used for producer inference. Pass a nullable funcref parameter into a block, then ref.func, drop and call_ref of a concrete type. Require rejection with and without a leading nop. Include a truly concrete positive. Possible false acceptance, unconfirmed. | 0.5 day |
| P1 | **EH.** Compare guest exact prefix matching at `bootstrap/compiler.watt:4308–4316` with wasmparser's operand checks at `src/validator/operators.rs:1645–1647,1662–1666`. Probe a non-null function reference tag parameter caught at a nullable label, then reverse the types. Compare catch and catch_ref. Possible false rejection. | 0.5 day |
| P1 | **Widths and declarations.** Compare explicit i32 memory and table with implicit width (`wast src/core/types.rs:562–566`, `bootstrap/compiler.watt:4960–4970,5032–5048`). Compare defined/imported table64 with the Studio raw controls. Keep the table64 denial pending its own decision. | 0.5–1 day |
| P1 | **Relaxed SIMD.** Enumerate the standardized family against the pinned decoder. Compare ordinary compilation, independent bytes and private execution separately. Use the existing disabled controls and `tests/unit/relaxed_simd.rs:43,70,101`. Keep execution nondeterminism outside ordinary builds. | 0.5–1 day |
| P1 | **GC.** Compare ordinary and experimental paths on `tests/gc/shared` cells, immutable, nullable, null-trap and i31-cast. Check recursive-group identity, variance, changed field mutability, source imports and type-only imports. Record private native source support alongside the historical summary at `docs/wat-conformance.md:96`. | 1–2 days |
| P2 | **Limits and tools.** Differential fixtures for exact float bits, NaNs, signed saturation, 126/127 signature slots, nesting limits, global constants, table indices, folded/flat forms, annotation offsets, duplicate options and tool diagnostics. Compare a multivalue target with a scalar wrapper to isolate test ABI restrictions. | 1–2 days |

## Completion record

For each feature keep a row per fixture, compiler generation and entry point.
Record the source revision, frontend and dependency versions, feature mask,
host grant, exact command, input and output hashes and validator result.
Distinguish source parsing, type checking, encoding, graph linking, binary
validation, tool decoding, suite generation and execution. Mark each as
accepted, rejected with reason and original location, out of scope with a
documented decision, or unverified. Record whether the target was instantiated.
For failures verify prior bytes and workspace revision where applicable.

Require a positive and a malformed neighbor for each supported form, plus
a valid target denied by a restricted execution host. Compare typed and
untyped routes and cached and uncached results. Use an independent decoder
and validator with the exact proposal set. Check custom sections, indices
and bodies even when whole-file identity is not a cross-compiler guarantee.
Preserve existing scalar goldens. Link the original receipts and independent
review to the matching PLAN item before closing it. An unknown cell on a
claimed route keeps the item open. Coverage counts and prebuilt probes remain
separate evidence.

### Upstream pairs

For each changed capability row, select a valid module and a negative
case from [Core](https://github.com/WebAssembly/spec/tree/7296ef2a49f97948933a429d754ef3beb4a132ac/test/core)
or [Threads](https://github.com/WebAssembly/threads/tree/cc535ada1aa21cfaa3cabf3ac73b89acef78a0a0/test/core).
Pin the revision, path, source span and any extraction or wrapper. Verify
the output independently and test the failing input at its expected stage.
Keep the [WAST distinctions](https://github.com/WebAssembly/wabt/blob/main/docs/wast2json.md)
between malformed syntax or bytes, invalid modules, unlinkable imports
and traps. A module that traps when invoked can be a valid compilation.
Do not instantiate a target to check its compilation. Record engine limits
separately. Two tools using the same validator library count as one check.

The following paths are relative to the pinned test/core directories.
Extract the inner module from each assert_invalid and preserve its body.
Wrap the isolated block function in a module. No invoke directives run.

| Feature | Suite and file | Valid lines | Invalid lines and reason |
| --- | --- | --- | --- |
| Shared limits | Threads memory.wast | 10 | 12 missing maximum |
| Atomic instructions | Threads threads/atomic.wast | 3–80 | 443–447 non-natural alignment |
| Wide memory | Core memory64/memory64.wast | 9 | 49 minimum exceeds maximum |
| Block input | Core block.wast | 275–281 | 497–500 unexpected result |
| Typed call | Core call_ref.wast | 129–135 | 211–216 insufficiently refined reference |
| Exception tags | Core exceptions/tag.wast | 3–9 | 19 nonempty result |
| Exception result | Core exceptions/try_table.wast | 467–475 | 478 missing result |
| Catch payload | Core exceptions/try_table.wast | 511–553 | 562–571 and 575–584 narrowing |

Run raw WAT through C0 and the C1 and C3 guest compilers. Use build with
no execution grant. Record typed WATT variants and dependency graphs
separately. An upstream raw case alone cannot prove typed lowering.
Keep the focused block provenance and catch widening regressions alongside
these upstream controls. Threads covers the base atomic operations only.
Shared-Everything Threads and Acquire-Release Atomics require separate decisions.

For this selection use WABT 1.0.41 wasm-validate with
`--enable-threads --enable-exceptions --enable-memory64 --enable-function-references --enable-multi-memory`.
Use the upstream expectations and Node 24 WebAssembly.validate for typed
exception results beyond that validator's reference support. Use WABT for
the valid maximum memory64 declaration beyond V8's implementation limit.
Always record the tool version, flags, rejected phase and preserved output.

WABT 1.0.41 also accepts the invalid narrowing at line 562 when given
its unchecked encoding and cannot parse the explicit exception heap type
at line 575. The pinned negative assertions govern both. Node 24.24.0
rejects the first encoding at the branch type check. A parser refusal on
the second is insufficient evidence for the required type rejection.
