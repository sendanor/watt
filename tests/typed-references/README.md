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
[WATT-142](../../CHANGELOG.md) pins the [native engine](../../Cargo.toml#L23) to Wasmtime
48.0.12 LTS. WATT-061 still requires its own [execution checks](../../PLAN.md)
on that engine, including fuel accounting.

The shipping profile still disables typed function references in the
[validator](../../src/compiler.rs), [execution engines](../../src/host/cache.rs)
and [profiler](../../src/measure/profile.rs), including for binary input.
The Studio interpreter Wasmi 0.46.0 also lacks this feature. The Studio
tests on the experimental tree checked explicit rejection and existing
operations. No deployed service was tested or changed.
