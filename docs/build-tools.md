# WATT build tools and distributed test workers

**WATT-076 design.** The CLI and MCP operations here are proposed.
The local Rust test worker experiment exercises the compiler project's
test adapter. Other WATT projects use the native WATT adapter by default.

## Developer workflow

A developer or authorized agent edits files in its project workspace,
then submits a build or test job. The same service core handles requests
from the WATT CLI and MCP. It assigns a job ID immediately. Clients
can inspect status, cancel a job and retrieve results. When a job has
produced an artifact, the client explicitly asks to list or get it.
Builds do not automatically copy files back into the editing workspace.

The following operations share one native implementation.

| Operation | Purpose |
| --- | --- |
| Submit | Project, selected profile and optional resource limit. Return job and immutable snapshot IDs |
| Status | Queue position, worker, lifecycle, progress and errors |
| Cancel | Cancel an authorized job and eventually confirm terminal state |
| Result | Exact completed build/test receipt, failures, reports and artifact IDs |
| Artifact list | List the authorized job's published artifact names, media types, sizes and digests |
| Artifact get | Read one authorized artifact by job and artifact ID |
| Artifact pull | Stage and verify a chosen artifact at an authorized destination on explicit request |
| Worker add | Owner-authorized setup of a compatible local or SSH worker |

Names and argument spelling need review. Commands such as
`watt build submit`, `watt build status`, `watt build artifact get`
and `watt build worker add` illustrate the intended namespace only.
The existing `watt build FILE -o OUTPUT` and `watt test FILE` remain
valid, including literal paths that resemble proposed command words.
There is no required CI script, Git repository, GitHub workflow or
NixOS knowledge.

## Small-project defaults and a reusable project description

A small project can select an existing WATT source entry point for
a build or test directly. The default native WATT adapter compiles
that entry and its explicitly resolved local dependencies using the
pinned toolchain, discovers the original test inventory for the selected
test input, and emits the same Wasm, reports and exit semantics as
the ordinary WATT commands. It does not infer a broad whole-directory
build or silently select one of several ambiguous entry points.
A missing or ambiguous entry point is an explicit validation error.

A project may optionally declare named profiles in a versioned project
manifest. Format and filename are not fixed here. Keep this data
declarative, small and independent of the source-control provider.
Each profile declares the following fields.

- A typed, versioned adapter/operation and explicit primary inputs.
- A complete bounded input closure including local source dependencies, fixtures
  and configuration needed by the adapter, plus pinned built-in
  tool/library identities. Reads outside the declared snapshot or
  unpinned external dependencies fail instead of reading host state.
- The selected target and toolchain identity, typed supported options
  selected by the operator, test
  requirements, and upper resource/time limits.
- A named output allowlist of snapshot-relative build products, reports
  and optional coverage evidence, with per-artifact and total byte limits.
  Outputs may not collide with input paths.

The native service owns the recipe schema and verifies every profile
against the selected adapter and worker capabilities. Extension adapters
are separately implemented, installed and enabled by the trusted local
operator. Project manifests and MCP requests may select a supported
recipe but may not install native executables, invoke a free-form shell
or escalate capabilities. The existing Rust libtest coordinator is
a candidate internal adapter for compiler development.

For example, a Sunwake project profile could select its WATT source,
resources and fixture closure, declare the Wasm and static test report
as outputs, and request native WATT build/test operations. A later
browser or device adapter could cover separately authorized checks.
No Sunwake worktree, remote browser, device or project files are
needed to test this first generic interface.

## Feature-specific testing and joint acceptance

Independent feature work is the unit of routine development. Give each feature
an explicit test entry or reviewed profile containing its positive and negative
cases and the relevant native, WATTLE and Studio checks. Submit separate jobs
for independent features; workers may execute them concurrently on separately
reserved resources. Keep queue, setup, execution and reporting receipts separate.
Do not require a Git checkout, CI script, Nix or GitHub to select a WATT test.

For a source test, the local worker candidate runs the ordinary test command
on the sealed closure of a project-relative `.watt` or `.wat` entry. It does
not cache verdicts. The launcher supplies each project's private socket.
For parallel jobs use two separately authorized worktrees with disjoint
scratch and output paths, a shared admission ledger and compatible grants.
One project accepts only one unsettled reservation at a time.

