# WATT-064 threads and atomics design review

**Native experiment approved, 29 December 2026.** The
[shared profile](../bootstrap/compatibility.md) still excludes threads.
Only an explicitly launched, separately supervised native process with
fixed shared memory is in scope. This leaves ordinary commands, the
public service and its permissions unchanged.
The [earlier atomic probe](wasm-features.md#reproduce-the-starting-point)
ran on one thread. It cannot demonstrate communication.

The [proposal tracker](https://github.com/WebAssembly/proposals#phase-4---standardize-the-feature-wg)
lists Threads in Phase 4. The [threads proposal](https://github.com/WebAssembly/threads/blob/main/proposals/threads/Overview.md)
defines shared linear memory and sequentially consistent atomic operations.
The embedder creates and joins agents. A shared declaration alone must never
start a worker. Shared-everything threads and a guest thread-spawn ABI are
outside this review.

## What the current hosts do

**Validation.** [C0 execution](../src/compiler.rs#L75) uses wasmparser 0.217.1 with
[WASM2](https://github.com/bytecodealliance/wasm-tools/blob/5d72003c4857150ed8176bcab12c050d8b135b27/crates/wasmparser/src/features.rs#L240-L247),
tail calls, extended constants and multiple memories. [Build validation](../src/compiler.rs#L199)
also accepts standard exceptions and validates eligible memory64 modules.
Both exclude `THREADS`. The
[guest compiler](../bootstrap/compiler.watt#L4056) accepts up to 100 memory32
or memory64 declarations per module, including imports. A memory index selects an
allocation without granting permission to share it. Neither the
[instruction encoder](../bootstrap/compiler.watt#L3808) nor the
[measurement decoder](../bootstrap/measure.watt#L459) handles atomic instructions.

**Native execution.** [Cargo.toml](../Cargo.toml#L53) pins Wasmtime and
`wasmtime-wasi` to 48.0.12 LTS with default features disabled. WATT requests
`runtime`, `cranelift`, `std`, `gc-drc`, `anyhow` and `backtrace` for Wasmtime
and `p1` for WASI. Only the optional `native-threads` feature requests
`wasmtime/threads`. Even with Cargo feature unification, the
[ordinary and operator profiles](../src/host.rs#L66)
explicitly exclude threads. The ordinary profile also governs [cached engines](../src/host/cache.rs#L94)
and [profiling](../src/measure/profile.rs#L12). [Pure run](../src/host.rs#L328) supplies
no imports. Ordinary commands have no [worker or shared memory grant](../src/host.rs#L132).
In 25.0.3 the [build feature](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/config.rs#L755-L776)
set the [default](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/config.rs#L1821).

**Studio execution.** The [server Worker](../studio/site/worker/index.ts#L19)
dispatches requests. [Program invocation](../studio/site/worker/wasm.mjs#L224)
hands bytes to a [fresh interpreter](../studio/site/worker/policy.mjs#L32).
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

* The [native host](../src/host.rs#L122) applies one optional `WATT_MEMORY_BYTES`
  grant to the program and any submitted test harness. If unset, the host
  adds no byte cap. The [bundled measurement driver](../src/host.rs#L156) has a
  separate scratch allowance.
* Studio shares [one grant](../studio/runtime/src/lib.rs#L330) between the
  program and its submitted suite. The [default](../studio/runtime/src/lib.rs#L47)
  is 8 MiB. An operator may set [a different allowance](../studio/README.md#program-memory-grant).
  The [private tool store](../studio/runtime/src/candidate.rs#L491)
  keeps its own 16 MiB limit. Guests cannot increase these grants.

The [native limiter](../src/host/aggregate.rs#L26) and
[Studio limiter](../studio/runtime/src/program.rs#L30) each track synchronous
growth within a store. The [alias and growth checks](../tests/multi-memory/accounting/README.md)
exercise unshared allocations. They do not prove accounting across workers.

## Approved execution boundary

For the initial reference case, bind a single one-page memory32 import with
equal minimum and maximum to two instances of one validated module. Use
host-selected entries, no start function and no active initialization of
shared data. Initialize the memory once before either entry runs. These are
test conditions. They do not impose a one-page language limit. Reject
unauthorized launches and growth before granting access to shared storage.

Run the pair in a disposable process with one store per native thread and
one host-created shared memory. An independent supervisor owns the deadline
and reaps the process. The Wasmtime 25.0.3
[wait implementation](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/runtime/vm/threads/parking_spot.rs#L104-L187)
can park indefinitely. Fuel and epoch checks alone cannot bound that wait.
The supervisor must still work when a guest immediately waits again.

### Compilation and execution have different requirements

At `95c28f2`, a native C0 build of a module with
`(memory 1 1 shared)` reports `threads must be enabled for shared memories`.
An atomic instruction on ordinary memory can instead report
`threads support is not enabled`. Both failures concern module validation.
The CLI rejects a precompiled shared-memory module before calling the guest.
A reference experiment with its own engine does not change these paths.

A future compiler profile may build and validate the standard module
without enabling execution. Keep Studio and MCP on their shared server
path. Two independent constraints apply to running the result there.

* The pinned Wasmi 0.46.0 interpreter lacks thread support. This applies
  even when the same runtime runs locally without a Worker deployment.
* [Cloudflare Workers](https://developers.cloudflare.com/workers/runtime-apis/webassembly/#threading)
  run single-threaded and lack the Web Worker API. The
  [isolate security model](https://developers.cloudflare.com/workers/reference/security-model/)
  also excludes sharing memory between concurrent contexts.

Report unsupported execution before dispatch through both interfaces.
Keep the previous output and revision intact. There is no separate browser
executor, container deployment or automatic fallback. A local native host
can request the supervised path only after its own acceptance.
Growing shared memory needs a separate accounting decision.

## Resource ownership and termination

Any approved experiment must apply the same rule across the whole job.
Reserve shared bytes once before creation. Count each private allocation
separately, even in identical instances. Keep the trusted driver on its own
grant. In Wasmtime 25.0.3, [shared allocation](https://github.com/bytecodealliance/wasmtime/blob/94c223fa694a33bf2eec429e91c8114660d28c57/crates/wasmtime/src/runtime/vm/threads/shared_memory.rs#L31-L38)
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
or terminate and reap the child. Discard run references. Never rely on guest cleanup or a
final message. Reject late replies. Never reuse shared pages for a new job.

## Explicit native pair candidate

The optional Cargo feature [`native-threads`](../Cargo.toml#L16) builds a separate
[`watt-thread-pair` executable](../src/thread_pair/main.rs#L319). The ordinary `watt` remains the default
binary with its original execution and build-validation profiles, even
when this Cargo feature is selected. The Sites and local Studio interpreter
and existing memoryless native Studio adapter are unchanged.

```sh
cargo build --locked --features native-threads --bin watt-thread-pair
wat2wasm --enable-threads tests/native-thread-pair/pair.wat.txt -o pair.wasm
target/debug/watt-thread-pair run pair.wasm "$(sha256sum pair.wasm | cut -d' ' -f1)" send receive32
```

The initial native pair path requires Linux. It opens the operator's
module with an owned no-follow O_PATH descriptor, verifies a regular
file before reopening that exact descriptor for I/O, and checks device,
inode, byte length and SHA-256 identity. A FIFO, special file, final
symlink or changed inode cannot supply the bytes. Other hosts fail closed
until equivalent identity and process supervision are verified.

The operator supplies the SHA-256 of the entire Wasm input and names both
`() -> i32` entries. This recipe always launches two workers. It grants no
guest spawn capability and sets no language-wide worker cap. The [only import](../src/thread_pair/engine.rs#L89) is `watt.memory`,
one shared memory32 with equal minimum and maximum. The
fixed page count can vary. The host checks its byte size once
against the operator's existing `WATT_MEMORY_BYTES` grant and verifies
the [allocation](../src/thread_pair/engine.rs#L171). Both stores import that handle.
A memory declaration never launches a worker. Private memory, tables,
other imports, active data initializers, start functions and growable shared
memory are denied. Growing by zero pages returns the current size. Positive growth
fails under the fixed maximum.

The [total fuel budget](../src/thread_pair/engine.rs#L52) is the lowest of
the run, test and command grants. The two workers split that budget. A disposable child validates and
pins the binary before creating the shared memory or executing either entry.
The [parent](../src/thread_pair/main.rs#L203) checks the deadline across
startup, file read, validation,
compilation, both workers, atomic waits and the complete response. A
private control pipe cancels on parent disappearance. With `--cancel-on-eof`,
any input or EOF on standard input requests cancellation.
The parent kills and reaps the child on deadline or cancellation and never
publishes a partial scalar response. The child starts its own
[watchdog](../src/thread_pair/main.rs#L150) before accepting the launch
ticket. The guest has no process-launch or WASI ABI.
Optional `--trace` emits only fixed host progress and the child PID and
start time on stderr. The termination checks use that exact process identity
instead of mistaking a reused PID for a surviving child.
This local tool trusts the operator running under the same user ID.
It exposes no server endpoint.

The [process regressions](../tests/native-thread-pair/verify.rs#L117) use the
[atomic rendezvous fixture](../tests/native-thread-pair/pair.wat.txt), including both wait widths, successful notify, contended RMW,
misalignment, out-of-bounds, fuel, fixed-growth refusal, variable fixed
page grants (one byte short), unsupported binding checks, and confirmed
timeout/cancellation after the sender has woken a real waiter. They verify
ordinary CLI refusal and a fresh page after each teardown.

```sh
cargo test --locked --features native-threads --test native-thread-pair
```

Keep the Linux pair checks separate from the ordinary and operator profiles.
On an admitted worker with the locked Wasmtime 48 toolchain, require all
three process tests to pass, including the [teardown](../tests/native-thread-pair/verify.rs#L267)
and [file identity](../tests/native-thread-pair/verify.rs#L310) controls.
A filtered or empty test run supplies no evidence of thread execution. Growing shared memory,
multiple host bindings, guest spawning and Studio integration remain
outside this scope.

## Acceptance evidence

Use common fixtures for native execution and explicit refusal on unsupported hosts. Check the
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

Retain module digests, compiler and engine versions and flags, host identity,
isolation checks, grant inputs, event order, trap categories,
deadlines and observed teardown. Use the [WATT-070 measurement record](resource-boundaries.md#measurement-record-required-for-each-proposed-change)
to compare accounting costs on matching workloads. Share one evidence set
for independent review.
The [plan](../PLAN.md) stays open until the complete host requirements have independent evidence.
Native acceptance alone cannot establish supported Studio execution.
