# WATT-063 and WATT-070 memory accounting checks

The operator policy calls for one aggregate grant over distinct program
memories, including their initial allocations and successful growth. Two
imports of the same memory count once. Trusted test drivers have separate
host-controlled budgets. An additional per-memory ceiling requires a measured
operator need. A general-purpose local run should have no optional ceiling or
use the genuine supported maximum. The reference checks do not grant
programs new imports or change deployed settings.

## Isolated checks

Use Node 24.24.0, WABT 1.0.41 and a trusted, already assembled
[measurement driver](../../../bootstrap/measure.watt). Run from the repository
root. The [runner](../../../scripts/check-memory-accounting.mjs) uses WABT on
these three text fixtures only. It feeds the private binary copies directly
to V8. The two compiler modes of the [broader suite](../README.md) remain
separate.

```sh
node scripts/check-memory-accounting.mjs --reference
node scripts/check-memory-accounting.mjs --baseline "$OLD_MEASURE_WASM"
```

[The alias fixture](aliases.wat.txt) binds two memory imports to either one
object or two equally sized objects. It also re-exports the second object
twice. With the same allocation a write through the second name changes the
first read from 17 to 42. A two-page aggregate has room for one additional
page only in that case. The runner computes this expectation with exact
integer arithmetic and unique memory handles. V8 has no such operator grant
in this test, so both calls actually grow. The negative control uses the
module's declared maximum. It checks status `-1`, byte length and the full
contents of each allocation before and after denial, then exercises the other
binding. Zero growth leaves the bytes unchanged too.

## Explicit aggregate grant in Wasmtime

Run `cargo test --locked --test memory_accounting` for the
[isolated Rust cases](../../memory_accounting.rs). Use
`cargo test --locked --bin watt host::aggregate_tests` for the
[callback and driver checks](../../unit/aggregate.rs) and
`cargo test --locked --test multi_memory` for [CLI checks](../../multi_memory.rs).
The [native limiter](../../../src/host/aggregate.rs) wraps Wasmtime limits. Install it
before allocating any unshared memory in a fresh store. Each allocation and
grow is charged in bytes. Binding another import or export to a memory
already in that store costs nothing. Drop the entire store on setup failure.

The tests give the same module different budgets in separate program and
driver stores. They check a one-byte shortfall at setup and growth, an exact
fit, alias identity, unchanged declared and host limits, and recovery after
denial. The rollback and integer-boundary tests call the limiter directly
to avoid inducing real allocation failures. The CLI tests check the
combined program and submitted suite grant, failure recovery and profiling
of selected memories. Shared memory remains outside this profile.

## Counter and trace evidence

The existing staged driver had SHA-256
`1f82d809b5bb91250a9f5249fd49b6e3b88e5c7ca955ae3a48f21c8f642bc9c3`.
The source at `175009e` had SHA-256
`2ba6afedaeb712c299b5b6dc2d5b0550e9a6b747944a255d1dfc30c2d47eea3b`.
The runner prints the input and output digests and absolute instruction
offsets. Reference stdout hashed to
`2301451fe01f38e8ffdc54d639043846f82d961e9a2695182c2dec6f1eecad82`.
Baseline stdout hashed to
`80f8f2078614270c2efc16bb01f8032a8c1adfbe9812ec2b8c850ba3f7cf8bae`.

| Fixture | Memory zero control | Memory one on the pinned driver |
| --- | --- | --- |
| [Scalar, vector and lane loads](profile-access.wat.txt) | Three results of 17 and ten sites in both copies | Original returns 42 three times. Both copies fail V8 validation. Six extra sites appear at bytes 68, 69, 79, 80, 98 and 99. |
| [Two calls at byte 60](profile-grow.wat.txt) | Returns 1 then −1. Cumulative growth reads 1 then 1 page. | Same results and actual growth. Counter reads 0 then 0 pages. |

