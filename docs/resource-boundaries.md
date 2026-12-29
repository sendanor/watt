# Resource boundaries and measurement

This is the audit and acceptance procedure for [WATT-070](../CHANGELOG.md).
The baseline below is revision `960459f`. The catalog comparison is a separate
change at `b5db8d3`. Neither the table nor a proposed setting grants a guest
additional resources.

## Classify a failure before changing a limit

1. Check the enabled WebAssembly profile and binary representation. For
   example, a memory32 address has 32 bits. The maximum addressable size is
   65,536 pages of 65,536 bytes. A module may declare a smaller maximum.
   Keep type checks, bounds traps, alignment rules and checked arithmetic.
2. Record the engine, allocator, address space and OS constraint. An
   allocation may fail below the representable maximum. Preserve the actual
   cause of that failure. A successful validation makes no reservation.
3. Identify the compiler data structure that ran out of space. Trace both
   the immediate buffer and the next object in linear memory. Bound writes
   before trying any growth. A full token table must produce a tool
   diagnostic without changing the meaning of legal WAT.
4. Identify any optional operating policy. General-purpose compiler and
   local runtime policies should be off unless requested, or set to the
   actual supported maximum where a numeric value is required. Public
   services must use explicit operator grants for untrusted workloads.
   Preserve current service protection until the replacement is tested.
   Reject malformed configuration. A request, module or nested command
   cannot enlarge a grant.

## Initial inventory

Follow each allocation through the [guest capacity audit](guest-capacity-audit.md)
and the [Studio request path](studio-capacity-audit.md). Treat the inventory
as one body of evidence. A caller and a callee may apply different limits
to the same request. The smaller effective limit depends on framing, copies
and encoding as well as payload size.

The original native ceilings came from `441c8eb`. Revision `b666acc` added
host configuration. In Studio, `5404172` established the program store
limits and 2,000,000 fuel. Later revisions isolated cases under a shared
allowance (`ab500bf`) and extracted shared instantiation (`b6bb1b3`).

Use `git blame 960459f -- PATH` and `git show COMMIT -- PATH` to distinguish
the introduction of a check from later moves. All revisions in this table
are by the Git author `nor-agent`. They document the mechanism and its
history. A finite loop test alone gives no basis for a particular number.

