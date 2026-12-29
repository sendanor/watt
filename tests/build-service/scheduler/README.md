# WATT-143 real shared-host acceptance fixture

**Staged, not a passing acceptance result.** The current public service at
`bf06fc5` exposes only source-build/source-test recipes and the four
`Running`, `Succeeded`, `Failed`, `Cancelled` states. Its snapshot adapter
requires UTF-8 source, the reservation route cancels a rejected one-shot
submission, and the worker has no enforced process-tree resource isolation.
It cannot yet execute the following acceptance gate. Do not weaken the gate
to the existing synthetic FIFO/sleep test, resubmit a denied job, or infer
physical admission from an aggregate ledger alone.

## Exact workload inputs

The operator copies the two independent project roots `long/` and `short/`
verbatim into separately authorized saved workspaces. They have no shared
writable files. `manifest.json` binds each input path, byte length, digest,
entry and the existing source-snapshot digest. `fixture.rs` checks the
saved bytes and snapshot without touching user data or writing either
workspace; use it in the external verifier alongside `verify.rs` once the
new service contract exists. These are MIT-licensed actual WATT programs.

* Long build: `long/main.watt` selects the typed compiler and imports a
  real linked library. `lib/work.watt` contains 128 distinct functions
  with 32 arithmetic steps each, all used by the exported fold. The
  actual built module must return 4096. Its source is 95,762 bytes in two
  files, below the documented compiler input and function arenas. There
  is no sleep, FIFO, injected host callback or arbitrary command.
* Short test: `short/main.watt` has two independent inline tests returning
  42. Before the concurrent gate, the operator obtains the production
  module, test suite and case report from the same sealed WATT CLI using
  the existing build and `test --emit-wasm` operations. Verify the suite's
  exports and report against `test_main`, `test_add`, then seal the actual
  resulting artifact lengths/digests and compiler identity. Do not
  invent binary bytes, replace the saved-artifact job with a fresh source
  build, or count this preparation as the concurrent test pass.

The manifest predicts the result and case names; they still need actual
compiler/runner proof. If the real long build is too fast to observe the
required overlap, that is an inconclusive/failed concurrency experiment,
not permission to insert sleep. Use the measured workload to choose a
larger real typed source graph in a separately reviewed fixture revision.
No workload calibration or actual build has been run for this candidate.

## Operator setup and readiness

Use the existing private `watt build serve --config FILE` supervisor
contract and the public CLI and stdio MCP described in `../verify.rs`.
The operator provisions and approves the host before execution, not the
fixture or a project request. One real physical host ledger with a single
verified epoch and budget must be shared by both independently authorized
project services. Each service has a separate private socket, source
root, scratch, output, profile and worker-containment root. Pin the same
sealed instrumented native CLI, exact source/lock/toolchain, and actual
CPU/memory/process/disk reservation and live headroom. Keep the existing
host exclusion locks until all cooperating workers use these reservations.
There is no network publication, credential copying, user-required build
script, sleep-based worker or unauthorized process cleanup.

The operator must provide two resource-compatible worker allocations A
and B (disjoint CPU sets, fitting aggregate memory/disk/process budgets)
and a bounded configured wait limit. To distinguish aggregate denial
from CPU/path conflict, provision a separate authorized over-budget
worker policy with an otherwise disjoint CPU allocation and separate
mutable paths (it may use the same immutable short project inputs).
Alternatively, use the future operator-declared resource profiles if
those expose exactly this distinction. Do not invent a request field to
change a worker's policy. All active processes and pending tickets must
be visible to the same authoritative ledger and actual containment.

**Readiness blocker:** the public service must first expose a real pending
submission with stable job and durable ticket identity, status without
resubmission, cancellation of that same pending ticket, a way to select
operator-authorized saved test artifacts with exact pins, and actual
process-tree/CPU/memory/disk enforcement and reaping evidence. The
operator receipts must expose phase times and profile inventory. The
verifier must bind to those reviewed actual field names and use existing
CLI/MCP clients; this document deliberately does not invent an API.

