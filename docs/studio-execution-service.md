# Studio Execution Service

**[WATT-075](../CHANGELOG.md) design approved on 29 December 2026.**
Independent review covered the proposal at `9ab37e1`. Sites continues to use
Wasmi by default. Local native execution is tracked separately in
[WATT-133](../CHANGELOG.md). Implementation of the optional HTTPS service,
external requests and deployment each require separate approval.
The signing and nonce rules, retention periods, permitted origins and resource
ceilings must be settled before implementation.

## Existing architecture and decision

The existing [Worker entry point](../studio/site/worker/index.ts) serves the
browser Studio and MCP through one [service](../studio/site/worker/service.mjs).
The [disk operation](../studio/site/worker/disk.mjs), [shell](../studio/site/worker/shell.mjs)
and [tool dispatch](../studio/site/worker/toolset.mjs) own source resolution,
compilation, authorization and commits. The [runtime adapter](../studio/site/worker/wasm.mjs)
passes validated, bounded inputs to Wasmi. Browser clients do not execute a
second copy of the Studio runtime. Preserve that architecture, shared shell,
command semantics, UI, MCP tools and authorization.

Cloudflare is the current hosting adapter because the ChatGPT Sites
installation requires a Worker and D1. R2 is optional. Sites does not expose
Cloudflare Containers as a native deployment option; do not make a container
platform or a Cloudflare-specific runner a requirement. A remote runner
would be separately provisioned by its operator, reachable over HTTPS.

The separately approved local, Cloudflare-independent self-hosted Studio is
a distinct implementation item. Retain the same server application, D1-compatible
database interface (`prepare`, `bind`, `first`, `all`, `run`, transactional
`batch`), [ordered migrations](../studio/site/drizzle/), owner isolation,
persistent local authentication and the same UI/MCP. Review the existing Node
test SQLite/D1 adapter and independently assess whether workerd/Miniflare adds
value; neither is a mandatory production dependency. A local native Wasmtime
runner, including a cancellable child for the fixed-memory WATT-064 profile
after its own acceptance, does not require an external service. This plan
does not duplicate the local hosting work or authorize any WATT-064 feature.

## One server-side execution boundary

Keep the existing internal interpreter as the default. Introduce one
server-side execution interface behind the trusted command and policy
resolution, used by both the browser and MCP actions. First extract the
pure `invoke` and suite execution operations from the runtime adapter; keep
check, build, source tools, settings, provider calls, shell dispatch,
persistence and authentication in Studio. The backend accepts *already
compiled* Wasm and the exact operation, not arbitrary commands. A future
scoped WASI job or native measurement is an extension with its own QA and
approval, not a way to send a disk or expose the CLI.

Per deployment the operator selects `internal` (current Wasmi, default),
`native-local` (separate self-host work, when accepted) or `remote-v1` for the
documented delegated operations. The remote mode uses one configured
execution service, not a user-selected destination, and cannot be enabled
by a program, tool argument or MCP token. It applies the same host policy
for all clients. Operations outside the delegated matrix remain on their
explicit existing path or are reported unsupported. Within a selected
operation never substitute another engine after a rejection, timeout,
capability discrepancy or network failure. A deliberate operator change is
a new configuration, not fallback.

The service does not host Studio, connect to its database, authenticate end
users, execute editor or AI calls, hold user settings, or expose a general
remote shell. Studio remains the sole authority for persistence and all
user-visible results. No direct browser-to-runner or MCP-client-to-runner
connection, no duplicate execution implementation in the browser.

## Proposed HTTPS protocol v1

The endpoints below are private service-to-service interfaces, not public
Studio API or MCP tools.

| Endpoint | Contract |
| --- | --- |
| `GET /v1/capabilities` | Authenticated bounded capability manifest, service/build identity, supported operations and profiles, exact runtime identity, limit ceilings and cancellation support. |
| `POST /v1/jobs` | Authenticate and validate one versioned job envelope. Admit or deny within a bounded queue. Return an opaque job ID and request digest with status `accepted`; repeated identical authenticated submissions cannot start the operation twice. |
| `GET /v1/jobs/{id}` | Return bounded status or one terminal result bound to the same deployment, owner pseudonym, job ID, capability digest and request digest. No guest-provided URLs. |
| `DELETE /v1/jobs/{id}` | Idempotent cancellation. Report cancellation acknowledgement separately from confirmed process teardown; unknown jobs reveal no cross-owner state. |

