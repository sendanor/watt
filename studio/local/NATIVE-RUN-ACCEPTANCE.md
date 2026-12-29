# WATT-133 local native run admission and acceptance

**Verified local option.** The [listener](server.mjs#L116) uses Wasmi unless
the operator selects the supervised adapter. Sites keeps Wasmi. The adapter
accepts only eligible, closed, memoryless runs. The earlier supervision
fixture at `bf27a7b` remains separate from the [WATT-133 result](../../CHANGELOG.md).

At `07fa0d1` the [session test](native-session.test.mjs#L18) passed with
the following SHA-256 pins on the accepted Wasmtime 48.0.12 profile.

| Input | SHA-256 |
| --- | --- |
| Ordinary WATT CLI | `50a2d2d6949dbefcdcb98fb41ed03f3ab4c6e9c9f33b20cf042c1dba7733f132` |
| `local-stage.json` | `c15ae3ddcd4d05889f74380b2c6957264786afc66c695c79953f8567c26eff20` |

## One shared authorization and dispatch path

* Leave the default local and Sites Wasmi path and UI/MCP schemas unchanged.
  An optional callback is owned exclusively by the local server, not a Sites
  binding, HTTP header, parameter, tool grant, compiler product or browser
  capability. The local ingress constructs a per-request closure over the
  sanitized Request (preserving its abort signal); shared serve accepts the
  optional local capability only along with its trusted local identity.
* Keep localHandler normal session/origin/header handling and service.mjs::serve
  session/profile or scoped external bearer validation, origin, content limits,
  schemas, read-only annotations and rate accounting. Pass the closure through
  mcp to operate, or browser to shell; invoke only after existing compute
  admission. MCP run is currently readOnlyHint=true: do not accidentally
  require a writable bearer or grant writes to a read-only bearer.
* In disk.mjs::operate, select only ordinary run after current owner snapshot,
  revision checks, project source resolution and trusted compilation. Initial
  scope: exact main, no arguments, compiler override, suite, coverage or
  alternate toolset. In shell.mjs::shell, select only a single trusted
  pure-run plan for a saved artifact (no temporary binaries, pending outputs,
  dirty editor, alternate toolset, changes or other commands). An unused
  compiler flag has no effect on a saved Wasm launch. A compiler override
  that produced the input excludes the native adapter. Existing
  dirty-save behavior, dispatch and compute accounting stay in place.
  All read, compile, test, profile, WASI, replacement tool, write/commit and
  compound command paths remain existing.
* Classify supported bytes before admission/spawn, using an immutable snapshot.
  Initial closed-module subset: exactly a function export main typed () -> i32,
  no imports, memory, tables, globals, start, shared memory or host dependencies.
  Distinguish well-formed unsupported modules from invalid input and preserve
  ordinary error behavior. The fixture section validator alone does not establish
  this contract. Preserve shared invoke input bound (binary plus main bytes
  ≤1 MiB) and all existing policy checks. Operator limits may further restrict
  native work; do not silently bypass them.
* Explicit unsupported/not-selected, before admission, is the only decision
  permitting ordinary Wasmi execution. Once selected, denial, input/pin failure,
  cancellation, timeout, trap, invalid output, stale workspace, failed start
  or unconfirmed teardown is terminal. Never catch and retry with Wasmi.
  Preserve existing {revision,path,output,passed} (MCP) and shell result shapes,
  including error mapping and no exposed job ID, PID, executable path, credential
  or scratch contents. No native workspace write or publication in this scope.

## Local ownership, supervision and operator configuration

Use the local registry and supervised child path only after shared admission.
Revalidate exact authenticated actor, credential, pinned owner workspace
identity/revision at admission and before result publication.
Admit with writesWorkspace:false; no publication/commit handle. The runner
must prove a terminal succeeded receipt with reaped child and closed pipes
before returning a result. Disconnect cancellation must use the exact initiating
request signal, including already-aborted requests and the admission race.
Stale head or revoked/expired credential rejects result. The supervisor owns
child arguments and scratch, not the request. Shutdown waits for in-flight
admissions, job cancellation and confirmed teardown before database close;
uncertainty fails closed.

Require explicit local operator selection and a validated absolute executable/
hash pin, owner-private scratch separate from state/stage, positive input/output
byte limits, deadline and reviewed native host limits (including run fuel).
Pin checked at startup, before launch and terminal inspection. No caller path,
shell, env, host grant or limit injection. Do not copy fixture-specific
64-byte/2s settings into production defaults. Threads/shared memory remain
unsupported; no arbitrary new general language memory cap. The supervisor's
allowlisted environment and one Rayon thread are part of the current scoped
child; general native execution policy needs separate review.

## Local run profiles

The operator selects the native adapter and supplies its positive active-job
and retained-receipt counts. They apply across the local listener. A full
listener rejects new native admissions. It never retries a refused job in
another engine. Old terminal receipts expire in completion order. If teardown
cannot be confirmed the slot stays occupied even after receipt eviction.

Selected runs include an `executionProfile` with engine, version, effective
fuel and unit. The Wasmtime 48.0.12 ceiling is 1,000,000 fuel. Lower operator
and host limits win. Wasmi 0.46.0 retains its 2,000,000 fuel budget. The units
are specific to each engine. In the fixed countdown in
[check-engine-fuel.mjs](check-engine-fuel.mjs), Wasmtime finishes 200,000
iterations and exhausts its default fuel at 200,001. Wasmi finishes 999,998
and exhausts its fuel at 999,999. These values apply to these bytes only.

The local adapter reports `fuel_exhausted`, `wasm_trap`, `timeout`,
`cancelled` or `host_error` in `errorCode` with a short message in `output`.
Only confirmed process teardown permits a cancellation receipt. Stderr,
operator paths and private identifiers stay on the host.

## Hard compatibility gate before enabling

* Pin exact accepted WATT-142 Wasmtime executable and matching Studio sealed
  stage. No alternate native engine/fixture binary acceptance.
* Current Wasmi studio/runtime/src/lib.rs::run initializes 2,000,000 fuel;
  native src/host.rs::pure_store uses default 1,000,000 WATT_RUN_FUEL.
  The local native profile reports engine, version, effective fuel and
  engine-specific units. Apply any tighter host limits. The same countdown
  loop first exhausts 1,000,000 Wasmtime 48.0.12 fuel at 200,001 iterations
  and 2,000,000 Wasmi 0.46.0 fuel at 999,999. Use
  [the paired boundary test](check-engine-fuel.mjs) to check both. Do not
  convert budgets, increase a limit or retry with the other engine.
* Under existing Wasmi run, main 42 outputs exactly "42"; native.test.mjs
  accepts "42\n" from CLI. Verify canonical signed i32 response (full range,
  exact newline validation) and normalize only the verified CLI terminator
  to preserve public output. Test trap, fuel exhausted, timeout, invalid module/
  output/export, unsupported operation and error type/status/shape through real
  shared endpoints. Do not simply expose stderr or collapse failures into
  success. Preserve Wasmi default behavior and supported error contract.
  This mismatch and the fuel policy gate rule out turning on the existing
  fixture adapter as a production selector.

## Integration checks for the local host

* Reject a valid executable pin that differs from the sealed stage's
  `watt_sha256`. Recheck the executable after asynchronous admission,
  immediately before spawn. The fixture checks it before admission.
* Bind the authenticated owner and exact workspace head used to read or
  compile the bytes. Pause before registry admission, erase and recreate
  the disk at the same numeric revision, then verify zero starts. A fresh
  head captured only inside `localJobs.start` cannot detect this change.
* Exercise both `run x.wasm` and `--compiler alt.wasm run x.wasm`. The
  [shared shell](../../bootstrap/shell.watt#L968) skips compilation for
  saved modules and emits the same launch for both. Both can use the same
  authorized saved bytes. Actual compilation with an alternate compiler
  excludes native execution.
* Both local routes expose the same short explanation and execution profile.
  Allowed error codes are `fuel_exhausted`, `wasm_trap`, `timeout`,
  `cancelled` and `host_error`. Report cancellation only after confirmed
  teardown. Child stderr and host file paths remain private.

## Targeted deterministic acceptance

Use actual shared public /api/studio, /mcp, /api/mcp, with local test-only
injected counting runner, real SQLite and matching sealed modules; do not use
fixture_local_job as the public action. Trace admission, starts, Wasmi invokes,
terminal/reap, workspace commits and per-owner quota deltas; compare a
default-disabled baseline. Use deterministic race barriers, not timing guesses.

1. Authorized saved main 42 and signed i32 extremes return identical public
   result, one compute charge, one start, zero Wasmi fallback and zero workspace
   commits. Ordinary read-only scoped bearer run remains allowed. Disabled
   host/Sites use original Wasmi only.
2. Missing/forged/wrong-owner credentials, cross-origin/profile mismatch,
   wrong bearer audience, expired/revoked grant, invalid args, compute exhausted
   and stale revision before admission: zero launch. Body/header native/
   executable/limit selection must not be accepted.
3. Disconnect before admission/while running, cancellation, deadline, revoked
   credential or changed head after start: one supervised stop where launched
   and no successful publication. Record deterministic failure and confirmed
   reaping. Native denial or invalid result: no Wasmi retry.
4. Dirty editor, mounted toolset or actual alternate compilation, arguments, nonmain,
   unsupported modules (memory/imports, start, other return type), compound
   commands and pending writes take only existing paths; invalid input is
   not repaired by retry. Ordinary guarded workspace write/commit and tests/
   coverage remain intact; revision/content unchanged during pure native run
   except independent legitimate concurrent writes.
5. Reject missing/tampered executable pin, unsafe scratch, invalid limits.
   During shutdown, reject new admission and drain in-flight owned requests
   before closing DB. Verify no scratch leak or child survival.
6. Replace test double with exact accepted native executable and repeat only
   affected compatibility, authorization, interruption and policy cases.
   Record binary/engine/stage/source digests, exact commands and results.
   No full repeated suite just to reprove unchanged source; independent QA
   determines required coverage/host gates. No production enable until those
   gates and fuel/error contract are accepted.
