# WATT build tools and distributed test workers

**WATT-076 private Linux candidate.** The CLI and stdio MCP session
share one operator-started service on a private Unix socket. Production
resource enforcement, recovery and cross-host acceptance remain open.
The local Rust test worker experiment exercises the compiler project's
test adapter. Other WATT projects use the native WATT adapter by default.

## Developer workflow

A developer or authorized agent edits files in its project workspace,
then submits a build or test job. The same service core handles requests
from the WATT CLI and MCP. It assigns a job ID immediately. Clients
can inspect status, cancel a job and retrieve results. When a job has
produced an artifact, the client explicitly asks to list or get it.
Builds do not automatically copy files back into the editing workspace.

The first seven operations use the local broker. Queue position, detailed progress and worker enrollment are planned extensions.

| Operation | Purpose |
| --- | --- |
| Submit | Send only a source entry and recipe. The operator fixes the project, profile and limits. Return job and snapshot IDs |
| Status | Show the job ID, project, worker, status and queue duration |
| Cancel | Cancel an authorized job and eventually confirm terminal state |
| Result | Read the completed job receipt, including its outcome. List products separately |
| Artifact list | List the authorized job's published artifact names, media types, sizes and digests |
| Artifact get | Read one authorized artifact by job and artifact ID |
| Artifact pull | Stage and verify a chosen artifact at an authorized destination on explicit request |
| Worker add | Owner-authorized setup of a compatible local or SSH worker |

### Local job requests

The operator starts a private service explicitly and authorizes a
project and its permissions. The Linux transport binds one approved session
to a socket in an owner-only directory. The host checks the session on
every turn and advances worker cleanup even without a polling client.
A tool request cannot choose that endpoint, a project root, a compiler
or an SSH host. This requires no network port or background installation.

| Command after `watt build` | MCP tool | Tool arguments |
| --- | --- | --- |
| `submit --source FILE --recipe build` | `build_submit` | `source`, `recipe` (`build` or `test`) |
| `status --job ID` | `build_status` | `job` |
| `cancel --job ID` | `build_cancel` | `job` |
| `result --job ID` | `build_result` | `job` |
| `artifact list --job ID` | `build_artifact_list` | `job` |
| `artifact get --job ID --artifact NAME` | `build_artifact_get` | `job`, `artifact`, optional `offset` and `length` |
| `artifact pull --job ID --artifact NAME --destination FILE` | `build_artifact_pull` | `job`, `artifact`, `destination` |

For a test job, use `submit --source FILE --recipe test`. A read
starts at byte zero unless `--offset N` is present. Use `--length N`
to request 1 through 65,536 bytes, with 65,536 as the default. The
destination is one new file name under the approved output directory.
Use an attached value such as `--destination=--result.wasm` for names
that may look like options. Read access by itself does not allow installation.

Each connection carries one bounded JSON request followed by a write
half-close and one reply. The service uses the lower of the client's
reply allowance and the host's frame limit. It checks that an acknowledgement
will fit before starting a job, cancelling one or installing a product.
A full connection queue fails before transmission. After sending a request,
a lost reply leaves the outcome uncertain. Check the job and destination
before deciding how to recover. Clients never replay the request automatically.

A cancellation can stop a worker before the host can retire its reservation.
In that case the local reply has a null result and `"unconfirmed":"cancel"`.
The CLI adapter returns an error and MCP reports a tool error. Check the
same job's status with read permission. Host ticks continue settling the
original reservation after session revocation, without accepting requests
or delivering buffered replies for the revoked session.

An explicit job selector distinguishes these operations from
`watt build FILE -o OUTPUT`. For example, `watt build submit -o result.wasm`
still names a source file. WATTLE keeps the existing file grammar.
There is no required CI script, Git repository, GitHub workflow or
NixOS knowledge.

### Operate the local service on Linux

This candidate uses the *Human-friendly CLI design* recipe, revision
`5affb20e-b792-446a-9b3d-934b94fb30b4`. Help and version work without
a workspace, configuration or running service. Check the actual binary
with `watt --help`, `watt build --help` or `watt build artifact get --help`.

A trusted supervisor starts `watt build serve --config FILE` with the read
end of a dedicated pipe as standard input. It keeps the write end open
without sending data. For a foreground session in a shell, the following
command keeps that pipe open until the operator presses Enter.

```sh
read -r stop | watt build serve --config "$CONFIG"
```

On EOF the server stops accepting connections, revokes its session,
cancels its own unfinished jobs and waits for cleanup. The ledger keeps
uncertain claims for recovery. A client closing its socket or an MCP
client exiting leaves the service running. Retrieve outputs before
stopping an ordinary service. Only an explicitly configured durable
service can reopen verified products from a previous process.

Each service needs one operator-owned regular JSON file with mode 0600,
one hard link, a private parent directory and no symlink. Use one socket
per project and grant set. More projects can run on separate sockets
under the same host ledger. Only trusted processes may access these
directories. Access to a socket conveys its entire grant set.

| Required configuration | Operator responsibility |
| --- | --- |
| `project`, `source`, `scratch`, `output`, `profiles`, `socket` | Give a project name and absolute paths. Use distinct private roots on one mount, empty scratch and a fresh socket name. |
| `compiler_sha256` | Pin the exact executable. Keep it sealed outside all five roots on the same mount as the source, scratch, output, profiles and admission ledger. |
| `immutable_source`, `grants` | Supply a boolean and explicit booleans for `build`, `test`, `read`, `cancel` and `pull`. |
| `limits` | Set positive `files`, `input_bytes`, `output_bytes`, `time_ms` and `jobs`. The latter bounds retained jobs including imported history. |
| `transport` | Set `message_bytes`, `clients` and `timeout_ms` for the private socket. |
| `admission.ledger`, `admission.epoch` | Supply the existing canonical ledger directory and exact 32-digit hexadecimal epoch. The server never initializes a replacement. |
| `admission.budget`, `admission.worker` | Set explicit `cpus` arrays of CPU IDs, `memory_bytes` and `disk_bytes` in both. The shared budget also requires `jobs` (ledger capacity, including waiting tickets) and `tasks` (concurrent threads across all workers). |
| `admission.host` | Set `cgroup_root`, `memory_floor` in bytes, `pid_floor`, `pid_headroom`, `scratch_available_bytes`, `tasks` and `pressure`. The latter has `cpu`, `memory` and `io` ceilings in hundredths of a percent for the 10-second pressure average. |

