# WATT-143 real shared-host acceptance fixture

The saved-pair and queue controls answer different questions. This
fixture specifies the evidence still required for full acceptance.
Keep their receipts separate. A pending job must keep its original
ticket. Observe the actual child as well as the ledger.

## Exact workload inputs

Use the two independent project roots `long/` and `short/` as the original
inputs for preparation. They have no shared
writable files. `manifest.json` binds each input path, byte length, digest,
entry and the existing source-snapshot digest. `fixture.rs` checks the
saved bytes and snapshot without touching user data or writing either
workspace. The source checks in `../verify.rs` exercise a separate CLI
and MCP path. These are MIT-licensed WATT programs.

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

## Prepare the saved pair

Use the same sealed CLI for preparation and execution. From the repository
root, set `WATT` to its absolute path and `DIR` to an empty operator-owned
0700 directory outside every project, scratch, profile and output root.
Run these commands with both cache directory variables unset.

```sh
(
  set -eu
  umask 077
  cp tests/build-service/scheduler/short/main.watt "$DIR/main.watt"
  cd "$DIR"
  "$WATT" build main.watt --no-cache -o target.wasm
  "$WATT" test --emit-wasm main.watt --no-cache -o suite.wasm --report cases.json
)
```

Write `DIR/provenance.json` as a JSON object mapping `compiler_sha256`
to the executable digest and `main.watt`, `cases.json`, `suite.wasm` and
`target.wasm` to their respective file digests. Use lowercase SHA-256
hex. Keep all five files private, singly linked and sealed. The
[observer](../overlap.py) checks these bytes, the original short source,
both reviewed binary pins and the report's exact two case IDs, targets,
arguments, expected results and source spans. The two-file snapshot differs from
the source snapshot in `manifest.json`.

Put only separate read-only copies of `suite.wasm` and `target.wasm`
in C's project. Configure its [saved test pair](../../../docs/build-tools.md#test-a-saved-wasm-pair)
with the matching `suite_sha256` and `target_sha256`. The latter must
match `implementation_sha256` in the report. The operator keeps the
provenance and case report outside the service inputs.

## Operator setup and readiness

Use the existing private `watt build serve --config FILE` supervisor
contract and the public CLI and stdio MCP described in `../verify.rs`.
The operator provisions and approves the host before execution, not the
fixture or a project request. Every participating service must share one
physical host ledger, epoch and budget. Each service has a separate private socket, source
root, scratch, output, profile and worker-containment root. Pin the same
sealed instrumented native CLI, exact source/lock/toolchain, and actual
CPU/memory/process/disk reservation and live headroom. Keep the existing
host exclusion locks until all cooperating workers use these reservations.
There is no network publication, credential copying, user-required build
script, sleep-based worker or unauthorized process cleanup.

Give A the long source project and build access. Give C test access.
Both need read access, disjoint CPUs and enough aggregate memory, disk
and tasks to run together. Allow at least two ledger slots. Leave the
scratch, output and profile directories empty.

For the four-service control, give B the same CPU allocation as A and
give D CPUs disjoint from A. B+C must fit the shared budget. A+D must
exceed the aggregate memory, disk or task allowance while each fits
alone. Give B and D their own source copies and read and build access,
grant D cancel access and allow at least three ledger slots.

## Observe the saved pair without a barrier

On Linux, use canonical absolute paths for all four policies in A, B,
C, D order and a fresh empty 0700 `EVIDENCE` directory. Set `WAIT_MS`
to a positive observation bound. Start from an idle ledger.

```sh
python3 -IB tests/build-service/overlap.py "$WATT" "$A" "$B" "$C" "$D" \
  "$EVIDENCE" --wait-ms "$WAIT_MS" --natural --saved-test "$DIR"
```

`--natural` requires `--saved-test DIR` and excludes `--barrier`. All
four paths must resolve. Only A and C policies are read and only those
two services start. Once the observer sees A's long build running, it
submits `suite.wasm` once through the CLI. Add `--short-mcp` to submit
C through the same project's stdio MCP service instead. Read the job
through the CLI using that service's socket. Require C's actual child,
its exit observed through a Linux pidfd and its reaping while A's child
is still live. Check A's active ledger claim throughout these events.
A job status or delayed collection of a receipt cannot establish that
ordering. Check C's receipt and actual stdout against `manifest.json`,
including exactly `PASS test_main (1)` and `PASS test_add (1)` in order.
Verify that A is still executing after C's complete result and artifact
have been retrieved and checked. Record the time from submission through
that check separately from child execution time. Verify the retrieved A
module returns 4096 after the observation.
A missed overlap is inconclusive. Keep the evidence and avoid adding
delays or treating this observation as a speed measurement.

The earlier source-based `--barrier` control holds A to observe B
queued on conflicting CPUs, a compatible C worker, D queued on the
aggregate bound and cancelled before launch, and B progressing after
A. It uses separate project inputs and evidence. It cannot establish
natural overlap with the saved pair or full process-tree enforcement.

## Remaining requirements for one combined acceptance run

1. Check both source snapshots and the sealed saved-artifact manifest;
   verify the ledger is idle and the four private services have independent
   project identities. Record a common monotonic clock and configured
   wait bound. Start the real long build on A, obtaining job and ticket
   identity. Observe its active ledger claim and actual live worker in
   its enforced reservation, not merely a `Running` string.
2. While A is active, submit a conflicting build to B. It conflicts with
   the reserved CPU and worker resources. Its acknowledgement must retain
   one stable pending identity/ticket. Poll the identical job and verify
   its pending state, no worker process, no output, no raw profile and no
   lease granted. Use no resubmission.
3. While A remains active, submit the short **saved-artifact** test on C.
   Verify the scheduler can bypass the older blocked request without
   consuming its future capacity. Require C's actual admission and start
   within the configured wait bound, and the fresh runner's completion
   before A's actual completion. Require both the observed live A worker
   and its active claim at C start/completion; use receipt monotonic event
   times as well as observer times. The expected two cases must each run
   exactly once and succeed, with no build of the sealed input on C.
4. Submit the independent over-budget reservation on D while A is active.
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

## Recover a failed direct worker

Use a fresh private ledger, the same four config paths and an empty
evidence directory. Replace the natural test options with `--worker-loss`.
Only A starts. The observer stops and terminates the confirmed direct
build child through its pidfd before any output exists. It checks the
job's failure receipt, private diagnostic, denied artifact read, reaping
and empty ledger. A second job on the same server must obtain a fresh
ticket and return a module identical to the independent uncached build.
The failed job must still have no retrievable module.

This exercise covers loss of one direct child with a live supervisor.
Server loss, descendants and host restart require separate evidence.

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
