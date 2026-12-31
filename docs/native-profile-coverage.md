# Optional native profile coverage evidence

The joint gate requires ordinary, JIT, operator and thread receipts.
Every scope uses its own objects and profile data. The ordinary Rust
line and function thresholds remain at 100%. The JIT checks and the
feature-specific semantic tests are mandatory.

The baseline before the durable worker had 94 tracked Rust source files,
89 ordinary mapped files (including the shared GC module), one JIT-only
source, one operator-only source, two native-thread-only sources, and one
include-only entrypoint. A future source change is classified and checked
against the exact tracked inventory rather than an obsolete fixed count. The latter is exactly the current four-line
`src/native_profile_main.rs` with SHA-256
`68e99b666f8e7c6fdcf1c29d90e2c41a480c3efdac88c56b729028a023fc51f0`.
Its include expands the existing main source, not a separately executable
source body. Changing that file requires a new review. A new mapped test-only
file belongs to the ordinary unit inventory; this is not a generic exclusion.

With the durable queue, the joint inventory adds eight production files and
three `#[cfg(test)]` modules under `src/build_jobs`. The latter belong to the
ordinary unit object. The complete mapped sets then contain 100 ordinary,
101 JIT, 101 operator and 102 thread sources. The include-only entrypoint
brings the tracked union to 105 files. The preflight checks the named files
and original baseline digest before any build. Keep separately compiled
containment proofs outside the Rust production inventory.

Use one integrated coverage campaign after reconciling the exact source
and test inventories. Build and run each mode independently on that same
clean source, toolchain, lockfile and target ABI:

- ordinary: feature-off CLI and unit objects, complete original suite.
- JIT: separate target, exact `test-jit-cache` only; existing JIT receipt with
  unit and CLI controls, private cache, mapped-UID checks and real profiles.
- operator: separate target, exact `native-operator-profiles` only; Cargo JSON
  resolves the feature-on ordinary CLI, companion and unit objects plus the
  actual integration-test binary. Compare both embedded CLI paths in the
  integration test depfile and binary. Every original selected feature test
  must pass, including denial, resource, cache and exact-input controls.
  Assign a fresh raw-profile directory per native executable (including
  child calls in the integration test), not just per test harness. A
  nonzero child exit is expected only if its assertion explicitly requires
  that status. Retain all expected raw profiles, reject missing/extra records,
  and record invocation, object/profile hashes, status and process lifetime.
  Build-script and test-harness-only profiles stay separate.
- threads: separate target with exactly `native-threads`, feature-on normal
  CLI and unit objects plus the real `watt-thread-pair` executable. The
  integration test uses both actual CLI paths, and its four Linux cases
  exercise real parent/child behavior, failure, cancellation and reaping.
  The parent and hidden worker are the same instrumented executable.
  Current production `env_clear()` intentionally drops arbitrary environment
  entries, including `LLVM_PROFILE_FILE`. The integration test also clears
  this variable before launching the pair and ordinary CLI. A coverage-only
  instrumented build and test adapter must explicitly propagate a validated
  private profile destination and inherited run lease through both boundaries;
  production remains environment-clean. Verify all normally exiting parent
  and child profiles. A genuinely killed worker is not expected to produce
  a profile; preserve its process/exit proof and cover actual child code
  through separate normal-exit controls. Never manufacture a profile for
  a cancelled or killed process. A feature suite with zero tests is failure.

Use the matching LLVM 21 tools and `llvm-profdata merge -failure-mode=any
-sparse` with only the exact independently validated raw set for each object
(or the already reviewed ordinary multi-object scope). No raw profile copied
between feature modes or from an old result. Existing JIT and ordinary
receipt validation remains mandatory. The verifier below accepts their
retained object/indexed-profile pairs; their provenance and test inventory
must be established by the corresponding scope runner before invocation.

The verifier accepts a JSON spec with `commit`, `tree`, `sources` (every
tracked `src/*.rs` path to SHA-256), and `config` (exact Cargo.toml, Cargo.lock, rust-toolchain.toml SHA-256),
`scope_inventory` and `toolchain` (actual rustc, cargo, llvm-cov and
llvm-profdata version outputs); `modes` contains exactly
`ordinary`, `jit`, `operator`, `threads`. Each mode is a list of objects
with `role`, exact `features`, absolute `object`, `profdata` paths and exact
`object_sha256`, `profdata_sha256`.