| Boundary and source | Baseline and configuration | What to verify |
| --- | --- | --- |
| [Native program store](../src/host.rs), `b666acc` | At `960459f` the defaults were 16 MiB and 10,000 elements. The [local host](../bootstrap/mvp2.md) now applies an additional size cap only when the operator sets `WATT_MEMORY_BYTES` or `WATT_TABLE_ELEMENTS`. Wasm and actual host constraints still apply. | Check initial memory and table sizes, successful and denied growth, explicit small grants and absent settings. Separate host representability from a configured limit. Include cache keys and replay. |
| [Studio program store](../studio/runtime/src/lib.rs), `b6bb1b3` | The original host allowed two memories of 8 MiB each. WATT-063 applies [one grant](../studio/runtime/src/program.rs) of [8 MiB by default](../studio/README.md#program-memory-grant) to all distinct memories of the program and its submitted suite, leaving the two-instance and two-table limits and 4,096 elements per table unchanged. Trusted tools use separate stores. | Compare 127, 128, 129 and 160 pages. Distinguish instantiation denial from a successful instance receiving a failed grow. Include aliases, failed reservations, a target and its suite. |
| [Private interpreter](../studio/runtime/src/candidate.rs), `177d4f8` | The tool store has 16 MiB, 4,096 table elements and one instance, table and memory. Ordinary input and output frames are each 1 MiB. The 8 MiB I/O allowance includes a 1,024-byte charge per memory access through the adapter plus the transfer charges. | Exercise a real compiler, shell, large source tree and empty I/O loops. Check pointer validation, path ownership, total call charges, partial writes and rollback independently. |
| [Editor](../studio/runtime/src/editor.rs), `ef7ec3a` | The editor store uses 16 MiB and 4,096 table elements. It sets fuel at the interpreter boundary. | Separate the editor store from its shared nested query allowance. Test repeated failing child calls, cancellation and another owner starting a clean session. |
| [Suite execution](../studio/runtime/src/lib.rs), `ab500bf` | A suite starts with 2,000,000 fuel. Tool roles use different grants. | Test useful long runs, endless computation, a trap, a pause and resume, and a fresh invocation. Record fuel by role, including nested work. |
| [Worker environment](../studio/site/worker/policy.mjs), `3231afd`, `fdd45a2`, `6ce8bff`, `09b3665`, `8c1839e` | The operator can set `WATT_TEST_CASES`, `WATT_LINT_DIAGNOSTICS`, `WATT_EXPLAIN_BYTES`, `WATT_EXPLAIN_REPLY_BYTES`, `WATT_LSP_HEADER_BYTES` and `WATT_LSP_BODY_BYTES`. | Check omitted, malformed, zero, last accepted and first rejected values. Trace each setting through the Worker and its fresh interpreter, including the distinction between explanations and response bytes. |

### Compiler and tool capacities

Inventory the [compiler](../bootstrap/compiler.watt) source area (983,039
bytes), token area (131,069 entries), symbols, nesting, section buffers,
reports and output arenas. Check offsets against the following region before
proposing a growable representation. Extend the inventory to source tools,
editor, measurement, library, shell, disk and host adapters. For every
boundary record the original revision, unit, consumer, configuration owner,
default, effective maximum and failure behavior. Identify any coupled
pointer, length, alignment and index encoding. Use the existing
[capacity checks](../scripts/check-capacity.mjs) and test the last valid
allocation as well as clean failure at the next size. Do not remove a guard
while a fixed layout still depends on it.

### Trusted library transfer

The [reader](../bootstrap/library.watt) accepts 4 MiB. The
[Studio contract](../studio/README.md) confines the separate catalog to the
bundled data. A pinned export that exceeds the ordinary frame compares
against previously read bytes and one LF. The host still charges for the
read, calls and LF. Include the CPU time of the comparison. Before considering
a simpler implementation, compare both routes with public and pinned tools,
malformed and incomplete output, denied paths and a late installation
conflict. Keep the existing proof until a replacement has independent QA.

## Scope of the review

Use the same measurements for the [compiler diagnostics proposal](../BACKLOG.md#watt-014--compiler-limits),
[host comparisons](../BACKLOG.md#watt-015--budget-parity),
[reference tables](../BACKLOG.md#watt-016--resource-inventory) and
[adjustable arenas](../BACKLOG.md#watt-017--adjustable-arenas).
WATT-070 owns the inventory and the measured review. Keep decisions about
a new diagnostic format, identical grants across hosts, a public reference
format or new arena configuration separate. This audit introduces none of them.

## Measurement record required for each proposed change

Use the same revision, build profile, host, resources, inputs, validation and
expected outputs for the two policy modes. Separate cold creation from
steady execution. Record hashes, compiler generation, command, repetitions
and ordering. Interleave paired measurements. Report wall and process CPU
time, median and p95, peak resident memory, allocations, copied bytes and
calls per second. Identify the counter source and state any unavailable
measurement. Avoid per-call accounting in the disabled path. Diagnostic
counters for the experiment must be identical in both modes.

Run a representative valid program, a real tool invocation, sizes just below,
at and above each boundary, and failures with no progress. Use an independent
supervisor for hostile loops even when evaluating a disabled policy. Prove
that recovery leaves prior output and other owners' data intact. Check a
fresh invocation after denial. Compare explicit public grants separately
from local behavior. Retain all ordinary correctness checks. Report the
observed trade-off and the basis for any service setting before changing
deployment policy.

## Native program memory cost on 29 December 2026

At `fbffe00`, ten pairs of fresh native processes per workload compared
an unset `WATT_MEMORY_BYTES` with an explicit aggregate grant. The
[limiter](../src/host/aggregate.rs) delegates to the engine when the
option is unset. Each process still validates, compiles, instantiates and
runs the program twice, first without probes and then with counters.
All 30 pairs matched in every report field except timing, including the
module hashes, ordered results, instruction sites and growth. The paired
wall-time differences had mixed signs across workloads. These observations
do not establish a consistent slowdown or a free check.

Use the locked debug build, a single CPU and the same CLI for both modes.
The measured CLI SHA-256 was
`3ba443dc5b4d14962992be5024b471de82c33c559c47adb305dd957c7f4a3032`.
Start with the cache, memory, table and profile fuel overrides unset.
Alternate the order of the two commands on each pair. The example uses
the [append fixture](../tests/multi-memory/accounting/append.wat.txt).
Run it from the workspace root. If the fixture is outside the workspace,
pass its parent with `--root` to both calls.

```sh
input=tests/multi-memory/accounting/append.wat.txt
target/debug/watt profile "$input" --iterations 100 --no-sampling --json
WATT_MEMORY_BYTES=6684672 target/debug/watt profile "$input" --iterations 100 --no-sampling --json
```

| Input | Calls per pass | Grant in bytes | Expected result per pass |
| --- | ---: | ---: | --- |
| [Copy](../tests/multi-memory/pair.wat.txt) | 100 | 131072 | 100 copies of two bytes, each returning 42 |
| Append | 100 | 6684672 | 100 growths, each copying one filled page and returning the prior size from 1 through 100 |
| [Sum](../examples/measure/profile.watt) | 4 | 327680 | Four pages grown, each call returning 1784293664 |

Each table cell below gives the unset measurement followed by the explicit
grant measurement. Wall and process CPU times are medians in milliseconds
for the whole command. With ten observations the nearest-rank p95 is the
maximum. Call rates use only the median uninstrumented call time from the
report, excluding compilation and instantiation.

| Input | Wall | Wall p95 | CPU | CPU p95 | Calls per second |
| --- | ---: | ---: | ---: | ---: | ---: |
| Copy | 82.687 / 83.771 | 90.110 / 97.021 | 81.292 / 82.351 | 88.803 / 94.946 | 378654 / 415653 |
| Append | 39.207 / 38.622 | 42.999 / 42.673 | 38.437 / 37.760 | 42.294 / 41.860 | 29145 / 28912 |
| Sum | 59.144 / 58.922 | 61.930 / 59.901 | 58.464 / 58.023 | 61.015 / 59.196 | 544 / 547 |

Subtracting the unset time from the explicit time **within each pair**
gave median wall differences of −0.021 ms for copy, +0.588 ms for append
and −0.235 ms for sum. In the append case the 100 uninstrumented calls
took a median of 3.431 and 3.459 ms. The two initial pages and 100 growing
pages fit exactly. At 6684671 bytes the last grow returned −1 after 99
successful appends. Fresh runs at 6684672 and 6684673 both returned 100.

The original process high-water mark included the parent reading the
executable. Discard that metric. Two separate pairs per input streamed
the digest and sampled the child's Linux `VmHWM` at 1 ms intervals. All
12 reports still matched. Observed peak ranges in KiB were 27608–27636
and 27724–27876 for copy, 33456–33916 and 33596–33760 for append, and
27572–27636 and 27312–27400 for sum. Short peaks can fall between samples.
The copy counts above describe guest instructions with known lengths.
The next experiment measures host allocation requests separately.

## Native growth accounting

At `badfe1d`, a diagnostic copy recorded the arguments and results of
[the aggregate limiter](../src/host/aggregate.rs) after each decision.
The fixtures, iteration counts and caps were the same as above. Each
profile command makes a plain pass and an instrumented pass. Both passes
start with fresh memories. The callback count includes initial allocations.

| Input | Callbacks per command, either mode | Guest bytes copied per pass | Allocation requests, unset / explicit |
| --- | ---: | ---: | ---: |
| Copy | 4 | 200 | 14,223 / 14,225 |
| Append | 204 | 6,553,600 | 4,846 / 4,848 |
| Sum | 10 | 0 | 5,403 / 5,405 |

The callback trace contains 436 requests across both settings and all three
inputs. Every request increased the desired size by one page. Only the
explicit grant recorded a reservation. The copy column counts successful
`memory.copy` operations with known lengths. It excludes fills, scalar
loads and stores, allocator activity and OS page management.

For the last column, run the ordinary CLI under jemalloc 5.4.0 with
`MALLOC_CONF=tcache:false,narenas:1,stats_print:true,stats_print_opts:Jbdmlx`
and its supplied `jemalloc.sh` launcher. Sum the small and large
`nrequests` for the single arena in the exit statistics. Four alternating
pairs per input returned identical reports apart from timing. All 12 pairs
had two extra allocation requests per **process** with the grant enabled,
even though callback counts varied. These totals include startup, parsing
and report generation. They cannot identify the allocating call site or
measure physical copies. Keep allocator substitution out of time comparisons.

At `fc07583` a store without a grant delegates to the engine before
clearing the undo slot. Its grant never changes in place. The enabled path
still clears the previous reservation before checking the next request.
Inspection of the original and revised limiter in isolation with rustc
1.98.1, LLVM 21.1.8 and optimization level zero confirmed that the
zero store moved inside the enabled branch. Neither version of the callback
directly allocates heap storage or copies a linear memory payload. Engine
allocation and error reporting are separate operations.

One follow-up allocator pair for each input reproduced all six counts.
With the ordinary allocator, six alternating pairs per setting compared
the old CLI (`ea9dd3be`) and new CLI (`6500196c`) on the append fixture.
All 24 reports matched after removing only timing. Differences below are
medians of new minus old **within each pair**.

| Setting | Wall, ms | CPU, ms | Peak RSS, KiB | Plain pass, µs |
| --- | ---: | ---: | ---: | ---: |
| Unset | −0.554 | −0.542 | +300 | −45 |
| 6,684,672 bytes | −0.405 | +0.050 | +90 | +147 |

Both sets of plain pass differences had both signs. The unset wall
differences included a −27.830 ms outlier. The evidence establishes the
removed write. It cannot establish a consistent time saving. The revised
CLI again denied the last growth one byte below the boundary, then accepted
all 100 growths at the boundary, one byte above it and with no grant.
The public Studio configuration and broader copy audit remain separate.

## Historical capacity receipts

The [additional compiler measurements](guest-capacity-audit.md#additional-staged-compiler-measurements)
use the staged seed compiler from the original audit. Each row identifies
the probe revision used for that scope. The combined
[driver](../tests/studio-io/compiler-arena-capacity.mjs) matches `a4feec8`
byte for byte. Review of the four JSONL records checked the compiler and
native control digests against the retained binaries, the 20 outcomes,
the previous output hashes at every rejection and the final files.

The [native Wasmi observations](../tests/studio-io/README.md#historical-native-wasmi-allocator-observations)
use separate measurements of process totals and individual calls. Review
checked 16 allocator exit records and 16 phase records against their raw
statistics and individual logs. All 3,200 results and the remaining fuel
matched expectations. The 1,600 sets of per-call counters summed to the
recorded phase totals.

| Historical source and scope | SHA-256 of retained JSONL |
| --- | --- |
| `e5c08bc`, sequential type-only imports | `2ecb0a21287b2ecb2913a4e16e892c13c0c41b966da06870944cd5f46a015847` |
| `69d01c9`, encoded active data section | `18bbe6bea2fd6c0aa500adc7ba5d1f514a851bec02d2489c6c772fe0933f52b2` |
| `7820ec5`, escaped UTF-8 test labels | `07ff8c0380874f1fd000956804e9956495767d2d0ffb62b8873612faece788ee` |
| `a4feec8`, specialization copy expansion | `a4d4566bc7695638796606bc0e81e54fafc0282029b489729db105d4cb5f55d9` |
| `65d7214`, native Wasmi jemalloc exit counts | `57453b4d549f3acf69841bbab436eae3cecd70566dc9ec21ddc7a42b01e264ec` |
| `65d7214`, native Wasmi System API phase counts | `055e9f678e07ee39aa1d3103114ee122ceb2eb4e0794455193ee3da43617325b` |

The [Worker measurements](../tests/studio-io/README.md#offline-worker-allocator-observations)
cover a separate wasm32 runtime. Its runtime and Worker source trees
matched `5c88722` at `a9ca74e`. The compiler changed, including its
memory64 encoding and effect checks. The [C1 and C3 comparison](guest-capacity-audit.md#compiler-capacity-after-the-typed-reference-changes)
covers scalar signatures, stack depth and an active memory32 data segment.
See the [canonical growth checks](guest-capacity-audit.md#canonical-record-growth)
for the separate typed cases. Public grants and deployment policy remain unchanged.

## Compiler capacity receipts

The first table identifies the retained JSONL records and manifest from `8b5018f`.
The [probe](../tests/studio-io/README.md#sealed-guest-compiler-capacity)
ran with a fresh private directory per generation and scope. The C1
group also received the pinned native CLI. Its mixed-signature and
data controls share the corresponding guest records. The native stack
control has its own file. All three native input and output digests
match the worker manifest.

| Receipt | SHA-256 |
| --- | --- |
| `c1-signature.jsonl` | `2da22ab74b2997532a4ffa7f58ca3a74fc7fb93c4c298ea0564ebc04aca716fa` |
| `c3-signature.jsonl` | `da06705005378f58136db429a8c43d5c9ccc40de9e40f8fb1e37cf8512324695` |
| `c1-stack.jsonl` | `a0ea23472e00978740beb971af91e4af61af23c9847e0d36615630bf011b659b` |
| `c3-stack.jsonl` | `c5bfd817fd3fca060bb259812fcd6e0e78f1b9d8e7b2ac890a2d4cf44d2e8c1c` |
| `c1-stack-native.jsonl` | `267486497b1aab6f05a49ffd859c3a1d5217755030d97ce2cb050ae014f89c68` |
| `c1-encoded-data.jsonl` | `1840f5e1338005443d1abd0bcf75be49a13ca057dd57934fb49b164fa7218c49` |
| `c3-encoded-data.jsonl` | `11679a633ec5a165eb43b95686450efb0b0f3be41bf3af99a8e2f8e66a8332a5` |
| `SHA256SUMS` | `2d6481da0b532bd3d1383db54786a12e7e375f73f603a79f4ebe65ded9acb3ca` |

| Input or rebuilt module | SHA-256 |
| --- | --- |
| `probe.mjs` from `513e88d` | `f83a932a76ee4107562bb69c06ddb0dd0a4d85f4c3d06dd6c92521b993ece17c` |
| `8b5018f` compiler source | `f25a13c7b6b78643cc4bffec8485cbcd1091b8960e506f03192206f1b9b6a7b6` |
| `8b5018f` C0 CLI | `545ef10843dde840e46650f8617d29d705274c6ad40871b5273123ae7523cb67` |
| `0a0c7d4` compiler source | `6159ec93b05d8319638f192486dbf15561852bcdab17cbe37cc73e5fe8a0a81b` |
| `0a0c7d4` C0 CLI | `ae46524d2aab9b128d6d3d45bbd16536fb51ef33ff7e300a9d87796c11ecf9ab` |
| `c1.wasm` from both revisions | `6139abb51f39d4a671919b8b9753a60e87049bfe6ba1c46ad9980b6a8cfd85ff` |
| `c2.wasm` and `c3.wasm` from both revisions | `6092569a7973ba1c9bfb47aceab5f113703adc7d5067f517dcf51e1bda902917` |

The [page-limit measurements](guest-capacity-audit.md#typed-reference-allocation)
used the rebuilt pair from `0a0c7d4`. See the [six retained JSONL files](../tests/studio-io/README.md#typed-compiler-page-limits)
for the 68 calls at limits of 242, 243, 246, 247, 248 and 249 pages.
These process-local V8 limits isolate allocation inside the compiler.
They do not measure RSS or set a production memory grant.

## Staged tool recovery

The [47 additional records](../tests/studio-io/README.md#sealed-shell-and-library-transport-boundaries)
cover [44 direct guest inputs](guest-capacity-audit.md#measured-command-and-source-limits)
and [three real editor sessions](studio-capacity-audit.md#staged-nested-editor-query-failure-and-recovery)
on stage `07fa0d1`. The first group isolates transport limits. The second
checks recovery from two compiler query errors in the same transcript.
Through `d4685bf` the four guest tool sources and two Worker modules
used by the probes were unchanged. The compiler source changed and the
interpreter gained an explicit memory64 setting. Keep this evidence
scoped to the measured stage.

[Sixteen additional calls](../tests/studio-io/README.md#source-tool-buffer-boundaries)
measured formatter output, names, helpers and escaped expansion reports
in the same staged source tool. Its source file remained unchanged from
`07fa0d1` through `d23aa64`. These calls check recovery in fresh instances.
The synchronous editor measurements establish no in-flight cancellation
guarantee.

## Audit decision

Keep optional local limits under host control. The historical 16 MiB
native limit does not apply as a general default. The separate Studio
program and tool policies retain their 8 MiB and 16 MiB boundaries.
The local startup grant changes only the program allowance. Requests
cannot raise it. Each distinct linear memory consumes the aggregate
budget once, including successful growth. A rejected request leaves
the available balance unchanged.

The paired results above give no basis for removing accounting.
Compare CPU, elapsed time, call counts and peak RSS only within each
documented experiment. The allocator probes and logical byte counts
describe different operations. Physical memory traffic was unavailable.
No throughput improvement, public quota change, deployment approval
or new language limit follows from these results.
