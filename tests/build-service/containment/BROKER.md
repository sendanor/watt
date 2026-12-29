# Supervised build and broker restart proof

The [operator test](broker-proof.rs) sits outside ordinary Cargo discovery.
All three operator tests are ignored by default. Running the proof
requires explicit opt-in. The [fixture](broker_fixture.rs) uses the real
local broker, shared ledger, private journal, cooperative gate and sealed
products. It covers graceful producer exit and a fresh reader. It does
not authorize hostile native programs, recover a crashed process or
expose a new command.

## Standalone and joint receipts

The standalone Linux harness `broker-proof.rs` keeps three tests outside Cargo discovery.
With explicit operator and trusted cooperative storage grants, `supervised_build_provision_new_ledger`
calls `provision()` once on a fresh ledger. `supervised_build_restart_on_verified_volume`
calls `run()` then `restart(false)`, spawns `supervised_build_producer_on_verified_volume`
through `produce()` then `produce_approved(false)` with a checked parent PID, then reaps it
before reopening the journal. Ordinary Cargo runs use
`build_jobs::server::broker_fixture::broker_coverage_needs_separate_operator_approval`
to check refusal without authority. Only a separate, tree-bound approval for the reserved CPU,
capped controller, storage floor, manager tools and sealed normal CLI lets joint coverage invoke
that same exact Cargo case in four processes. The roles call `provision()`, `restart(true)`,
`produce_approved(true)` on a sealed copy of the unit with an extra read-only service probe,
and `exercise_gate()` for an independent protocol check. This leaves the three ignored
selectors exclusive to the standalone harness. Merge only the four fresh broker profiles
bound to the current unit, distinct PIDs and matching discovery schema with the approved
ordinary shards. Retain the named Rust worker’s discovery and two-case execution profiles
separately. Discovery, isolated pilots and historical runs earn no additional counters.

The standalone [reserved wire test](wire-proof.rs) has its own ignored
selector, `reserved_wire_authorized_session`. Its [relay](wire-run.py)
checks an explicitly approved permit, two refused handshakes and two live
compiler processes, one cancelled by command and one on end of input.
Keep the SSH session, ledger and host diagnostics separate from the
restart and coverage receipts.

## Run on a trusted cooperative worker

Reserve one CPU under the existing physical host lock, with enough capacity
for the controller, one simultaneous worker and the launcher. Keep the
lock until the transient units exit. A fresh proof ledger only coordinates
these jobs inside that reservation. Never substitute it for the host lock.
Require the [Linux supervisor prerequisites](README.md), Python 3.11 or
newer, and a user manager with CPU, memory and PID accounting. Exclude all
other writers to the proof roots and tools. Use the same reviewed checkout
for both Rust programs and the launcher.

Prepare the [gate](proof.rs) with the compile-time canonical
`WATT_BUILD_CLI` and `WATT_BUILD_CLI_SHA256` of the sealed ordinary CLI.
Compile [broker-proof.rs](broker-proof.rs) separately using the matching
native unit test compiler and retained locked dependencies as described
below. Export the following absolute canonical paths. For each, also
export the reviewed lowercase hex digest in the variable with suffix
`_SHA256`, including `BROKER_PROOF_SHA256`.

- `WATT_BUILD_CLI`, `WATT_GATE` and `BROKER_PROOF` on the same mount as the
  fresh proof root. Use mode 0500 for the CLI.
- `WATT_SYSTEMCTL` and `WATT_SYSTEMD_RUN` for the user manager.

Set `NEW_ROOT` to an absent absolute path directly under a private,
canonical directory. Supply the approved positive free space floor in
bytes as `FLOOR`. Run this command only with explicit permission for
**trusted cooperative** storage. The helper also reserves 64 MiB above
the floor, with 16 MiB per worker. The floor and allocated-block checks
are cooperative observations and do not enforce a physical quota.

```sh
WATT_BROKER_PROOF=1 WATT_BROKER_STORAGE=trusted-cooperative \
  WATT_BROKER_FREE_FLOOR_BYTES="$FLOOR" \
  taskset -c "$CPU" python3 -IB tests/build-service/containment/broker-run.py "$NEW_ROOT"
```

The [launcher](broker-run.py) uses a fresh, nonpersistent user service
with 50% CPU, 1 GiB memory, no swap, 48 tasks and a 360 s runtime limit.
The gate and compiler share a separate transient service on the same CPU
with 50%, 512 MiB, no swap, 12 tasks and a 60 s runtime limit. The launcher
keeps stdout and stderr separate and records the actual command, timings,
exit status, control values and mount identity. It checks all three exact
test names. Only `supervised_build_provision_new_ledger` can create the new
epoch. This runs inside the controller mount namespace before the live and
restart processes. A separate reference build must return 42.

Require launcher status 0 and the final verified record. Retain the private
directory, including `restart.stdout`, both ledger snapshots, tool pins,
configuration, raw result data and diagnostics. Verify ticket progression
from 1 to 4, no pending records, and byte-identical `WATT_BROKER_WITNESS`
and `WATT_BROKER_RESTART` payloads separated by `WATT_BROKER_REAP`.
A timeout or failure leaves the evidence for investigation. Do not retry
in place or reset an unsettled ledger.

## Manual provisioning with a dedicated volume