Start with `python3 -IB scripts/coverage-profile-regions.py --inventory-only`
in the clean exact checkout. This read-only preflight emits commit/tree,
source/config hashes and the exact declared feature/object role/source
inventory without invoking Cargo or LLVM. The corresponding runner must
independently bind each role to the actual compiler-artifact JSON target and
profile and the exact test/process receipts; the classifier does not infer
artifact provenance from a filename or trust an arbitrary asserted role.
Use a fresh exact spec from the validated receipts, not an accepted stamp
or an unverified caller-provided digest. The verifier invokes llvm-cov
separately for every pair, verifies the source and artifact hashes before
and after export, validates exact file inventory, and computes executable
line, function mapping and code-region deltas against ordinary. Counts are
never added between modes. The full lexical source region shape identifies
a source function independent of Rust's crate-specific symbol hash; a
changed shape is treated as new evidence, not silently equated. Each
additional executable region must be covered even if the same physical
line is already covered by ordinary execution.

Run once to produce the exact machine-readable mapping inventory and
uncovered list (exit 2 pending review). Independently review and pin the
`delta_sha256` for the exact source/blob, Cargo/lock, toolchain and mapping inventory, then
reverify from the unchanged receipts with
`--reviewed-delta-sha256 <digest>`. This does not rebuild or rerun tests.
A missing mapping, unexpected source, source change, incomplete delta,
profile/object reuse across modes, malformed LLVM export or missing
reviewed digest fails closed. It does not infer a 100% global gate result.

## Impossible-state controls

In the initial operator tree, the operator transport cannot construct
relaxed-SIMD WASI, an isolated direct command cannot mount a disk, and the
feature-on production Host workspace exception branch is deliberately
inaccessible through the opaque token. The production-only branch must
either be eliminated by typed route separation or exercised by a test
hook that executes the exact production branch without making it publicly
reachable. The existing `cfg(test)` Host exception path has a different
source region. It is not evidence for the `cfg(not(test))` branch.
Likewise the companion identity condition cannot be failed by renaming
argv[0]; a feature-enabled ordinary unit test must separately verify its
denial if the branch is retained. The final gate must report real uncovered
mappings rather than exclude them or claim coverage from an adjacent line.

Run the standalone synthetic verifier fixtures with
`python3 -IB scripts/test-coverage-profile-regions.py`. They do not invoke
Cargo, run WATT, or claim a native coverage result.

## Current joint gate handoff

The shell gate now requires the current four-mode preflight, reviewed
ordinary sharded inventory, retained exact base seal, Linux integration
inventories, isolated profile-producer receipts and joint success
condition. Historical JIT-only revisions retain their legacy behavior;
the current optional feature declarations cannot use that fallback. Preserve the existing JIT guard and independent
negative checks. The GC module belongs to the ordinary unit and operator
builds. Any new operator-only mappings require independent hits even when
the same lines run in unit tests. The exact inventories must come from the compiled
libtest executables and independently reviewed lists, not source regex
counts or a Cargo process's status alone.

## Cargo target and runtime evidence

Before registration, compare the ordinary test inventory with the targets
reported by `cargo metadata --locked --offline --no-deps --format-version 1`.
The current package has 35 targets including 30 ordinary test executables,
four feature-gated targets and one build script. The manifest has no library
and no doctest target. A new library or rustdoc suite requires separate
review. The gate records the actual target kinds and flags in the base seal.

Check both spellings of the Cargo configuration file in the checkout, its
ancestors and Cargo home. Reject target runners including conditional
runners, a forced build target, includes and overrides of the reviewed
runtime, worker, profile or cache settings before dispatch. Only the
explicit host runner installed by the coverage script may register
targets. Every Cargo callback and every group must match the same digest
of the working directory, PATH, LD_LIBRARY_PATH, CARGO_MANIFEST_DIR and
OUT_DIR. The base seal and resume check the digest against the original
registrations. Keep the underlying paths private.

## Authorized ordinary broker coverage

The four-mode run also requires a private broker plan approved for the exact
clean tree. Keep the existing host reservation while the transient controller
and its separate worker use one reserved CPU. Follow the [cooperative proof
prerequisites](../tests/build-service/containment/BROKER.md). In this phase
the gate and worker must both use the same reviewed, sealed **normal** CLI
from this checkout with the internal generation gate. Keep it outside the
Cargo target being instrumented. Preserve the normal executable and its
build provenance separately. An instrumented worker would introduce a
producer in the service's intentionally empty profile store.

Set `WATT_COVERAGE_BROKER_PLAN` to the canonical absolute path of a JSON
object with exactly the following fields. Supply the reviewed digest of
its original bytes in `WATT_COVERAGE_BROKER_PLAN_SHA256`.

