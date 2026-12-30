# Relaxed SIMD checks

## WATT-162 compilation

Run the following command with a matching CLI and guest compiler images,
Node.js 24 and WABT 1.0.41. It compiles the targets without running them.

```sh
WATT="$PWD/target/debug/watt" node scripts/check-simd.mjs target/bootstrap/c1.wasm target/bootstrap/c3.wasm --relaxed-only
```

The [matrix](operators.wat.txt) covers all 20 standard operations in
subopcode order. The check compares flat and folded bodies with WABT and
validates each output with `wasm-validate --enable-relaxed-simd` and
`WebAssembly.validate`. It builds [the typed entry](linked.watt.txt) with
a scalar alias and a vector-valued local import. A bad dependency or
[invalid operand](invalid.txt) must preserve the previous output.
The ordinary CLI also tests cache hits and execution denial.

The upstream controls use Core commit
`7296ef2a49f97948933a429d754ef3beb4a132ac`.

- [The raw module](core.wat.txt) comes from
  [i8x16_relaxed_swizzle.wast lines 3–10](https://github.com/WebAssembly/spec/blob/7296ef2a49f97948933a429d754ef3beb4a132ac/test/core/relaxed-simd/i8x16_relaxed_swizzle.wast#L3-L10).
  The check excludes the invocation directives.
- The relaxed SIMD files at this revision contain no `assert_invalid`.
  [simd_bitwise.wast line 408](https://github.com/WebAssembly/spec/blob/7296ef2a49f97948933a429d754ef3beb4a132ac/test/core/simd/simd_bitwise.wast#L408)
  supplies a binary-vector type error. The first negative case preserves
  its inner module verbatim. The second replaces only `v128.and` with
  `i8x16.relaxed_swizzle`. Both require type rejection of the scalar
  second operand after parsing.

## WATT-068 reference checks

Run from the repository root with Node.js 24 and WABT 1.0.41
(`wat2wasm` and `wasm-validate`) on `PATH`.

```sh
node tests/relaxed-simd/reference.mjs
```

This standalone [check](reference.mjs) uses standard WAT and V8. It leaves
WATT's default profile unchanged. It does not test a WATT opt-in, host
support or cache policy. The `.wat.txt` suffix keeps the fixtures out of
default program checks. The runner passes source and binaries through pipes.

Each module owns one page. The host writes 16 input bytes at offset 0.
The exported `probe` reads those bytes and writes 16 result bytes at offset
16. The check compares all lanes and verifies that the input stayed intact.

- [Swizzle](swizzle.wat.txt) selects from the bytes 1 through 16. Lane zero
  visits every unsigned byte index. Indices below 16 select the indexed byte.
  Indices 16 through 127 may produce zero or select by the low four bits.
  Higher indices always produce zero. See the [core swizzle rules](https://webassembly.github.io/spec/core/exec/numerics.html#op-ivrelaxed-swizzle).
- [Signed Q15 multiplication](q15.wat.txt) uses little-endian lanes. The first
  pair multiplies −32768 by itself. After rounding, 32768 can saturate to
  32767 or wrap to −32768. The other seven products have a single required
  result. See the [core Q15 rules](https://webassembly.github.io/spec/core/exec/numerics.html#op-irelaxed-q15mulr-s).

The runner checks both legal outcomes and a third, forbidden result against
each comparison, regardless of which outcome V8 produces. Replacing just
the opcode with its stable counterpart must give exact results under
WABT's default settings.

For each relaxed instruction, default WABT must reject both the source
and the encoded module. With `--enable-relaxed-simd`, both must pass.
Changing the second operand to an i32 load must fail even with that flag.
The runner uses `--no-check` only to encode this type error so WABT and
V8 can independently reject the same binary.

## WATT-162 lane results

[The lane check](lanes.mjs) runs 40 fixed vectors across all 20 operations
in V8. Use a little-endian host, Node.js 24 and WABT 1.0.41. The first
command runs independently. The rest add a native artifact and two trusted
guest compiler images from this checkout.

```sh
node tests/relaxed-simd/lanes.mjs
dir=$(mktemp -d)
node tests/relaxed-simd/lanes.mjs --wat > "$dir/lanes.wat"
target/debug/watt build "$dir/lanes.wat" --root "$dir" --no-cache -o "$dir/lanes.wasm"
node tests/relaxed-simd/lanes.mjs --artifact "$dir/lanes.wasm" \
  --guest target/bootstrap/c1.wasm --guest target/bootstrap/c3.wasm
```

Each guest builds in its own temporary directory. Before instantiation,
each product must exactly match one of two WABT encodings of the same
source, with `--enable-relaxed-simd` and optionally
`--no-canonicalize-leb128s` for the guests' padded lengths. The probe reads
up to three vectors at byte offsets 0, 16 and 32. The check compares all
16 output bytes at offset 48 with independently computed scalar results
and verifies the input bytes. It grants no WATT runtime permissions.

The fixtures follow the [pinned Core operation set](https://github.com/WebAssembly/spec/tree/7296ef2a49f97948933a429d754ef3beb4a132ac/test/core/relaxed-simd)
and [relaxed numeric rules](https://webassembly.github.io/spec/core/exec/numerics.html#aux-relaxed).
The check exercises both operand orders for canonical NaNs and opposite
signed zeros, both rounded and fused result sets for multiply-add, partial
selection masks, Q15 overflow and swizzle alternatives. Truncation inputs
stay in range and dot products use nonnegative i7 inputs. These cases test
allowed results for each vector separately. They do not establish which
implementation choices an engine makes globally.


## Private native execution pilot

The initial typed native execution pilot was an internal test-only seam.
The ordinary runtime validator, production engine configurations, profiler,
WATTLE, Studio and proof/replay keep their execution gates.
The separate native test engine allows only the additional relaxed SIMD
proposal, keeps fuel and existing pure execution limits, uses no WASI imports,
and does not enter the ordinary module, disk-JIT or test-result caches.
That pilot had no environment switch, Cargo release feature or module metadata grant.

The focused native tests use the same swizzle and Q15 fixture sources as the
independent reference. Their allowed-result assertions check every lane, all
256 swizzle indices, signed Q15 saturation/wrap and rounding. They also check
invalid operands, ordinary scalar/fixed SIMD, denied unrelated proposals,
disabled validation before and after the opt-in, independent engine identities,
and a deliberately planted PASS record that may not authorize a disabled
execution. At `e8b6def`, independent review confirmed all four controls on
the same binary. Reproduce the checks with a matching CLI, operator and
[local Studio stage](../../studio/README.md).

```sh
cargo test --locked --features native-operator-profiles --bin watt -- private_relaxed_simd relaxed_simd_never_reuses_a_pass
node scripts/check-relaxed-reuse.mjs "$PWD/target/debug/watt" "$PWD/target/debug/watt-native-profile"
WATT="$PWD/target/debug/watt" node studio/check-relaxed-hosts.mjs "$STAGE" studio
WATT="$PWD/target/debug/watt" node studio/check-relaxed-hosts.mjs "$STAGE" wattle
```

### Proposed public contract (requires separate approval and implementation)

Use an explicit per-operation `--wasm-profile deterministic|relaxed-simd`
CLI option and a closed enum `wasmProfile` on authorized Studio/MCP/build-job
requests. Absence means deterministic. Reject unknown, repeated or conflicting
values and unsupported operation/profile combinations before compilation or
execution, not by falling back. Do not infer the selected profile from the
module, an environment variable or engine defaults. Every source compiler,
binary validator, execution engine, child launch and report must carry this
same explicit selection. Nested tool invocations remain deterministic unless a
separate authorized request selects the relaxed profile; no guest can broaden
its caller's permission. Keep the profile outside host import/grant semantics.

Before enabling each operation, verify C0/C1/C3, WATTLE and Studio profile
transport, disabled and enabled byte validation, actual engine results, and
profile-specific output/replay/instrumentation identity. An opt-in request
must bypass deterministic result reuse even when its bytes happen to contain
only stable instructions. Prove/check-certificate/replay and deterministic
profiling comparisons must reject an opt-in unless their semantics and reports
are explicitly extended to support permissible result sets. Prior deterministic
artifacts and receipts do not authorize a relaxed request. Compiled code reuse,
if later enabled, needs a separately reviewed profile and engine identity key.
Do not import cached test verdicts.

### Local operator entry point

The optional `watt-native-profile` executable exposes only an explicit raw
native run. The same private engine and proposals are selected through a
consumed per-operation authority. The ordinary CLI still denies the request,
including when built with the optional feature. `cargo test --locked
--features native-operator-profiles --test native-operator-profile` checks
actual CLI result sets, malformed requests, invalid lanes, other proposals,
no imports, existing fuel budgets, stable controls and untouched cache paths.
The private native unit fixtures remain the exhaustive lane controls. No
Studio, MCP, WATTLE or measurement execution profile is enabled.