The host ledger counts tasks, memory, disk and disjoint CPU sets. It uses
v3 without stores, v4 with uncharged stores and v5 for positive reserves.
A positive v4 charge blocks the pool. Preserve the evidence, drain and
reconcile all projects under the old policy, then provision a fresh epoch.
Never reset a live ledger. Each job's `admission.host.tasks` includes the
launcher, two pipe readers and at least one child thread. Reserve headroom
separately for the service and other host users.

The launcher narrows its own affinity to the granted CPU set and checks
the result before starting the CLI. Admission uses the smaller of the
operator allowance and live free space on the scratch filesystem. Worker
checks sample child RSS, thread count and allocated scratch and profile
blocks. A sampled excess stops the job. Short peaks between samples
require independent kernel limits.

The supervisor must verify the full cgroup v2 hierarchy, reserve the
reported headroom, enforce resource limits and arrange recovery outside
the service. Admission measures availability and coordinates cooperating
workers. The ordinary reservation service samples its direct worker. The durable
build service additionally verifies dedicated kernel controls and retains
receipts. Keep the existing host locks until all workers participate. Use the same host ledger for every cooperating
worktree. SSH worker enrollment requires a separate host authorization.

Set `immutable_source` only when the operator excludes every writer for
the service lifetime. The socket service requires this guarantee and
`read` for `pull`. For an editable project, keep both `immutable_source`
and `grants.pull` false. Authorized clients can still read results,
list artifacts and get their bytes. The separately tested in-process
editor can also authorize installation under its shared write lock and
monotonic revision. A matching digest alone cannot detect an intervening
edit followed by restoration of the original bytes.

### Verify a capped worker service

The private `admission.host.service_unit` object is required for the
supervised durable adapter. Ordinary reservation-only configurations may
omit it. Set `path` to the absolute cgroup directory beneath `cgroup_root`.
Specify `cpu_quota_us`, `cpu_period_us`, `memory_bytes`, `swap_bytes` (zero)
and `tasks`. The service checks its live cgroup identity, membership,
ancestor limits, CPU, memory and task headroom. It verifies the configured
ceilings again during operation. CPU affinity controls placement. The
quota limits aggregate CPU time.

Choose one storage policy on the same pinned mount as the ledger, source,
compiler, scratch and profile roots. An omitted `storage` selects `quota`.
A null, unknown or incomplete selection fails before admission.

| Operator selection | Required storage evidence |
| --- | --- |
| `"storage": "quota"` | Provide only `volume_bytes` in addition to the common fields. Use a dedicated volume. Its observed total capacity must be positive and at most this grant, within the host disk budget. Free space alone cannot satisfy this check. |
| `"storage": "trusted-cooperative"` | Provide only `free_floor_bytes` in addition to the common fields. A positive floor and the entire aggregate reservation must fit the actual free bytes available to this user. Only an authorized cooperative worker may use this policy. |

The service never creates a volume or changes its quota. In cooperative mode,
check filesystem availability on the pinned mount before launch, during
capture and before publication. Charge allocated blocks across the private
work, profile and retained product trees, including simultaneous staging
copies. Both recipes disable caching. Any enabled writer, including
a future cache, must have a reserved, monitored root. A retained product
continues to consume its ledger charge across restart, even before a reader
imports history. Do not assign intersecting writable roots to other jobs.

Deny admission on insufficient space. Stop the identified generation on
overuse or an uncertain observation, withhold publication and keep any
unsettled reservation. A low-space condition must never prevent an
authorized emergency stop. Sampling can miss transient peaks. It provides
neither a hard disk limit nor isolation against a hostile program. The
same-UID user manager is suitable only for cooperative tools. An untrusted
worker needs an independently enforced identity and containment boundary
as well as verified quota-backed storage. This adapter cannot grant it.

### Restart an authorized source build service

Use the existing `watt build serve --config FILE` invocation, dedicated
supervisor pipe and private socket. Add the operator-only `durable` object
to the configuration for a supervised source build. Set `immutable_source`
to true, enable `build`, `read` and `cancel`, disable `test` and `pull`, and
omit the saved pair. Never accept these settings from a submission.

- Set `trust` to `cooperative-user-manager`. Provide `systemctl` and
  `systemd_run` objects with canonical absolute `path` and lowercase
  `sha256`. Pin the running CLI with `compiler_sha256`. The manager starts
  that same sealed executable for each generation.
- Provide separate private `journal` and `products` directories, a positive
  `journal_bytes` budget, the generation's `cpu_percent` and bounded
  `control_ms` and `stop_ms` within the job lifetime. Keep both directories
  on the admission mount and outside all mutable work roots.
- Select `action` as `initialize` only for a new journal with an empty product
  store. Select `open` for the existing ledger binding, worker, retained
  directory identity and exact charge. A reader needs no new dispatch
  capacity. A rejected directory must leave the ledger unchanged.
- Choose `limits.time_ms` within the dispatch frame's unsigned 64-bit
  nanosecond representation (at most 18,446,744,073,709 ms).
  Read-only recovery requires a fresh session with `read` alone. It verifies
  retained bytes and manifests before listing or retrieving products.
  An unresolved generation cannot be converted into a successful job by
  restarting the service.

The [operator proof](../tests/build-service/containment/BROKER.md) compares
the original producer's results with a separate reader after reaping.
Keep the physical host reservation and the existing developer lock for the
whole operation.

