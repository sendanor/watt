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

This external reference for WATT-061 and WATT-058 uses the original
text directly. WABT and V8 run independently of the WATT compilers
and the Studio interpreter.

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
48.0.12 LTS. See the [WATT-061 verification](../../CHANGELOG.md).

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

## Combined source checks

The [native tests](../typed_references.rs) compare source and saved
binaries, including null traps, 20,000 typed tail calls, a fuel refusal
and exact diagnostic positions. Removing a required effect must fail
even if the fixture never calls the imported function. The [guest call check](../../scripts/check-c1-typed-calls.mjs) exercises linked and
type-only imports with different local numbering. Both paths expect the
[three former denials](ordinary.txt) to produce 42, 42 and 1.

The [guest subset](../../bootstrap/compatibility.md#typed-function-references)
has focused checks for [nullable branches](../../scripts/check-c1-typed-branches.mjs),
[branch order and result types](../../scripts/check-c1-typed-covariance.mjs),
[abstract references](../../scripts/check-c1-typed-abstract.mjs) and
[nominal boundaries](../../scripts/check-c1-typed-boundary.mjs). Check
[local initialization](../../scripts/check-c1-typed-local-init.mjs),
[globals](../../scripts/check-c1-typed-globals.mjs),
[table operations](../../scripts/check-c1-typed-tables.mjs) and
[table initializers](../../scripts/check-c1-typed-table-init.mjs) separately.
The [raw hint comparison](../../scripts/check-c1-typed-raw-hints.mjs) covers
offset changes during linking and coverage, malformed offsets and the
unsupported import order.

For [profile.wat.txt](profile.wat.txt), the native tests compare source
and binary site counts with sampling off. The [guest rewriter check](../../scripts/check-c1-typed-profile.mjs)
checks exact offsets and trace events across the 127/128 index boundary.
The call through a reference suspends its caller. The typed tail transfer
adds no suspended frame. A trace sequence alone cannot establish sampled
stack attribution on a running host.

The deterministic native profile keeps fuel enabled and grants no GC,
exceptions, memory64, threads or relaxed SIMD at runtime. Separate native
operator grants stay independent. The [Studio interpreter](../../studio/runtime/src/lib.rs)
still uses Wasmi 0.46.0 and rejects valid typed calls explicitly without
running a fallback engine. Test malformed modules separately. The [combined regression and coverage gate](../../PLAN.md) also checks
these paths when the other features are integrated.

## Sample a typed tail transfer

Use a fresh directory, a matching native CLI and no cache variables.
Save the module below as `typed-tail.wasm` by decoding the hexadecimal
bytes. Keeping the original binary fixes the offsets in the report.

```text
00 61 73 6d 01 00 00 00
01 05 01 60 00 01 7f
03 04 03 00 00 00
07 08 01 04 6d 61 69 6e 00 02
09 05 01 03 00 01 00
0a 2a 03
19 01 01 7f 41 80 80 80 02 21 00 03 40 20 00 41 01 6b 22 00 0d 00 0b 41 29 0b
06 00 d2 00 15 00 0b
07 00 10 01 41 01 6a 0b
```

Run `watt profile typed-tail.wasm --invoke main --json`. Function 2 calls
function 1 at byte 76. Function 1 transfers to function 0 with
`return_call_ref` at byte 71. Function 0 counts down from 4,194,304
before returning 41. The suspended caller adds one. Check the result
42, 14 instruction sites and 20,971,529 executed instructions. Each
transfer site must have one hit.

Map each index in `cpu.stacks` through `sites`. For samples in function
0 the function indices must be `[0, 2]`. An observation in the bridge
before the transfer is possible. A run with no attributed sample in
function 0 is inconclusive. The sample count and exact loop position
depend on scheduling.

At `c591b3e` all 13 samples landed at offsets 52 and 76. The input
SHA-256 was
`4e253615a4b114e72945e800d77e6b53ebdac564ac6badf2b81750bfb9f3b484`.
The [native and independent WASI checks](../../scripts/bootstrap.cjs)
also matched the self-hosted output. The scoped run used the independent
rebuild and probe checks from that script. The full generation matrix
belongs to the combined gate.
