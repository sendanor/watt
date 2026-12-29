# Generation-specific worker containment reference

This standalone operator fixture demonstrates an actual difference between
reaping a direct child and retiring its entire process tree. It is not a
production worker, broker, admission controller or privilege boundary.
It does not replace the ordinary build/test commands or their existing
resource leases.

## Run on a designated Linux worker

Use an explicitly authorized worker with cgroup2, an active systemd user
manager, a pinned Python 3 interpreter and a private owner-only scratch
root. Do not use a shared service identity or a public request handler.
Acquire the existing physical-host admission lease first. No additional
package, privilege, persistent service or external network access is
needed. Create a fresh private subdirectory for this fixture and copy the
two files there, preserving their bytes. With `PYTHON` set to the absolute
path of the pinned interpreter and `FIXTURE` set to that private directory,
run:

```sh
"$PYTHON" "$FIXTURE/controller.py" "$FIXTURE" "$PYTHON"
```

The controller creates two UUID-named, nonreused transient user *services*
with `ExitType=cgroup`, `KillMode=control-group`, `Delegate=no`,
`NoNewPrivileges=yes`, a 1.5 s stop deadline and a 25 s maximum runtime.
Each has a 50% CPU quota, 64 MiB memory ceiling and eight-task ceiling.
These are small fixture-specific resource reservations, not limits on a
WATT program. The controller checks the effective service properties and
its cgroup identity. It operates only on the two fresh generated unit names;
the bounded runtime is an additional cleanup safeguard. Run in a
cooperative test account in which no other controller can reuse those
unique service names. The controller's final cleanup by fresh unit name is
not a production reaper authorization protocol.

A's direct child forks a descendant that closes both output pipes, moves
to its own process group and session, ignores SIGTERM and keeps running.
The direct child returns success and the service's direct monitor reaps it
and sees both EOFs. The descendant remains in the exact A cgroup, which
reports `populated 1`. B is independently live in its own identified
cgroup. Bind the retirement request to the exact unit, systemd invocation
ID and cgroup inode. Deliberately substitute B's invocation ID and inode
into the A request and reject each without issuing a stop. A's descendant
must still be running after both refused requests.

Stop only the exact identified A unit through the trusted systemd manager
outside its worker leaf. Check that the cgroup is removed or empty and
that the original descendant identity is reaped, using its process start
identity rather than sending a signal to a bare PID. Verify that B remains
live in its unchanged distinct leaf after A retires. Then stop B and
confirm independent cleanup. Preserve the controller output, fixture
source hashes, status and receipt for QA; do not merge synthetic fixture
profiles into compiler coverage.

## Observed reference result

The exact checked-in fixture ran on Linux cgroup2 with systemd 262 and
Python 3.14.11. The ordinary admission lease was held throughout.

- A's direct child exited 0, had both EOFs, and was already reaped.
- Its detached, SIGTERM-resistant descendant remained live in A's cgroup;
  the original process group did not represent the complete tree.
- Both wrong-generation identity controls refused the stop.
- A's exact stop completed in 1.652 s, its cgroup was removed and the
  descendant was reaped. B remained active in its original cgroup.
- B's exact stop completed in 0.014 s, its cgroup was removed and its
  process was reaped. Both transient units were absent afterward.
- All four retained receipt entries independently matched SHA-256, with
  receipt manifest SHA-256
  `de5b69010fcca248216b5f9af294485d5ed52b365c8fcf8fd5353fa5624b1e24`.
  The actual result status was 0. The private evidence includes exact
  invocation IDs, process start identities, cgroup inode and membership,
  event transitions, limits and elapsed times.

The exact source SHA-256s are:

| File | SHA-256 |
| --- | --- |
| `worker.py` | `8448a50798a474007e590b8ed9abf4aea9eae3bbdafe0ebb1dae91a90fbd7f2c` |
| `controller.py` | `c005f7f0a58bcdabba6d15cc2362b74d58d9a3cbe0182d7ce3742008e689328a` |

## Required production boundary

The actual user's cgroup delegation allowed the same UID to write both
the worker's and its parent cgroup's `cgroup.procs`, despite
`Delegate=no` on the transient unit. The reference therefore establishes
whole-tree retirement for **cooperative trusted native WATT workers**,
not containment against arbitrary hostile same-UID native code. A worker
with the user-manager control socket or writable delegated cgroup can
potentially migrate or change its management environment. No attempt to
exercise such a privilege was made. Do not treat `NoNewPrivileges=yes`,
process-group termination or direct-child wait as substitutes for a
nondelegated worker boundary. An admission claiming a stronger threat
model must refuse this environment until a separately privileged or
separately identified trusted supervisor manages nondelegated worker
leaves, denies worker migration and manager-control access, and verifies
its actual enforcement.

For production, retain the exact job/project/generation, ledger epoch and
ticket, supervisor/unit invocation identity and pinned cgroup identity
before launch. Never reuse a worker unit or cgroup identity for a later
generation. The trusted external supervisor must validate the exact
identity before stopping it, confirm that no descendants remain and
reap owned children, verify output closure and durable artifact/profile
inventory, then allow retirement of precisely that ledger reservation.
A stale or unknown identity must never stop another generation. A
missing, changed or unverifiable leaf leaves the reservation unresolved,
not automatically free. Preserve independent workers during cancellation.

