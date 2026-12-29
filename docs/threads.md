# WATT-064 threads and atomics design review

**Open at `fbffe00`.** This updates the review based on `6bf883f`.
The [shared profile](../bootstrap/compatibility.md)
excludes threads. This review proposes a way to test an explicit host capability.
It authorizes no worker, import, grant, header change or execution path.
The [earlier atomic probe](wasm-features.md#reproduce-the-starting-point)
ran on one thread. It cannot demonstrate communication.

The [proposal tracker](https://github.com/WebAssembly/proposals#phase-4---standardize-the-feature-wg)
lists Threads in Phase 4. The [threads proposal](https://github.com/WebAssembly/threads/blob/main/proposals/threads/Overview.md)
defines shared linear memory and sequentially consistent atomic operations.
The embedder creates and joins agents. A shared declaration alone must never
start a worker. Shared-everything threads and a guest thread-spawn ABI are
outside this review.

## What the current hosts do

**Validation.** [C0 execution](../src/compiler.rs#L43) uses wasmparser 0.217.1 with
[WASM2](https://github.com/bytecodealliance/wasm-tools/blob/5d72003c4857150ed8176bcab12c050d8b135b27/crates/wasmparser/src/features.rs#L240-L247),
tail calls, extended constants and multiple memories. [Build validation](../src/compiler.rs#L68)
also accepts standard exceptions. Both exclude `THREADS`. The
[guest compiler](../bootstrap/compiler.watt#L3991) accepts up to 100 memory32
declarations per module, including imports. A memory index selects an
allocation without granting permission to share it. Neither the
[instruction encoder](../bootstrap/compiler.watt#L3759) nor the
[measurement decoder](../bootstrap/measure.watt#L366) handles atomic instructions.

**Native execution.** [Cargo.toml](../Cargo.toml#L19) pins Wasmtime and
wasmtime-wasi 25.0.3. Wasmtime defaults are off and its direct features
are `runtime`, `cranelift`, `std` and `gc`. The current dependencies do not
request `threads`. [Wasmtime configuration](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/config.rs#L755-L776)
gates `wasm_threads` at build time and [defaults it to the compiled feature](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/config.rs#L1821).
Recheck Cargo feature unification before any change. A build enabling the
feature must explicitly disable threads for ordinary [cached engines](../src/host/cache.rs#L40)
and [profiling](../src/measure/profile.rs#L36).
[Pure run](../src/host.rs#L181) supplies no imports. The
[authorization of workers and shared memory](../src/host.rs#L93) remains open.

**Studio execution.** The [server Worker](../studio/site/worker/index.ts#L19)
dispatches requests. [Program invocation](../studio/site/worker/wasm.mjs#L198)
hands bytes to a [fresh interpreter](../studio/site/worker/policy.mjs#L25).
[Studio pins](../studio/runtime/Cargo.toml#L14) wasmi 0.46.0 with `std` and
`simd`. Its [feature set](https://github.com/wasmi-labs/wasmi/blob/50ac76771d631f642e8c4c61bf44c99546024461/crates/wasmi/src/engine/config.rs#L64-L84)
omits threads. [Studio](../studio/runtime/src/lib.rs#L14) enables fuel and
fixed SIMD. There is no browser worker execution path in this checkout.

### Existing WATT-063 and WATT-070 requirements

The [distinct allocation rule](wasm-features.md#profile-decisions-of-28-december-2026)
counts each program memory once, including initial allocation and successful
growth. Imports and re-exports of the same handle add no bytes. Use checked
arithmetic and leave the grant unchanged on failure. Preserve module maxima
and address checks. A separate per-memory ceiling requires an explicit
operator setting and evidence of need.

* The [native host](../src/host.rs#L74) applies one optional `WATT_MEMORY_BYTES`
  grant to the program and any submitted test harness. If unset, the host
  adds no byte cap. The [bundled measurement driver](../src/host.rs#L117) has a
  separate scratch allowance.
* Studio applies [one 8 MiB grant](../studio/runtime/src/lib.rs#L317) to
  the program and its submitted suite. The [private tool store](../studio/runtime/src/candidate.rs#L484)
  keeps its own 16 MiB limit. Guests cannot increase these grants.

The [native limiter](../src/host/aggregate.rs#L27) and
[Studio limiter](../studio/runtime/src/program.rs#L30) each track synchronous
growth within a store. The [alias and growth checks](../tests/multi-memory/accounting/README.md)
exercise unshared allocations. They do not prove accounting across workers.

## Decisions required before implementation

The following choices require owner approval. No launch mode, worker budget
or cancellation mechanism has been selected.

1. **Approve an explicit launch contract.** For the first experiment, bind
   one reviewed memory32 import with equal minimum and maximum of one page to
   two instances of the same validated module. Require host-selected entry
   points, no start function and no active initialization of shared data.
   Initialize once before either entry runs. These are proposed host
   restrictions for the experiment. Keep ordinary runs,
   suites, MCP calls and private tools outside it. Reject unauthorized modes
   before allocating, starting or publishing anything.
2. **Choose the native cancellation boundary.** A candidate is a disposable
   child process with one store per native thread and a single host-created
   `SharedMemory`. Supervise the child independently. Wasmtime's
   [wait implementation](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/runtime/vm/threads/parking_spot.rs#L104-L187)
   can park indefinitely. Fuel and epoch checks alone cannot bound that wait.
   Require a way to stop and reap the entire job even when a guest ignores
   cancellation or immediately waits again.
3. **Choose the browser execution and trust boundary.** A browser proof
   needs two dedicated Web Workers in the same agent cluster. Each must
   instantiate the module with the same shared WebAssembly memory. Keep the
   UI responsive and never block the UI thread. Choose whether to keep this
   as an isolated conformance harness or approve an additional Studio host.
   The latter needs reviewed metering, cancellation, deployment isolation and
   rules for trusting results. A browser result must not confer server-side
   authority or substitute for Studio's mandatory checks.

### Browser isolation review

The [response wrapper](../studio/site/worker/index.ts#L28) copies upstream
headers and sets private no-store caching, nosniff, same-origin referrer
policy and CSP restrictions on framing, objects, base URLs and forms. It
does not set COOP, COEP, a `cross-origin-isolated` permissions policy or
`worker-src`. Actual deployed headers and platform support are unverified.

Test a secure, top-level page with
`Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`. Check the
[HTML isolation rules](https://html.spec.whatwg.org/multipage/browsers.html#cross-origin-opener-policies),
matching policy on worker responses, same-origin scripts and eligible
cross-origin resources. Review [CSP worker and Wasm restrictions](https://www.w3.org/TR/CSP3/#directive-worker-src)
without relaxing unrelated policy. Verify login, OAuth callbacks and asset
loading. Require [`crossOriginIsolated`](https://html.spec.whatwg.org/multipage/webappapis.html#dom-crossoriginisolated)
in the page and workers and a successful
[structured clone](https://html.spec.whatwg.org/multipage/structured-data.html#structuredserializeinternal)
of shared memory within that cluster. A shared buffer cannot be transferred.
Exercise missing headers, a blocked worker, denied sharing and clone failure.
Report unavailable capability and clean up any partially started group.

## Resource ownership and termination

Any approved experiment must apply the same rule across the whole job.
Reserve shared bytes once before creation. Count each private allocation
separately, even in identical instances. Keep the trusted driver on its own
grant. Wasmtime's [shared allocation](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/runtime/vm/threads/shared_memory.rs#L31-L38)
and [host grow](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/runtime/memory.rs#L899-L905)
pass no store. A per-store limiter cannot enforce this policy alone.
Before admitting growable sharing, prove checked concurrent reservations,
actual growth and rollback on every engine and host path. Otherwise deny
that capability without changing module limits.

The host must bound live agents, total work, wall time including blocked
waits, and message counts and bytes per job. Partition work before launch
so adding workers cannot multiply the grant. Bind handles to a single owner,
run and input revision. No guest gets credentials, storage or network access.

On cancellation, timeout, trap or startup failure, stop accepting results
and cancel every peer. A cooperative stop flag and notify can speed teardown.
Keep an independent deadline for uncooperative guests. Join native workers
or terminate and reap the child. In the browser, [terminate workers](https://html.spec.whatwg.org/multipage/workers.html#dom-worker-terminate),
close ports and discard run references. Do not rely on guest cleanup or a
final message. Reject late replies. Never reuse shared pages for a new job.

## Acceptance evidence

Use the same small fixtures on both hosts. Check the
[draft validation rules](https://webassembly.github.io/threads/core/valid/instructions.html#atomic-memory-instructions)
against a pinned independent assembler and validator with threads enabled
and disabled. Record which failures are invalid modules, missing capability,
binding errors, runtime traps or ordinary instruction results.

| Check | Required observation |
| --- | --- |
| Validation and linking | A shared memory requires a maximum. Reject missing or inverted limits, unknown memories and encoded atomic alignment above or below the accessed width. Reject mismatched shared and unshared bindings. A naturally aligned instruction with a dynamically misaligned or out-of-bounds address traps. Test narrow operations at their actual access width. |
| Allocation identity | Compare two bindings of one allocation with two distinct allocations of equal size. At the exact grant and one byte short, verify the charged total, failure recovery and unchanged trusted driver allowance. If growth is approved, race reservations and check the final byte total against successful growth only. |
| Real communication | Record two live agent identities and a bounded rendezvous. Publish a payload with an atomic flag and verify the peer's observation. Race two sets of `N` atomic increments from zero. Require the exact final value `2N` and each old value from zero through `2N − 1` once. Check successful and unsuccessful compare-exchange. |
| Wait and notify | For both `memory.atomic.wait32` and `wait64`, require mismatch 1, equal with zero timeout 2 and a real wake 0. Confirm one waiter woken by the peer at the same address. A ready message alone cannot prove parking. Bound retries, keep the expected word unchanged and check notify count zero at a different address. Negative timeouts have no expiry. Wait on unshared memory traps even though ordinary atomic accesses there are valid. |
| Failure and recovery | Cancel during launch, while waiting indefinitely and during a busy loop. Trap one participant while its peer waits. Verify bounded teardown, expired handles, unchanged disk and prior outputs, no cross-owner visibility, and a fresh successful run. Check exact grants and one-unit shortfalls. |
| Regression | Compare ordinary scalar module bytes, return values, diagnostics and resource denials with the feature disabled. Check compiler, host, effects and measurement paths separately. Unsupported operations must fail before producing a partial artifact. |

Retain module digests, compiler and engine versions and flags, browser version,
response headers, isolation checks, grant inputs, event order, trap categories,
deadlines and observed teardown. Use the [WATT-070 measurement record](resource-boundaries.md#measurement-record-required-for-each-proposed-change)
to compare accounting costs on matching workloads. Share one evidence set
for independent review.
The [plan](../PLAN.md) stays open until both hosts meet these conditions.
