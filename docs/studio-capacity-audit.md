# WATT Studio capacity audit

[WATT-070](../CHANGELOG.md) · Source review at `694abc4`. This extends the
[resource inventory](resource-boundaries.md#initial-inventory) along the
Worker request path. The revisions below identify the introduction of a
check or a change to its scope. Git records `nor-agent` as the author of
each. They establish what the code enforces. The cost and the reason to
choose each number still require measurements.

The figures below are fixed in the Worker or runtime unless a setting is
named. The [operator settings](../studio/site/worker/policy.mjs#L10) apply
to fresh instances. A larger grant at one stage leaves every other check
in force. Treat deployment quotas as explicit public service policy.
Retain existing protections until an operator policy passes review. In
general-purpose local builds, optional accounting should be off by default
or use the actual supported maximum if a number is required. Keep ABI,
allocation, pointer, ownership and representation checks in either mode.

## Program memory checks on 29 December 2026

The [operator setting](../studio/README.md#program-memory-grant) controls
the [aggregate allowance](../studio/runtime/src/lib.rs#L330) in each
fresh program store. Without it the store starts with 8 MiB. The
private tool store still has 16 MiB. A configuration that requires the
setter fails before use if the runtime lacks it.

In `c34a1a6` the [interpreter checks](../tests/studio-io/program-memory.mjs)
tested 127, 128, 129 and 160 pages with the default and with the exact
initial byte count minus one, at the boundary and plus one. They also
checked target and suite allocations, growth, fresh stores after denial,
evaluation, profiling, benchmarking and the separate private tool budget.
On both the UI shell and MCP, growing from zero by one page returned
`-1` with 65,535 bytes available and `0` with 65,536 or 65,537.
A client could not raise the host allowance. The test runs covered all 46
interpreter cases and 183 Worker cases. These tests verify the effective limits.
A cost comparison and deployment review remain separate.

## Request and workspace

| Resource and origin | What consumes it and where work stops |
| --- | --- |
| [Request body](../studio/site/worker/service.mjs#L296) · `5404172`, `1ade02b` | The Worker cancels the stream above 2,000,000 bytes. After JSON decoding it returns HTTP 413 above 400,000 bytes except for browser install and source write, and MCP `write_source`. Count the whole encoded request, including escapes. |
| [Reservations](../studio/site/worker/access.mjs#L40) · `5404172` | Fixed minute and day windows regulate work admitted across requests. Compute allows 20 per owner and 180 site-wide per minute, 500 and 5,000 per day. General operations allow 90 and 900 per minute, 3,000 and 30,000 per day. [Shell dispatch](../studio/site/worker/shell.mjs#L377) can reserve compute separately. A failed operation does not refund earlier reservations. These counts do not measure CPU time. |
| [Saved revision](../studio/site/worker/disk.mjs#L363) · `1ade02b`, split storage `208b957` | The legacy single-row charge survives splitting payloads into rows. Count UTF-8 JSON for sources, directories, artifacts and pinned tools [including separators](../studio/site/worker/disk.mjs#L310), plus owner bytes and 16 bytes. The cap is 2,000,000 bytes. A [text field](../studio/site/worker/disk.mjs#L37) can pass the raw size check yet fail commit. The same change removed the old workspace file and directory counts. [Install](../studio/site/worker/disk.mjs#L477) also budgets each new parent path plus three bytes before encoding. |
| [Repeated Wasm](../studio/site/worker/disk.mjs#L65) · `5494fda` | Direct references can save up to 128 KiB of repeated base64 text per revision. Excess copies are stored in full and pay the disk charge. [Restoring](../studio/site/worker/disk.mjs#L204) rejects excess or chained references. The charge uses the encoded string length. |
| [Command](../studio/site/worker/shell.mjs#L33) · `2d12423`, [paths](../studio/site/worker/disk.mjs#L45) and [call](../studio/site/worker/disk.mjs#L550) · `5404172` | One shell line allows 3,583 UTF-8 bytes. Workspace paths allow 128 ASCII characters. The direct call string allows 256 UTF-16 code units. [REPL input](../studio/site/worker/service.mjs#L218) and each [query option](../studio/site/worker/disk.mjs#L529) allow 3,500 UTF-8 bytes (`b6bb1b3`, `5494fda`). Check both argument rejection and subsequent frame construction. |
| [Import traversal](../studio/site/worker/shell.mjs#L231) · `e42c9f3`, [index](../studio/site/worker/index-sources.mjs#L118) · `2eb5744` | Query preparation stops above 64 distinct sources including the entry. Indexing sums UTF-8 records up to 4 MiB before joining. The bundled JSON joiner can combine many private results. Each private invocation must still fit its own frames. A byte-identical private source tool can use the [metadata protocol](../bootstrap/mvp2.md#L326) to omit a second copy of the input. The host checks both records against the selected path, SHA-256 and UTF-8 length, restores the exact source and charges the full JSON size. Older tools keep their original protocol. |
| [Source selection](../studio/site/worker/agent.mjs#L37) · `ab500bf`, `72f440f`, `316eda3` | Drafts accept up to eight library selections. The [index check](../studio/site/worker/agent.mjs#L81) measures 8,192 UTF-16 code units even though the message says KiB. Count the encoded prompt separately. The [retry loop](../studio/site/worker/agent.mjs#L95) defaults to one turn and accepts 1–32. Use scripted replies only. |

## Transfers and host work

The [direct adapter](../studio/site/worker/wasm.mjs#L63) runs bundled
commands (`5404172`). Since `2d12423`, each file write allocates the new total length and
copies the previous contents. Stream chunks accumulate separately.
Measure repeated small writes as well as a single write of the same size.
The private interpreter's transfer counter does not cover this path.

- **Inputs.** [Program invocation](../studio/site/worker/wasm.mjs#L191)
  (`5404172`) counts the binary, optional suite and either encoded call or
  coverage copy together. [Private commands submitted by the Worker](../studio/site/worker/wasm.mjs#L251)
  (`177d4f8`) instead pay four bytes per field plus its payload, including
  code, stdin, arguments, grants and file pairs. Both stop above 1 MiB
  before execution. [Private code](../studio/runtime/src/candidate.rs#L478)
  has a separate 128 KiB check and at most 64 arguments. A pinned shell
  [launch](../studio/runtime/src/candidate.rs#L196) has 1–64 words and
  3,584 bytes including NULs. The 16,384-byte check applies to the launch
  list **before** appending the next two-byte header and words. The
  [trusted plan](../studio/site/worker/toolset.mjs#L67) still controls dispatch.
- **Outputs.** The private output path count defaults to two in the
  interpreter (`177d4f8`). Compiler, file utility and library roles allow
  three (`1ab8fb4`), 64 (`467d98b`) and 128 (`f4a33dd`) respectively.
  The host supplies the exact paths. Ordinary tools can hold
  [one reader and one writer](../studio/runtime/src/candidate.rs#L337) at once.
  [Packing](../studio/runtime/src/candidate.rs#L626)
  checks 1 MiB including four bytes per output, log and launch field.
  Isolated WASI (`fd4afbf`), mounted WASI (`5e57f9c`) and read-only reports
  (`79e2617`) instead pay nine bytes plus stdout and stderr. Only a
  successful mount can append changes, each costing eight bytes plus
  path and data. A stream or file can fit alone and fail packing.
  [Verified catalog export](resource-boundaries.md#trusted-library-transfer)
  is a separate path.
- **Display.** [Program verdicts](../studio/runtime/src/lib.rs#L765) use
  a growing string (`5404172`), outside private result framing.
  [Compiler detail](../studio/site/worker/shell.mjs#L16) over 1,024 UTF-8
  bytes falls back to a generic message (`dae4190`). The
  [shell error handler](../studio/site/worker/shell.mjs#L803) takes the
  first 600 UTF-16 code units (`2d12423`). Check truncation with non-ASCII
  names separately from a rejected transfer.
- **Charges.** Each [memory access through the adapter](../studio/runtime/src/candidate.rs#L81)
  debits 1,024 units of the 8 MiB allowance (`177d4f8`). After checking
  one vector, [ordinary reads](../studio/runtime/src/candidate.rs#L156)
  charge bytes returned, writes charge bytes requested and
  [argument copies](../studio/runtime/src/candidate.rs#L227) charge the
  terminated strings. A zero-byte transfer still pays for access.
  [Mounted file transfers](../studio/runtime/src/candidate.rs#L116)
  charge the requested length even on short reads or a missing descriptor.
  [Mounted opens](../studio/runtime/src/candidate.rs#L272) add 32 units per
  file and directory before lookup, including unsuccessful searches
  (`5e57f9c`). Exhaustion aborts the command. These units are neither a
  physical copy count nor a general host-call counter.
- **Mounts.** [WASI stdin](../studio/site/worker/shell.mjs#L328) stops
  above 64 KiB (`fd4afbf`). The [image reader](../studio/site/worker/mount.mjs#L38)
  checks 1,024 files and 1,024 directories separately, with 512 UTF-8
  bytes per name (`3064872`). The [mounted interpreter](../studio/runtime/src/candidate.rs#L512)
  enforces both counts and has 64 descriptor slots (`5e57f9c`).
  [File growth](../studio/runtime/src/candidate.rs#L128) stops at 1 MiB.
  Publication still requires a successful exit and a valid revision.

## Execution and intermediate storage

| Operation and origin | Independent budget or representation |
| --- | --- |
| [Tool execution](../studio/runtime/src/candidate.rs#L563) · `177d4f8`, `f4a33dd`, `fd4afbf`, `5e57f9c`, `79e2617` | Compiler, source, library and report roles get up to 200 million fuel. Shell, file tools and both WASI modes get 10 million. Each execution creates its own I/O counter. The editor deducts nested compiler and source execution from one shared allowance [even when `_start` fails](../studio/runtime/src/candidate.rs#L595) (`414c282`, `e2811d9`). |
| [Field sessions](../studio/runtime/src/editor.rs#L138) · `ef7ec3a`, `414c282` | The [driver](../studio/runtime/src/editor.rs#L27) has 200 million fuel, the [edit module](../src/host/loader/editor/bridge.rs#L240) one million and the nested queries a separate shared 200 million. [Proposal extraction](../src/host/loader/editor/bridge.rs#L148) checks 256 edits, 64 KiB per ID, old value or replacement and 4 MiB total before JSON encoding. The [outer result](../studio/runtime/src/candidate.rs#L460) leaves only 1 MiB minus eight bytes for JSON. |
| [Language server](../studio/runtime/src/editor.rs#L168) · `5cd0477`, `41348a2`, `59827f6` | Up to [128 saved paths](../studio/runtime/src/candidate.rs#L435) share the input frame with the drivers and transcript. The operator's per-message body maximum of 8 MiB cannot enlarge that frame. All responses together share 1 MiB minus eight bytes. The [decoder](../src/host/loader/editor/protocol.rs#L506) gets one billion fuel per session, distinct from driver and nested allowances of 200 million each. [Dependency preparation](../src/host/loader/editor/protocol.rs#L303) checks 63 dependencies and 8 MiB of expanded dependencies (`5a791a0`). |
| [Tests and coverage](../studio/runtime/src/lib.rs#L774) · `ab500bf`, `c8e2ae4`, `d4382d8` | A fresh instance per case retains the remaining run fuel. Each [coverage replay](../studio/runtime/src/lib.rs#L252) starts a separate run, admits up to 16,384 line probes and subtracts one unit per probe per case before host reads. [Trap metadata](../studio/runtime/src/lib.rs#L98) stops at 1,024 names. Both test and trap names stop at 512 bytes even if `WATT_TEST_CASES` permits more exports. [Expression evaluation](../studio/runtime/src/lib.rs#L660) uses one million fuel (`b6bb1b3`). |
| [Benchmark](../studio/runtime/src/benchmark.rs#L27) · `3590e30` | Target and harness share [1 MiB](../studio/site/worker/benchmark.mjs#L61). Up to 32 cases share two million fuel across validation calls, warmups and samples. The bundled meter independently checks the requested workload. The [v2 report check](../studio/site/worker/benchmark-v2.mjs#L123) reserves space for the rows and checks the final UTF-8 length against 2,000,000 bytes even for stdout. Saving also requires space on the disk. Text-only comparisons retain no new row history. |
| [Profile](../studio/runtime/src/lib.rs#L439) · `b9d4002`, `fc5d4dc` | Each plain, instrumented or sampled run accepts 1–100 iterations sharing two million fuel and [1 MiB of input](../studio/site/worker/pprof.mjs#L28) including the export name. A [64-event pause](../studio/runtime/src/lib.rs#L312) resumes without replenishment. The [Worker](../studio/site/worker/pprof.mjs#L38) checks the last event of each full batch against a 200 µs interval and retains up to 4,096 stacks. This sampling schedule supplies no CPU deadline. |
| [Location decoding](../studio/site/worker/pprof.mjs#L4) · `7daea97`, [pprof packing](../studio/site/worker/pprof.mjs#L161) · `eb49d9e` | Each adapter uses a 2 MiB input view and reads output starting at byte 2,097,152. Packing needs 32 bytes per site, four per function ID, four per stack length and frame, and length-prefixed UTF-8 labels. Count before comparing to the view size. Preserve bounds failures and prior reports. |

## Evidence still needed

Start with the existing [quota](../studio/test.mjs#L504),
[storage](../studio/test.mjs#L4672), [mount](../studio/test.mjs#L1317),
[EOF accounting](../studio/runtime/src/tests.rs#L582),
[editor](../studio/test.mjs#L5101) and [profile](../studio/test.mjs#L1926)
fixtures. These are starting points for the following checks, which this
source review did not run.

1. For each boundary vary one quantity just below, at and just above it.
   Include escaped and multibyte names, repeated binaries, a workspace
   with many small files, nested imports and a late mount conflict. Record
   the first rejecting layer. Use a direct adapter fixture when an outer
   frame prevents reaching an inner guard. Compare bundled and pinned
   builds, successful growth, suite replay, field edits and saved profiles.
2. In an isolated harness with an independent timeout, try a compute loop,
   empty writes, repeated EOF and failed opens, descriptor exhaustion,
   failed child queries and repeated trace pauses. Record which debit or
   guard stops each case. Check unchanged prior files, reports, revision,
   another owner's workspace and a fresh successful invocation. Test the
   minute and day rollovers with a controlled clock.
3. Follow the [paired measurement procedure](resource-boundaries.md#measurement-record-required-for-each-proposed-change)
   before proposing a policy change. Match status, diagnostics, result
   values, checksums, generated bytes and disk changes between modes.
   Separate clock-dependent fields. Measure CPU and wall time, allocations,
   copied bytes, peak RSS and calls per second by role. Include parsing,
   preparation, transfer, packing and publication outside guest execution.
   Compare optional accounting on and off only in the isolated harness.
   Retain identical probes and document unavailable counters. No service
   quota follows from this review alone.

## Staged nested editor query failure and recovery

The [offline role 8 probe](../tests/studio-io/README.md#staged-editor-nested-query-recovery)
sent three requests in one open document on stage `07fa0d1`. The
[nested compiler invocation](../studio/runtime/src/editor.rs#L108)
includes four NUL terminators. A 3,584-byte argument vector reached
record lookup and returned `unknown record`. One extra byte yielded
`record layout failed`. Both errors carried JSON-RPC code −32602.

The next valid request returned the open document's `value` field at
offset zero. Its result matched both fresh controls. The saved document
had a different field and retained its original digest. No session
proposed writes or launched a child. This demonstrates synchronous
recovery. Cancellation during a running request remains unverified.
