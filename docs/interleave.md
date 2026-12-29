# Scheduling independent SIMD assignments in C0

On this branch, ordinary native `watt build` uses `--interleave=auto`.
It can change instruction order in the final linked Wasm. Select
`--interleave=off` to reproduce the original byte order.

| Option | Effect on an ordinary native build |
| --- | --- |
| omitted or `--interleave=auto` | Consider width 3 for deep, parallel SIMD regions. |
| `--interleave=off` or `--interleave=1` | Keep the unscheduled bytes. |
| `--interleave=2` through `--interleave=255` | Limit each scheduling wave to the specified number of assignments. |

Use one option with an equals sign. Numeric widths use decimal digits without
leading zeros. A forced width bypasses the profitability check. All safety
checks still apply.

## Preserving exact bytes

* A verified build with no option takes the original proof path. The
  certificate covers the unscheduled bytes. Explicit `off` and `1` work
  too. Explicit `auto` and widths above one fail before compilation, even
  if the source would have stayed unchanged.
* The build cache stores the complete unscheduled artifact. Cold builds,
  hits, `--verify-cache` and `--no-cache` apply the requested schedule
  only after obtaining that artifact. Reusing an entry with a different
  policy never replaces the cached bytes.
* `--strip-custom` runs after normal validation and before scheduling.
  Any remaining custom section, including a branch hint, preserves the
  entire module because opaque data can contain instruction offsets.
  C0 already discards generated debug names in ordinary linked source builds.
* The Linux build service retains the original recipe and byte order.
  Its two launchers mark the fixed build invocation with
  `WATT_INTERNAL_KEEP_BUILD_ORDER=1` in the worker's cleared environment.
  The marker grants no capability. It selects the old order only for that
  exact command layout. A normal `--no-cache` command still defaults to
  auto. Upgrade the launcher and compiler together. An old launcher cannot
  supply this marker to a newer CLI.
* Guest compilation, WATTLE, WATT Studio and the native test and run
  commands use their existing paths.

## Safety and ordering

The [pass](../src/compiler/interleave.rs) consumes the validated artifact from
the linker, typed compiler or cache. After stripping custom sections,
the CLI validates the stripped input before scheduling. The pass considers
functions with i32, i64 and v128 parameters, locals and results. Each
candidate consumes its own stack operands, leaves exactly one value and
ends in a single `local.set`. It moves as a complete byte range. Stack
producer order within that range is fixed. No instruction reads a value
from below the range. Reads and writes use numeric local indices, including
parameters. All other storage retains its original ownership and layout.

The allowlist covers integer constants and local reads, selected wrapping
integer arithmetic, shifts, rotates, bit operations and selected fixed SIMD
operations. Calls, branches, block delimiters, `local.tee`, globals, loads,
stores, potential traps, unknown operations, unsupported stack effects and
overlong expressions end a window. An unsupported local or signature skips
the entire function. The scheduler takes no aliasing assumptions from source
names. Each window contains at most 256 assignments. A candidate can have at
most 128 operators before its final write. Those limits bound compiler
scratch space independently of chain count.

A read must follow the latest write to that local (RAW). A write must follow
the latest write (WAW) and every outstanding read (WAR). The scheduler
records the maximum level of any prior access to each local, since an
independent later read might fit into an earlier wave. It places each
assignment in the first wave after its predecessors with remaining capacity.
Earlier source positions win ties. For example, two independent chains
`A1 A2 A3 B1 B2 B3` become `A1 B1 A2 B2 A3 B3` at width two.
The pass never adds storage, spills, opcodes, calls or imports.

Auto computes the longest dependency path separately without width limits.
It requires depth at least 6, at least three assignments per level on
average and at least 75% of assignments containing a SIMD opcode. No
profiling, AI or trial execution takes place in the compiler. The compiler
checks for at least 14 SIMD prefix bytes before walking operators. No function with fewer can meet the
threshold of 18 assignments with at least 75% SIMD. Bytes in immediates
can cause an extra scan, but only decoded operators qualify. Every changed
output must pass validation. Failure returns the original bytes.

## Check the experiment

From the repository root with the matching native CLI and Node.js 24,
run the [CLI cases](../tests/interleave/cli.rs) and prepare both
workloads in a fresh directory within the workspace.

```sh
set -eu
unset WATT_BUILD_CACHE_DIR WATT_TEST_CACHE_DIR
cargo build --locked --bin watt
cargo test --locked --test cli interleave::
cargo test --locked --test build_cache interleave_
watt=target/debug/watt
lab=tests/interleave
out=$(mktemp -d target/interleave.XXXXXXXX)
node "$lab/auto-pairs.mjs" "$watt" "$out/pairs"
cp "$lab/chains.wat" "$out/chains.wat"
node "$lab/blake3.mjs" > "$out/blake3.wat"
for name in chains blake3; do
  for policy in off 3 auto; do
    binary="$out/$name-$policy.wasm"
    "$watt" build "$out/$name.wat" --interleave="$policy" -o "$binary"
    test "$("$watt" run "$binary")" = 42
    if test "$name" = blake3; then node "$lab/verify.mjs" "$binary"; fi
  done
  for policy in 3 auto; do
    node "$lab/compare.mjs" "$out/$name-off.wasm" "$out/$name-$policy.wasm" \
      > "$out/$name-$policy.json"
  done
done
```