- `tree` is the full Git tree ID for the ordinary inventory.
- `cpu` is CPU 4 in the current physical reservation.
- `service_cases` must be `withdraw-loss-recover-dispatch-saved`. This authorizes
  the three additional supervised trials on that CPU under the same leases.
- `trust` is `cooperative-user-manager`. `storage` is `trusted-cooperative`.
- `free_floor_bytes` is the required 1 GiB floor (1073741824 bytes) above
  the 64 MiB reservation.
- `tools` contains canonical absolute paths under `WATT_SYSTEMCTL`,
  `WATT_SYSTEMD_RUN` and `WATT_BUILD_CLI`, plus each corresponding lowercase
  hexadecimal digest under the same name with suffix `_SHA256`.

Leave `WATT_BROKER_PROOF` and `WATT_BROKER_COVERAGE_ROLE` unset for Cargo.
The ordinary test
`build_jobs::server::broker_fixture::broker_coverage_needs_separate_operator_approval`
checks refusal without authorization. The [supplement](../scripts/coverage-broker.py)
rechecks the plan after sharding and invokes this exact case on the same
instrumented unit executable inside the capped service. The provisioner,
live producer, restart reader and gate control must each exit successfully.
The fourth process runs an isolated protocol check against the controller's
own Unix socket inside its actual service. It accepts and rejects operator
permits, refuses a malformed plan, and builds the reference module under a
10 s gate deadline. It exits normally so its counters can flush. Require
the bound receipt and the same reference bytes. Each process needs its own
raw profile, actual PID, unit module ID and matching discovery schema.
This restart check contributes exactly four records. Keep
`broker/SHA256SUMS`, the byte witnesses, journal, ledger and raw profiles
with the ordinary receipt. The base seal and final publication verify
the manifest again. The operator proof's standalone test executable cannot
substitute for these unit profiles. No profile is attributed to the stopped
CLI gate. The hidden CLI dispatch and full line and function thresholds
remain separate requirements.

The ordinary runner also executes withdrawal, loss recovery and dispatch.
Standalone trials previously ran outside this runner, so their counters
could not attest to the current object. The service supplement now uses
the ordinary unit executable and the same sealed normal worker. Only the
successful provision, withdrawal, recovery, source writer, source reader,
saved-test writer and saved-test reader supply profiles. The two saved-test
roles use their own ledger and journal. Require a sealed pair, an exact
case report, no module and byte-identical products after read-only restart.
Exclude both dispatch trials' listing and provisioning profiles. The deliberately interrupted controller must exit 76 and
never supplies coverage. Keep the service manifest and raw files alongside
the broker receipts. Each role is verified before merging, on replay and
before publication. An earlier diagnostic run cannot substitute for them.

Nested Cargo fixtures inherit the outer workspace wrapper unless the test
runner separates their environment. The outer wrapper authenticates a
single WATT CLI link and rejects an unrelated workspace's compiler probes.
Discovery and test children use the ordinary instrumentation wrapper after
the runner checks the outer wrapper and lease directory. They retain the
group profile destination. The shared-target regression switches workspaces
three times and checks the embedded tools after every switch.

## Extra-scope runner prototype

The additive Linux runner `scripts/coverage-extra.py` uses the ordinary
coverage run's actual inherited fd9 lease. Supply a private retained
evidence directory and a base spec containing the independently verified
ordinary/JIT object/profdata pairs, source/config/toolchain identity and
exact preflight inventory. The caller must validate the original complete
ordinary/JIT receipts; this prototype does not replace those gates.
For discovery only, the base spec needs the identity fields but not the
completed ordinary/JIT modes.

Compile the two extra scopes separately and discover their exact actual
libtest inventories once:

```sh
python3 -IB scripts/coverage-extra.py "$work" "$receipt" "$identity_spec" --discover-only
```

This returns 2 pending independent case-list review and leaves exact
artifacts, Cargo JSON, embedded CLI dependency paths and discovery profiles
in the private run. Review the proposed `extra-review-plan.json`; its
digest binds both prepared artifact receipts. Resume on the same objects
without compilation:

```sh
python3 -IB scripts/coverage-extra.py "$work" "$receipt" "$verified_base_spec" \
    "$work/extra-review-plan.json" --reviewed-plan-sha256 "$reviewed_plan_sha" --resume
```

A pre-reviewed complete list can instead use the one-shot command without
`--resume`. The current thread integration inventory has four actual Linux
tests (including fixed-pair memory index/zero growth/busy cancellation).
The complete Linux integration listings must match the named operator and
thread tests in `scripts/seed-package.py`. All those cases must execute.
The required unit selectors are a lower bound. Review the complete actual
libtest discovery before adding any other unit selectors. The original complete
ordinary and JIT suites are not rerun by this runner. A completed extra
scope from this exact run can be verified and reused if the other scope
failed; an incomplete scope is retained rather than overwritten.

