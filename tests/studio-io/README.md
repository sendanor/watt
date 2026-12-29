# Offline Studio transfer checks

Run this [WATT-070 audit](../../docs/studio-capacity-audit.md#transfers-and-host-work)
from the repository root with Node.js 24 and a trusted, already staged site
from the same revision. The optional directory argument defaults to the path
shown. Use an independent timeout even though the guest loops are bounded.

```sh
timeout -k 2s 30s node tests/studio-io/check.mjs target/sites/watt-studio
```

Only the staged `worker/compiler.wasm` and `worker/runtime.wasm` run directly
in Node. The [Worker adapter](../../studio/site/worker/wasm.mjs) compiles
the fixtures in memory and passes them to the interpreter under the
[default grants](../../studio/site/worker/policy.mjs). Two synthetic files
and 30 directory names form the entire mount. No network, database or live
workspace is involved.

The script prints the Node version, both staged SHA-256 digests and one
line per check. Each line requires success one unit below and at the limit,
the exact error one unit above, then a fresh success at the limit. It checks
returned values, streams, status and proposed writes as applicable, and
compares the original mounted bytes after every attempt.

| Quantity | Last accepted | First check to reject |
| --- | ---: | --- |
| Program bytes including the UTF-8 call `π` | 1,048,576 | Worker invocation |
| Private tool bytes | 131,072 | Interpreter code limit |
| Snapshot bytes including four bytes per field | 1,048,576 | Worker snapshot |
| Tool log bytes plus two length fields | 1,048,576 | Tool result packing |
| Isolated stdout bytes plus nine framing bytes | 1,048,576 | WASI stream packing |
| Mounted file bytes plus 19 bytes for streams, status and the `λ` path/data pair | 1,048,576 | WASI change packing |
| Empty writes or stdin reads at EOF, tested separately | 8,190 each | I/O budget |
| Opens returning NOENT | 4,095 | I/O budget |
| Empty mounted reads after opening the file once | 4,094 | I/O budget |

The [guest](transfer.wat.txt) reads a 1,024-byte control record once.
The [interpreter](../../studio/runtime/src/candidate.rs) charges 1,024 units
for access plus the bytes read, leaving 8,386,560 units. Empty writes and
ordinary EOF reads cost 1,024 each. A mounted read at EOF also pays for
1,024 requested bytes. Each open pays for 32 entries at 32 units each on
top of access, even if the file is absent.

Existing checks cover [persistent mount rollback](../../studio/test.mjs#L1317),
[oversized snapshots](../../studio/test.mjs#L3670) and [EOF exhaustion
during catalog export](../../studio/runtime/src/tests.rs#L582). This probe
stops at the adapter. Publication, owner isolation, CPU cost and allocation
measurements remain separate [audit work](../../docs/resource-boundaries.md).

## Operator program memory grant

Use the exact new staged compiler and runtime after a reviewed build:

```sh
timeout -k 2s 30s node tests/studio-io/program-memory.mjs target/sites/watt-studio
```

This separate fixture checks the default and explicit host-owned grant at
one-byte boundaries, actual initial and growing memories, submitted suites,
evaluation, profile and benchmark stores, and the unchanged private tool
limit. It includes a forged guest capability, invalid settings and a
fresh invocation after denial. It logs the two staged artifact hashes.
The runtime source unit test separately checks aggregate budget semantics.
No server configuration, live environment, or deployment is changed.

## Editor guest and Studio frame boundaries

Use the exact reviewed staged editor/source/compiler/runtime artifact
manifest and match its relevant editor and adapter source. These standalone
probes are small and do not start a Studio listener or touch a user disk:

```sh
timeout -k 2s 25s node tests/studio-io/editor-capacity.mjs "$STAGE" "$VERIFIED_STAGE_PIN" field
timeout -k 2s 25s node tests/studio-io/editor-capacity.mjs "$STAGE" "$VERIFIED_STAGE_PIN" lsp
```

The `field` probe directly instantiates the trusted guest editor in V8,
not an arbitrary user module. It checks the independent 64 KiB staging
bounds, handles 255/256/257 (including release and stale handles), exact
original/replacement arena bytes and 255/256/257 proposal descriptors.
It also exhausts the 4 MiB read charge precisely, including the one-byte
charge for an empty read, then proves a fresh instance can work.
Rejected primitive instances are discarded.

The `lsp` probe runs the actual Studio private Wasmi adapter. Both
objects and arrays at nested depth 125 and 126 produce identical valid
replies. Depth 127 fails the guest's separate parser limit. The same
UTF-8 request and response are used for operator-defined header/body
limits one byte below, exactly at and one byte above the actual frame.
Fresh normal requests succeed after denial; no writes are returned.

Retain the raw JSON lines and actual artifact hashes. These establish
editor field and selected frame boundaries, not the larger aggregate
document arena, a live database publication, complete hostile editor
coverage or physical allocation/copy costs. The outer private snapshot
limit is independent of the inner editor's document-store capacity.

The separate `document` scope tests the trusted guest's document arena
directly. The private Studio input frame is too small to reach this
aggregate arena; it remains unchanged.

```sh
timeout -k 2s 25s node tests/studio-io/editor-capacity.mjs "$STAGE" "$VERIFIED_STAGE_PIN" document
```

It fills all 256 live document slots, rejects slot 257, closes one
and checks reuse plus compaction of an unrelated record. It mirrors
the adapter's body/URI writes to the reserved record and verifies the
combined 8 MiB boundary one byte below, exactly at and one byte above
the capacity. Same-size replacement at capacity must retain its
pointer; a failed enlargement must preserve the prior version,
record and digest. After close/compaction and reopen, verify the
remaining document and a multibyte URI across the 64 KiB lookup
boundary, with a CRLF split in the retained body. Separate disposable
instances verify rejected change chunks/offsets. This establishes
the inner guest document-store behavior, not a bypass of Studio frame
limits, live editor publication or a physical-copy measurement.

## Isolated native Wasmi accounting cost diagnostic

This diagnostic compares the additional aggregate byte accounting in the
actual Studio `ProgramLimits` source with a Wasmi store using the identical
non-byte limits and no extra aggregate byte cap. It does **not** disable
any production guard. It runs native Wasmi rather than a staged runtime in
V8, so it cannot establish the cost of the deployed Worker, JavaScript
copying or frame transport. Both modes use the exact same module and fuel.
The original native audit's copy, append and sum fixtures retain their
100, 100 and 4 calls and exact results; do not lower an acceptance workload
to hide a failure. The optional sum diagnostic may need a larger explicit
fuel grant than Studio's deployment allowance.

After the independent host resource gate, use an existing matching
**native** Wasmi 0.46.0 rlib from the reviewed locked Studio runtime build
with the same Rust compiler. Select the exact artifact from its build
receipt, not a filename glob or the wasm32 dependency directory. Keep the
source, compiler version, Wasmi rlib identity and actual tested Wasm digest
in the receipt. Build the diagnostic outside the project test targets and
ordinary coverage. For example, with `RLIB`, `RUSTC`, `SCRATCH` and
`GNU_TIME` pointing to the exact authorized artifacts/tools:

```sh
"$RUSTC" -vV
"$RUSTC" --edition=2021 -C opt-level=s --crate-name program_memory_cost \
  --extern "wasmi=$RLIB" -L "dependency=$(dirname "$RLIB")" \
  tests/studio-io/program-memory-cost.rs -o "$SCRATCH/program-memory-cost"
sha256sum "$RLIB" "$SCRATCH/program-memory-cost" \
  studio/runtime/src/program.rs tests/studio-io/program-memory-cost.rs
```

Assemble the original
[`pair.wat.txt`](../multi-memory/pair.wat.txt),
[`append.wat.txt`](../multi-memory/accounting/append.wat.txt) or
[`profile.watt`](../../examples/measure/profile.watt) using the exact
reviewed WATT compiler and verify the resulting binary. Select one
authorized CPU and a bounded explicit fuel/time allowance for both arms.
The following is a command template, not an instruction to run while a
shared host gate is active:

```sh
taskset -c "$CPU" python3 tests/studio-io/run-program-memory-cost.py \
  --binary "$SCRATCH/program-memory-cost" --artifact "$COPY_WASM" \
  --wasmi-rlib "$RLIB" --time "$GNU_TIME" --workload copy \
  --fuel "$FUEL" --pairs 10 --timeout "$SECONDS_PER_ARM" \
  --output "$SCRATCH/copy-pairs.jsonl"
```

Use a new receipt path for each workload. The driver alternates fresh
process order, records every raw result and GNU time CPU/RSS receipt,
verifies the entire non-timing result including fuel and computes median,
p95 and paired deltas. It stops on the first failure without replacing
raw evidence. Compile, instantiate and call times are separate. Known
guest instruction copy, fill and growth demand are **not measurements of
physical host copies or allocation counts**; those fields are deliberately
null and require a separate reviewed instrumented run. This diagnostic
does not satisfy the remaining Studio transfer, hostile workload,
allocation or deployment policy audit by itself.

For actual limiter callback counts, run the same exact binary, module
and fuel once per arm with an additional `--observe` argument:

```sh
taskset -c "$CPU" "$SCRATCH/program-memory-cost" off copy "$COPY_WASM" "$FUEL" --observe
taskset -c "$CPU" "$SCRATCH/program-memory-cost" on copy "$COPY_WASM" "$FUEL" --observe
```

These separate diagnostic passes wrap and forward the actual engine
limiter requests, approval/denial and failure callbacks without changing
the policy. Verify their results and fuel against the ordinary timed
arms; discard the instrumented timing. Requested bytes and callbacks
are distinct from actual heap allocations or physical copied bytes.
The ordinary paired runner never enables this wrapper.

## Staged adapter transfer cost

This separate diagnostic invokes the real offline staged Studio
`candidate` adapter. It does not install a runtime, start a server,
change a grant or run an unrelated project. Use a reviewed stage with its
actual source revision and compiler/runtime/source/editor SHA-256
manifest. Check that the Worker adapter and fixture source match the
selected stage; the stage pin argument is a provenance label, not a
substitute for verification. The program logs all four actual artifact
digests and the assembled original `transfer.wat.txt` digest.

```sh
timeout -k 2s "$SECONDS" node tests/studio-io/transfer-cost.mjs \
  "$STAGE" "$VERIFIED_STAGE_PIN" smoke 1
```

The deliberately tiny smoke pairs one 1,024-byte write with two
512-byte writes. For the substantive measurement, choose the remaining
role and a reviewed repetition count on an authorized idle host:

- `stream`: 16 KiB as one write or sixteen 1 KiB writes.
- `mounted`: identical proposed file bytes for both write patterns;
  verify the caller's prior private snapshot remains intact.
- `index`: the same pinned private source tool and UTF-8 input produce
  a legacy JSON record or metadata plus actual host restoration.
- `editor`: replay identical small LSP requests with ordinary
  Content-Length framing or the accepted additional Content-Type
  header; compare identical responses.

Each pair alternates order and checks exact output identity. All normal
public tool memory, input/output frame and call/byte accounting guards
stay enabled. This measures the cost of different transport work, not
an accounting-disabled experiment. A separate untimed diagnostic pass
temporarily observes JavaScript Uint8Array set/slice and UTF-8
encode/decode calls and logical byte lengths, restoring the original
methods afterward. It cannot observe native Wasmi allocations or calls,
V8 internal copies, allocator operations, or physical copied bytes.
Known guest import counts from the deterministic transfer fixture and
framed protocol sizes are separately identified; unknown counts are
null. Memory snapshots are process observations and RSS high-water is
cumulative, not an individual-arm peak. Use independent fresh processes
and the host allocation profiler for per-arm peak and physical allocator
metrics; do not infer them from these counters.

The output is newline-delimited raw observations, including CPU/wall
time, logical byte counts, visible JavaScript operation counts and
result digests. Retain all repetitions; do not discard failed arms.
This diagnostic does not replace the earlier boundary, rejection or
rollback tests, or satisfy the remaining accounting-off and wider
public deployment audit.

## Sealed guest compiler capacity

This standalone probe takes an already reviewed WASI guest compiler,
its verified source/artifact pin, an empty owner-private directory and
one scope. It runs a fresh compiler instance per request. It does not
bootstrap the toolchain or alter compiler bytes or limits.

```sh
timeout -k 2s 25s node tests/studio-io/compiler-arena-capacity.mjs \
  "$COMPILER_WASM" "$VERIFIED_PIN" "$EMPTY_PRIVATE_DIR" signature
```

Select `signature`, `frames`, `modules`, `linked-bytes`,
`linked-tokens` or `stack`. Use a separate empty directory for each
scope. The probe checks the actual status, source/previous output
identity, independent V8 validation and a fresh successful recovery.
The small accepted fixtures also execute their exported function;
the giant operand-stack fixture is validated without unnecessarily
executing it. Flat control syntax isolates the semantic frame limit
from lexical nesting. Linked source padding and the generated token
count separately reach their respective aggregate guards. The stack
probe uses 126-result calls to reach 65,536 values without first
exhausting tokens or encoded section size.

For the optional native raw-WAT control, pass a separately verified
native CLI path as the fifth argument with `signature`, or select the
one-case `stack-native` scope. This distinguishes the guest's fixed
arena from the host's supported Wasm representation. Retain all
JSON lines and raw stderr. The measured staged seed compiler is not
an implicit proof for the latest self-hosted C1/C3 generation.

## Recorded scope on 29 December 2026

The Node.js 24.24.0 runs used the staged site identified as `c34a1a6`.
The field and LSP checks used `10bcd6f` and the document checks used
`04fedaf`. The transfer probe at `bc0acdc` recorded ten pairs each for
`stream`, `index` and `editor`. Within each workload, all twenty timed
results and both separate instrumentation results had the same digest.
These records do not cover the `smoke` or `mounted` modes.

The native Wasmi diagnostic at `4b1874e` recorded ten pairs each for
`copy` and `append` with 2,000,000 fuel per arm. Results and fuel agreed
in both arms. Separate observation runs recorded two memory requests
per arm for `copy` and 102 per arm for `append`. No `sum` result is
claimed here.

See the [guest compiler measurements](../../docs/guest-capacity-audit.md#independent-sealed-staged-compiler-arena-checks)
for the distinct probe revisions and compiler pins. These historical
measurements leave the current toolchain, physical allocation and
deployment checks open.
