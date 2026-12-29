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
`linked-tokens`, `stack`, `type-only`, `encoded-data`, `escaped-label` or
`specialization`. Use a separate empty directory for each scope.
The pin is a label. Compare the compiler digest and any native CLI
digest in the header with the approved inputs before accepting a result.
The probe checks the actual status, source/previous output
identity, independent V8 validation and a fresh successful recovery.
The small accepted fixtures also execute their exported function;
the giant operand-stack fixture is validated without unnecessarily
executing it. Flat control syntax isolates the semantic frame limit
from lexical nesting. Linked source padding and the generated token
count separately reach their respective aggregate guards. The stack
probe uses 126-result calls to reach 65,536 values without first
exhausting tokens or encoded section size.

The [additional measurements](../../docs/guest-capacity-audit.md#additional-staged-compiler-measurements)
use four independent scopes. `type-only` checks sequential dependencies
and a later runtime link. `encoded-data` decodes the emitted section
and checks the initialized memory. `escaped-label` checks all three
outputs across rejection and recovery. `specialization` varies the
number of private template copies at a fixed source size and token count.

For the optional native raw-WAT control, pass a separately verified
native CLI path as the fifth argument with `signature` or `encoded-data`.
The one-case `stack-native` scope requires this path. This distinguishes
the guest's fixed arena from the host's supported Wasm representation. Retain all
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

## Historical native Wasmi allocator observations

The separate native report at `65d7214` used Rust 1.98.1 and a debug
Wasmi 0.46.0 dependency. It compared aggregate byte accounting enabled
and disabled in an isolated process. The [copy](../multi-memory/pair.wat.txt)
and [append](../multi-memory/accounting/append.wat.txt) workloads each
made 100 calls per process. Four alternating pairs per workload in each
diagnostic produced matching results and remaining fuel of 1,999,400
for copy and 1,692,000 for append.

The jemalloc 5.4.0 observations used native probe `91cf003c…` and library
`cad50d17f…` with one arena and the thread cache disabled. They reported
179 allocation requests per process for copy and 118 for append in both
modes. A separate observer recorded requests
to Rust's system allocator by phase. Enabling accounting added 32 requested
bytes during instantiation in both workloads. The 100 calls requested
1,568 new bytes in three allocations in either mode. Copy had no
reallocations. Append had seven on calls 1, 2, 4, 8, 16, 32 and 64,
with 8,323,072 bytes of previous layouts and 16,646,144 bytes of new
layouts in total.

The [historical receipts](../../docs/resource-boundaries.md#historical-capacity-receipts)
cover different allocators and scopes. They do not measure physical copies,
peak RSS, timing or the behavior of the staged wasm32 interpreter.
The original native observers are outside this checkout.

## Offline Worker allocator observations

The [paired driver](runtime-allocation-audit.mjs) compares an ordinary
wasm32 runtime with a separately supplied diagnostic binary. This checkout
ships neither that binary nor its allocator override. The ordinary runtime
has no observer export. Keep the two binaries separate from deployment,
ordinary staging and coverage.

For a replay, first verify the approved manifest and digests of the
ordinary stage, its compiler, Worker adapter and policy, and the external
observer. The pin argument labels the run. The driver logs hashes but does
not authenticate the stage or the JavaScript it imports. Use a fresh
Node.js 24 process for each workload. The diagnostic temporarily wraps
typed array and text operations and restores the original descriptors
before the next trial.

```sh
for workload in stream append; do
  timeout -k 2s 25s node tests/studio-io/runtime-allocation-audit.mjs \
    "$PLAIN_STAGE" "$VERIFIED_BASE_PIN" "$AUDIT_RUNTIME" "$workload" \
    > "$EMPTY_PRIVATE_DIR/$workload.runtime-allocations.jsonl" || exit 1
done
```

The driver requires zero imports in both runtimes and exactly one
additional function export, `watt_allocation_audit_counter`, in the
diagnostic. Each scenario alternates the order of the two runtimes across
four pairs of fresh instances. The driver checks results, visible JavaScript
operations and repeatable fuel in the diagnostic arm. The ordinary arm
cannot report remaining fuel. Its value is recorded as `null`.

### Historical observations on 29 December 2026

The report at `ca06c14f` records a separate instrumented build from
`2cb623e` and an ordinary runtime from `5c88722` (`72e6314f…`).
Both used compiler `2f39fd23…`, adapter `be50d639…` and policy `5092b59b…`.
The instrumented runtime SHA-256 was
`9d79167403746524000a6bec486a7a38052aea8fb43329169bca0d7e3ecd8469`.
The recorded Node.js 24.24.0 run passed 20 pairs across 40 instances.
These measurements apply only to those inputs. The later memory64
source compiler requires a separate comparison.

The counters describe logical Rust allocator requests and selected
explicit copies. The initial 19 outer pages grew to 20 in `prepare`,
which requested 1,600 bytes for stream or 174 bytes for append.
The following counts cover the subsequent call. Peaks are cumulative
from the start of each fresh instance.

| Actual `candidate` or `execute` phase | Stream 1 write | Stream 16 writes | Append default or exact limit | Append one byte below |
| --- | ---: | ---: | ---: | ---: |
| Rust alloc calls | 155 | 155 | 89 | 89 |
| Alloc requested bytes | 1,145,088 | 1,129,728 | 138,913 | 138,913 |
| Realloc calls | 60 | 64 | 18 | 18 |
| Realloc new requested bytes | 56,308 | 87,028 | 16,646,488 | 16,646,488 |
| Realloc with changed address | 25 | 25 | 9 | 9 |
| Prior layout bytes for changed addresses | 2,184 | 2,184 | 8,323,168 | 8,323,168 |
| Peak live requested bytes (since fresh instance) | 1,146,070 | 1,146,070 | 8,460,172 | 8,460,173 |
| Outer pages, before / after | 20 / 38 | 20 / 38 | 20 / 283 | 20 / 283 |
| Final instrumented guest fuel | 9,999,709 | 9,999,769 | 1,691,498 | 1,694,566 |

The [stream input](transfer.wat.txt) emitted 16,384 identical bytes
through one write or sixteen writes. Four frame fields accounted for
1,584 bytes. Explicit I/O copies increased from 2 to 17 calls for the
same 17,408 bytes. Both result frames were 16,393 bytes. The JavaScript
observations matched across those workloads. A change of address on
reallocation does not establish how many bytes the host physically copied.

The [append workload](../multi-memory/accounting/append.wat.txt) attempts
up to 100 operations in one invocation. It returned 100 under the default
grant and at 6,684,672 bytes, and −1 one byte below the boundary. The
wrapper returns −1 on the first unexpected value without reporting
which iteration produced it. All three cases reached 283 outer pages.

Reported SHA-256 digests for independent review

- Evidence manifest `fc3dd05524ed490b914a77d5437cc1344ac665ec99982fca415ebce4c05dd7ab`
- Stream JSONL `d1fdb41d0a1d3ee662064b87492936e533ec36c007eef95efb0dc31ebd53806b`
- Append JSONL `9963e9fa0834fbdb6634063da171e95a5e0c7683914ae0c1f47b33ef4ab35383`

These records leave physical copy volume, allocator overhead, RSS,
timing comparisons and the cost of disabling accounting open. They do
not justify changing a grant or deploying the observer.

## Sealed shell and library transport boundaries

Use an owner-approved, read-only stage and its independently verified
full revision for both probes below. Keep the directory unchanged for
the entire run. The editor probe imports JavaScript from that directory.
Never use a request-supplied path, module or manifest. The drivers compare
the revision and selected files with the local manifest. The caller must
first authenticate the manifest and verify the stage against it.

For the 29 December 2026 measurements the stage revision was
`07fa0d143f327d9dcb1e1e48daf7d98e55c8c1e99fdb775e03985bbda0fbbb1d`.
Review matched the retained `local-stage.json` against SHA-256
`c15ae3ddcd4d05889f74380b2c6957264786afc66c695c79953f8567c26eff20`
and checked all 64 input sizes and hashes, including the ten generated
files. The imported `worker/wasm.mjs` and `worker/policy.mjs` also
matched the Git sources at that revision. Use Node.js 24 and a fresh
private output directory. Keep stderr and check exit status and the
final pass record before using any partial results.

```sh
for scope in library shell source; do
  timeout -k 2s 25s node tests/studio-io/tool-boundary-recovery.mjs \
    "$VERIFIED_STAGE" "$VERIFIED_STAGE_PIN" "$scope" \
    > "$EMPTY_PRIVATE_DIR/$scope.jsonl" 2> "$EMPTY_PRIVATE_DIR/$scope.stderr" || exit 1
done
```

The [transport probe](tool-boundary-recovery.mjs) instantiates the
actual tool modules with bounded synthetic WASI imports. See the
[boundary table](../../docs/guest-capacity-audit.md#measured-command-and-source-limits)
for the accepted and rejected sizes. The 15 library cases covered
optional LF, a truncated catalog, a UTF-8 path and the 15-byte source
returned by `show`. Excess argv bytes failed before argument copying
or reading stdin.

The 15 shell cases checked direct and interactive input, including a
quoted UTF-8 word and an empty word. Invalid input launched nothing.
When the callback returned 7, the shell propagated it after reading
only the first 18 of 33 bytes. The next fresh instance succeeded.
The callback recorded arguments without running a child. Real rollback
and catalog authority have separate checks in
[WATTLE](../environment.rs#L1341) and [Studio](../../studio/test.mjs#L3659).

### Source-tool scratch and transport recovery

The 14 `source` cases ran `query draft.watt --stdin --format source`.
The probe varied input size, syntax nodes, comment records and nesting
independently. Each first excess returned status 2 with
`Source tool capacity exceeded.` and empty stdout. Each successful
response matched stdin byte for byte. The library and source probes
also tested a zero-progress write and fresh recovery.

## Staged editor nested query recovery

Run the [editor probe](editor-query-recovery.mjs) with the same trusted
stage. It checks generated Wasm digests under `files` and both JavaScript
sizes and digests under `inputs` before importing the adapter and policy.

```sh
timeout -k 2s 25s node tests/studio-io/editor-query-recovery.mjs \
  "$VERIFIED_STAGE" "$VERIFIED_STAGE_PIN" \
  > "$EMPTY_PRIVATE_DIR/editor.jsonl" 2> "$EMPTY_PRIVATE_DIR/editor.stderr"
```

The [three role 8 sessions](../../docs/studio-capacity-audit.md#staged-nested-editor-query-failure-and-recovery)
used an open buffer with `value i32` and a saved snapshot with `other i64`.
The valid result digest matched across both fresh sessions and the
session with two denials. The two fresh response streams had SHA-256
`c26ef964b5aa152bd0e1fcbe55e5ca0b92ee107475328ca9788123e8404d1c2b`.
See also the [WATTLE workspace check](../environment.rs#L4715).
An earlier preflight looked for a JavaScript digest in `files` and
stopped before the first session. Its empty log contributes no cases.

### Recorded recovery inputs and results

The library and shell used the earlier `dc73af5` driver. The source
extension in `187387b` retained their case bodies. The editor used
`4230b5e`. Independent review checked all four raw records, including
input, output and launch digests for 44 requests and the three LSP
transcripts, error codes, result digests and saved snapshot. Elapsed
times exclude Node startup. The editor entry sums three session times.

| Scope | Cases | Elapsed, ms | SHA-256 of JSONL |
| --- | ---: | ---: | --- |
| Library | 15 | 771 | `834014a46ca49f759e6d970b2423decacabcbdd495a126e72cf1364e120811cb` |
| Shell | 15 | 62 | `e480dadbb01c463d86f19abc3c7c9afbfcead9a6666fa2823059e2e29f6dfde8` |
| Source | 14 | 558 | `69536e32486b46700c7b73070ea2b0f32430fd2d2cf18de22eabd9162ff8ad04` |
| Editor | 3 | 729 | `1cc559136d1f2eeb936b0f5b67348bcb4ebaea5d8a80a6ad77ba433d350e4384` |

| Input | SHA-256 |
| --- | --- |
| Library and shell driver | `6e77f69e5210011265926b75bb7fadee7c49d3de6f9c73b372d259ae686f5af5` |
| Source driver | `896d72c9dcfba58f0766f463bd7f53f877f8ce0f9565013ad55852d454001816` |
| Editor driver | `d3d45e14a967432b5f7b64c389d84c42f1af6160f40cd0eae3a43fc23d94803e` |
| Library | `21d6e766432188b1ec39015cba29e8c75dbde9d49739048dd2f2f697c62bb6ce` |
| Shell | `cc575ac07953ef7f8815d3149c2b8c605bd949bc380aace05b58eff25edff9b2` |
| Source | `6adc35e460408ad3e8216928ca4fc2b25314d9f018b59a8f1974a0513b9ba20f` |
| Editor | `185a50f5c718cb0575874ecc5bbb36414f1c44faf7c9a7285e233d05c77ac7ac` |
| Compiler | `2f39fd230f08b1dc12a1040161813b594270d5966377c540138c58d09368b4a6` |
| Runtime | `843776fae3b6897651ef7a2ac115879611807ebc0a566c32ce49226ab62a3730` |
| Adapter | `be50d639a98f4ba6d021d9e6f717cc64d79728c65c37a404e8b67eb1517e070a` |
| Policy | `5092b59bbe6d13eee659e0fa98405f20165a5b85efc85ed5475eee6869a4cf08` |

## Reproducing the scalar compiler checks

For the [paired scalar checks](../../docs/guest-capacity-audit.md#compiler-capacity-after-the-typed-reference-changes)
use the command under [sealed guest compiler capacity](#sealed-guest-compiler-capacity)
with pin `8b5018f9c6f5e9f51a44ed43e42bc2c19bff832b475a91da796af1124855e870`.
Verify the [inputs](../../docs/resource-boundaries.md#compiler-capacity-receipts)
before running. For C1 and C3 separately, select `signature`, `stack`
and `encoded-data`. Pass the verified `8b5018f` native CLI only for C1
`signature`, C1 `encoded-data` and an additional C1 `stack-native` run.
Save stdout outside each scratch directory as `c1-SCOPE.jsonl` or
`c3-SCOPE.jsonl` and keep stderr separate. The records include elapsed
times. Compare the case outcomes and artifact digests across runs.

## Typed compiler page limits

The [portable driver](typed-compiler-pages.mjs) compares approved WASI
compiler modules from the [compiler capacity receipts](../../docs/resource-boundaries.md#compiler-capacity-receipts).
Set `C1` and `C3` to those verified files. Use Node.js 24.24.0 and
a new, empty private directory for `EMPTY_PRIVATE_DIR`. The process
limit applies to this invocation of Node. The driver preopens a
different private subdirectory for each compiler and page limit.

```sh
hash1=6139abb51f39d4a671919b8b9753a60e87049bfe6ba1c46ad9980b6a8cfd85ff
hash3=6092569a7973ba1c9bfb47aceab5f113703adc7d5067f517dcf51e1bda902917
for cap in 242 243 246 247 248 249; do
  timeout -k 2s 25s node --wasm-max-mem-pages="$cap" \
    tests/studio-io/typed-compiler-pages.mjs "$EMPTY_PRIVATE_DIR" \
    "$C1" "$hash1" "$C3" "$hash3" \
    > "$EMPTY_PRIVATE_DIR/$cap.jsonl" 2> "$EMPTY_PRIVATE_DIR/$cap.log" || exit 1
done
```

The [68 recorded calls](../../docs/guest-capacity-audit.md#typed-reference-allocation)
used the original `allocations.mjs` with six limits, two compiler
generations and four fixtures. The 20 denied requests each added a
scalar recovery. Expect 14 rows apiece at 242, 243 and 246 pages, 10 at
247 and eight apiece at 248 and 249. The portable version accepts explicit
paths and digests, reads the [same input](../typed-references/ordinary.txt)
relative to the driver, and checks count and cross-generation equality
in the process. The original run checked these separately. Both drivers
use the first two fixture lines, derive the non-nullable local from the
first, and use the same scalar control.

| Retained file | SHA-256 |
| --- | --- |
| `allocations.mjs` | `31431aa6dc3c7338b7d3bb028c40c325eabda5389b2d48d26df5c64c718c457a` |
| `ordinary.txt` | `359ffed843688479b18710e0a1f78fd62e70f9ea50402cdecc418f9ab339555b` |
| `242.jsonl` | `61baddec0aeff8ce0b5add41e6fc00d8ccea8d658bc876d4d438601f2b9a41ea` |
| `243.jsonl` | `e3aa9199df6003aa02d999d4c19ebcfd3b0a672cf3098b701e7d3208a56842a1` |
| `246.jsonl` | `6083e8f671d30a357100e26c257d248d6a36c314fb89ae566c14d9323ebbfe7c` |
| `247.jsonl` | `9812e2a0f2adbeb0dc5d970035c7af19bc965062499bb86da22481c1f1b5fa8c` |
| `248.jsonl` | `8734327fa21dfbd29084a72cfe00bbfb741c92233caceb15a8cf7616df63f0f0` |
| `249.jsonl` | `b586e3ddd09c639c82b5fce8f6a057447a2da0845b13e587864e95dc502f4744` |
| `manifest.sha256` | `e3c91d97e08fba8f99d03f6dacceb8c0d9a59b448305842d413e615911b2c598` |

## Source tool buffer boundaries

Use the [verified stage](#sealed-shell-and-library-transport-boundaries)
at `07fa0d1` and a fresh empty private directory. The [driver](borrowed.mjs)
checks the exact manifest and `worker/source.wasm` hashes before loading
the tool. Only a synthetic `draft.watt` is visible to the guest. The
WASI adapter limits each transfer to 257 bytes.

```sh
for scope in fmt names helpers escaped; do
  timeout -k 2s 30s node tests/studio-io/borrowed.mjs "$VERIFIED_STAGE" "$scope" \
    > "$EMPTY_PRIVATE_DIR/$scope.jsonl" 2> "$EMPTY_PRIVATE_DIR/$scope.err" || exit 1
done
```

Each JSONL file contains a header, four [boundary results](../../docs/guest-capacity-audit.md#formatter-names-and-expansion)
and a final success record. Check the process exit status as well.
Node.js 24.24.0 produced 12 successes, including four fresh recoveries,
and four expected guest denials. These 16 requests are additional to the
earlier 14 source queries. The `SHA256SUMS` digest identifies the original
inventory including timings and runner inputs. The individual JSONL
digests identify the results.

| Retained file | SHA-256 |
| --- | --- |
| `borrowed.mjs` | `21a78bc85ff356f5273255f86477ad02f107e838bd712f8c13e6a8b0237eb27e` |
| `fmt.jsonl` | `9ce5568bc0bfd3e403f83e57e34e79020b24a9a0b1574b3cfffb3e7e177f5b3e` |
| `names.jsonl` | `52f4c2fac275ebf9d9dde38616a840278a347f928623a76ab16dc4684c47c952` |
| `helpers.jsonl` | `cebcf8456c23ccc2fec845d8d5c719f131299119a7c6be63da9754a5990ccdfa` |
| `escaped.jsonl` | `b2dd92f79444fd378144dd8e39aa4eb4feac6834c45a7185fbd7f1437ae2c04c` |
| `SHA256SUMS` | `cd6be8e532017d8b95f6dcb6466433d300a1eaa3c68a5014313136698d36402b` |
