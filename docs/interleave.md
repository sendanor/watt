# Experimental C0 instruction interleaving

The native `watt build` experiment is **off by default**. It reorders
independent local assignments in an already linked module. It cannot change a
build service recipe, WATTLE, Studio, the guest compiler or the code that runs
while the compiler is building a module.

| Option | Effect |
| --- | --- |
| omitted, `--interleave=off`, `--interleave=1` | Preserve ordinary output. |
| `--interleave=2` through `--interleave=255` | Limit the number of assignments in each scheduling wave. |
| `--interleave=auto` | Consider width 3 only for deep, parallel SIMD regions. |

Use one option with an equals sign. Numeric widths use decimal digits without
leading zeros. Verified builds reject enabled policies before compiling.
The normal build cache stores the full, unscheduled artifact. When requested,
`--strip-custom` runs after normal validation and before scheduling. Any
remaining custom section, including a branch hint, preserves the entire
module because opaque data can contain instruction offsets. C0 already
discards generated debug names in ordinary linked source builds.

## Safety and ordering

The [pass](../src/compiler/interleave.rs) validates its input. It considers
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
profiling, AI or trial execution takes place in the compiler. If output
validation fails, the original bytes survive.

## Check the experiment

From the repository root with the matching native CLI and Node.js 24,
run the [six CLI cases](../tests/interleave/cli.rs) and prepare both
workloads in a fresh directory within the workspace.

```sh
set -eu
cargo test --locked --test cli interleave::
cargo test --locked --test build_cache interleave_applies_after_every_cache_path_without_replacing_the_entry -- --exact
watt=target/debug/watt
lab=tests/interleave
out=$(mktemp -d target/interleave.XXXXXXXX)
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
and end-to-end timings separately. This experiment makes no performance
guarantee and changes no defaults. A guest implementation would require
separate review of instruction emission in `$body` and `$seq`, offset
tracking and both host interfaces.
