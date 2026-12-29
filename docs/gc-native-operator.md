# WATT-067 native GC tests

The GC-specific host module is compiled only in tests. It adds no executable, public profile request, production feature
flag, capability or implicit resource allowance. The ordinary deterministic
engine still rejects GC. It uses the previously verified raw Wasmtime 48
reference and the same dependency/collector: deferred reference counting.

## Selected raw execution boundary

After WATT-061's shared type mapping and independent acceptance, add the GC
variant to the existing dedicated `watt-native-profile` closed request and
operator grant, never to an ambient option accepted by ordinary WATT,
WATTLE, Studio, AI/MCP or child commands. Reuse the existing binary, not a
new transport. Initial operator GC scope is an explicitly selected `.wasm`
file, import-free pure `() -> i32` entry, no source compilation, WASI, disk,
root, Git, AI, benchmark, proof, test or profile transport. Validate the
complete operation before reading bytes, then pass the exact opaque grant
once to the fresh GC engine/store. Preserve normal conflict and unsupported
profile rejection. No GC references cross the scalar host boundary.

The GC-specific test module adds only GC and typed function references to
the stock parser/engine profile. Relaxed SIMD, exceptions, threads and
Memory64 remain disabled. The future shared compiler `ExecutionProfile::Gc`
validation branch must retain these same exact feature masks, with source
compilation/type/linking still separately gated until WATT-061 and the GC
recursive type mapping are implemented and independently reviewed. Do not
infer that raw engine execution implements WATT source, reports or Studio.
The selected engine remains fresh, outside ordinary code/JIT/result caches.

With `native-operator-profiles` enabled, unit tests can pass the raw bytes
and export name through the same single-use `OperatorRun` and pure dispatch.
The GC grant variant exists only under `cfg(test)`. Both executable parsers
still reject `--wasm-profile gc` before reading a file. The test grant checks
imports and the scalar entry before instantiation so a rejected entry cannot
run a module start function. Changing the typed reference baseline alone
does not enable the grant in either executable.

## Resources and lifecycle

Use the existing WATT `Aggregate` limiter and fuel grant, not a separate
GC-only implicit cap. In Wasmtime 48, the GC heap uses the ordinary memory
allocation and growth callbacks; therefore an explicit aggregate byte grant
must cover linear memory and GC heap capacity together. An unset grant makes
no additional aggregate reservation. The configured host/address-space limits
still apply. The test-local engine does not promise that fuel meters every
native GC operation; retain operator-enforced host memory/time/process
bounds for untrusted or long-running programs.

Deferred reference counting cannot reclaim cycles inside the same store.
Each operator run drops its store and all roots; the explicit byte grant,
when supplied, bounds combined capacity throughout its lifetime. Do not
claim unbounded cycle reclamation or that GC frees capacity back to the
aggregate grant after collection. A later collector change is a new profile
and requires its own reviewed resource/lifecycle proof.

## Required acceptance before public activation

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
  inventory. It is currently test-only and covered by the unit object; the
  shared native-operator/JIT coverage inventory must be reconciled, including
  the other operator-only files, before accepting a combined campaign. Never
  remove the path from the inventory just because it is not publicly active.

## Reproduce the private checks

Use a private working directory and the locked toolchain. Verify the four
resource tests, two internal grant tests and one rejection test by name.

```sh
cargo test --locked --bin watt -- host::gc_profile::tests::gc_operator_
cargo test --locked --features native-operator-profiles --bin watt -- native_operator::tests::gc_grant_
cargo test --locked --features native-operator-profiles --test native-operator-profile -- --exact gc_is_not_selectable_or_inherited_by_other_operator_profiles
```

The [raw engine reference](../tests/gc/README.md) is a separate pair of
tests. None of these commands grants public access to GC.