The actual reference does not implement that broker integration, a
restart journal, a production recovery protocol, verified disk quota or
complete coverage manifest. Those remain separate WATT-143/WATT-076
acceptance requirements. See the [build-service contract](../../../docs/build-tools.md).

## Cooperative Rust supervisor probe

The standalone [Rust probe](proof.rs) exercises the host's
[generation supervisor](../../../src/build_jobs/generation_supervisor.rs)
on a worker authorized for the reference above. Run this separately from
ordinary tests. Use the same physical-host lock and an explicitly reserved
CPU set. The launcher copies the calling thread's affinity into each
transient service and checks the actual gate process before dispatch.
Reserve room for both services and the controller. Use an owner-private
empty scratch directory as `HOME`.

Compile with the exact locked artifacts from the same build. Use the
serde artifact with derive support and rustix with net, thread and fs.

```sh
rustc --edition 2021 tests/build-service/containment/proof.rs \
  -L dependency="$DEPS" --extern serde="$SERDE" --extern serde_json="$JSON" \
  --extern sha2="$SHA2" --extern rustix="$RUSTIX" -o "$PROOF"
```

Set `WATT_SYSTEMCTL`, `WATT_SYSTEMD_RUN` and `WATT_PYTHON` to the canonical
absolute paths of the reviewed native binaries. Use the real interpreter
behind any wrapper. Export their reviewed SHA-256 values as
`WATT_SYSTEMCTL_SHA256`, `WATT_SYSTEMD_RUN_SHA256` and `WATT_PYTHON_SHA256`.
Set `WATT_UNIT_SHA256` to the independently pinned probe digest and
`WATT_WORKER_SHA256` to the reviewed worker digest above. The probe embeds
those exact worker bytes. Run `WATT_SUPERVISOR_PROOF=1 "$PROOF"` within the
reserved CPU set. Retain the output, status, files and hashes privately.

Each job has its own new journal. The approval records the planned service
name and Running state before asking the manager to start a trusted gate.
The gate connects by local socket and waits. The controller checks peer
credentials against the manager's main PID, the executable, working
directory, invocation ID, exact cgroup mount and inode, membership,
affinity and controls. It repeats these checks after persisting the
observed identity. A final grant and durable record check precedes the
single dispatch byte. The controller rejects stale invocation, inode and
sibling substitutions while both jobs remain live. A successful stop
requires the original identity, manager collection and a removed or
empty original cgroup. Unit names must be reserved exclusively and never
reused. The manager's stop interface addresses a unit by name.

This probe authorizes only the fixed fixture. It does not certify a disk
quota, recover an interrupted generation, publish a result or release an
admission ticket. Its journal records deliberately remain Running. The
service continues to refuse active journaled work. A production operator
must check aggregate quota, resource grants, cancellation and ownership in
the authorization hooks, keep the grant stable through dispatch, and
validate all output, retained products and exact lease evidence separately.

### Optional gated source build

Compile a separate copy of the Rust probe with `WATT_BUILD_CLI` set to
the canonical absolute path of the approved ordinary, uninstrumented WATT
CLI and `WATT_BUILD_CLI_SHA256` set to its reviewed digest **at compile
time**. This selects only the two source builds. The controller and gate
use the same pinned binary. Run it with the same manager pins, fresh
`HOME`, explicit opt-in and its own new `WATT_UNIT_SHA256`. Python and its
fixture pins are unused in this variant.

Reserve two sequential jobs on the approved CPUs, each with a 50% CPU
quota, 512 MiB of memory, zero swap, 12 tasks, a 60 s runtime limit and
a 1.5 s stop limit. The two tiny inputs and results use a 64 KiB aggregate
output grant per job. A successful scalar build must return the module and
the exact cache-bypass diagnostic. An invalid result type must exit 2 with
a diagnostic and leave no module. Check the accepted module independently
with the same CLI under the existing lease. The exported `main` returns 42.

The [internal capture protocol](../../../src/build_jobs/generation_supervisor/build.rs)
allows one host-approved build per gate. The supplied entry is a relative
source path under the materialized input directory. Both ends verify the
compiler independently. The executable path and argument vector never
cross the socket. The receipt binds the request, process ID, exit code,
stream lengths, hashes and exact bytes. The gate waits for both output
pipes and reaps its child before issuing a receipt. It stays alive until
the controller retires the original generation. An error, cancellation,
timeout, unexpected profile or incomplete receipt cannot certify output.
This test uses no public service route or reusable job grant.

For this build variant, the planned name is paired with a digest of the
compiler, entry, snapshot, workspace and profile roots and identities,
file and byte grants, and numeric host allowances. The supervisor hashes
the materialized source tree using the original version-one snapshot
format. The gate independently verifies the same tree and executable and
confirms the digest of the length-delimited request before dispatch. It
requires a separate affirmative byte. EOF at the end of the JSON request
cannot start the compiler. Cancellation or a changed source after
readiness prevents that byte. The operator must exclude other writers
throughout the operation.

