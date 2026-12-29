# WATT-065 memory64 reference cases

These are standalone standard WAT inputs for [WATT-065](../../PLAN.md)
at `21d25f7`. They exercise WABT and V8 independently of the WATT profile.
Run from the repository root with Node 24 and WABT 1.0.41 on `PATH`.

```sh
node tests/memory64/check.mjs
```

The [runner](check.mjs) uses stdin and stdout. It enables memory64 and
multiple memories explicitly in WABT. It checks each valid binary with
`wasm-validate` and V8 before execution. For each module in [invalid.txt](invalid.txt)
it requires text rejection, then uses `--no-check` only to produce a binary
for independent rejection. A missing tool, a different verdict on an
executable case or an unexplained rejection fails the run. The separate
validation-only probe below distinguishes an engine limit from a core
validation error. No host configuration or WATT grant changes.

## What to check

- [access](access.wat.txt) returns 42 and matches the entire first page of
  the [memory32 control](../multi-memory/scalar.wat.txt). The address is
  i64 even when the value is i32. A static offset of 2³², a dynamic address
  of 2³² and the sum of unsigned −1 and 1 must trap without changing bytes.
  A two-byte store at 65,535 succeeds only after growth. The next grow
  returns −1 as a BigInt and preserves both pages.
- [mixed](mixed.wat.txt) gives memory32 and memory64 identical one-page
  minima and two-page maxima. Both copy directions use i32 counts. A copy
  within memory64 takes an i64 count. The passive segment still uses i32
  source and length. Size and growth return a Number and a BigInt in that
  order. The largest instance uses four 64 KiB pages after both grows.
