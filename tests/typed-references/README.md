# Typed call reference checks

Run the [reference check](../../scripts/check-typed-references.mjs) from the
repository root with Node.js 24 and WABT 1.0.41 on the search path.

```sh
node scripts/check-typed-references.mjs
```

[The module](calls.wat.txt) exports direct, indirect, typed and tail calls.
Each must return 42. A null reference must trap with either typed call.
The validator must reject the module when typed calls are disabled.
[Four invalid modules](invalid.txt) must fail validation with the feature
enabled, both in WABT and in V8.

This is an external reference for WATT-061 and WATT-058. The text fixture
uses the same suffix as other inputs outside the current WATT execution
profile. The script always assembles and checks the original input. Running
it does not enable these instructions in WATT or WATT Studio.

## Native experiment

The isolated C0 candidate `9b80caa` checked and built the reference fixture.
Its debug CLI failed five of seven native tests. In the directory containing
the fixture as `calls.wat`, even `watt run calls.wat --invoke direct` failed
while compiling the module. The same failure occurred in
`watt profile calls.wat --invoke tail --no-sampling --json`.
Wasmtime 25.0.3 stopped at the
[Cranelift fuel assertion](https://github.com/bytecodealliance/wasmtime/blob/v25.0.3/crates/cranelift/src/func_environ.rs#L289-L399)
and the process returned 101. The engine compiles functions outside the
selected export too. Keep fuel enabled and do not enable typed calls on
that engine.

The [upstream fix](https://github.com/bytecodealliance/wasmtime/pull/14407)
and [advisory](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-m63x-6p34-q65x)
describe the accounting problem. The observation on the opt-in v25 candidate
comes from its source and test results. The advisory lists later releases.
[WATT-142](../../CHANGELOG.md) pins the [native engine](../../Cargo.toml) to Wasmtime
48.0.12 LTS. The [WATT-061 acceptance gates](../../PLAN.md) remain open.

The shipping profile still disables typed function references in the
[validator](../../src/compiler.rs), [execution engines](../../src/host/cache.rs)
and [profiler](../../src/measure/profile.rs), including for binary input.
The Studio interpreter Wasmi 0.46.0 also lacks this feature. The Studio
tests on the experimental tree checked explicit rejection and existing
operations. No deployed service was tested or changed.

## Wasmtime 48 candidates

The isolated raw engine probe at `a5c0fcd` passed 28 checks on Wasmtime
48.0.12 across both Cranelift optimization modes. It measured total fuel
separately from the minimum successful grant and checked the trap one
unit below that minimum. Cases include 20,000 typed tail calls, both
nullable branches and the unchanged ordinary feature gates. The receipt
manifest SHA-256 is
`2e9a763005d1531387792cd135e1e447c495dbb6ced46e5ead52498a6477cc2c`.

At `7ced44e` the separate native candidate exercises canonical C0 linking,
typed calls and their tail form, effects, source diagnostics and profile
rewriting. Its seven integration tests live in `tests/typed_references.rs`
at that revision. Keep fuel enabled. The raw engine result above covers
only that engine probe.

The guest compiler at that revision still rejected the three typed forms.
The separately scoped C1/C3 candidate at `26addb8` now accepts those
exact fixtures, concrete calls, globals, tables, non-defaultable locals,
nullable branches, tail-result covariance and abstract non-null function,
extern and exception references. Its focused abstract test passed the
full 65536-word stack layout and prior ordinary byte parity (receipt
manifest SHA-256 `796aaccf10a823b7546c72f2545789c7cac5a2cf98226e7518ba0ee4530b6fc4`).
Typed raw branch hints are verified in native-before-source import order;
interleaved typed raw imports remain explicitly rejected.
The source-only merge candidate preserves the existing C0 disabled fixture
list until the native owner accepts the corresponding profile. Guest
validation uses an explicit typed-reference target profile, not a shipping
runtime change. Shared compatibility, affected coverage, Studio Wasmi
explicit rejection and independent review remain prerequisites.

The stage-specific layout and bootstrap scripts retain the exact historical
inputs used at their respective candidate commits; they are not a second
ordinary acceptance gate. The final focused typed profile script tests the
current guest compiler and measurement driver without a fresh Rust build.
