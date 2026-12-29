# WATT-063 multiple-memory checks

These standalone memory32 modules exercise standard WAT. The `.wat.txt`
suffix keeps unsupported and intentionally invalid inputs out of the default
program checks. The [runner](../../scripts/check-multi-memory.mjs) copies
them unchanged into a private directory with `.wat` names.

The [memory accounting checks](accounting/README.md) exercise aliased
imports and the instrumentation of scalar, SIMD and growth instructions.
The optional `--meter OLD.wasm NEW.wasm` check compares two trusted versions
of the measurement driver without invoking any WATT compiler.

## Run the checks

From the repository root, put WABT 1.0.41 on `PATH` and use Node 24.24.0.
The reference check uses `wat2wasm`, `wasm-validate` and V8. Compiler
checks also use `wasm2wat` and trusted C1 and C3 guest binaries.
Only `--baseline` and `--candidate` invoke the native CLI.

```sh
node scripts/check-multi-memory.mjs --reference
WATT="$PWD/target/debug/watt" node --no-warnings scripts/check-multi-memory.mjs \
  --candidate target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

The reference enables `--enable-multi-memory` for WABT. It checks each
invalid text and uses `--no-check` only to produce a matching invalid
binary for independent rejection by `wasm-validate` and V8. With WABT's
default profile, only the two valid single-memory binaries pass. Each
`WABT` row ends with the source and binary SHA-256 digests.

Use `--guest` to test a guest change independently of the C0 feature
profile. Both implementation checks require successful builds for all five
valid texts, matching disassembled instructions including alignment and
memory indices, and correct execution of the emitted binaries in V8. Bad
sources must fail at the offending instruction or declaration and preserve
the previous output byte for byte. Both modes also check the guest's
separate table and memory names, inline data in two memories, duplicate
and unknown names, the 100-declaration boundary including imports and
the initial page count used to bound a typed borrow in memory zero.
The large declaration case only compiles and validates zero-page memories.

`--candidate` additionally checks C0 and the CLI on WABT binaries, including
a real bounds trap and rejection of an unbound import. Both implementation
checks must fail on the baseline.

```sh
node --no-warnings scripts/check-multi-memory.mjs \
  --guest target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

## Expected behavior

- `scalar` and `zero` return 42 and produce identical bytes within each
  compiler generation. The runner pins both native and guest digests.
- `pair` copies between different memories in both directions. The active
  segments start at byte 5. Passive segment 2 initializes memory 1. The
  checks compare entire memory images after stores, fill, growth and traps.
  Only memory 1 grows. A store spanning two pages must first trap and then
  succeed. A copy with either range out of bounds must leave both untouched.
- `vectors` loads at offset 131, transfers all 16 bytes, distinguishes the
  optional memory index from a lane and compares the last valid vector
  store with one a byte too far.
- `imported` supplies `host.bytes` from JS. Inline data initializes the
  defined memory. The host checks identity, contents and two incompatible
  bindings with a smaller minimum or larger maximum.
- `bad-*` covers a missing memory in a single-memory module, an invalid
  load index, both indices of `memory.copy`, the owner of an active data
  segment, inverted import limits and excessive scalar and SIMD alignment.

## Recorded baseline

The compiler sources were at `694abc42759af3ac49dd49a2e55e0f8f8586c2db716d8afc612f14f8cc602b84`.
The runner disables both native cache directories and runs C1 and C3 under
Node WASI with a single `/home` preopen for the test directory.
Use `--baseline` in place of `--candidate` only with those historical tools.

| Artifact | SHA-256 |
| --- | --- |
| Native CLI | `976e040b4f31d4621ba66dd3eeaa0fe9da8a3795ef054c4ecbad8e7dbe8db53f` |
| C1 | `8fd88ef9060fc6278927036e7007a18f2a4996034c4955aa628225beb24836e3` |
| C3 | `c730684dd98c0f972ae0660abe70fb8930ebe8300de63725f02fa259d8e57e35` |
| Reference stdout | `6f45b56b2eb0c584cc1dab41915c9b13212d9873c19f360fe94cc536656c5b49` |
| Baseline stdout | `a120b7115fff5740809e6e91fd28a370e52b67be7520848c583c3e067163cddd` |

All five valid modules returned 42 in V8. All eight invalid modules failed
reference validation. C0, C1 and C3 each built both scalar controls and
rejected the other eleven texts with status 2, preserving the previous
binary. `pair`, `vectors` and `imported` failed at the second memory
at bytes 183, 110 and 196 respectively. The native CLI rejected the same
three reference binaries. The first `--candidate` failure was `check pair.wasm`.

The disabled profile masked six invalid operands at the second declaration.
`bad-import` reached the invalid maximum at byte 106. `bad-zero` reached
byte 121 in both guests. C0 reported the enclosing function at byte 87.
These are observations of the old profile. The candidate must locate the
operand or instruction itself.

## Integration boundaries

- [C0 validation](../../src/compiler.rs) selects the feature profile.
  [Source mapping](../../src/source.rs) identifies the affected declaration
  or selected operand, including explicit indices.
- The [guest compiler](../../bootstrap/compiler.watt) uses 100
  memory32 bindings after the table slots. This is a declaration limit,
  independent of the host's allocation budget. Scalar and vector accesses
  share the indexed memory argument encoder. Typed borrows and generated
  field accesses still use memory zero.
- The [profile driver](../../bootstrap/measure.watt) reads indexed memory
  arguments and samples the selected memory. In `pair`, only `grow` can add
  a page. Two calls in one instance return 1 and then −1.
- [Effects](../../src/source/effects.rs) group reads and writes by kind.
  The [native store](../../src/host/aggregate.rs) charges an explicit byte
  grant across distinct allocations. The [Studio program store](../../studio/runtime/src/program.rs)
  shares its 8 MiB grant between the target and an untrusted suite. Aliased
  imports reuse an allocation. Trusted drivers use a separate memory grant.
  The [native benchmark](../../src/host.rs) installs the scratch grant only
  during driver initialization, then restores the program grant in that store.
  [Native accounting](../memory_accounting.rs) and [Studio](../../studio/test.mjs)
  have separate checks. Keep [resource policy](../../docs/resource-boundaries.md)
  and the full [acceptance plan](../../PLAN.md) distinct from compiler checks.