`wasm-objdump -d` supplies the independent instruction boundaries. For example,
`28 40 01 83 01` encodes `i32.load 1 offset=131 align=1`. The flag in
`40` adds the index `01` before the two-byte offset. The lane operation has
one further byte. The pinned driver's `$operands` skipped only two LEBs per
memory argument and `$update` sampled memory zero. The corrected driver
consumes the optional index and samples the selected memory on both sides
of each grow. The [native source instrumenter](../../../src/measure/probes.rs)
uses the corresponding index from the decoded instruction.

Run both direct rewriter checks with a corrected driver. They use WABT and
V8 independently of the CLI and Studio hosts. The CLI checks above
cover both the native source path and precompiled binaries.

```sh
node scripts/check-memory-accounting.mjs --candidate "$NEW_MEASURE_WASM"
node scripts/check-multi-memory.mjs --meter "$OLD_MEASURE_WASM" "$NEW_MEASURE_WASM"
```

The first requires matching original sites, valid counted and trace copies,
the same values and tick sequences, and exact hit and growth counts on both
memories. It fails on the pinned driver at the first access-site comparison.
The second requires byte-identical single-memory copies across drivers. It
replays the scalar, vector, lane and bulk operations on both rewritten copies,
including bounds traps, denied growth and full memory image checks. All
eight invalid modules must still fail reference validation before rewriting.

## Limiter feasibility at the pinned versions

The following paths are relative to each crate's source root. The original
review checked crate file checksums and package pins against the native and
Studio lockfiles. The versions below are available at `9a0afd4`. Check the
[native limiter](../../../src/host/aggregate.rs) again with the
[48.0.12 candidate](../../../Cargo.toml#L53).

- **Wasmtime 25.0.3.** `src/runtime/limits.rs:32–91,227–237` defines a
  per-memory builder and byte-valued callbacks. `src/runtime/store.rs:1261–1288`
  and `src/runtime/vm/instance/allocator.rs:436–459` exclude imports from the
  count and allocation loop. `src/runtime/vm/memory.rs:82–145,541–550,642–671`
  requests the minimum before allocation. Nonzero growth asks the limiter
  before checking the maximum. A permitted grow that fails at the maximum
  or allocator calls `memory_grow_failed`. Initial allocation can fail after
  permission without a matching callback. Discard failed setup state.
- **wasmi 0.46.0 and wasmi_core 0.46.0.** `wasmi/src/limits.rs:24–35,136–154`
  also limits each memory. `wasmi_core/src/limiter.rs:72–138` and
  `wasmi_core/src/memory/mod.rs:70–114,181–256` show that the engine checks
  the declared maximum and representability before the growth callback.
  A subsequent fuel or allocation failure notifies the limiter. Both engines
  skip the growth callback for zero pages.
- **Memory count is separate.** In wasmi, `src/module/builder.rs:202–205,293–306`
  appends both imported and defined types. `src/module/mod.rs:356–357,405–413`
  returns the entire vector length for the count check but skips imports for
  allocation. `src/module/instantiate/mod.rs:133–141,228–239` and
  `src/store/mod.rs:129–136` show that an existing allocation plus two import
  slots would exceed a count of two even with one underlying allocation.
  This is a source-level prediction. Current WATT suite bindings are
  [function-only](../../../src/host.rs) in both the CLI and
  [Studio](../../../studio/runtime/src/lib.rs).

Both engines pass current, desired and maximum bytes without an allocation
identity, role or success callback. A fresh store with one budget can count
new allocations once and reserve checked `desired - current` deltas against
remaining bytes. Denial must leave the total unchanged. Roll back only the
current reservation on an engine failure. Account for any pre-existing
imported memory exactly once at the trusted binding boundary. Test failed
setup and reuse separately before enabling a public policy.

The [native guest benchmark](../../../src/measure/bench.rs) creates the
trusted driver, target and harness in one store. A callback cannot infer
ownership from equal byte counts or from the caller of a nested function.
[Profile setup](../../../src/measure/profile.rs) uses separate stores for
the driver and the program. The [native host](../../../src/host.rs)
constructs the trusted driver only from its embedded source. The driver
has no imports, a single 62-page allocation and no grow instruction.
Only its instantiation uses the scratch grant. The program limiter is
restored before the driver can call a workload. A user-supplied test suite
gets no such exception. No Studio or deployment settings change here.