```sh
WATT_BUILD_SOCKET="$FEATURE_A_SOCKET" watt build submit --source tests/feature-a.watt --recipe test
WATT_BUILD_SOCKET="$FEATURE_B_SOCKET" watt build submit --source tests/feature-b.watt --recipe test
```

Copy each returned job ID. Use the same socket for all queries about that
job. Repeat the status check until the job reaches a terminal state.

```sh
WATT_BUILD_SOCKET="$FEATURE_A_SOCKET" watt build status --job JOB_A
WATT_BUILD_SOCKET="$FEATURE_B_SOCKET" watt build status --job JOB_B
```

Read the receipt and list the available artifacts. For a successful test,
read the full stdout artifact in chunks and check the cases against the
reviewed inventory. Repeat with the other socket and job ID.

```sh
WATT_BUILD_SOCKET="$FEATURE_A_SOCKET" watt build result --job JOB_A
WATT_BUILD_SOCKET="$FEATURE_A_SOCKET" watt build artifact list --job JOB_A
WATT_BUILD_SOCKET="$FEATURE_A_SOCKET" watt build artifact get --job JOB_A --artifact stdout --json
```

The first chunk starts at offset zero. Read the JSON `bytes` array.
For each subsequent request add `--offset N`, where N is the total byte
count already received. Stop at the listed length and verify the digest.

The same candidate MCP request uses `build_submit` with
`{"recipe":"test","source":"tests/feature-a.watt"}` and `build_result` with
`{"job":"JOB_ID"}`. The paths above are illustrative project test entries, not
files supplied by the WATT compiler repository. Read the actual case inventory
and result, not just the successful submission or process exit. This is a
selection of one WATT test source, not a new public case-filter API. A worker
must fail or report an explicitly empty inventory instead of accepting it as
feature proof. The candidate does not yet authenticate exact case inventories
in its native receipt; until that is implemented, verify them independently
against the sealed entry and its actual output. Do not claim that a public
deployed worker already supports this workflow where the frontend is absent.

For compiler development, the reusable internal adapter must select an
operator-reviewed named profile mapping to exact Cargo target/case IDs (or a
WATT test entry, a compatibility fixture or a Studio check), not arbitrary
shell commands. An independent expected inventory is sealed with the source,
fixture, adapter, toolchain/ABI and build identities. Expand any reviewed
selector against the actual executable listing and reject zero, extra,
duplicate or missing cases. Execute only those exact cases on the matching
sealed artifacts with independent mutable scratch and profile paths. Record
the selected and actual IDs, command identity, exit codes, artifact digests,
feature and dependency scope, and QA outcome. For example a split compiler
semantic-type family is one reviewed profile with all its current exact test
names, not a broad `cargo test` invocation for every edit. The local worker
candidate supports typed WATT recipes. Its saved-test option requires the
operator to pin both the suite and its target. A compiler Cargo profile
still requires an adapter. Do not add a free-form command or reinterpret an untrusted manifest as code.

For example, the following is an illustrative **adapter selection record**
for the fixed-v2 benchmark regression family, with exact case names present
in the compiler tree when this policy was written. It is not a public request
schema or a claim that these are every affected case for a future change.
The trusted adapter expands its reviewed profiles from such selections and
adds all affected cases, fixtures and the input/build identities before
admission. Unit cases are selected by their full module-qualified libtest IDs.

```json
{
  "profile": "fixed-v2-benchmark-regressions",
  "native": {
    "measure": [
      "benchmark_v2_checks_every_call_and_rejects_bad_bindings_before_start",
      "benchmark_v2_checks_ordered_bits_and_empty_rows_in_mixed_suites",
      "benchmark_v2_reserves_the_resolved_report_before_publication",
      "benchmark_v2_roundtrips_typed_inputs_and_observations"
    ]
  },
  "wattle": {
    "environment": [
      "watt_benchmark_v2_runs_saved_modules_and_rolls_back_failed_reports"
    ]
  },
  "studio": {
    "studio/test.mjs": [
      "Studio binds C0 fixed and mixed benchmark wrappers before invoking any case"
    ]
  }
}
```