The supervisor pins both its own cgroup mount ID and the gate's view
through the authenticated process root. The underlying device and inode
must agree. A private gate error frame carries at most 512 bytes of
diagnostic text and cannot count as a successful receipt.

The controller retains the original cancellation token and monotonic
deadline for capture. The gate prepares the command before reporting
readiness. Immediately before release the controller sends the remaining
duration and rechecks cancellation and deadline. The gate measures that
duration from its earlier readiness instant. Handshake latency can shorten
the allowance but cannot extend it. An expired release starts no child.
The manager's longer runtime ceiling remains available for retirement.

### Recovery-only retirement

The host can persist `Prepared::seal()` in the operator's private journal
before launch. This binds the original boot, user manager, runtime
directory, controller tools, gate and compiler pins, job directory,
resource limits, affinity, unit and full build plan digest. A controller
recovering after a crash must hold the exclusive journal and original
admission lease. Its authorization callback must authenticate the **Bound**
record and match both the prepared seal and observed leaf twice, before
inspection and again immediately before requesting a stop. The same
preflight deadline covers both approvals and the intervening inspection.
Starting alone never authorizes recovery.

`Supervisor::retire_recovered` checks the same materialized plan against
independently approved local inputs and makes two live observations of
the original manager invocation, process and pinned leaf before requesting
an exact stop. If the leaf or manager has disappeared, changed or cannot
be verified, the original reservation remains unresolved. Recovery cannot
issue another dispatch, manufacture an output receipt or release a lease.
The caller still owns job reconciliation and durable publication.

### Opt-in controller loss after dispatch

The [loss probe](loss.rs) uses a separate fresh build of the gated source
probe above. Keep the same systemd and compiler pins, worker limits and
physical host lock. Use a single-link, mode-0500 pinned CLI on the same
mount as the disposable private `HOME`. Reserve the exact launch affinity
and room for one worker generation plus the coordinator, controller and
manager helpers. Require at least 20 available task slots, 640 MiB of
available memory and 16 MiB of free scratch after provisioning the binaries.
The probe checks pressure and reserves 8 MiB of scratch in a private ledger.
The physical operator lease must cover the whole experiment. No hard disk
quota or general service activation is established here.

Run only the outer coordinator, once, without arguments.

```sh
WATT_SUPERVISOR_PROOF=1 WATT_CONTROLLER_LOSS_PROOF=1 "$PROOF"
```

The coordinator admits a fixed scalar build. It kills and reaps only its
own launching controller after the worker has been authorized and a real
scratch module exists. The controller deliberately never reads the result
receipt. The manager gate must remain alive in its original cgroup. A fresh
controller PID reopens the pool and exclusive journal, rejects stale identity,
wrong task demand and authority withdrawn at the second check, then retires
the exact original generation. Reopening must show the durable stopped state
without command evidence. The scratch bytes are unavailable for publication.
The original ledger must still charge the exact same claim, byte for byte,
even after the coordinator drops its lease handle.

Keep the private ledger, charged copy, journal, pre-stop bound copy, starting
seal, dispatch identity, scratch, output and process status for review. Never
reuse this disposable ledger, infer release from the manager disappearing or
treat the unverified scratch module as a successful job.

### Opt-in settlement of a freshly recovered loss

A separate experiment tests the journal and ledger transition after a
**confirmed** controller loss. Keep the same physical reservation and
all of the loss probe prerequisites above. Use a new disposable private
directory with exclusive operator access and enough additional storage for
the archive. Authorize moving the new synthetic source and provisional
module into its private archive before starting the probe. Never point
this experiment at historical work, retained products or an existing
ledger. The original loss-only mode still leaves its reservation charged.

Pin the exact provisional scalar module as `WATT_LOSS_MODULE_SHA256` using
a reviewed independent build of the same `main.watt` source. The controller
checks its bytes for evidence retention. This does not certify a successful
build. With that variable exported, run only the coordinator.

```sh
WATT_SUPERVISOR_PROOF=1 WATT_CONTROLLER_LOSS_PROOF=1 \
  WATT_LOSS_SETTLEMENT_PROOF=1 "$PROOF"
```

The replacement process must still hold the original in-memory stop proof
and the same exclusive journal. It preserves both journal snapshots, the
charged ledger, launch seal, dispatch identity, input and provisional result
in `archive`. It verifies the complete inventory, file identities, mount,
ownership and digests before disposition. A wrong archive digest must leave
the stopped journal and ledger unchanged. Two successful authorization
checks permit recording one failed job and removing only its original
active claim. A second attempt must fail. The coordinator independently
reopens the journal and ledger and verifies the archive, empty work, profiles
and product store, unchanged store charge and one failed receipt with no
exit code or artifacts. Require the final events `verified-loss-settlement`
and `verified-loss-reopen`, status zero and retained private evidence.

This probe uses a fixture-specific failed envelope and the internal journal
and pool APIs. It does not expose a broker command or restore client grants.
