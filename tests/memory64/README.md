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

## WATT compilation and execution

At `9a0afd4` the native host used Wasmtime 25.0.3. The
[current pins](../../Cargo.toml) use Wasmtime 48.0.12 and wasmparser
0.217.1. The parser's memory64 flag also admits table64, so WATT checks
table declarations separately.

The [C0 validator](../../src/compiler.rs) accepts memory64 for ordinary WAT
`build` and `check`. The [guest compiler](../../bootstrap/compiler.watt)
also encodes wide declarations. Both reject imported and defined table64.
The [CLI cases](../cli.rs) check C0 and C1 output, including mixed widths,
wide offsets, validation failures and preservation of the previous file.
The [shared negative case](../compat-invalid.txt) now expects rejection
when a function promises i32 but returns a wide memory's i64 size.

The guest records width in each of its 100 memory slots. It encodes
unsigned limits up to 2⁴⁸ pages and uses the selected memory's address
type for scalar and SIMD accesses, active segments, size and growth.
A wide offset can use all 64 bits. Memory32 offsets remain limited to
32 bits. Use explicit declarations and data segments for memory64.
The guest's inline data abbreviation and lexical borrows still require
memory32. See the [mixed example](mixed.wat.txt) for bulk operations.

Ordinary native execution rejects a wide module even after a successful
build. The separate [local operator executable](../../docs/relaxed-simd-profile.md#memory64-operator-profile)
accepts a saved, closed binary with at least one wide memory. Its
[tests](../native_operator_profile.rs) check a one-page program at 65,535
and 65,536 bytes, two memories at 131,071 and 131,072 bytes, competing
growth at three and four pages, an out-of-bounds offset and fuel exhaustion.
`WATT_MEMORY_BYTES` applies to all distinct program memories together.
An explicit allowance above 2³² bytes must fit the host's `usize` and is
available only on the memory64 route. The allowance reserves no memory. The
[reference tests](../unit/aggregate.rs) also compare memory32 and memory64
under the same byte grants.

## Studio raw execution

The [Studio service controls](../../studio/test-memory64.mjs) pin the
original source and C1 binary digests for access, mixed memories and the
memory32 control. The shell runs saved binaries. For the two wide modules,
the existing MCP compiler override returns those same bytes. The memory32
control uses the staged compiler. MCP still requires a source path.
Both routes check results, traps and byte grants without changing the disk.

The source controls use the bundled compiler in both the editor shell
and MCP. They compare the binary output of the access and mixed fixtures
with the same C1 bytes, run the saved module alongside the original
source, and check one through four pages of aggregate memory. A wrong
address width or a table64 declaration must preserve the previous output
and disk revision.

Wasmi couples table64 to its memory64 validation flag. The
[table64 fixture](table64.wat.txt) checks small raw tables, wide indices
and growth. WABT encodes the [overflow fixture](table64-overflow.wat.txt)
with `--no-check` for the expected rejection of its maximum by the wasm32
runtime. Its minimum is zero. C0, the guest compiler and the native
operator profile still reject table64.

## Remaining checks

The [native probes](../../src/measure/probes.rs) and [guest driver](../../bootstrap/measure.watt)
extend the size of a memory32 to i64 when counting growth. For a wide
memory the size is already i64. The [guest test](../guest_coverage.rs)
uses the [growth fixture](profile-grow.wat.txt) to check successful growth,
failed growth and a trap on a private copy. The companion exposes no profiling command.
Verify measurements, denied growth and unchanged trap reports on each
host before claiming profiling support.

The [recorded Studio probe](../../docs/wat-conformance.md#recorded-probes)
ran an independently assembled one-page binary. Wasmi 0.46.0 enables
memory64 by default and [Studio](../../studio/runtime/src/lib.rs) sets
that flag explicitly. The wasm32 interpreter still requires representable byte
sizes for allocation and growth. [Staging](../../studio/stage.mjs) builds
the compiler from this checkout. Repeat source compilation and execution
on a matching stage after integration, including grant boundaries and
failed growth. The earlier binary probe does not establish those results.