A compiler-profile job returns one feature result with every selected phase's
status and immutable report/artifact IDs, while preserving the original
per-case receipts. A missing phase or case prevents feature acceptance. The
operator chooses the profile by its registered name and version; the client
never supplies a shell, executable path or an unrestricted argument vector.

A feature's scoped receipt is eligible for independent integration when every
required affected check passes and QA verifies the exact snapshot and dependency
closure. Compatible independent changes may be reconciled immediately, without
forcing repeated full test campaigns. If a reconciliation changes shared
compiler, host, adapter, fixture, ABI, dependencies or relevant configuration,
rerun affected checks and record the new identity; leave unchanged evidence
attached to its original scope. Keep an explicit list of remaining joint
acceptance obligations. A scoped passing receipt never asserts whole-project
coverage or release readiness.

Once the combined integration candidate is ready, schedule one shared full
acceptance campaign for its exact source, complete inventory and required
host/guest/Studio profiles. Collect fresh coverage for every original assertion,
including negative cases and separate optional-feature coverage, at the existing
100% Rust line/function and WATT executable-line thresholds. Share the result
with independent QA; do not duplicate the campaign per feature or count a cached
verdict as fresh coverage. If an integrated input changes after the run, identify
the affected evidence and satisfy the required final gate for the actual
candidate rather than claiming the older result applies.

## Identities, snapshots and worker execution

The owner registers a project by a local opaque project ID and an
authorized workspace root. Neither a client-supplied absolute path nor
an SSH destination is itself project authorization.

At submission, seal a canonical manifest of actual file paths, sizes
and content digests for the profile's complete dependency closure.
Read the saved workspace bytes, including authorized uncommitted changes
and new files. Exclude unrelated files and credentials. Bind the project
ID and monotonic generation to this submission and its output receipt.
Include the profile schema, target, toolchain and adapter identities.
Reject path traversal, symlinks, ambiguous/colliding paths, undeclared
dependencies and changed inputs during snapshot creation. Use a
versioned canonical encoding and a cryptographic digest for the
snapshot and build identity. The build identity additionally binds the
exact typed recipe, relevant compiler/host ABI and options. A job ID
is a separate service-generated ID for an individual submission and
execution. Reusing an input digest never implies a fresh test pass.

Only immutable, verified setup or compiled artifacts may be shared.
Jobs receive independent mutable scratch/storage, imports, resources
and test output paths. Default builds and tests run without new grants.
File edits after submission belong to the next snapshot. Active jobs
remain bound to their original inputs and do not read current editor
state. Use fresh test executions, disjoint complete case inventories,
and unique raw profiles if coverage is required. Never cache or
invent a passing verdict.

The service enforces resource admission across cooperating local
workers, durable job state and process-tree cleanup before remote
deployment. A worker advertises its protocol version, trusted adapter
versions, compiler/ABI, CPU capabilities and available resources.
An authorized independent machine may attach over correctly verified
normal SSH with existing credentials and a fixed restricted WATT worker
stdio entry point. No arbitrary remote shell recipe, extraction of SSH
keys or new public port is required. Validate immutable artifact
digests on transfer. Do not assume an incompatible worker's native
binary can run on another host. Later a pinned Nix shell can supply
a common reproducible builder/worker toolchain internally, without
becoming a user prerequisite.

## Explicit artifact retrieval

The service publishes only declared outputs after sealing an execution
receipt. Each artifact has a job ID, logical output name, byte length,
media type and content digest. Its immutable bytes are stored
content-addressably. Publication never includes arbitrary worker
files, ambient environment data, logs containing secrets or input
source merely because it was reachable. A failed or cancelled job can
expose its declared diagnostic reports, labelled with the job's actual
state, but not silently publish an incomplete product as a successful
build.

Artifact list and get verify project and job authorization every time.
Get resolves the exact requested artifact ID, checks that the receipt
belongs to the requested job and snapshot, and streams bounded bytes
with digests and sizes. It never silently retrieves a newer run or an
artifact for another project. MCP can return an authorized file handle
or bounded chunks. The CLI and MCP call the same retrieval logic.
An explicit materialization request authorizes only the designated
destination under the selected allowed root. Reject traversal,
symlinks (including ancestors), path collisions, wrong length or
digest, stale or mismatched identities and unrelated existing files.
The initial policy is no overwrite. A later deliberate replacement
operation would require an explicit separately checked expected old
digest.