The caller supplies actual reserved CPUs and `CARGO_BUILD_JOBS`. Optional
`--operator-warm-target` and `--threads-warm-target` are already completed,
operator-authorized dependency targets on the admitted host. Copy them
only by reflink, never modify the donors or hard-link mutable targets.
The actual root compiler artifacts must be fresh builds of the current
coverage configuration. No whole native suite is run per extra scope.
A fresh target without a verified warm dependency donor will build its
necessary dependency graph; coordinate that compilation with the shared
resource admission.

The instrumentation wrapper uses a private compile-time cfg. Only that
build forwards the exact private LLVM profile destination and verified
inherited lease root through the thread test and supervisor environment
clears. The ordinary shipping pair and uninstrumented tests do not compile
this adapter. A separate watchdog owns the tracer; runner death or expiry
terminates its process group, and strace kills tracees on tracer death.
Each normal process must have one matching module/PID raw profile opened
by that actual traced PID or its own CLONE_THREAD descendant. Only a
supervised stop in the park/send or busy/observe tests may omit the
hidden worker's profile. The matching supervisor must create that child,
successfully send SIGKILL to its PID, reap it with that signal and exit 2.
Check the exact inputs, entry names, cancellation flags and retained traces.
The integration tests still have to prove cancellation or deadline expiry
and a successful subsequent run.
Do not count discovery, build-script, test harness or killed-worker counters.
Merge only verified raw files per exact executable using failure-mode=any.
Retain all producer, profile, artifact and test receipts.

The final classifier sees the four independent mode specs. If its reviewed
mapping digest is absent, it writes the proposed mapping and uncovered
regions, returns nonzero and preserves all raw evidence. Reverify directly
with `coverage-profile-regions.py four-profile-spec.json
--reviewed-delta-sha256 ...` after independent mapping review; no tests
need repeat. A scope runner success is not a joint coverage PASS until
the full final classifier, original ordinary/JIT statuses, reviewed
inventory and independent QA all succeed.

## Ordinary test setup

In the sharded four-profile gate, Cargo builds the ordinary suite with
`profile.dev.package.cranelift-codegen.opt-level=1` alongside the existing
SHA-256 dependency override. This changes how Rust builds the guest
compiler backend. It preserves WATT instrumentation, debug assertions,
overflow checks and the guest execution settings. The JIT, operator,
threads and clean offline builds keep their separate recipes.

The extra compilation cost is paid on a cold dependency build. In one
instrumented comparison, six WATTLE invocations took 14.545 seconds at
the original level and 4.881 seconds at level one. The commands covered
two missing inputs, two invalid sources, a build and a run. Their output,
exit status and disk contents matched. These times exclude building the
CLI and preparing the disks. Compare build and execution time separately
when evaluating the full gate.

Each environment test receives private host files and a new disk.
Repeated image fixtures in one test process copy the initial bytes
captured after installing all five modules. Directory disks still install
every module through the CLI because their revisions can depend on file
metadata. The fixture never saves a guest execution result.

## Recovery during ordinary dispatch

The four-profile gate checkpoints each ordinary group under its existing
private run lease. The scheduler fills parallel slots with the longest
measured groups first when the eight-slot partition matches. It waits for
all ordinary peers and their receipt writers before admitting the complete
`watt/0` unit suite. This protects the worker audit from competing test
groups. The 250 ms worker limit remains in force. A failure reports
monotonic nanoseconds for the completed preparation, work and profile
walks, open, write, synchronization and final allocation steps. Compare
`deadline_crossed` with the phase that observed the failure. Neither
field identifies the cause of an operating system delay.

Only a terminal ordinary libtest failure can qualify for **one** reviewed
continuation. Preserve the first failure and investigate it. Use the same
operator reservation, private checkout, invocation environment, affinity
and immutable inputs. Reacquire the shared host lock before either command.
The shell takes the original run lock on a new file descriptor and refuses
a live holder. From the same checkout, use the absolute paths reported by
the failed command.

```sh
scripts/coverage.sh --group-review "$work" "$receipt"
sha256sum "$work/group-review.json"
```

The reviewer checks the original log, the case lists in `reuse` and
`rerun`, and the excluded profiles. Check the source, compiler, host,
boot clock, runtime, CLI, each test object and embedded map, raw identities
and LLVM schemas. Match each reused group to its exact discovery and
terminal output, producer trace, exit, reap and closed output stream.
Check that the two sets partition the reviewed inventory exactly and
that exclusive and parallel intervals do not overlap. Obtain independent
approval of the exact review bytes before supplying the digest.