### Test a saved Wasm pair

The operator can authorize one pair on a reserved local worker. Omit
`saved_test` to disable this option. To enable it, add a top-level
`saved_test` object to the operator configuration with exactly these
four string fields. Hash each complete file as stored and use 64 lowercase
hexadecimal digits per SHA-256 digest.

| Field | Value |
| --- | --- |
| `suite` | `suite.wasm` |
| `suite_sha256` | Digest of `suite.wasm` |
| `target` | `target.wasm` |
| `target_sha256` | Digest of `target.wasm` |

Place both regular files directly under `source` with one link each,
no symlinks and no write bits. Exclude all writers for the service
lifetime. Set `immutable_source` and `grants.test` to true. Allow at
least two files and their combined size in `limits.files` and
`limits.input_bytes`. Reading results still requires `grants.read`.

Submit `watt build submit --source suite.wasm --recipe test` or call
`build_submit` with `{"source":"suite.wasm","recipe":"test"}`. Only
this exact binary name works. A prefix such as `./`, a different Wasm
file or the `build` recipe fails. Clients cannot supply a target,
digests or a case filter. Ordinary `.wat` and `.watt` entries still
select source jobs outside a [dedicated durable test project](#supervise-a-saved-test).

At startup the service checks the file identities, limits and pins
and validates both modules. Submission captures a two-file snapshot.
The reservation includes read claims for both inputs. Before launch
the worker checks the original pair against the queued snapshot and
both private copies against the pins. It runs the following fixed
command in the private input directory.

```sh
watt test ./suite.wasm --target ./target.wasm --no-cache
```

The runner checks the target bindings and runs the suite afresh, with
a separate instance per test. The reserved worker derives the full list of
`test_` exports from the pinned suite and checks their signatures and the
case budget before starting the CLI. It binds that list to this job,
project generation, snapshot, compiler and limits. A successful child must
produce exactly one passing result per export in module order. Missing,
extra or ambiguous lines prevent publication of a successful result.
The worker makes a best-effort attempt to record a private diagnostic
in the pinned profile directory. A missing diagnostic cannot turn the
failure into success. The client cannot select a command, phase or case
subset. The source report identifies cases by ID. The worker checks the
ordered export names and emitted bytes, so retain the source report and
both file digests to relate those names to the reviewed case IDs.

### Submit and retrieve a job

In a second terminal use the operator's socket. The following example
uses the [two-file project](../tests/build-service/project/main.watt).
Copy the identifier printed by submit into `JOB`. Wait for the status
to say `succeeded` before retrieving the module.

```sh
export WATT_BUILD_SOCKET="$SOCKET"
watt build submit --source main.watt --recipe build
JOB=replace-with-the-printed-job-id
watt build status --job "$JOB"
watt build result --job "$JOB" --format json
watt build artifact list --job "$JOB"
watt build artifact get --job "$JOB" --artifact module.wasm --json
watt build artifact pull --job "$JOB" --artifact module.wasm --destination panels.wasm
```

Status shows the authorized project and the worker class `local`.
Use `artifact list` and `get` to inspect a product without installing it.
Pull revalidates the artifact and source before publication. If the
destination exists, inspect it and choose a new name. Repeating a
submission creates another job. After a lost reply check for existing
effects before attempting another change.

Use `--format text` for readable results. `--json` and `--format json` each
select a single JSON value on stdout. An empty artifact list yields `[]`.
Get returns a byte array with offset and artifact metadata. The CLI
escapes controls in text and emits no color sequences or progress prompts.
Diagnostics go to stderr. Valid reads exit 0. A failed operation or a
failed or cancelled terminal result exits 1. Usage errors exit 2.
The client starts with the existing stdio frame allowance of 5 MiB and
timeout ceiling of 60 seconds. The launcher can supply positive decimal
`WATT_MCP_MESSAGE_BYTES` and `WATT_MCP_MAX_TIMEOUT_MS` settings.

Launch `watt build mcp --socket "$SOCKET"` as a separate stdio server.
The seven tools above share the same service and permissions as the CLI.
The regular WATTLE MCP server gains no build-service privileges.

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
feature proof. For source jobs, compare the selected cases independently with the sealed
entry and actual output. The [saved pair](#test-a-saved-wasm-pair) also
checks all suite exports against the reaped process's result. The general
compiler profile selector remains internal. Do not claim that a public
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
operator to pin both the suite and its target. The [compiler project adapter](#compiler-project-adapter) registers
one reviewed, prebuilt Rust target internally. There is no client-supplied
Cargo command or executable manifest.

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

The internal v1 stdio adapter can serve a single preinstalled snapshot
through the reserved broker. The host authenticates the connection and
bounds its lifetime. It provides the operator's 0600 permit and a sealed
0500 CLI, an enforced policy, fresh capacity observations and private
scratch. The worker checks the same entry, source digest and compiler
before submission. Version 1 has no queued state. When capacity is
unavailable, the worker declines the submission without a job and retires
the pending ticket. A cancellation without a confirmed reap requires a
status check. Loss of the transport never authorizes an automatic retry.
The original unreserved test adapter is unsuitable for a remote endpoint.
Provisioning and source transfer still require separate authorization.

## Explicit artifact retrieval

The service publishes only declared outputs after sealing an execution
receipt. Each artifact has a job ID, logical output name, byte length,
media type and content digest. The durable store keeps immutable bytes under a job-specific directory
and verifies the digest and file identity on retrieval. Publication never includes arbitrary worker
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

The in-process broker keeps installation disabled for an ordinary
registration. A host that exclusively owns the source writers and
private output directory can register a fresh coordinated project.
Every save must run through its editor handle, including writes that
may fail after changing files. Drain in-flight saves before transferring
ownership. The handle expires with its project. Do not enable this
mode for a directory also edited by independent processes.

An authenticated session needs explicit installation permission in
addition to artifact read access. Snapshot capture and the final
check and link share the editor guard. A busy editor causes a retryable
refusal. A save invalidates older installs even if later edits restore
the same bytes without submitting a job. This contract does not enable
any public command or grant a remote worker access to local paths.

## Compiler project adapter

The internal Linux broker accepts a reserved Rust job for one prebuilt,
operator-reviewed libtest target. Register the source and build manifest as
a private read-only `compiler.snapshot` under the project root (0400).
Pin its SHA-256, the sealed target (0500), CLI, adapter version, full case
inventory and selected profile. The operator must verify the manifest's
source, toolchain and build inputs before registration. Only self-contained
quiet tests without child processes qualify. The broker has no public
compiler profile request. Ordinary source and saved WATT jobs keep their
existing syntax.

The worker lists the target again under its reservation. An exact pretty
listing and an exact successful report must agree with the registration,
including the selected names and filtered count. Inventory and test outputs
share the job's byte and time limits. They use separate profile filenames.
The explicitly registered LLVM adapter requires separate discovery and
test producer slots. Its manifest binds the executable, profile files,
exact named cases, generation, successful exit, reaping and both pipe
closures. A failed late exit or missing raw file invalidates the run.
Fetch the report and the verified manifest through the authenticated list
and get operations.
It is not a source build product for installation. Keep the host supervisor
and shared lease in place for containment of the whole process tree.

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

### Exact coverage producer manifest prerequisite (candidate)

The host-only [profile manifest](../src/build_jobs/profile_manifest.rs)
verifies the exact independently registered case and producer union. It
is available to the registered broker adapter. A separate coverage merger must validate the LLVM data. An expected plan
binds the project, complete accepted submission, job and generation,
admission/worker identity, snapshot, build, toolchain, adapter and
instrumentation pins. The plan's canonical digest also covers the expected
producer slots, their case identities and explicit byte budget. Neither
the test output nor a requesting peer defines this plan.

The trusted adapter registers each instrumented logical process, its exact
object digest and its fresh raw output slots. A process ID from a filename
is not an identity. A process may have one execution-result or discovery
owner and additional explicitly declared support slots with the same object.
Discovery and support slots cannot satisfy any case result. The execution
owners must partition the independently verified Rust, WATT, WATTLE and
Studio case identities exactly, with Rust cases for one target per libtest
execution. A nested producer must be recorded in the independently
authenticated spawn roster before its output can be considered expected;
never infer missing roster entries from directory listings or accept
arbitrary extra profiles. Distinct slots may legitimately have identical
bytes, but cannot share a physical file identity or logical slot ID.

The adapter provides actual observed job, process, slot, object, format,
file identity, profile length and digest, independently observed normal
process exit/reap and output closure, and freshly parsed case outcomes.
A PASS line or raw profile followed by a failed exit cannot authorize a
successful manifest. Execution and discovery owners require exit zero.
An independently registered negative support command can require its exact
nonzero normal exit without owning a test result; signalled or unresolved
processes cannot supply fresh coverage. Every output slot of one logical
process must agree on its independently expected exit.
The verifier rejects incomplete, duplicated, mismatched, failed, cancelled
or skipped inventories before opening profiles. Its private directory reader
uses generated slot names (not case or project names), a pinned directory
and `openat` with non-following O_PATH. It refuses unexpected files,
symlinks, hardlinks, crossed mounts, changed or nonregular files, and hashes
actual output bytes with a bounded read. The collector must already have
verified that the exact contained worker tree has retired and the outputs
are immutable; the manifest is not a process-tree proof or sandbox against
a malicious same-UID local writer.

Only after successful exact verification may the broker seal the canonical
manifest and its domain-separated digest alongside the durable terminal
receipt and actual immutable products. Confirm the directory, profile
writers, artifact flushes and exact generation-specific reservation
retirement before atomic terminal publication. On restart or transfer,
reauthorize the request, compare against the original independently trusted
plan and origin manifest, verify retained product/profile bytes before
merging, and use the exact recorded origin/transfer identity rather than
mistaking a copied file's inode for its original producer. A digest alone
is not an authentication signature or authority to publish. The collector
and verified transport, not a peer-supplied record, establish authenticity.
This component does not parse LLVM or WATT coverage payloads, establish
coverage counters, convert failed runs to success or permit cached receipts
as fresh coverage. Keep the existing exact-object tool compatibility and
100% Rust/WATT coverage gates. Real two-worker producer collection and the
atomic broker/terminal integration still require independent acceptance.

## Opt-in grouped coverage sharding

Default coverage remains serial. With an explicit physical-host admission
lease and observed CPU/RAM/disk headroom, select `WATT_COVERAGE_SHARDS=N`
(up to the assigned CPU affinity) and `CARGO_BUILD_JOBS=M` (same bound).
Retain `RUST_TEST_THREADS=1` and `RAYON_NUM_THREADS=1`. Cargo builds once,
selects the unfiltered native suite and provides its normal runtime environment.
Each Cargo callback registers its executable and digest. The final callback
checks the reviewed target set and runs all groups in one pool of up to
`N` workers. Workers take the next group as they finish, even if a different
target is still running. Only `ai`, `cli`, `environment`, `measure`, `qa_regressions`,
and `source_tools` split sorted case names round-robin across up to `N` groups.
Other targets run once each. Every group has its own scratch directory and
raw profile prefix. Progress lines report exact names and monotonic dispatch,
return and verification times after case and producer checks. The complete
run still requires final verification. Python 3.11+ and Linux flock support
are required.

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

The component tests exercise the local job lifecycle, typed client
requests and explicit retrieval. End-to-end startup, durable receipts,
physical resource enforcement and cross-host acceptance remain separate
requirements. The compiler project has its own libtest adapter checks.

### Host resource admission component (candidate)

`src/build_jobs/admission.rs` provides the native coordinator's host-local
reservation core, separately from the project/wire broker. The operator must
provision one canonical, owner-private ledger for **all** cooperating
worktrees and workers on a physical host. Explicit `Pool::initialize_new`
creates a previously nonexistent directory; reopening never initializes
missing controls. Tickets bind a kernel-generated persisted epoch and gate
inode, so a stale ticket cannot address a replacement pool. It binds a durable FIFO ticket to
explicit CPU IDs, task and RAM/disk maxima, verified read-only artifact roots with
manifest digests, declared mutable directories, and independent private
scratch and raw-profile directories. The aggregate budget and live available
capacity are host inputs, not public job parameters. Resource overlap includes
canonical ancestry and inode identity; incompatible seals cannot share a root.
The local primitive requires the same actual kernel mount ID and mount namespace
for ledger and resource roots, rejects nested mounts and untrusted ancestors,
and revalidates every active root before further admission. Ancestor trust is
checked before and after each probe; the mount ID and mode are obtained from
an inode-checked, no-follow O_PATH descriptor, never by opening a resource
for I/O. Cross-mount and
cross-namespace resources require a future physical-host coordinator, not a
lexical alias exception. The short ledger lock serializes only state transactions;
contention retries are bounded at 250 ms, then the caller may reschedule. A compatible light
job may start while an earlier heavy job holds independent resources. A blocked
older request may be passed only when the newcomer will not consume the older
request's future capacity or resources. The scheduler ranks older requests
against earlier reservations, then reserves aggregate currently eligible older
capacity, including eligible jobs compatible with each blocked older future
reservation. A nominally runnable middle ticket blocked by an older reservation
cannot become a global barrier for a disjoint light job.
There is no fixed two-job cap in the component.

The controller must enforce actual CPU affinity, resource ceilings, verified
immutable snapshots and recipe restrictions, feed current host capacity after
safety floors, and retain every output/profile/test result. It must release a
reservation explicitly after its complete process tree is reaped and output
flushes finish. A transient busy lock returns an error without consuming the
lease; retry the same exact token. A completed exact-token release is idempotent.
Cancel a pending reservation without launching it. Lost active
reservations are durable and fail closed; this candidate does not automatically
reclaim them, and recovery requires an independently verified process-tree
reconciler before operational use. The coordinator is cooperative, not a
sandbox against same-UID mutation. One machine-local ledger does not coordinate
other VMs on the same physical host; the owning admission service must include
those reservations in its capacity policy. Existing global locks and gates
continue to apply until all overlapping actions are migrated to the shared
admission service. The private socket broker uses this ledger. A separately managed
developer run still requires explicit outer admission.

On the matching native unit binary, select `build_jobs::admission::tests::`. The tests cover admission while an active heavy reservation remains,
a distinct worker process using the same ledger, same mutable path/CPU denial,
RAM and disk admission, queue fairness, cancellation/release, private resource
identity changes, active-root drift, epoch replacement, bounded contention,
and fail-closed orphan/corruption handling. The full native
acceptance and coverage gates still apply when integrated.

#### Coordinated local worker lifecycle pilot (candidate)

The host-only `Project::open_reserved` requires an owner-reviewed SHA-256
identity for an executable read-only compiler artifact. `reserved::Policy`
binds one host ledger, explicit CPU IDs and RAM/disk reservation estimates,
and an owner-private profile parent. `Broker::submit_reserved` accepts this
policy only from the trusted in-process operator, binds the broker to one
ledger epoch and checks every registered project's paths against the profile
parent. The owner-private socket service selects the reservation route for its
explicit CLI and MCP jobs. The operator-only `wire::serve_reserved` path
uses immediate admission and its own session maintenance thread to release
completed jobs even when the client is idle. Account for that thread in the
supervisor's control budget. The original `wire::serve` fixture still uses
the legacy gate. Keep global exclusion for noncooperating jobs.

The pilot makes an independent private scratch and profile directory, captures
the source closure or saved pair, checks the compiler seal and digest, and
acquires the physical-host ledger lease before spawning the fixed build/test recipe. The
Project retains the lease instead of moving it into the worker closure. The
actual fixed child must be reaped, scoped output readers joined, and worker
operations complete before this proof permits release. A failed wait or panic
leaves a durable reservation and preserves scratch evidence. A transient
release error retains the same token for retry. The host can call
`Broker::reap_finished` on a maintenance tick, including after a session
expires. A fair cursor visits at most one registered project and one reservation
per tick, advancing even on an error and never waiting for a contended ledger
gate. This bounds the number of lock/reap attempts independently of the queue;
storage sync and OS calls are not strict real-time guarantees. Both submission
paths also perform one such step. The broker keeps one pending failure and
a saturating count for the host. The next host tick reports these failures
even if its own step succeeds. Clients receive no other project's details.
A retained unrelated orphan does not turn a
reserved submission into a global broker error: its claims remain durable and
are checked by the actual ledger, while the legacy unreserved path still
requires all reservations retired. They join only finished workers and retry
durable release without a client poll or extra read/cancellation grants. A
standalone project performs a bounded retry for its own reservation before its
next submission. The private service also advances maintenance while clients are idle.
Reserved broker cancellation signals the live worker and reports the existing
unconfirmed outcome without joining it on the socket event loop. The host
maintenance/status path joins only a finished worker and retries the same
durable lease. A child exit without actual EOF on both output pipes is not
reap evidence: bounded nonblocking drains stop after the deadline/grace,
preserve the reservation and suppress terminal publication. Discarding excess
or cancelled output is not counted as EOF. The legacy unreserved worker path
keeps its existing behavior and exclusion.

Terminal receipts, artifact reads and publication remain blocked until the
lease is durably retired. Profiles are kept separately for the trusted operator;
this pilot does not yet turn them into authenticated coverage receipts. A denied
one-shot submission cancels its pending ticket and reports retryable contention;
failed cancellation or uncertain ledger commit retains evidence and fails closed.
The private socket accepts one bounded pending job per project, retains its
original ledger ticket and captured inputs until an idle host tick can admit it,
and reports Queued with queue time. The configured job time is also a separate
upper bound on admission waiting; execution time begins after reservation.
Pending cancellation removes only that exact ticket without launching a child.
The trusted controller must arrange recovery after process loss; a retained
ledger entry without a live broker fails closed and cannot be replayed.
Use the durable profile below for supervised source builds and recovery.

Source-only regressions exercise an actual sealed test fixture subprocess held
at a FIFO rendezvous, a separate short fixture worker admitted while the long
worker remains live, a conflicting request denied before launch, wrong compiler
identity and ledger epoch denial, terminal read blocked on a held ledger gate,
exact release retry and absent-reap proof. These fixture profiles are synthetic
and not counted as production coverage. The socket service binds worker CPU affinity before launching the CLI.
It samples memory, task counts and allocated disk blocks. The
[direct worker checks](../tests/build-service/scheduler/README.md) observed both workers on their
assigned CPUs. These direct-worker tests cannot establish cross-VM accounting, process-tree
retirement or durable recovery. Do not expose the pilot as a public
operation or bypass current run locks until those gates and all cooperating
controllers are migrated.

### Immutable in-process artifact reads (candidate)

A completed product owns the fixed manifest row and immutable boxed bytes
inside a private module. The first authorized read verifies the exact digest,
length and, for Wasm, the complete build-profile module validation; the result
is cached only for that object, including a failure. A new or replaced product
cannot inherit another product's validation even when names or digests match.
Every bounded broker chunk still checks the current authenticated session,
project, read grant, completed receipt/manifest and offset/length before
copying at most 64 KiB. No full-size rehash or payload copy is needed per chunk.
Local and remote installation continue to revalidate before publishing; the
wire protocol and remote client verification are unchanged. This scope is
in-process immutable lifetime only, not durable artifact storage or a remote
streaming protocol; persistence across service restart remains separate.


### Durable receipt metadata prerequisite (candidate)

The host-only [journal](../src/build_jobs/journal.rs) provides explicit
initialization and restart of one owner-private project metadata directory.
It supports the opt-in broker queue below. The operator
binds the directory to a digest of the project, exact configuration and
admission-ledger epoch. Never supply that binding from a request or
initialize an empty replacement as a restart. Separate configured metadata
byte and job budgets bound the snapshot; exhausting either fails before
publication. An operator must define verified retention before operational
use, rather than silently deleting old records or resetting generations.

The journal holds an exclusive lock on its pinned directory. Each mutation
writes a private staged snapshot, checks its length and SHA-256, syncs the
file, renames it over the previous state and syncs the directory. Reopen
requires exactly one valid state file under the same binding, refuses an
unfinished staging file, and confirms directory durability. Live reads
and mutations refuse a changed file digest or inode. Ancestor validation,
non-following `O_PATH` descriptors and the pinned directory prevent an
input path from redirecting the state read to an arbitrary file. As with
the admission ledger, the operator and same-UID local writers are trusted;
this is not protection against an administrator rolling back the whole
storage volume, or against malicious software running under that UID.

Wire this prerequisite into the service in the following order:

1. Explicitly initialize the journal during operator provisioning. On
   restart only open the original directory under the exact binding.
   Allocate a new generation durably before returning any identity using
   that number. Multiple jobs of the same captured generation may use
   that number, but never allocate it again. Create a queued record before
   acknowledging submission; durably change it to running before spawn.
2. Before terminal publication, the trusted external supervisor must
   independently establish retirement of the exact generation-specific
   worker containment: no surviving process tree, all owned children
   reaped, output pipes and profile writers closed. Verify and durably
   flush the exact products and manifest, including original project,
   job, generation, recipe, snapshot, compiler and expected producer
   inventory. Retire the exact admission token only with that evidence.
   The terminal envelope stores the canonical receipt and product manifest;
   the caller must validate them against retained immutable artifact bytes.
   A terminal call is not itself proof of a stopped process or a valid
   artifact. The journal cannot release a lease or authorize an MCP read.
3. On restart, reauthorize each new session and verify the terminal
   envelope, manifest and actual product bytes before exposing any result.
   A queued or running record is unresolved even if it has no current
   process in the broker table. Reconcile it against the original ledger
   epoch and ticket, generation-specific supervisor evidence and durable
   product store. Never rerun or reclaim it automatically, reset the
   journal, or allow an unknown token to retire an active reservation.
   If a crash occurred between retirement and publication, retain the
   unresolved record until its exact disposition is verified.

The opt-in [durable queue adapter](../src/build_jobs/durable_queue.rs)
connects this prerequisite to the existing host-only project and broker
queue without exposing an enable switch to a wire request. Journal format
v2 binds each record to the exact submitted identity digest, generation and
domain-separated admission epoch/ticket identity. A former candidate v1
file is not silently reset or imported. `Policy::journal_binding` derives
the project, immutable compiler, root identities, limits and exact
admission/configuration binding; `Project::attach_durable_queue` accepts
only a freshly registered sealed project with a separately provisioned
journal and no unresolved historical records. A generation is allocated
durably before submission, and the precise pending ticket and submission
are recorded before acknowledging the queued job. A confirmed job or byte
budget refusal before staging retires only that never-started ticket. The
writer sets mode 0600 on the open staging file even under a restrictive
umask and verifies its owner, mode, link count, identity, length and
contents before replacement. Uncertain writes or failed cancellations
retain the reservation and private evidence for operator reconciliation.
Reopening never restores a session or installation grant. Before ordinary
broker registration, the host can explicitly call
`Project::restore_durable_history` to restore completed cancellations,
admission timeouts and sealed supervised builds. The host checks every canonical terminal envelope
against this project, policy, submission and generation, confirms the
tickets are absent from the original live ledger and imports the entire
validated set together. A fresh read grant is required.

The [product store](../src/build_jobs/retained_products.rs) separately
checks an operator-supplied manifest and output budget before creating
files in a fresh private job directory. It flushes mode-0400, single-link
files, their directory and its parent. Readback rejects unexpected files,
cross-mount entries, changed contents, and malformed Wasm. Incomplete
writes stay private for reconciliation. Successful reads own their exact
immutable bytes. The store alone cannot authorize an active receipt or
retire a generation.

Ordinary broker maintenance keeps durable tickets queued. Cancellation
and the existing admission deadline retire only an exact never-started
ticket. An admission timeout requires a recorded wait at least as long
as the original deadline. Immediate, legacy and remote launches remain
closed for this queue.

The [supervised worker](../src/build_jobs/durable_queue/worker.rs)
is synchronous within the service worker thread. Only the operator's
[durable configuration](#restart-an-authorized-source-build-service)
enables it. The operator owns the cooperative user manager, the enclosing
physical reservation and the [storage policy](#verify-a-capped-worker-service). The calling
thread must use the exact reserved CPU affinity. The owner provides the
pinned gate and compiler, explicit unit limits, a live cancellation flag
and a mandatory grant and storage check. These checks complement the live
ledger and configured service unit checks. The host must refuse activation
without these prerequisites. Only a source build or a [sealed saved test](#supervise-a-saved-test)
can run here. Source tests and instrumented workloads remain ineligible.

For either recipe, the broker checks the submitting session and
the exact pending ticket. Before the gate starts, the journal stores the
canonical submitted identity and the supervisor's prepared seal. The seal
covers the generated unit, command plan digest, affinity and limits, boot,
manager, executable pins and work directory identity. Before dispatch the
journal also stores the exact invocation, control group, device, inode,
mounts, main PID and plan.
The supervisor verifies the active leaf again, and the adapter rechecks
its journal, authority, input snapshot, storage, cancellation and live claim
before a single dispatch. A successful capture must include the child exit
and both stream closures. The named generation must also retire under the
same supervisor. A failed command can publish its bounded diagnostics,
never a module.

The operator assigns a dedicated mode-0700 directory on the admission
mount with `Policy::retained_products`. Use `Policy::open_retained_products`
to reopen only the original store. This store has its own exclusive
lock. Its path, device, inode and mount identity bind the journal. Keep it
disjoint from the ledger, journal, source tree, compiler, output, scratch
and profile roots. The broker flushes each job's products to a fresh private
`receipt-JOB` directory there. Both scratch and profiles can then pass the
ordinary empty-directory check at shutdown and on restart. A queue-only
journal keeps its existing binding and cannot authorize supervised builds.

Reserve 4 KiB per receipt directory. For each file reserve 4 KiB plus
its length rounded up to a minimum of one 4 KiB unit. While staging, charge
the existing directory as well as the larger of this full reservation and
the estimated copy cost. Commit the reservation under the ledger lock with
the journal before releasing the active ticket. Recheck the file identities,
manifest, contents and allocation on restart. A file can gain allocated
blocks after a successful sync. Keep the reservation on shrinkage and
refuse publication or import if any allocation exceeds its allowance.

The broker records `Admitting` under the ledger lock before activating
the reservation. A crash during preparation leaves the original submission
and ticket available for reconciliation. `Starting` records the prepared
seal before the manager starts. `Bound` adds the observed live generation.
Before dispatch, reserve metadata for the larger of the stopped record
and the failed receipt with its archive digest. At recovery, a reduced
metadata grant that still fits the stop record must allow an exact stop.
After a verified stop, `Stopped` preserves both records and the retirement
evidence even when capture fails or a late cancellation prevents publication.
All four states block queue activation on restart. After dispatch, a
confirmed cancellation requires the original signal, bound generation,
trusted retirement and a verified stop or complete capture. Its
`WorkerCancelled` record carries neither an exit code nor products.
A missing or truncated reply cannot attest success. A complete
`WorkerTerminal` record also includes the product directory identity, child
PID, generation proof, receipt and exact manifest. The writer validates the
prospective record and metadata capacity. It locks and verifies the exact
active claim, checks authority again after staging and immediately before
replacement, then flushes the journal before removing the ledger entry.
The owner callback must never acquire either lock. A refusal keeps the
claim. A crash between journal publication and ledger removal prevents
history import while that ticket is charged. The private evidence remains
for operator reconciliation. Empty non-instrumented profile directories
are removed only after successful settlement. Restart never relaunches or reclaims such a
generation. A fresh reader can use Result, List and Get only after the
entire restored set passes verification. No old installation generation
is recreated.

A separate trusted operator with exclusive ownership can call
`Project::retire_bound_build` on a fresh project under the original service
and independently approved recovery grant. The controller checks the
original prepared seal, canonical identity, current source, exact active
ledger claim, storage and live manager generation before stopping the
still-live gate. Earlier records without the seal, a planned name alone,
a missing gate or a different reservation remain unresolved. A verified
recovery stop records `Stopped` without a command receipt. It does not
publish a result, replay work, issue a new lease or remove a ledger entry.
Keep all private evidence for explicit owner reconciliation.

Only that recovery process can call `Project::settle_retired_build`.
Keep the original exclusive journal, product lock, private 0500 compiler
and live retirement proof. Archive the bound and stopped journals, ledger,
source, launch identity and provisional bytes under a separate reservation.
Sync the archived files and directories and verify the complete inventory.
Leave the original work and profile directories empty with their original
identities. The approval callback must independently verify the archive
digest again at commit. A changed claim, digest, source, product set or
authority prevents settlement. A successful `WorkerLost` publication
records failure with no exit code or products and retires only that
ticket. A new journal handle cannot replay the approval. Unresolved
claims stay charged. Neither operation has a client command.

The [operator loss probe](../tests/build-service/containment/loss.rs)
at `5024df7` killed its own controller after dispatch, with a provisional
module already present. A replacement verified and stopped the exact live
gate. Wrong archive, unexpected file and replay checks failed as required.
The fresh reader found a failed job with no product. The probe exercises
the journal and pool directly. Separate project tests cover the delivery
of the failed receipt and changes of authority or archive during commit.

The focused journal tests cover exact terminal and unresolved state across
reopen, generation high-water after an unused allocation, exclusive lock,
conflicting transitions, different project/epoch binding, malformed and
interrupted state, live state replacement, symlink/root replacement and
explicit metadata limits. Run the `journal::tests` native unit filter on a
matching candidate. The [separate operator proof](../tests/build-service/containment/BROKER.md)
checks the configured storage policy, including the free-space floor
in trusted cooperative mode. It compares all live receipts, manifests
and bytes after the producer exits and a second process reopens the broker.
The [service trials](../tests/build-service/containment/service-run.py)
also exercise active cancellation and supervisor EOF with a live compiler,
followed by a fresh read-only process. An uncertain cancellation reply
requires a status check.

### External worker containment

Direct child wait and actual pipe EOF are necessary, not sufficient, for a
complete process-tree proof. A descendant can close both pipes or escape its
process group. The private socket pilot must not be used to replace developer
run locks on the strength of these checks alone. Do not rely on PID reuse-prone
signals, a process-group broadcast, an apparent empty pipe or a fixed sleep
as proof of whole-tree retirement.

The cooperative Linux launcher checks the generation's own cgroup v2
leaf, invocation, main process, CPU bandwidth, memory and task ceilings.
It verifies placement separately by affinity. A bandwidth ceiling alone
cannot restrict the set of usable CPUs.
The [storage policy](#verify-a-capped-worker-service) applies to all writes.
The delegated user manager cannot prevent a hostile same-UID program
from migrating. Require a stronger independent security boundary for
untrusted work and reject it on this adapter.
The supervisor must retain exact ledger epoch/ticket, service/process identity
and resource roots. On loss or cancellation it must stop the contained tree
within the configured deadline, verify it is empty and reap owned children,
verify output closure and profile completion, preserve failure evidence and
only then permit explicit durable lease retirement. An uncertain or
unavailable controller keeps the reservation; it does not clean or overwrite
a potentially live scratch directory. The current service shutdown still
joins outstanding workers and needs this bounded external reaper.

### Check a remote build over an existing SSH transport

An operator may attach [the acceptance client](../tests/build-service/confirm-remote.mjs)
to an already authorized binary stdio connection. Pin the SSH host key,
remote executable, project and server configuration outside the tool
request. The remote operator runs one private `build serve` instance
with its own control pipe. The remote `build mcp` process connects to
that socket. Its caller receives neither a remote command selector nor
a way to change the project or grant. Keep SSH forwarding disabled.

The check at `43b89d6` used the [two-file project](../tests/build-service/project/main.watt)
and a pre-staged, read-only snapshot. An independent local build provided
the expected module. The client checked the complete source manifest,
submitted once, followed the job to completion, and read the module
and diagnostics in two chunks each. The 50-byte module matched the
reference that returned 42. The first client disconnect left the
operator's service running. Closing its separate control pipe drained
the service, removed the socket and left the ledger empty.

The ledger pins its mount namespace. Provision and run in the same
operator-managed namespace. Two independent logins can see different
mount identities even at the same path. A launched job retains its own
profile directory even when the ordinary binary emitted no profiles.
These checks cover the remote MCP route. The version 1 worker stream
has separate loopback tests for framing, authorization and retrieval.
Its [SSH check](../tests/build-service/containment/wire-run.py) at
`d63206c` refused an incorrect version and a different permit digest
before accepting an approved session. It observed each live compiler
before cancelling the first job and closing the stream during the second.
The worker reaped both processes, retained only private diagnostics and
left no active claims. Each attempt used the same approved ledger and
mount namespace. The relay belongs to the acceptance harness only.

The [second fixture](../tests/build-service/scheduler/short/main.watt)
uses an immutable private project and a separate installation grant on
the ordinary route. The client checks both original test cases and the
module bytes, installs `short.wasm` once and verifies that the same name
cannot be replaced. The operator checks that the installed module returns
42. Never enable installation on a mutable project or durable reader.

### Supervise a saved test

Use a separate durable project for one [saved Wasm pair](#test-a-saved-wasm-pair).
Follow the [supervised service setup](#restart-an-authorized-source-build-service)
with these changes.

1. Give the service an immutable source directory and the two pinned files,
   each owned by the operator with mode `0400` and one link. Use a separate
   journal, product store, scratch directory and profile root for each project.
2. Set `grants.test`, `grants.read` and `grants.cancel` to true. Disable
   `grants.build` and `grants.pull`. Submit only `suite.wasm` with recipe
   `test`. The client cannot substitute another target or run a source build.
3. For read-only restart, keep both original files and pins, select `open`
   and enable only `read`. The reader verifies the retained report against
   the original case inventory. A test never publishes a compiled module.

For workers sharing one ledger across disjoint CPU sets, set
`durable.shared_host_affinity` to true on each participating controller.
Start each controller with exactly the aggregate CPU set. Admission needs
that complete view to account for existing jobs. Each dispatch thread
narrows its own mask to the configured worker CPUs before preparing the
generation. The listening thread retains its original mask. Keep this
setting unchanged on restart. Omission preserves the single-worker setting.

The supervisor reserves the compiler and both input files for reading
and the two private worker trees for writing. The same ledger accounts
for retained output after restart. A missing or changed input cannot be
used to settle an uncertain execution. Cooperative monitoring requires
trusted workloads and a verified service unit. Direct capped workers
still require quota-backed storage. This procedure grants no authority
to execute untrusted code.