Write to a private unique temporary file on the same filesystem and
verify the complete length and digest before atomic no-replace
publication. Use a reviewed native filesystem adapter that prevents
races at the destination. Recheck authorization, the live source snapshot,
generation and destination under the project write guard immediately
before committing. Refuse publication if any changed or if the adapter
cannot enforce these guarantees. Failure, interruption or cancellation
removes only this operation's temporary file. The worker cannot choose
the client's destination. An authorized client can list and read an
older immutable result by its exact ID and original snapshot. A stale
result cannot be installed into the active workspace.

## Compiler project adapter

Build once for the exact source tree, Cargo.lock, toolchain, ABI,
features, settings and instrumentation. Bind the CLI, executables,
verified seed and C2/C3 pair, tools and initial disk bytes to a
versioned manifest. Keep the original absolute CLI path embedded by
Cargo. Bundle immutable tools once per worker or run compatible exact
cases in a single process so bootstrap setup survives. The compiler's
existing [ticket setup](../scripts/ticket.sh) copies separate disks.
Preserve separate writable copies, stores, sessions and grants for
each case. Disk creation, migration, bootstrap and cold-start controls
perform their own setup. Check [bootstrap identity](../scripts/compat-bootstrap.mjs)
and use the [scratch ownership rules](../scripts/scratch.sh).

For the compiler tests, expand selectors against the built test inventory.
Starting with `f072a4c`, the `ai` target has six `shell_authoring_` cases,
and `cli` has fourteen `semantic_types_are_checked_before_erasure_` cases.
The old authoring name now selects one case. The old exact semantic name
selects none. For the two complete families, use these filters on that tree.

```sh
cargo test --locked --test ai -- shell_authoring_ --test-threads=1
cargo test --locked --test cli -- semantic_types_are_checked_before_erasure_ --test-threads=1
```

Check the exact names and counts before accepting a result. Keep the two
listing profiles separate from the execution profiles. The local run
recorded 20 distinct tests. This changes the Linux inventory from 604 to
622 on that tree. It leaves the earlier full run pinned to its original
inventory. The worker acceptance still requires a complete profile union.

Admit work by physical host. Count VMs on that host together. Check CPU
placement, available memory, disk and pressure against the aggregate
admitted jobs. A constrained or unreserved shared host uses the conservative
fallback in [AGENTS.md](../AGENTS.md) until cooperating workers have a
verified common admission mechanism. On a dedicated or explicitly reserved
worker (local or authorized SSH), size each phase to its actual reservation,
not the fallback from another host. Bound the full process tree, including
nested Cargo, libtest, Rayon and guest work, and account for their combined
parallelism. Record configured and effective CPU placement, build jobs,
test threads, memory and disk headroom, pressure, observed peak usage and
wall time. Raise configurable budgets in measured steps when headroom and
isolation are verified; reduce them or defer further admissions when pressure
or limits are reached. Do not interrupt an active check merely to change its
budget, lift a conflicting resource lease, impose an arbitrary universal
worker count, or omit cases to improve timing.

Distinguish a build or other mutable setup from a test of already sealed,
read-only artifacts. The former leases only its actual mutable resources.
The latter uses a private scratch directory, profile and output path; it
may start while the former is running when the aggregate resources and
nonoverlapping access are independently verified. An exclusive build
cache lease must not become a host-wide test mutex. A job that cannot
prove its immutable inputs, independent scratch or resource budget waits
or fails with the specific reason. Do not bypass an actual conflicting
lease. An authorized SSH worker applies the same admission policy.

Schedule eligible short checks promptly while preserving progress of
older heavy jobs. Expose both queue time and execution time in status
and receipts. A deterministic scheduler regression must demonstrate that
a short job on sealed objects begins before an independent long build
ends when resources suffice, that jobs sharing mutable resources do not
overlap, and that insufficient CPU, memory or disk, cancellation and
worker loss release or retain the appropriate lease safely. Multiple
worktrees on the same host must share admission state. No job may skip
its assertions merely because another job performed a test. Keep queue,
setup, execution and reporting wall time and CPU separate.