[Integer chains](../tests/interleave/chains.wat) update three independent
recurrences 1,024 times. The [SIMD generator](../tests/interleave/blake3.mjs)
applies the [BLAKE3 reference algorithm](https://github.com/BLAKE3-team/BLAKE3/blob/master/reference_impl/reference_impl.rs)
to the [public unkeyed vectors](https://github.com/BLAKE3-team/BLAKE3/blob/master/test_vectors/test_vectors.json)
of lengths 0, 1, 63 and 64. The [checker](../tests/interleave/verify.mjs)
checks each digest, changes one input lane at a time and restores it.
These are interoperability and performance fixtures.

[Paired timings](../tests/interleave/compare.mjs) cover repeated calls on
already instantiated V8 modules. Keep the CPU reservation, host settings,
CLI and source identities alongside the JSON files. Four warmup pairs
precede twenty timed pairs with alternating order. Positive time changes
indicate slowdowns. Check the module digests before attributing a timing
difference to scheduling. Report unchanged outputs, all slowdowns and
engine differences. Collect compilation, cold instantiation, interpreter
and end-to-end timings separately. The default is under evaluation in this branch.
A guest implementation would require
separate review of instruction emission in `$body` and `$seq`, offset
tracking and both host interfaces.

## Auto versus off

**Keep this default experimental.** On the measured developer build, all
four selected programs took longer to compile at the median. Two ran faster
on V8. The size of every module stayed the same. A program that runs often
can amortize compilation differently from one built for a single call.

| Input | Reordered | Bytes | CLI build | Slower builds | V8 call | Wasmtime call |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Xorshift | yes | 744 | +3.10% | 27/40 | +0.06% | +0.31% |
| Rotate | yes | 852 | +4.52% | 27/40 | −1.12% | −0.38% |
| Horner | yes | 780 | +2.42% | 26/40 | −0.04% | +0.08% |
| BLAKE3 | yes | 9,549 | +7.57% | 39/40 | −7.84% | +0.05% |
| Shallow SIMD | no | 468 | +1.68% | 24/40 | −0.02% | +0.16% |
| Scalar | no | 1,714 | −0.21% | 19/40 | −0.29% | +0.12% |

Each percentage is the median of 40 paired time changes, `100 × (auto/off − 1)`.
Two sessions supplied 20 pairs each, alternating which policy ran first.
The CLI measurement includes process launch, C0 compilation and file output
with `--no-cache`. V8 and Wasmtime measured repeated calls after instantiation.
They used identical Wasm for each input and option. Timing differences on
identical control modules show variation in this setup. Small differences
with mixed signs do not establish an engine benefit or regression.

The BLAKE3 build took an additional 1.578 ms at the paired median. It had
cost 2.223 ms (+10.18%) in an earlier implementation that repeated input
validation. Its V8 call saved 12.817 ns at the paired median, faster in
40 of 40 pairs. Rotate was faster in 39 of 40 V8 pairs. Neither result
predicts invocation time in a hosted service. An earlier local workerd
experiment on BLAKE3 measured −0.11% for direct V8 and +4.41% for Wasmi,
each faster in three of six pairs. That experiment used different batch
sizes and provides no production WATT Studio measurement.

The host was Linux x86-64 on a Ryzen 5 3600, with measurements pinned to
one logical CPU. The CLI used Rust 1.98.1 with the root crate at optimization
level 1 and existing development dependencies, including an unoptimized
Wasm parser. These figures do not estimate the cost of a release build.
Node 24.24.0 used V8 13.6. Wasmtime 48.0.12 used the native deterministic
feature set, speed optimization and fuel metering. Its measurements came
from the first two sessions. All 28 Wasm outputs matched byte for byte
across those sessions and the two final sessions.

### Reproduce the pairs

Run the [paired driver](../tests/interleave/auto-pairs.mjs) twice with
different fresh output directories. Clear `WATT_BUILD_CACHE_DIR` and
`WATT_TEST_CACHE_DIR` first. The driver records the CLI, source and module
digests, both execution orders, batch sizes and all timings in `pairs.json`.
Discard the four warmup pairs with negative indices. Each timed V8 batch
contains 10,000 calls, or 100,000 for BLAKE3. A separate
[scalar oracle](../tests/interleave/auto-workloads.mjs) computes a wrapping
checksum across all 12 words. The driver checks selection, implicit policy,
the width-one alias, forced width three on selected inputs, result values,
size and deterministic output before interpreting timings.

For the optional [Wasmtime comparison](../tests/interleave/paired-wasmtime.rs),
set `WASMTIME_RLIB` to the exact Wasmtime library used by the CLI. Select it
from the same build's Cargo artifact records. The harness calibrates one
shared call count per pair of modules, sets fuel before each batch and
checks every result. Repeat with the signed `value` in `pairs.json` for
each input.

```sh
rustc --edition 2021 -O -L "dependency=$(dirname "$WASMTIME_RLIB")" \
  --extern "wasmtime=$WASMTIME_RLIB" "$lab/paired-wasmtime.rs" -o "$out/runtime-pairs"
"$out/runtime-pairs" "$out/pairs/blake3-off.wasm" "$out/pairs/blake3-auto.wasm" 42 20
```