Use TLS verification and a dedicated, rotation-capable service identity with
short-lived authenticated requests. For example, sign method, fixed endpoint
path, key ID, timestamp, nonce and SHA-256 of exact body bytes with a separate
service key; use an authenticated response bound to the request identity.
Select and review the exact signing/nonce format before implementation.
Reject stale or replayed requests (allow only explicitly idempotent job
resubmission), revoked credentials and mismatched deployment identifiers.
Never forward browser or Sites identity headers, cookies, MCP tokens,
provider credentials, private encryption keys or database credentials.

A capability manifest has `protocol: "watt-exec/1"`, deployment/service IDs,
a service build commit and binary digest, runner WATT source/lockfile and
toolchain identities, Wasmtime/runtime artifact digest and engine version,
supported operations and exact feature profiles, ABI/report versions,
per-operation ceilings, expiry and cancellation support. Bind every job to
the verified manifest digest and the expected operator-pinned service,
build and runtime. Re-negotiate at configuration or release changes, and
deny mismatches or unsupported profiles; do not trust a feature string as
proof of execution support.

### Request and result

The initial operations are `invoke` and `test`. The latter accepts the
verified suite and, when needed, the coverage-instrumented target/probe
input according to the existing contracts.

A test request must also carry a Studio-authenticated `test_origin` and
the originating extraction ID. Follow the [existing role rules](../studio/README.md#L245).
Studio derives the role from objects it holds for this invocation. Neither
the caller nor the guest may claim a role. A digest identifies bytes alone.

| Origin | Required check | Policy |
| --- | --- | --- |
| `temporary_target` (0x04) | Exact target from this trusted compiler invocation | The target can supply a coverage minimum. |
| `extracted_pair` (0x08) | Both implementation and suite from the same extraction | Only the suite supplies the minimum. Production custom sections stay opaque. |
| `saved` (0) | No temporary identity, extraction ID absent | Reject ambiguous saved test metadata before reading it as policy. |

Bind the role, extraction ID when present, job ID, revision, owner, compiler
pin and digests of the target, suite and any probe to the authenticated
request and receipt. Preserve this binding through a coverage retry and
bind the new probe to the original request. Reject swapped objects, foreign
jobs and stale or missing provenance for trusted roles. Never infer trust
from a section named `watt.tests.v1`. Testing a saved pair can fail even
when running its implementation as an ordinary module succeeds.

A minimal invocation request follows.

```json
{
  "protocol": "watt-exec/1",
  "request_id": "<unique opaque id>",
  "deployment": "<configured deployment id>",
  "owner": "<opaque deployment-scoped owner handle>",
  "revision": 42,
  "snapshot_sha256": "<authorized exact input manifest digest>",
  "capabilities_sha256": "<verified manifest digest>",
  "operation": "invoke",
  "profile": "<approved feature profile id>",
  "pins": {
    "studio_commit": "<commit>",
    "compiler_sha256": "<actual selected compiler Wasm digest>",
    "toolset_sha256": "<selected toolset manifest digest>",
    "runtime_sha256": "<expected runner artifact digest>"
  },
  "inputs": {
    "target": { "bytes": 0, "sha256": "<digest>", "base64": "<binary>" },
    "suite": null,
    "probes": null,
    "export": "main",
    "args": []
  },
  "limits": {
    "fuel": "<positive decimal integer>",
    "wall_ms": 1000,
    "memory_bytes": "<positive decimal integer>",
    "table_elements": "<positive decimal integer>",
    "instances": 1,
    "threads": 1,
    "output_bytes": 10000
  }
}
```

The example shows the field shape, not accepted default values. Studio
chooses limits from its verified operator policy and remaining grant; the
runner enforces the lower of that request, its installed ceiling and the
profile bounds. Use canonical base64 and explicit byte lengths and content
digests. Cap encoded bodies, decoded payloads and object counts before
allocation; integer/limit fields use an unambiguous bounded representation.
Reject unknown fields, missing inputs, duplicate or ambiguous fields,
unrecognized profiles, overflow, invalid signatures and mismatched hashes.
The snapshot digest fixes the permitted input set (including the selected
compile inputs and generated artifacts) and revision, not the entire disk.
Only the minimum compiled artifacts the operation needs travel in v1.
Name and version the exact scalar and typed-value ABI; use ordered
types and fixed-width hexadecimal bit strings under the
[approved measurement contract](wasm-features.md#measurement-arguments-and-reports),
not lossy JSON numbers. Preserve integers, vectors, signed zero and NaN.

A terminal result includes protocol, job and request IDs/digest,
deployment/owner/revision/snapshot and capability digests, actual service
build/runtime/toolchain and input artifact identities, status
(`ok`, `rejected`, `trap`, `test_failed`, `budget_exhausted`, `cancelled`,
`unavailable`, `internal_error`), typed values or the verified test and
coverage report, bounded diagnostics/stdout/stderr, artifact descriptors
(if explicitly granted in a later operation), and timing/usage attribution
where supported. Distinguish expected traps and failed tests from transport
failure or unsupported capability. A malformed, oversized, late, mismatched
or unverified response never becomes a success. Map these outcomes through
one server-side adapter to existing Studio and MCP result/error semantics.
The first pure execution profile cannot return persistent writes. This
minimal terminal success envelope illustrates the binding and typed-value
shape (the actual schema must specify all pin fields and size ceilings):

```json
{
  "protocol": "watt-exec/1",
  "job_id": "<opaque accepted id>",
  "request_id": "<original id>",
  "request_sha256": "<original authenticated body digest>",
  "deployment": "<same deployment>",
  "owner": "<same opaque owner>",
  "revision": 42,
  "snapshot_sha256": "<same authorized manifest digest>",
  "capabilities_sha256": "<same manifest digest>",
  "actual_pins": {
    "service_build_sha256": "<verified service binary digest>",
    "runtime_sha256": "<actual runner artifact digest>",
    "target_sha256": "<same target digest>",
    "compiler_sha256": "<same selected compiler digest>"
  },
  "status": "ok",
  "results": [{ "type": "i32", "bits": "00000001" }],
  "report": null,
  "stdout": "",
  "stderr": "",
  "artifacts": []
}
```

A test job returns a verified report under its declared report version
instead of treating the process exit code or log text alone as the verdict.
The full result, including usage fields when supported, is authenticated
and length-bounded before Studio interprets or displays it.

## Authority, isolation and failure

- Authenticate the existing owner and connection scope and reserve admission
  using the [access policy](../studio/site/worker/access.mjs) before building
  or dispatching a job. Resolve the saved revision and exact inputs in
  Studio. The remote owner handle is an unlinkable deployment-scoped value
  generated by Studio, not an email, raw user ID or session credential.
  A read-only MCP caller retains its current permissions and cannot
  authorize extra input, an external destination or a persistent write.
- Operator opt-in must name the execution endpoint, allowed operations,
  pinned service and runtime, policy ceilings, retention and deletion
  behavior. Show the data route to the owner and record consent before the
  first off-host execution for that endpoint/policy. Require fresh consent
  after a material destination or sharing change. Default internal operation
  sends nothing remotely. A denied consent or unavailable selected backend
  fails explicitly; local use is a separate deliberate selection.
- Only a configured HTTPS origin and fixed service routes are permitted.
  Reject userinfo, query/fragment in origin, redirects and unapproved hosts,
  addresses or ports. Do not derive URLs from source, output, headers or
  capability manifests. Verify the TLS hostname and constrain egress and
  DNS resolution to the operator's approved endpoint (including DNS-rebinding,
  private/loopback/link-local and metadata-service denial on public
  deployment). If the selected host cannot enforce this boundary, do not
  enable remote mode. Never disable certificate validation.
- Pure jobs receive just exact target/suite/probe bytes and canonical
  arguments. No full workspace, disk image, database rows, provider
  credentials, auth headers, secrets, environment or user-private catalog
  unless a future separately approved operation grants a bounded subset.
  A future scoped mount must normalize paths using the
  [current mount boundary](../studio/site/worker/mount.mjs), disclose exactly
  named inputs, directory metadata where needed and explicit bounded write
  grants. Never attach a live storage handle.
- The runner validates modules and imports, enforces the selected
  [resource profile](resource-boundaries.md), launches fresh isolated state,
  and returns bounded results. No inherited host file descriptors,
  environment, network, OS shell or ambient credentials. Use a supervised,
  nonprivileged sandbox/process with per-job memory, CPU/wall, fuel, thread,
  file/IO, output, queue and concurrency ceilings. Keep immutable binary
  reuse identity-checked; never reuse an instance, borrowed grant or result.
  For any future WATT-064 backend, require fixed initial=maximum shared
  memory, checked aggregate accounting, bounded worker count and real
  wait/notify/atomic execution in an independently cancellable child, only
  once that profile has separately passed its gate.
- The absolute deadline includes queue time. Accept an explicit cancellation
  from Studio, supervise descendants and traps, stop work on timeout,
  terminate all job processes/threads and remove temporary inputs/outputs.
  Network disconnect is not proof of termination; use deadline and bounded
  retry of the idempotent cancel operation. Confirm teardown before treating
  a resource reservation as released. No unbounded polling or background
  queue. Repeated failure is explicit; never rerun on another engine.
- On completion Studio reauthenticates owner/grant and checks job/result
  identity, revision and snapshot token (including erase/recreate or
  concurrent replace). Return a revision-pinned result only if the expected
  state still holds; otherwise reject stale. In a future writable extension,
  validate path, type, requested artifacts, content/hash, quotas and
  expected revision and use the existing optimistic
  [atomic commit](../studio/site/worker/disk.mjs) only after complete success.
  No commit for trap, failed writeback, cancellation, stale revision,
  revocation, unauthorized output or transport failure; the previous disk
  and artifacts remain intact.
- Keep service logs/telemetry limited to pseudonymous job ID, verified
  identities, outcome, duration and bounded resource usage. Do not record
  source, arguments, raw payloads, outputs or secrets in diagnostics.
  No retained private files beyond execution; use a short documented limit
  for terminal receipts and unretrieved output, erase with job cleanup and
  cancel/delete on workspace erasure. Test cleanup after crash and restart.
  Return bounded, user-safe errors; do not leak cross-owner job existence.

## Delivery plan and acceptance

1. **Design and review (approved).** Freeze the boundary, protocol
   shape, initial operation matrix, data minimization, supported host policy,
   authentication and explicit cancellation. Validate references and obtain
   owner and independent QA review. Record unresolved deployment policy and
   data-retention decisions. Do not create an endpoint or add dependencies.
2. **Shared adapter and contract fixtures (requires approval).** Keep the
   current default path unchanged, add one execution interface to both
   callers, define typed schema validation and a mock remote contract;
   preserve UI, MCP tools, existing auth, disk CAS and internal test
   results. No network or remote release required for this stage.
3. **Isolated service prototype (requires approval).** Build one native
   Wasmtime runner using the separately reviewed local execution capability,
   exact artifact pins, explicit bounds, cancellation and teardown. Validate
   against synthetic fixtures using local authenticated HTTPS or a mocked
   transport, not production user data. Extend no operation beyond its
   proved capability or profile.
4. **Transport and operator opt-in (requires approval).** Connect the
   shared server adapter using the reviewed service auth, allowlist, limits,
   privacy and owner consent. Test failure and lifecycle. Keep the service
   off by default. Assess Sites and self-hosted adapters through their
   supported configuration, without a second UI/runtime or a platform-specific
   execution requirement.
5. **Compatibility and independent QA.** Run affected fixture groups and
   reuse exact immutable evidence under [AGENTS.md](../AGENTS.md). Use one
   required final gate when a real candidate is ready and preserve all
   original validation and coverage. Record exact artifacts, commands,
   policy, hosts, elapsed/CPU and resource results. Review external
   operational deployment independently; no deployment is authorized here.

| Acceptance area | Required evidence |
| --- | --- |
| Existing behavior | Identical browser and MCP inputs resolve the same execution request; default internal Wasmi has no remote network use. Same scalar values, tests/traps, source locations, authorization, revision and rollback. |
| Test provenance | Compare identical bytes as a fresh target, a pair and saved files. Check retries, spoofed roles, mixed extraction IDs, changed probes, opaque names and the strictest real minimum. Keep old output on failure. |
| Protocol and trust | Exact version/pin/capability negotiation; reject unsupported versions/profiles, changed compiler/target/suite/runtime hashes, truncated/oversized/ambiguous frames, duplicate IDs, stale/replayed auth, revoked service identity, forged responses, redirects/DNS-rebinding and off-allowlist origin. |
| Data and owner isolation | Inspect outbound/authenticated fixture bytes: only selected artifacts and allowed metadata, no full disk, source dump, keys or tokens. Two owners and read-only grants cannot read, cancel, commit or infer each other's jobs; verify explicit opt-in and erase. |
| Resources and lifecycle | Admission, queue deadlines, fuel, fixed/aggregate memory, table/instance/thread limits, output cap and hostile/trapping/infinite input. No imports/access beyond grant. Cancel at each state and after worker failure; prove descendant/thread termination and private scratch removal after success, rejection, crash, disconnect and restart. |
| Revision and failure | Concurrent writes, revoked grant, erased/recreated owner, stale snapshot, malformed receipt, timeout and unsupported feature leave original workspace/artifacts untouched; no silent fallback or duplicate operation. |
| Execution semantics | Exact standard scalar and stable SIMD fixtures with accepted C0/C1/C3 artifacts, valid and rejection controls, typed bit values, suite and expected trap reports and coverage/probe parity. Additional features only on the separately approved matching native and internal profiles. |
| Performance and measurement | Separate setup/compile/network/queue/run/teardown timings and byte + resource budgets. Report different engines/hosts separately; do not conflate backend overhead, clock or CPU differences with program speed. |
| Release | Independent QA of exact combined candidate and configuration, unchanged default backend and authorization, verified security and coverage gates; explicit separate external deployment approval. |
