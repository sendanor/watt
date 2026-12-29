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

These observations refer to crate source paths at the versions in the
[native lockfile](../../Cargo.lock) and [Studio lockfile](../../studio/runtime/Cargo.lock).

- Native `wat` 1.217.1 uses `wast` 217.0.1. Its `src/core/types.rs` limits
  parser recognizes i64, and `src/core/binary.rs` encodes wide limits and
  offsets. `wasmparser` 0.217.1 defaults `MEMORY64` off. Its
  `src/validator/core.rs` checks both memory64 and table64 with this flag.
  [C0](../../src/compiler.rs) selects an explicit profile without it.
  Keep the table profile separate when testing a memory-only change.
- Wasmtime 25.0.3 exposes `Config::wasm_memory64` in `src/config.rs`,
  disabled by default. Both the [ordinary](../../src/host/cache.rs) and
  [profiling](../../src/measure/profile.rs) engines leave that default.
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
