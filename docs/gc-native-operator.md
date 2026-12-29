# WATT-067 local GC operator checks

Only an operator authorized to run the separate
[local companion](relaxed-simd-profile.md#separate-local-operator-entrypoint)
can request this experimental execution profile. Keep the executable
private. Anyone with access to it can select the profile.

```sh
watt-native-profile run FILE.wasm --wasm-profile gc --invoke main
```

The operation requires an import-free raw binary with a zero-argument
i32 export. The default name is `main`. The host checks the entry before
instantiation, so a rejected entry cannot run the module start function.
The explicit profile adds GC to the deterministic typed reference engine.
It accepts no reference arguments or results across the host boundary.
It cannot grant WASI, disk, host imports, Git, AI or shell access.
It has no compilation, test, profile, proof, replay or cache operation.

Ordinary WATT, WATTLE and Studio receive no GC authority. The other
operator profiles still exclude GC. The GC engine excludes memory64,
threads, standard exceptions and relaxed SIMD. Source support and
recursive group mapping have separate checks.

## Resources and lifecycle

Use the existing WATT `Aggregate` limiter and fuel grant, not a separate
GC-only implicit cap. In Wasmtime 48, the GC heap uses the ordinary memory
allocation and growth callbacks; therefore an explicit aggregate byte grant
must cover linear memory and GC heap capacity together. An unset grant makes
no additional aggregate reservation. The configured host/address-space limits
still apply. The operator engine does not promise that fuel meters every
native GC operation; retain operator-enforced host memory/time/process
bounds for untrusted or long-running programs.

Deferred reference counting cannot reclaim cycles inside the same store.
Each operator run drops its store and all roots; the explicit byte grant,
when supplied, bounds combined capacity throughout its lifetime. Do not
claim unbounded cycle reclamation or that GC frees capacity back to the
aggregate grant after collection. A later collector change is a new profile
and requires its own reviewed resource/lifecycle proof.

## Acceptance boundaries

- Exact current native profile validator, raw engine and opaque operator
  request; rejected ordinary/other optional profile and unauthorized
  capability combinations must fail before reading or executing inputs.
- Actual `Aggregate` mixed linear/GC capacity, no-grant behavior, bounded
  cyclic graph allocation, fresh-store reset, scalar boundary, trap identity
  and fuel exhaustion. Independently retain the existing raw engine and V8
  reference controls, including malformed GC modules.
- WATT-061 typed mapping and GC recursive source/linker index mapping before
  any WATT compiler build support. Deterministic stock scalar output remains
  unchanged. WATTLE/Studio must keep unsupported GC rejection until their
  explicit independent profiles are implemented and verified.
- The new source module must appear in the exact production/source coverage
  inventory. It is shared between unit and operator objects. The
  shared native-operator/JIT coverage inventory must be reconciled, including
  the other operator-only files, before accepting a combined campaign. Never
  remove the path from the inventory just because it is not publicly active.

## Reproduce the private checks

Use a private working directory and the locked toolchain. Verify the four
resource tests, four internal grant tests and two operator tests by name.

```sh
cargo test --locked --bin watt -- host::gc_profile::tests::gc_operator_
cargo test --locked --features native-operator-profiles --bin watt -- native_operator::tests::gc_grant_
cargo test --locked --features native-operator-profiles --test native-operator-profile -- --exact gc_requires_the_dedicated_pure_grant_and_is_never_inherited gc_operator_enforces_combined_heap_capacity_fuel_and_fresh_stores
```

The [raw engine reference](../tests/gc/README.md) is a separate pair of
tests. None of these commands grants public access to GC.
