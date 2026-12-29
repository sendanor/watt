# Resource boundaries and measurement

This is the audit and acceptance procedure for [WATT-070](../PLAN.md).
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
| [Studio program store](../studio/runtime/src/lib.rs), `b6bb1b3` | The original host allowed two memories of 8 MiB each. WATT-063 applies [one 8 MiB grant](../studio/runtime/src/program.rs) to all distinct memories of the program and its submitted suite, leaving the two-instance and two-table limits and 4,096 elements per table unchanged. Trusted tools use separate stores. | Compare 127, 128, 129 and 160 pages. Distinguish instantiation denial from a successful instance receiving a failed grow. Include aliases, failed reservations, a target and its suite. |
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