- An additional zero-minimum module declares the inclusive maximum of
  2⁴⁸ standard pages. WABT must accept it. Node 24.24.0 with V8
  13.6.233.17-node.66 reports a smaller implementation limit of 262,144
  pages. When V8 reports such a limit, the probe checks its exact diagnostic,
  acceptance at that boundary and rejection one page above. It never
  instantiates a module used to probe the maximum. The invalid set includes
  a minimum and a maximum one page beyond that bound. None of these three
  modules is instantiated. The relevant core rules cover [limits](https://webassembly.github.io/spec/core/valid/types.html#memory-types),
  [operand widths and offsets](https://webassembly.github.io/spec/core/valid/instructions.html#memory-instructions)
  and [execution](https://webassembly.github.io/spec/core/exec/instructions.html#memory-instructions).

## Source inventory before activation

These observations refer to the native and Studio lockfiles at `9a0afd4`.
The [48.0.12 candidate](../../src/host.rs#L79) explicitly excludes memory64
from ordinary and profiling engines.

- Native `wat` 1.217.1 uses `wast` 217.0.1. Its `src/core/types.rs` limits
  parser recognizes i64, and `src/core/binary.rs` encodes wide limits and
  offsets. `wasmparser` 0.217.1 defaults `MEMORY64` off. Its
  `src/validator/core.rs` checks both memory64 and table64 with this flag.
  [C0](../../src/compiler.rs) selects an explicit profile without it.
  Keep the table profile separate when testing a memory-only change.
- Wasmtime 25.0.3 exposes `Config::wasm_memory64` in `src/config.rs`,
  disabled by default. Both the ordinary and profiling engines at that
  revision kept the default.
  The [guest compiler](../../bootstrap/compiler.watt) stores memory32
  page counts and offsets as i32. The [native probes](../../src/measure/probes.rs)
  and [guest driver](../../bootstrap/measure.watt) both insert
  `i64.extend_i32_u` after `memory.size`. A wide size already returns i64.
- Studio uses wasmi 0.46.0 and wasmparser 0.228.0. The wasmi default in
  `src/engine/config.rs` enables memory64 and multiple memories.
  [Studio's interpreter](../../studio/runtime/src/lib.rs) retains those
  defaults. Its wasm32 build still needs byte sizes representable on that
  host. In `wasmi_core` 0.46.0, `src/memory/mod.rs` checks conversion to
  `usize` at allocation and growth. A feature flag alone cannot establish
  compiler, execution or profiling parity.

Before enabling the profile, repeat the controls with C0, the guest
compilers and both hosts under the same byte grants. Check exact fit,
denial without mutation and measured growth per selected memory. The
[existing invalid list](../compat-invalid.txt) still treats a valid i64
declaration as unsupported. Replace that expectation only when the shared
profile changes.

## Staged C0 build implementation (not yet a shared profile change)

This isolated candidate adds memory64 to C0 build validation only, with
explicit rejection of imported and defined table64 despite the pinned
validator's coupled feature flag. Ordinary valid modules keep their
original validation path; only failed build validation with a memory64
declaration retries with the wide proposal. Runtime `validate` and the
Wasmtime engine configuration still deny memory64 execution, and valid
build-only output is not an execution receipt. Keep the shared C1/C3
negative corpus and its current rejection case until the guest compiler
is updated. The native CLI controls replace only the previous C0 denial
of the valid declaration with C0 build acceptance and explicit runtime
refusal; all other negative inputs and output-preservation checks remain.

The next compiler slice must retain per-memory width in the existing
100-slot index space, without overwriting adjacent compiler arenas. In
`bootstrap/compiler.watt`, `$memory` and `$limits` must parse unsigned
64-bit pages for i64 declarations and encode the memory64 flag and ULEB64
limits, up to 2^48 pages without allocating them. Keep `$state-number`
index resolution identical; add width lookup for `$memarg` (64-bit
unsigned offsets for wide memory, 32-bit bound for narrow memory),
`memory.size`/`memory.grow` stack and result typing, scalar/SIMD load/store,
data initializers, and `memory.copy`, `memory.fill`, `memory.init` with
the correct selected-memory width and mixed-width length rule. Preserve
inline-data sizing and existing WATT field/layout rules; test imported,
defined and mixed memory indices. Table64 must remain rejected.

Before runtime enablement, update native `src/measure/probes.rs` and
portable `bootstrap/measure.watt` to read the selected memory width and
extend `memory.size` only for memory32; add mixed-growth, failed-growth
and unchanged trap/report controls for both measurement routes. Keep
unsigned wide offset decoding in all binary walkers. Check the existing
aggregate limiter against real small memory64 allocations and preserve
memory32 under the same byte grants. Explicit grants above the memory32
address-space ceiling need host-representability and resource-policy
review, not a larger implicit cap or a large allocation test. Studio's
existing Wasmi server path requires its own compatible address-width,
validation, grant and measurement checks; no new browser execution path.

The C0 candidate has not been compiled or run. Do not merge it into the
shared profile or change the public feature status before C1/C3 and the
native/portable host checks satisfy their own acceptance gates.

## Staged guest compiler candidate

The next source candidate uses the memory slot's impossible memory32
minimum (-1) as the wide marker, with no expanded arena and no loss of
memory32 borrow bounds. Declarations encode unsigned 64-bit limits, and
scalar, fixed SIMD, size/grow, bulk memory and active segment widths are
selected by the actual memory index. Wide offsets use unsigned LEB64;
narrow offsets retain the existing u32 parser bound. Memory64 lexical
borrows and inline `(memory i64 (data ...))` abbreviation are not enabled
by this slice. Table64 remains rejected, and no engine feature gate is
changed. The formerly unsupported valid declaration moves from the shared
negative corpus to explicit positive compile-only cases; it is replaced
with an actual result-width mismatch, keeping the negative row count.

The new C1 controls validate emitted binaries independently, inspect wide
scalar/SIMD offsets, preserve output on invalid input, and verify ordinary
runtime refusal. The existing guest coverage runner exercises the new
branches using the compiler only. The new source is uncompiled and must
pass those focused checks and C2=C3, followed by the independent C3 build
and portable/native measurement and host acceptance described above.
No claim is made about shared execution or the WATTLE/Studio profiles.

## Explicit native operator execution

The optional shared `watt-native-profile` companion is the only selected
native execution route in this candidate. `run FILE.wasm --wasm-profile
memory64` takes exact saved bytes, requires an actual memory64 declaration,
validates the memory64-only profile without exceptions or relaxed SIMD and
rejects imported or defined table64 before creating a fresh native engine.
Only pure closed modules are admitted: no WASI, disk, host imports, source
execution, or ordinary CLI/MCP request grants. The explicit `WATT_MEMORY_BYTES`
allowance is one aggregate byte grant checked against the host `usize`; the
ordinary CLI retains its 2^32 bound. No large allocation or wider default
allocation is required. Native and portable compiler and counted-copy
proofs do not imply Studio support. The selected companion does not yet
expose benchmark/profile commands; those need their own operation grant.