Bound list and execution time, reap child processes on cancellation and
isolate discovery profiles.

Compare the complete expected inventory to actual case and profile IDs.
Reject missing, duplicate, empty, wrong-job or wrong-build evidence.
Merge fresh raw profiles only for matching LLVM tools, source and
instrumented objects. Check doctests and the executable WATT inventory
separately. Keep every acceptance and rejection case and 100% Rust line
and function and WATT line coverage. Keep the diagnostic JIT experiment
limited to its own eligible cases. A reused development result supplies
no fresh coverage.

## Opt-in grouped coverage sharding

Default coverage remains serial. With an explicit physical-host admission
lease and observed CPU/RAM/disk headroom, select `WATT_COVERAGE_SHARDS=N`
(up to the assigned CPU affinity) and `CARGO_BUILD_JOBS=M` (same bound).
Retain `RUST_TEST_THREADS=1` and `RAYON_NUM_THREADS=1`. Cargo builds once,
selects the unfiltered native suite and provides its normal runtime environment.
Only `ai`, `cli`, `environment`, `measure`, `qa_regressions`, and
`source_tools` use deterministic disjoint groups of exact names, preserving per-process immutable setup reuse; all other targets run
once as before. Python 3.11+ and Linux flock support are required.

Require `WATT_COVERAGE_EVIDENCE_DIR`, an independently reviewed JSON inventory
at absolute `WATT_COVERAGE_INVENTORY`, and its independently fixed SHA-256
in `WATT_COVERAGE_INVENTORY_SHA256`. The JSON has exact `tree`, `total`, and
`targets` (target name to sorted unique test names). A runtime listing is
checked against this inventory, never used to define expected coverage.
Every target, case, raw-profile identity and executable hash is verified
before merging; discovery profiles stay outside the merge. The run-owned
lease is inherited by children and cleanup refuses active descendants.
The ordinary Rust and WATT coverage requirements are unchanged. No cached
verdict supplies coverage. A failed or incomplete receipt cannot pass.

Before adoption, compare exact serial and grouped inventories and coverage
counts, actual cancellation, peak RSS/disk/CPU and elapsed time. Select worker
counts from measured resource headroom (e.g. 2, 4, then 8 on a dedicated host),
not a fixed implementation cap. This pilot does not provide physical-host
admission by itself; that service must reserve resources first.

## Staged definition of done

1. **Generic local submission.** A typed shared service core accepts the
   default native WATT source-entry build and test recipes. A second
   small independent WATT fixture with a declared custom profile
   demonstrates that it is not compiler-specific. Reject ambiguous,
   stale or incomplete snapshots, unknown recipes and escaping inputs.
   CLI and MCP submission/status/cancel/result exercise the same core.
   Ordinary direct WATT file commands remain compatible.
2. **Artifact list/get.** Build once, receive an immutable artifact ID,
   retrieve explicitly, verify exact bytes, and demonstrate independent
   simultaneous jobs. Test no automatic write-back, path/digest/size
   rejection, unauthorized or cross-job retrieval, existing-file
   protection, interrupted transfer cleanup and atomic publication.
3. **Isolated execution and admission.** Independently verify worker
   resource limits, resource-specific leases, independent short and
   heavy job progress, queue and cancellation/restart accounting, no
   missing/duplicate test cases, unchanged original assertions, and
   correct receipts. Verify immutable setup reuse without sharing mutable
   state or test verdicts. Demonstrate and measure these controls on a
   host with jobs from separate worktrees.
4. **SSH worker.** With an owner-authorized destination, attach a real
   compatible worker using normal SSH, verify host key and bounded
   stdio protocol, transfer exact snapshots/artifacts, reject wrong
   version or digest, and handle worker disconnect and cancellation.
5. **Acceptance.** Measure matching workloads once per required gate. On the compiler project retain the full
   original native, Rust and WATT coverage requirements, including
   separately identified optional feature coverage. On a second WATT
   project independently verify the declared build artifacts and
   original tests. Record source, toolchain, worker, artifacts, test
   inventory, receipts, results and elapsed times.

No MCP server, generic adapter, distributed worker, project manifest
format or artifact retrieval service is implemented by this design.
The existing local libtest proof is intentionally separate.