```sh
scripts/coverage.sh --group-resume "$work" "$receipt" "$approved_group_sha"
```

The continuation verifies those bytes and inputs again. It quarantines
failed evidence and repeats only the unresolved groups, including the
partition that creates disposable nested Cargo objects whose coverage
maps no longer exist. The unit suite always runs fresh after a failure.
Retain `tests.failed.log` and inspect the separate attempts in
`group-records/`. The final manifest covers these records and the
checkpoint files. Normal verification still requires the exact complete
inventory and every coverage threshold. The ordinary/JIT seal and both
later reviews below remain mandatory.

Stop on a timeout without terminal proof, an incompatible object, changed
environment, incomplete group checkpoint, rejected review or failed
continuation. Do not edit the evidence to make it eligible or import
profiles from another run. Diagnose the failure before a fresh campaign.
This recovery mechanism does not resume a failed build, report or later
feature scope. The separate `--resume` command below requires a successful
ordinary/JIT seal.

## Mandatory shell workflow

Run the existing `scripts/coverage.sh` only with the independently
reviewed full ordinary inventory (`WATT_COVERAGE_INVENTORY` and its
SHA-256), actual admitted `WATT_COVERAGE_SHARDS`/`CARGO_BUILD_JOBS`,
the original serial test settings and a new private
`WATT_COVERAGE_EVIDENCE_DIR`. The current four-feature-source tree refuses
an unsharded ordinary suite or filtered Cargo arguments before compilation.
Set optional `WATT_COVERAGE_OPERATOR_WARM_TARGET` and
`WATT_COVERAGE_THREADS_WARM_TARGET` to already completed authorized
dependency targets if available; only reflink copying is permitted.

The first invocation completes the ordinary and original JIT gates
once, seals the real objects, profiles, case lists, source/config/toolchain
and same-run lease, then discovers the two extra scopes' actual inventories.
It exits nonzero while awaiting independent review. It prints the private
work and evidence paths. The original JIT strict and environment-pair
profiles remain distinct; a separate same-CLI indexed union is used only
for source mapping coverage.

Review the generated `<work>/extra-review-plan.json` and its exact digest.
Then resume with the same retained work/evidence (no rebuilding and no
ordinary/JIT rerun):

```sh
scripts/coverage.sh --resume "$work" "$receipt" "$reviewed_plan" "$reviewed_plan_sha"
```

This executes the two exact feature scopes and retains their actual
producer evidence, four-profile spec and mapping review log. The classifier
checks the SHA-256 digest of the bytes it parses. Its parent captures both
output streams in one pipe and hashes those bytes before accepting the
saved log. The status pins both the input and the output. Two runs can
share a mapping digest even when different regions are uncovered. The gate
exits nonzero until the exact mapping digest is independently approved.
If a feature fails, completed same-run scopes remain verifiable and
incomplete evidence is not silently overwritten.

After reviewing every additional mapping/uncovered record, finalize:

```sh
scripts/coverage.sh --finalize "$work" "$receipt" "$reviewed_delta_sha"
```

Finalization revalidates the same source/config/toolchain, retained
ordinary/JIT objects, case/producer inventories, raw and indexed profile
identities, approved extra plan and all four statuses. It recomputes
the reviewed exact mapping digest from the already evaluated immutable
spec/log, so it does not rerun tests or LLVM exports. Any missing,
changed, failed or uncovered evidence returns nonzero and preserves the
private directory. The checked assessment in `four-profile-final.json`
is provisional until the runner reacquires the same lease, checks ownership,
verifies the receipt checksums and publishes `COMPLETE` atomically. The
publisher checks the assessment against the digest supplied directly by
the verifier. It rechecks the approved plan, classifier result, base and
feature manifests, profiles and exact outer checksum list. If a
descendant still holds the lease, retry finalization after it exits. The
runner revalidates the evidence and requires an identical assessment.
A later scratch cleanup failure produces a warning and leaves the verified
result in force. No phase may accept evidence from another checkout, lease
or run.

LLVM may report more summary lines than explicit LCOV DA rows; compare
LF/LH/FNF/FNH with the exact matching LLVM JSON file summary, check each
unique emitted DA line against the JSON counted segments, and check
feature-only lexical function and code region identities independently.
No synthetic DA row or borrowed feature counter is added. Every actual
raw file must match its exact module and decoded counter schema and have
a successful write-capable traced open by its real process or a traced
thread of that process.