Obtain explicit approval for this worker, its storage and the physical host
reservation. Keep the existing host lock and the same mount namespace.
Reserve the controller, manager helpers and one gate with its compiler at
a time. Exclude all other writers to the project, tools and service volume.
Refuse the run if the operator cannot establish this isolation. Use Linux
with the [cooperative Rust supervisor prerequisites](README.md) and a
controller running inside its own capped service unit.

Use the [private operator configuration](../../../docs/build-tools.md) with
a provisioned ledger and epoch. Set `WATT_BROKER_CONFIG` to the canonical
absolute path of this mode-0600 file in a private directory. Use these
settings and retain the original configuration for the whole run.

- Grant build, read and cancel only. Require immutable source and no saved
  test. Reserve at least three jobs, at least 60 seconds per job and exactly
  65536 output bytes. Use the exact worker CPU set as the launching thread's
  affinity. Each transient unit uses a 50% CPU quota, the configured worker
  memory and host task request, a 60 s runtime and 1.5 s stop limit.
- Configure `admission.host.service_unit`. The proof verifies live controls
  and checks the volume's **total** capacity against `volume_bytes`, bounded
  by the approved host budget. Free space alone never qualifies for quota mode. Allow space
  for the sealed CLI, source, ledger, journal and retained products as well
  as the active worker. Keep the scratch and profile roots empty.
- Set `WATT_BROKER_JOURNAL` and `WATT_BROKER_PRODUCTS` to separate fresh
  mode-0700 directories on the same approved mount. Use fresh private
  output storage. Keep the journal, retained store, ledger, tools, source,
  output and worker paths disjoint.
- Set `WATT_SYSTEMCTL`, `WATT_SYSTEMD_RUN`, `WATT_BUILD_CLI` and `WATT_GATE`
  to the canonical approved executables, each with a matching variable
  ending in `_SHA256`. The CLI is the ordinary uninstrumented executable.
  Build the gate from [proof.rs](proof.rs) with the same compile-time CLI
  pins as in the optional gated source build instructions.

Prepare the two source files below **before** sealing the source directory.
Run the reference commands inside a separate approved private workspace.
Pin the accepted module's independently verified SHA-256 as lowercase hex
in `WATT_BROKER_MODULE_SHA256` and confirm that its exported main returns 42.

```sh
printf '%s' '(module (func (export "main") (result i32) i32.const 42))' > accept.watt
printf '%s' '(module (func (result i32) f32.const 0))' > reject.watt
"$WATT_BUILD_CLI" build ./accept.watt --root . --no-cache -o reference.wasm
"$WATT_BUILD_CLI" run reference.wasm
sha256sum reference.wasm
```

## Standalone test and manual run

Build the standalone test with the matching locked native unit build's
Rust compiler, edition 2021, `--test`, dependency search path, exact
`--extern` artifacts, build-script output and Cargo environment. Use
`tests/build-service/containment/broker-proof.rs` in place of the ordinary
unit root. Retain `CARGO_BIN_NAME=watt`, the matching
`CARGO_PKG_VERSION`, `CARGO_MANIFEST_DIR` and `OUT_DIR` containing the matching
`source.wasm` and `compiler.wasm`. Give the output its own path in `BROKER_PROOF`. Check that the
exact name below occurs once in its test inventory. Clear cache overrides
and run only that name on the approved host.

```sh
"$BROKER_PROOF" --list --ignored --exact supervised_build_restart_on_verified_volume
WATT_BROKER_PROOF=1 "$BROKER_PROOF" --ignored --exact \
  supervised_build_restart_on_verified_volume --nocapture --test-threads=1
```

The parent starts only `supervised_build_producer_on_verified_volume` in
a child process using the same executable and service. Reserve capacity
for both processes. Require one executed test and exit zero in **each**
process. Keep the product bytes and logs private.

The producer cancels a queued job, builds the accepted source and checks
that the rejected source exits 2 with diagnostics and no module. It saves
the live receipt, exact List and every Get byte, including stderr. Each
17-byte chunk must have the right job, offset, artifact and remaining
length. The producer checks generation retirement, empty scratch and
profiles, reopens the journal under a fresh grant and rejects its old
session. It sends this evidence to its parent over a private pipe.

The parent verifies the producer PID and successful exit before opening
the service roots. It rejects a copy with identical bytes under a different
product directory inode, restores the original directory and reopens the
journal and ledger. A fresh reader must recover exactly the live receipts,
manifests and full bytes, including diagnostics. Installation must fail.
Retain all pins and test output for independent review.
An interrupted proof or an unmet prerequisite cannot count as success.
Never reset an unsettled ledger or reuse the test's private directories.

## Persistent product reservations

An empty, newly provisioned ledger uses v3. Enrolling the first private
product store switches that ledger to v4. Charging a store requires v5.
Reject v4 with positive charges across all projects. Each store row includes its
encoded path, device, inode, owning journal binding and retained byte
charge. No active ticket remains after a clean proof. The store row stays
in the ledger when the broker exits, including when a later broker chooses
to skip history import. Older readers must reject the new ledger.

The launcher checks the original directory and file identities, exact
contents and allocated bytes against the recorded manifest and journal.
Reserve one 4096-byte unit for the directory and one per file plus its payload
rounded up to at least one unit. The two-file success and one-file rejection
reserve 20480 and 12288 bytes. The ledger must retain 32768 bytes even when
the actual blocks change within these bounds after sync. The operator provisions the
empty parent directory separately. A job that cannot fit alongside retained
products must wait. A cache or other job may not claim the store, a parent
directory or any descendant. This proof provides no store reclamation API.
