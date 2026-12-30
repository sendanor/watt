# Benchmarks and profiles in MVP 8

Use `watt bench` to time a repeatable workload. Use `watt profile` to see which instructions ran, where the runtime sampled a call stack and which calls grew linear memory. Both commands run offline in the Rust CLI. Start in the repository root after [building C0](seed.md#build-c0).

## Check a result before timing it

The [square function](../examples/measure/square.watt) contains two fixtures. Change one expected value to see the run stop before it times that case.

```sh
watt=target/debug/watt
src=examples/measure/square.watt
"$watt" test "$src"
"$watt" bench "$src" --seed 42 --iterations 1000 --samples 7 --report target/old.json
```

Look for `small result=1764` and `other result=1849`. Those are the answers for 42 and 43. The timed calls use a sequence of inputs prepared after compilation. The fixture argument alone does not describe that sequence.

The original v1 workload uses an exported `(i32) -> i32` function. Give each case a unique name. Use `(args 42)` for the required fixture, `(expect 1764)` for an optional check and `(range -100 100)` for an inclusive input interval. The default interval is 0 through 255. Without an expectation the report records the observed result. Use deterministic functions that accept the whole interval. Cases share an instance in declaration order, including fixture calls and warmup.

## Repeat a fixed input in the native CLI

For other numeric signatures, C0 can extract a v2 harness and run it against
a matching export. The [example suite](../tests/measurement-bench.wat.txt)
checks that adding 42 and −1 as signed 64-bit integers gives 41.

```sh
watt=target/debug/watt
src=tests/measurement-args.wat.txt
suite=tests/measurement-bench.wat.txt
"$watt" bench "$src" --suite "$suite" --iterations 2 --samples 1 --json
"$watt" bench "$suite" --emit-wasm -o target/add.wasm
"$watt" bench target/add.wasm --target "$src" --iterations 2 --samples 1 --report target/add.json
"$watt" bench --recheck target/add.json --max-ns 1000000
```

The equivalent inline declaration is
`(benchmark "signed" (args 42 -1) (expect 41))` on an exported
`(param i32 i32) (result i64)` function. Use one WAT immediate per scalar
and one complete `(v128.const ...)` per vector, in signature order.
Write `(args)` for zero arguments and `(expect)` for zero results. Omitting
`expect` records observations without requiring a particular answer.
References cannot be benchmark inputs or results.

Each fixed case repeats the same arguments for the initial check, 32 warmup
calls and every measured call. An expectation checks every call bit for bit,
including floating-point signed zeros and NaN payloads. Runtime samples
include the wrapper call, checking and packing each result. The host checks
the work budget, reserves output space and prepares arguments before timing.
The checksum and JSON conversion run afterwards. For this workload the seed
remains part of the workload digest but never changes the arguments.
Only the original scalar cases use `range` and the seeded generator, including
when a harness contains both kinds of cases.

For the native CLI and local WATTLE, the host may set
`WATT_BENCH_RESULT_BYTES` to a positive decimal byte count. Leaving it
unset keeps the existing work and host limits. Before the target starts,
the runner adds the result widths of all fixed cases and multiplies by
iterations and samples with checked arithmetic. The budget counts 4 bytes
per i32 or f32, 8 per i64 or f64, 16 per v128 and zero per empty tuple.
It excludes warmup and fixture calls. A v1 scalar case keeps its existing
checksum and consumes no fixed rows. For example, an i64 and a v128 with
three iterations and two samples fit exactly in 144 bytes. A 143-byte
budget rejects that workload, even for text output.

The budget covers packed results per workload. Rust allocations, JSON
encoding, disk space and process RSS have separate costs. Text output
without a report or comparison keeps one sample at a time and folds all
its bytes into the checksum outside the timed interval. Reports and
comparisons retain every measured row. An invalid budget, overflow, excess
or a fixed sample with no clock advance fails without replacing a report.
The same budget applies when validating stored v2 observations.

A v2 harness declares `watt.bench.v2` in its custom section. It has one
function type per case, in order. Each wrapper forwards every parameter to
the matching import and returns every result unchanged. The native runner
reconstructs the harness exactly and validates each binding to the target
before running its start function. C0 and the guest compiler both emit
v2 harnesses for inline declarations and standalone suites. Local WATTLE
can run a saved harness from either compiler. For example, on a disk with
the guest compiler and the two example sources named `suite.watt` and
`numbers.wat`, use the following commands.

```text
build numbers.wat numbers.wasm
bench suite.watt --emit-wasm -o add.wasm
bench add.wasm --target numbers.wasm --iterations 2 --samples 1 --report add.json
```

Only a unary i32 case returning i32 may specify a generated range.
A malformed declaration leaves the previous harness in place. A target
signature mismatch leaves any earlier report intact.

For example, after generating `target/add.wasm` above, use a development
disk named `dev` with the matching shell. Only the two saved modules need
to be on the disk alongside the shell.

```sh
"$watt" build "$src" -o target/numbers.wasm
"$watt" disk put dev add.wasm target/add.wasm
"$watt" disk put dev numbers.wasm target/numbers.wasm
"$watt" run --shell --disk dev shell.wasm -- bench add.wasm --target numbers.wasm --iterations 2 --samples 1 --report add.json
"$watt" run --shell --disk dev shell.wasm -- bench --recheck add.json --max-ns 1000000
```

WATTLE uses the same fixed input and packed observations as the native
runner. The bundled WATT driver checks work, computes statistics and applies
limits. When saving a report, the host checks the minimum row size against
the remaining disk quota before running and checks the full encoded size
before replacing the file.

The JSON report has `format` set to `watt.bench.v2`. Each fixed case in
`workload.cases` contains `target`, `name`, `signature`, `args` and `expected`.
The last field is null for an omitted check. The signature and bit strings
follow the [numeric profile format](../docs/measurement-values.md#reading-the-report).
The corresponding `runtime` entry contains the initial `result` tuple and
one tuple in `results` per timed call, in sample order. In this example the
latter is `[["0x0000000000000029"], ["0x0000000000000029"]]`.
The signed 64-bit checksum starts at zero. For each timed result in order,
take each byte from least to most significant, multiply the accumulator by
31 and add the unsigned byte, wrapping modulo 2⁶⁴. Empty results still
produce one empty array per call and use the same work budget.
Rechecking validates every shape, applicable expectation and checksum before
applying the new limit. Timing comparisons check the recorded rows as well
as the initial result and checksum.

For native v2 runs and rechecks, the CLI streams a requested report to a
private staging directory next to the resolved output. It flushes and
syncs the file before replacing the destination with one rename. An error
while writing leaves the previous report intact. The same directory,
ownership and permission checks apply as for [paired profile reports](#export-a-counter-profile).
A single benchmark report requires no temporary hard link.

## Reuse one benchmark across implementations

When an inline benchmark and its explicit `--target` name the same source file, the native CLI compiles it once. Saving a new version during the run cannot pair the old fixture with the new implementation. Use a separate target file to compare implementations.

The [standalone suite](../examples/measure/square-bench.watt) binds the same cases to an interface.
Use only parameters and results in a benchmark interface. The harness
cannot enforce a contract on the target. Put contract checks on the
implementation or in a separate [test suite](contracts.md).

The commands below produce identical harnesses and run one of them against another implementation.

```sh
watt=target/debug/watt
"$watt" bench examples/measure/square.watt --emit-wasm -o target/inline.wasm
"$watt" bench examples/measure/square-bench.watt --emit-wasm -o target/external.wasm
cmp target/inline.wasm target/external.wasm
"$watt" bench target/external.wasm --target examples/square/b.wat
```

Each v1 harness entry imports `target.<function>` and exports `bench_<case>` with the same signature. The body forwards a runtime argument and returns the result to the host. Inspect it with `wasm-objdump -d target/inline.wasm`. The host checks the entire harness against the declarations in its `watt.bench.v1` custom section. An ordinary build omits the declarations and harness. C3 and WABT can supply compiled targets for the Rust CLI.

### Save a harness in Studio or the virtual shell

From `/home`, install the measurement examples once. Run these commands in the [Studio](https://studio.wattlang.site/) terminal or on a [development disk](mvp2.md).

```sh
library install watt/examples/measure
cd /home/watt/examples/measure
test square.watt
bench square.watt --emit-wasm -o inline.wasm
bench square-bench.watt --emit-wasm -o independent.wasm
bench square.watt --suite square-bench.watt --emit-wasm -o selected.wasm
```

All three harnesses have identical bytes. The first uses the entry module's own declarations. The second uses a standalone interface and suite. With `--suite`, the compiler reads only the separate specification and protects both input paths. Inside an implementation, imported libraries keep their own cases. Names must be unique within a module, use 1 to 128 UTF-8 bytes and contain no control characters. Up to 32 cases fit in one harness.

For both compilers, place inline benchmarks after the function's inline exports
and complete signature, as in [square.watt](../examples/measure/square.watt).
Tests, benchmarks and locals can appear in any order before the first instruction.
Extraction checks the declarations without running the workload. To run it in either shell, stay in the example directory and try these commands.

```sh
bench square.watt --report run.json
cat run.json
build square.watt app.wasm
bench app.wasm --suite square-bench.watt --iterations 1000 --samples 7 --seed 42 --json
bench inline.wasm --target app.wasm
```

The [WATT driver](measure.watt) generates inputs, warms up each case, computes a rolling checksum and summarizes the samples. The host links the harness and measures elapsed time around each batch. Each command creates a fresh target. Cases and batches within that command share its state. Keep benchmarks deterministic. A wrong fixture result, trap or failed limit leaves the previous report untouched. Use `--max-ns N` to require every sample to take strictly less than N nanoseconds per operation.

Studio runs the target and harness in Wasmi with a combined 1 MiB module limit and two million fuel units per command. A clock that stays still during any batch makes that case's timing unavailable. Studio keeps the result and checksum, returns an empty sample list and null statistics, and fails any requested time limit. Its report also marks build times unavailable.

### Recheck or compare in either shell

If `run.json` contains timings, try these commands in the same directory.

```sh
bench --recheck run.json --max-ns 1000000 --report policy.json
bench square.watt --baseline run.json --json
bench square.watt --root . --iterations 100 --baseline run.json --baseline-target square.watt
```

The first command recalculates the median, MAD, throughput and both verdicts from the original observations. It runs without a target or compiler on disk. A successful recheck can save a new report. The output path must differ from the input even after resolving `.` and `..`. Missing timings, invalid sample counts, nonpositive samples, changed workload digests or inconsistent fixture results stop the command.

The second command compares the current run with saved samples. The third changes the batch size and supplies the original implementation. The shell checks its digest, then runs both implementations on both workloads. If you have edited the original, pass a saved copy of the old Wasm as `--baseline-target`. A missing export on either side produces a `CROSS_RUN_FAILED` row. Studio reports `ENVIRONMENT_CHANGED_OR_UNKNOWN` when it lacks a CPU identity. It can still recheck a limit with complete timings.

Use `--root DIR` to restrict the compiler's source snapshot, including imports and suites. Name the entry relative to the working directory. Wasm and JSON operands still refer to the current disk. Use the Rust CLI for profiling.

Time both candidates in the same environment. The two shells identify their driver as `watt.measure.v1` and use different engines. To time a Studio harness with the native runner, download `inline.wasm` into the repository's `target` directory and run the following command.

```sh
target/debug/watt bench target/inline.wasm --target examples/measure/square.watt
```

### Interpret the native timings

- **Build** records the source build when applicable, target Wasm size, cold Wasmtime compilation and target instantiation separately. A prebuilt target has a null source build time.
- **Runtime** records each warmed sample in nanoseconds per operation. The default is seven batches of 1,000 calls after 32 warmup calls per case. The host generates inputs from seed 42 with a 64-bit linear congruential generator. Every batch reuses the same sequence. The timer includes the host call, Wasm wrapper, target, return and rolling checksum. It excludes input generation, warmup and reporting.
- **Variation** includes the median, median absolute deviation (MAD) and operations per second based on the median. MAD describes spread. Tiny functions can spend most of their time crossing the host boundary. Repeat runs on an idle machine before drawing conclusions.
- **Environment** records runtime, engine, fuel, architecture, OS and available CPU model and flags. Compare the same host executable and machine settings. Keep the report and exact target together. A report is an observation supplied by its author and can be edited.
- **Limits** allow up to 32 cases, 1 to 31 samples, 1 to 1,000,000 iterations and 10 million timed calls overall. Wasmtime gives each case 500 million fuel units by default. The host supplies no imports to the target. Missing allocator hooks leave allocations and bytes per operation unavailable.

The native CLI and local WATTLE record `wasmtime-48.0.12` in
`environment.runtime`. A saved `wasmtime-25.0.3` report still supports
`--recheck`. Comparing its timings directly with a new run gives
`ENVIRONMENT_CHANGED_OR_UNKNOWN`. Use `--baseline-target` to run the
original implementation on the current engine.

The Wasmtime CLI and local WATTLE accept positive decimal environment settings.
`WATT_BENCH_SETUP_FUEL` covers setup before the first case (default 1000000).
`WATT_BENCH_FUEL` covers each case including the fixture, warmup and timed
batches (default 500000000). Reports record both as `environment.setup_fuel`
and `environment.fuel_per_case`. Changing either makes runs incomparable.
Rechecking observations never reruns a target. The WATT statistics driver
receives `WATT_BENCH_RECHECK_FUEL` per series (default 250000).

## Compare the same work

Keep `target/old.json` from the first example. Now shorten the batch and switch to an implementation that adds zero.

```sh
watt=target/debug/watt
"$watt" bench examples/square/b.wat --suite examples/measure/square-bench.watt \
  --iterations 100 --baseline target/old.json --baseline-target examples/measure/square.watt \
  --report target/comparison.json
```

Expect `WORKLOAD_CHANGED` and `IMPLEMENTATION_CHANGED`. Each row below compares the two implementations with identical inputs. The CLI checks the old target's SHA-256 digest before rerunning it.

| Batch | Original target | Candidate |
| --- | --- | --- |
| 1,000 calls | Rerun | Rerun |
| 100 calls | Rerun | Current measurement |

Without the old target, a changed workload is incomparable. A missing export or failing fixture in a cross-run also makes that row incomparable. For unchanged workloads, saved samples can serve as the baseline. Different environments or an unknown CPU block comparisons. A different result or checksum yields `result_changed`. Matching checksums do not prove equivalence. With three or more samples, `faster` and `slower` describe strictly disjoint sample ranges. Overlap or too few samples yields `inconclusive`.

### Change a time limit

`--max-ns N` requires **every** measured batch average to be strictly below N ns/op. Exit 1 indicates a missed limit. Exit 2 indicates invalid input, a fixture mismatch or an execution error. When a v2 run or recheck misses its limit, the native CLI prints the text or JSON verdict and leaves the report path untouched. The native CLI retains the v1 behavior of saving the report even on a missed limit.

Reclassify saved samples without calling the target again.

```sh
target/debug/watt bench --recheck target/old.json --max-ns 1000000 --report target/rechecked.json
```

For example, samples of 99, 100 and 101 ns/op fail a 90 ns limit and pass a 110 ns limit. The `THRESHOLD_CHANGED` record contains the old and new limits and verdicts. A recheck leaves the performance comparison list empty. Workload hashes cover the case declarations, seed, iterations and sample count. Changing a limit preserves that hash.

A saved sample must be positive and finite. Rechecking also rejects samples whose median, median absolute deviation or throughput would overflow. An invalid baseline leaves an existing output report untouched.

## Find a hot loop and a memory increase

```sh
target/debug/watt profile examples/measure/profile.watt --iterations 4 \
  --report target/profile.json --pprof target/profile.pb
```

The [example](../examples/measure/profile.watt) calls `grow` and then `sum`. Four calls grow memory by four pages (262,144 bytes). Look for four million hits on the arithmetic instructions inside the loop. Each run returns 1,784,293,664 after i32 wraparound.

The CLI builds the ordinary module, adds counters to a private copy and checks that fresh instances return the same sequence. The sampled run uses the ordinary bytes with Wasmtime epoch checks enabled. The timing report gives elapsed invocation time for each run and the ratios to the plain run. These single-run ratios can be noisy. Compilation and instantiation are outside the timer.

| Signal | How to read it |
| --- | --- |
| CPU | By default a timer requests Wasmtime stack samples every 200 microseconds for up to 4,096 ticks. The [sampling engine](../src/measure/profile.rs#L23) sets the capture depth to 64 frames per stack. Epoch checks favor function entries and loop headers. A hot loop can therefore appear on the `loop` line. |
| Exclusive and inclusive | Exclusive counts samples at a leaf site. Inclusive counts stacks containing that site, including work in callees. Stacks list zero-based site indices from leaf to caller. Null frames lack a source mapping. Unmapped leaves count toward `unattributed`. |
| Instructions | `hits` counts executions of each mapped operator, excluding `else` and `end` delimiters and compiler-generated guard wrappers. The counters also see a module start function. Instruction costs vary. |
| Memory | At `memory.grow`, `hits` counts attempts and `growth_pages` measures the actual size difference. A failed request adds zero pages. Other sites have null growth. Allocation counts, allocated bytes, live and peak live bytes and host memory are unavailable. |

Use `--no-sampling` for counters only. A disabled sampler or a run too short to sample marks CPU samples unavailable. Both commands support `--json` on standard output and `--report FILE` for JSON on disk.

## Profile typed source and binaries

Use `watt profile app.watt --json` for source locations or
`watt profile app.wasm --json` for offsets in a saved binary. The native
CLI uses the WATT instrumenter for typed sources and binaries, as does
local WATTLE. Typed compilation adds a private map that the driver removes
before measuring and hashing production bytes. A standalone binary has no
source locations. The WATT driver rejects start functions. Plain C0 source
keeps the native instrumenter.

These positive decimal host settings apply to Wasmtime, outside the
virtual disk. Studio has separate execution limits.

| Setting | Default | Scope |
| --- | ---: | --- |
| `WATT_PROFILE_FUEL` | 500000000 | Each production, counted or sampled pass |
| `WATT_PROFILE_DRIVER_FUEL` | 100000000 | Each WATT map decoder, pass controller with instrumenter, or pprof encoder instance |
| `WATT_PROFILE_PERIOD_US` | 200 | Microseconds between sampling requests |
| `WATT_PROFILE_TICKS` | 4096 | Maximum sampling requests per run |

See `cpu.fuel_per_pass`, `cpu.driver_fuel` (WATT driver only),
`cpu.period_us` and `cpu.tick_limit` in JSON. The WATT stack format accepts
up to 4096 samples. A higher tick setting requires native C0 profiling or
`--no-sampling`. A timer tick can expire without producing a stack.

## Read a pprof report

The optional `--pprof` file uses the [uncompressed profile format](https://github.com/google/pprof/blob/main/proto/profile.proto). Each mapped location records a Wasm byte offset, function, source file, line and byte column. Profile comments identify the production Wasm by SHA-256 and list unavailable measurements.

The default view shows CPU samples when the runtime captured a stack. With `--no-sampling` or no samples, the default switches to instructions and the profile omits the CPU column. A zero in the growth column means the program did not grow memory at that site.

Run these commands from the same directory as the profile command so pprof can find the WATT source.
Native profiles label source files relative to that directory, including
when `--root` selects a nested import root. On systems with separate
filesystem volumes, labels remain relative to the import root if it lives
on a different volume. Use `-source_path` pointing to that root to read them.

```sh
go tool pprof -top -lines target/profile.pb
go tool pprof -list=sum -sample_index=instructions target/profile.pb
go tool pprof -top -lines -unit=bytes -sample_index=growth target/profile.pb
```

In the four-call example, the loop body runs four million times. The growth view attributes 262,144 bytes to `grow` on line 5. Pprof may warn that the main binary filename is unavailable. The embedded source locations still work.

Run `scripts/pprof.sh` for an independent read of sampled and counter-only profiles. It uses `go tool pprof` or builds the reader offline from the Go distribution’s bundled sources. You can also set `PPROF` to a standalone pprof executable. After staging Studio, run `PPROF=/path/to/pprof studio/check.sh` to decode Studio downloads from recursive sampling and memory growth tests with the same reader. The Rust integration tests decode the exported records and compare them with JSON without requiring Go.

## Profiling limits

WATT Studio built from this checkout accepts the same [numeric profile arguments](../docs/measurement-values.md#run-the-workload-in-watt-studio) as local WATTLE. Each interpreter pass has 1 MiB for the module, export name and optional argument array together. All 1 to 100 calls in a pass share two million fuel units.

The native CLI and local WATTLE profile closed modules with [numeric parameters and results](../docs/measurement-values.md). They select `main` by default. Use `--invoke NAME` and supply one `--arg VALUE` for each parameter. The original `() -> i32` signature keeps its scalar report. Use the WAT-based frontend, including local source links and macro expansion. Typed modules carry a separate WATT source map. Standalone binaries use offsets. Lines and byte columns start at 1. Function indices and byte offsets refer to the ordinary linked module. The limit is 16,384 source instructions, 1 to 100 calls per instance and a default of 500 million fuel units per pass. The native host imposes no additional Wasmtime memory-size cap unless `WATT_MEMORY_BYTES` is configured.

## Portable instruction counters

The WATT measurement module can instrument a private copy of a closed Wasm binary. In either shell, save this program as `grow.watt`.

```wat
(module
  (memory 1 2)
  (func (export "main") (result i32)
    (memory.grow (i32.const 1))))
```

Run `profile grow.watt --iterations 2 --no-sampling --json`. The two calls return 1 and -1. Only the first grows memory, so the report counts four instructions and 65,536 bytes of growth. Use `--invoke NAME` to choose another export. A saved Wasm binary works too. Each run starts fresh and repeats 1 to 100 times. Both the original and the counted copy must finish within their respective execution limits and agree on every result.

Use `profile pkg/grow.watt --root pkg --report counts.json` to restrict compilation to sources under `pkg`. The input path is still relative to the working directory. For source input, `--root` must resolve to a directory. The native CLI uses that same directory to label the source locations in JSON and pprof, even if a directory link changes during compilation. An already compiled Wasm target can live elsewhere on the disk. Use `cat counts.json` to read the saved JSON even when the terminal printed a text summary. A failed run leaves an existing report unchanged.

The terminal prints a row for each instruction. For example, `growth_pages=Some(0)` means a growth instruction added no pages. `growth_pages=None` identifies an instruction that cannot grow memory. Read `unavailable` in the terminal, JSON report or pprof comments before interpreting a zero. The interpreter cannot infer allocation counts, allocated bytes, live or peak live bytes, or host memory usage from page growth.

Use `wasm_sha256` to identify the original program and `instrumented_sha256` to identify the private copy executed with counters. The two shells use the same WATT instrumenter. Different instrumenters can produce different copies of the same original program.

Each site has a function index and a name such as `wasm-function[0]`. At a memory growth instruction, `growth_pages` counts added pages across all calls. Zero means no pages were added. At other instructions the field is null. When no CPU stacks were captured, `exclusive` and `inclusive` are zero. Check `cpu.samples` before interpreting them.

Both shells report instruction counts and memory growth. Source inputs include the virtual path and one-based line and byte column of each mapped opcode. A linked library keeps its own path and line numbers. The JSON `unavailable` list includes `source_locations` when any site has no mapping, including raw Wasm inputs. The local virtual shell samples a fresh instance of the original program at Wasmtime epoch interrupts. The nominal period is 200 microseconds. The sampler captures up to 4,096 stacks with at most 64 frames each. Short runs can finish without a sample. Use `--no-sampling` to skip this run. The native CLI and both shells report elapsed invocation time in nanoseconds.

Read `timing.plain_ns` and `timing.instrumented_ns` for the total time across all iterations. The ratio divides instrumented time by plain time. Preparation, instance creation and counter extraction are outside the timed interval. Studio reports a null duration and ratio when its clock does not advance during a run. Check `unavailable` for `timing` before comparing results. The sampled duration and ratio are null when no sampled run took place.

### Studio stack sampling

Studio runs a third, private Wasm copy under the same interpreter limits. It pauses every 64 trace events and records at most one stack when 200 microseconds have elapsed since the previous sample. The clock stays outside the guest. The interpreter, probes and pause handling contribute to sampled time. Periodic loops can bias observations toward particular instructions. Use the plain run for elapsed time.

A short run or a stationary clock can yield zero samples. Check `cpu.samples` before drawing conclusions. The sampler follows direct calls and `call_indirect` through function tables. Each `return_call` or `return_call_indirect` counts as one instruction at the original call site. A sample in the callee keeps only the callers that still await a return. An uninitialized table entry traps just as it does in the ordinary run. Use `--no-sampling` to skip the third run. A trap or a result mismatch in that run prevents publication.

Source profiling needs a guest compiler with the `mapped` command. If your private compiler predates it, rebuild the toolset or profile a saved binary for offset-only results.

### Export a counter profile

For a native profile with both output paths, the CLI resolves aliases and stages both reports beside their destinations in private `.watt-<digest>.writing` directories named after the SHA-256 of each resolved path. Both parents must permit staging. Existing targets must be writable regular files. On Unix a replacement keeps the same owner, group and read/write bits. The first file system must support a temporary hard link when replacing an existing pprof file. If the second rename fails, the CLI restores the previous pprof or removes the newly created one. Each rename is separate. A concurrent reader can see the first change before the second. A crash or a second filesystem failure during rollback can require manual recovery from `previous` in the pprof staging directory.

Run `profile grow.watt --iterations 2 --report counts.json --pprof counts.pb` in either shell. A successful command saves both files together. Use a `.pb` or `.pprof` suffix. Studio also offers the binary as a download. For a local virtual disk named `dev`, run these commands on the host.

```sh
target/debug/watt disk cat dev counts.pb > counts.pb
go tool pprof -top counts.pb
go tool pprof -top -sample_index=growth -unit=bytes counts.pb
```

Look for four instructions and 65,536 bytes of growth in `wasm-function[0]`. The name identifies a function index in the original binary. Use `-lines` to see the file and row. For a binary without source information, the profile uses `module.wasm` as a generic label and zero for unknown line and column numbers. Compare the SHA-256 comment with `wasm_sha256` in the JSON report to identify the exact program.

When the native CLI profiles typed source with macros, it translates the guest locations back to the original files before producing JSON, text and pprof output. Each source import uses its own expansion map. Instructions in a shared helper use the same representative call as `expand --json`.

### Guest source map

The guest compiler command `mapped SOURCE -o COPY.wasm` appends one `watt.map.v1` custom section after the normal build. The mapping is temporary. Hosts pass only the original prefix to the execution engine, the digest and the counter rewriter. Raw binary inputs bypass map extraction.

The section payload after its name contains little-endian u32 values. First come the absolute offset of the code vector's first body and the file count. Each of up to 64 paths has a byte length followed by UTF-8 bytes. Each of up to 16,384 records stores the relative opcode offset, zero-based file index, line and column. The last word gives the original binary length. The compiler records locations after folded operands have been emitted. Generated instructions inherit the location of the operation that produced them. For example, the bounds check and address calculation for `object.addr` share a source column. The operand that computes the dynamic offset keeps its own location. A zero-hit trap in a successful bounds check is expected. Immutable sequence initializers and their private local stores share the initializer location. Specializations point to the template body.

Group sites by file, line and column to attribute all generated work to one expression. Keep individual offsets when checking which instructions ran. A single line can contain several operations with different hit counts.

In a fresh measurement instance, place up to 2 MiB at zero and call `locations(size)`. The return value is the original length. Read the record count at 4001200 and 16-byte records at 2097152. Each contains the absolute offset, pointer to a length-prefixed path, line and column. File names are display labels only. Hosts validate the original Wasm before execution.

### Stack attribution

The WATT driver's `attribute(size, sites, stacks)` consumes a buffer at offset zero. Each stack starts with its length and contains leaf-first site indices as little-endian u32 values. An unknown frame uses 0xffffffff. A site receives one exclusive sample when it is the leaf and at most one inclusive sample per stack, including recursion. The return value counts stacks with empty or unknown leaves. At 2097152, each site occupies 12 bytes for exclusive count, inclusive count and a private generation tag. Read the counters before reusing this arena for pprof encoding.

### Profile pass ABI

The virtual shell and Studio use one fresh [WATT driver](measure.watt)
for each profile. Native profiles of typed sources and saved binaries use
the same driver. The native C0 source path keeps its own location table
and sampler. Its tick grant can exceed the WATT stack limit.

The host validates the original module, selected export, arguments and
execution limits before invoking the target. Each pass gets a fresh target
instance. Iterations within that pass share the instance. Clocks, sandbox
limits and the exact result tuples stay in the host. The following driver
calls run outside the timed interval. All parameters and results are i32.
Pass state resides in private globals independent of the rewrite buffers.

1. Call `profile_begin(requested, capabilities, iterations, ticks)`.
   Set `requested` to 0 or 1. The host advertises at most one sampler.
   Bit 0 selects Wasmtime epoch interrupts, bit 1 selects Studio trace
   pauses, and zero offers counters only. An unknown or ambiguous mask
   fails. With sampling requested, a sampler and 1–4096 ticks are required.
   Otherwise pass zero ticks. The iteration range is 1–100.
2. On return value 1, run the plain program. Report the completed action
   with `profile_step(completed, rows, matched, sites, stacks)`. Count one
   row per call, even for an empty result tuple. Use `matched = 1` for the
   plain pass, with zero sites and stacks.
3. On 2, run the counter copy. Pass the original site count (0–16,384)
   and zero stacks. For this and any sampling pass, set `matched` to 1
   only if the signature, arguments and all result bits agree with the
   plain pass. Keep the same site count on the next step.
4. On 3, sample the original program with epoch interrupts. On 4, run a
   separate trace copy with cooperative pauses. Report the actual number
   of stacks, which can be zero. The host must enforce its advertised
   capability and the original sampling request on every transition.
5. Only 5 allows attribution, encoding and publication. Zero rejects the
   sequence. Discard failed runs and keep both previous outputs. A host
   must never retry without sampling after a rejection.

The [shared growth fixture](../tests/profile-growth.wat.txt) returns 42
then 40 when called twice with 1 and 41. The second growth fails. Each
pass must reproduce both values and count only one added page. The
[independent reader](../tests/profile-growth.mjs) compares each report
with its original byte offsets and decoded pprof samples. Different
samplers need not observe identical stacks or elapsed times.

### Driver ABI

1. Validate the original module in the host using the supported Wasm profile. Copy up to 1 MiB to offset 0 in a fresh measurement instance. The rewriter assumes valid instruction encodings. It rejects imports, unsupported opcodes, modules without defined function bodies, more than 16,384 sites and exhausted output space.
2. Call `instrument(size)`. Read the returned number of bytes at 2097152. Validate and run this copy with the normal sandbox limits. Keep the original bytes for publication and digests.
3. Read three little-endian u32 values starting at 4001200 for site count, export prefix length and counter count. Site records start at 1048576. Each contains four little-endian u32 values for function index, original instruction byte offset, absolute hit global index and a memory growth flag.
4. Start the prefix with `__watt` and append `x` to the reported length to avoid existing exports. Read the exported i64 global `<prefix>_hits_<offset>` for each site. A flagged site also exports `<prefix>_pages_<offset>` at the next global index. It counts pages actually added, including zero on failed growth.

A defined body containing only local declarations and its final `end` has no
sites. When all bodies are empty, the counted copy is byte-identical to the
original and has zero sites and counters. The trace copy still imports
`watt.tick` and shifts function indices, but emits no events. For example,
profiling `(module (func (export "main")))` twice reports `instructions` of
zero, `sites` of `[]` and `results` of `[[], []]` with or without sampling.

Before calling the profiled function, check that the counter pass can rewrite any
`metadata.code.branch_hint` section. If a counter or trace rewrite traps,
the little-endian u32 at 4001212 gives the start of the offending hint payload
in the original binary. Zero means no hint error was reported. Each rewrite
clears the word. Never publish a report or consume a copy after a trap.

Offsets are decimal positions in the original binary. Counters include generated instructions without source locations and exclude `else` and `end`. Match locations against the original source map before comparing mapped counts with a native report. Counter totals alone cannot reconstruct sampled stacks.

The [private decoder tests](../tests/measurement/decoder.rs) validate closed
modules and their two copies without executing them. They cover GC opcodes
through `i31.get_u`, `ref.eq`, all 20 standard relaxed SIMD instructions and
mixed 32- and 64-bit tables. The trace pass counts every type in a recursive
group when appending the `watt.tick` signature. Wide table limits use u64
while table indices remain u32. The decoder preserves instruction bytes and
original site offsets, including the cast branch flags and heap types.

The host must validate the input and both copies under the chosen feature
set. The decoder assumes validated types, stack effects and instruction
encodings. It rejects imports, exception tags and exception instructions.
Shared-Everything Threads are outside the profile. Rewriting grants no
execution rights and does not make relaxed SIMD results deterministic.

### Profile report ABI

After reading attribution counts, call `limitations(samples, mapped, timed)`. Set `mapped` when every site has a source line and `timed` when both plain and instrumented times are available. Split the returned UTF-8 text on a comma followed by a space for the JSON list. Use the same labels in the pprof comment.

To print a row, write the UTF-8 source label at zero and call `site(file_bytes, line, column, function, offset, hits, exclusive, inclusive, pages)`. Hits and pages are unsigned i64 values. Pass all ones for pages on instructions other than `memory.grow`. Both calls return a byte length at 2097152. Copy the text before reusing that arena.

### Trace ABI

Call `trace(size)` on a fresh instance with the same validated, closed input as `instrument`. Read the returned byte count at 2097152. The trace copy imports only `watt.tick(i32)` at index zero. Direct calls (including `return_call`), function exports, element function indices and `ref.func` references shift by one. The rewriter preserves table and type indices, segment order and null references. It handles active, passive and declarative segments. Start sections are rejected. Validate the trace copy independently and discard it after execution.

Feed each event in order to `capture(event, due)` on a dedicated driver instance. IDs 0 through 16383 identify original instruction sites. An ordinary direct or indirect call emits its site plus 16384 before entering the callee and 32768 on normal return. A tail transfer emits only its plain site ID. The [typed reference profile](../scripts/check-c1-typed-profile.mjs) follows the ordinary rule for `call_ref` and the tail rule for `return_call_ref`. Both retain their type indices. Studio cannot execute these typed calls. A nonzero `due` requests a snapshot before the operation. Copy the returned number of leaf-first u32 IDs from offset zero before the next event. Returns pop the caller and yield no snapshot. Only the nearest 64 frames are retained in a sample. The private caller stack starts at 1048576 and holds at most 16384 entries. Discard the instance on any trap. Supply at most 4096 snapshots to `attribute`.

## Portable pprof encoder

The [WATT measurement module](measure.watt) exports `pprof` for hosts that already have instruction counters and sampled stacks. Both shells pass captured stacks alongside counters and supply an empty list when no sample was recorded.

Create a fresh encoder instance for each profile. The host can reuse the compiled measurement module while giving the encoder its own memory and fuel budget. The host owns the input buffer starting at offset 0. Call `pprof(input_bytes, site_count, function_count, stack_count)` with four unsigned 32-bit arguments. On success, read the returned number of bytes at offset 2,097,152. Discard the instance and any partial output on a trap. The encoder has no imports and does not run the program.

Write the following regions in order using little-endian integers. All lengths are byte counts unless noted.

| Region | Layout |
| --- | --- |
| Instruction sites | One 32-byte record per site. Four u32 fields for the function index, Wasm offset, source line and column, then u64 hits and pages grown. Use zero for missing growth. |
| Functions | One u32 per distinct function index in ascending order. |
| Stacks | Up to 4,096 stacks. Each begins with a u32 frame count up to 64, followed by zero-based u32 site indices, leaf first. Use `0xffffffff` for an unmapped frame. |
| Comments | Two UTF-8 strings with u32 length prefixes. Supply the Wasm digest comment followed by the unavailable measurements comment. |
| Labels | One pair of length-prefixed UTF-8 strings per function in function-table order. Supply the function name and virtual source path. |

Only pass trusted observations with matching function indices and labels. The encoder checks buffer bounds and stack references. It accepts up to 2 MiB of input and 1,902,848 bytes of output. It reserves location 1 for unmapped frames. Without stacks, the default metric is instructions and the CPU column is absent. With stacks, samples become the default. Growth is always reported in bytes.

[CLI tests](../tests/measure.rs) feed native runtime observations to the WATT encoder, compare every byte with the Rust encoder and independently decode the profile. [Studio tests](../studio/test.mjs) exercise the self-hosted build, including a full stack, large counters and invalid inputs.