## One bounded exact acceptance run

1. Check both source snapshots and the sealed saved-artifact manifest;
   verify the ledger is idle and the two private services have independent
   project identities. Record a common monotonic clock and configured
   wait bound. Start the real long build on A, obtaining job and ticket
   identity. Observe its active ledger claim and actual live worker in
   its enforced reservation, not merely a `Running` string.
2. While A is active, submit another real build to A. It conflicts with
   the reserved CPU and worker resources. Its acknowledgement must retain
   one stable pending identity/ticket. Poll the identical job and verify
   its pending state, no worker process, no output, no raw profile and no
   lease granted. Use no resubmission.
3. While A remains active, submit the short **saved-artifact** test on B.
   Verify the scheduler can bypass the older blocked request without
   consuming its future capacity. Require B's actual admission and start
   within the configured wait bound, and the fresh runner's completion
   before A's actual completion. Require both the observed live A worker
   and its active claim at B start/completion; use receipt monotonic event
   times as well as observer times. The expected two cases must each run
   exactly once and succeed, with no build of the sealed input on B.
4. Submit the independent over-budget reservation while A is active.
   Its CPU and mutable paths do not collide. Verify that only aggregate
   capacity causes pending admission; the stable ticket survives status
   polls, and no spawned process, output or profile exists. Cancel the
   conflicting request and this over-budget request before spawn. Require
   explicit terminal cancellation, durable retirement of the exact
   tickets and no result artifacts, profiles or live worker. If a valid
   over-budget request becomes eligible after A finishes, demonstrate
   fair progress without re-submission in a separate reviewed case; do
   not silently reinterpret the cancelled-ticket check as that proof.
5. Obtain A's genuine completed build receipt and exact artifact through
   existing public result/artifact operations. Confirm `main` returns
   4096 using the same sealed CLI and a separate authorized verification
   path, after the timing interval. No automatic copy into either source
   root; verify source snapshots unchanged. Assert both independent
   successful worker receipts have actual process exit and reaping, no
   surviving process tree, and the original reservation retired. Cross-
   project status/read/cancel/artifact controls deny access.
6. Perform a bounded worker-loss control using only a fixture-owned worker
   with an active real reservation and verified containment identity.
   Require durable orphan state (no speculative reuse), fail-closed
   admission while it remains unsettled, operator-confirmed complete
   process-tree teardown, and exact-token recovery/retirement. This is a
   separate control, never kill an unrelated process or reset the ledger.

If phase 2/3/4 cannot be observed within one real long build, do not claim
success from separate nonoverlapping runs or fake a duration. Keep the
first exact evidence and adjust only the next legitimate fixture run.

## Required evidence, not just status strings

For each submitted job, retain job/project/snapshot/recipe/compiler and
stable ledger ticket identity, policy and observed queue, setup, build,
execution and reporting phase start/end or durations; actual admitted
CPU placement, memory/process/disk limits and peaks; terminal state, exit
and complete tree-reap proof. Preserve separate private JIT/LLVM raw
profiles and source/artifact identities. The successful short test must
match the exact saved suite and expected case inventory, reject missing,
duplicate, unexpected or replayed case IDs, and preserve its actual
stdout and status. Compare measured profile IDs against the exact worker
process inventory and instrumented object; never combine a profile from
another job or compile-only setup, or attribute the fixture's test
inventory to Rust coverage. A successful build/test process must supply
its fresh expected worker profile; never-spawned cancelled jobs must
supply none. An instrumented supervisor's own profile is not a worker
receipt. Keep all existing WATT and Rust coverage thresholds separately.

Record the complete ledger ticket inventory before and after the gate,
with every expected ticket issued once and no outstanding claim except an
explicitly retained, identified failed worker-loss case awaiting recovery.
Keep failure receipts and exact blocker details. Only actual execution on
this fixture after the implemented public pending/saved-artifact and
containment paths, followed by independent QA, can close WATT-143.
