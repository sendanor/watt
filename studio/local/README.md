# Host WATT Studio locally

**Verified locally, 29 December 2026.** The Node host uses the shared
Studio UI, MCP service, shell and Wasmi runtime. See the [package checks](#package-verification)
for the tested versions. Native execution remains a separate task.

## Architecture

A Node.js 24 process listens only on 127.0.0.1. It serves the same
[Studio component](../site/app/studio.tsx) built with a small Vite/React
entry and routes both browser and MCP calls to the existing
[service](../site/worker/service.mjs). Server-side WATT/WATTLE compilation,
shell, policy, Wasmi execution, disk transactions, settings and MCP scopes
are shared with the Sites Worker. No duplicate execution runtime runs in
the browser. The existing Sites path, its deployment authentication and
default internal interpreter are unchanged.

The [local database adapter](database.mjs) uses persistent Node SQLite and
maintains the D1-shaped interface consumed by the service: prepared/bound
statements, first/all/run results and all-or-nothing batch transactions.
It applies the same [ordered SQL migrations](../site/drizzle/) once, records
their SHA-256 digests in a local migration ledger, and denies a changed or
newer migration history. It is not a full implementation of Cloudflare's
D1 product or HTTP API. The adapter exposes the subset currently used by
Studio; D1 platform limits, distributed replication, bookmarks, complete
metadata and remote service behavior are not emulated. Current metadata
contains the SQLite changes/lastInsertRowid values, and the shared worker's
encoded workspace and request quotas remain in effect. There is one local
database connection per server process. The existing
[Studio tests](../test.mjs) already use SQLite behind a D1 test adapter.
Keep the same SQL and migration ownership; reevaluate optional
workerd/Miniflare only for genuine interoperability needs, not as a
production prerequisite.

No Cloudflare account, Wrangler, Sites manifest, OAuth callbacks, or
Cloudflare runtime is needed by this local path. Dependencies of the local
UI have their own [pinned lockfile](ui/package-lock.json). The default
local runtime remains Wasmi. The optional supervised native adapter
accepts only closed, memoryless modules. The [WATT-064 Linux pair](../../docs/threads.md)
does not grant Studio permission to use shared memory.

## Set up from a matching source revision

Use a clean worktree for the selected revision, Node.js 24 and the
[pinned native and interpreter tools](../README.md#build-and-host-a-copy).
Build only when the matching verified artifacts are not already available.
For a first full qualification of a clean checkout:

```sh
cargo build --locked
CARGO_TARGET_DIR="$PWD/target/studio-runtime" cargo build --locked --release \
  --manifest-path studio/runtime/Cargo.toml --target wasm32-unknown-unknown
node studio/stage.mjs --local target/studio-local
(cd target/studio-local && npm ci && npm run build)
```

The staging directory must not already exist. Use `WATT` to select the
matching CLI if the approved build is elsewhere. The same staging
algorithm assembles the compiler, shell, source, editor, tools, library
and other binaries; the local mode does not request or copy a Sites
project or its identity helper. It records the clean source revision,
native CLI digest, runtime/tool/catalog digests and complete staged source
inventory (including the frontend dependency lock and build inputs) in
`local-stage.json`. The build verifies those inputs before and after Vite
runs, and writes a new `local-ui.json` receipt binding every generated
frontend file's length and SHA-256 to that exact stage. Rebuilding requires
a new private stage rather than silently updating a previously sealed
receipt. These are identity records, not evidence that the actual build
passed QA. The server requires the matching clean Git revision and ordinary
tracked files (no hidden assume-unchanged or sparse input), rechecks the
complete input and output inventories, runtime/toolset bytes and UI catalog
before opening, and checks each served asset against the sealed digest
again. Only the exact recorded files in Vite's `dist` directory are served.
The stage is not a database or credentials location. The planned full
UI/actual runtime gate is still required before accepting this setup.

Initialize a new **private state directory outside the stage**, once:

```sh
node studio/local/server.mjs init "$HOME/.watt-studio-local"
node studio/local/server.mjs serve "$HOME/.watt-studio-local" target/studio-local
```

Save the single generated random local sign-in token in your password
manager. It is printed only by the explicit init command. The service
stores its hash, not the token. Do not place the token in a URL, shell
argument, project file or logs. Init refuses an existing state directory.
The generated settings encryption key stays in a separate private file.
Use the same state directory on restart. Keep its database and key private
and back up while the server is stopped. Losing that key loses access to
saved provider keys; never regenerate it silently. This first adapter is
intended for POSIX hosts, one local owner and one server process. State and
stage must be separate, canonical owner-only directories under trusted
ancestors. Symlink ancestors, shared-writable directories (except a
system-owned sticky temporary directory), foreign-owned non-system
ancestors, multiply linked private files, unsafe SQLite sidecars and
unsafe stage links are rejected. Ordinary hosts trust only root and the
current effective UID for ancestor ownership, never the real nobody UID.
A restricted Linux user namespace can traverse unmapped conventional
system ancestors (`/home`, `/tmp`, `/var`, `/var/tmp`) only if the
kernel's actual UID map contains exactly one mapping: the current
effective UID mapped to root or itself, count one. Check the kernel's
actual overflow UID, never infer it from 65534. Every such ancestor must
be above a canonical, actual-UID, owner-private directory, whose identity
and mode are verified. No overflow owner is accepted below that anchor.
This exception relies on a trusted outer host and namespace configuration;
it is not protection against the host or a process able to alter its
mounts. Create the private state or stage below an existing private
mapped-user directory; outside the qualified namespace the exception
fails closed. Check identity before and after opening private files. SQLite
opens by path, so private ancestor
ownership and the absence of other untrusted local writers remain
essential. These checks do not protect against a malicious operator,
another process with the same OS identity, root or a compromised machine.
Cross-platform permissions, local token recovery/rotation, multi-user
installation and network-facing auth are not accepted here.

Open `http://127.0.0.1:8787/` and enter the local token. An optional final
port argument supports another loopback port (1024–65535). The backend
never binds to a non-loopback address. It requires an exact local Host
header to prevent DNS-rebinding, origin/profile validation and same-origin
browser writes. It discards Sites/forwarded identity headers and supplies
only the authenticated local owner to the server's existing authorization.
A random session is persisted by digest, bound to the exact loopback
origin, expires after 24 hours, and uses a port-specific HttpOnly,
SameSite=Strict cookie name. This avoids accidental collision and replay
between two legitimate local installations; old unbound draft sessions
are revoked on upgrade while the owner token and workspace remain.
Browser cookies are host-wide, **not isolated by port**. A malicious
localhost process controlling another port can receive those cookies;
origin binding is not protection against such a process replaying a
stolen token. Use a trusted local machine and operator only. The cookie
intentionally uses loopback HTTP, not a network TLS deployment; do not
proxy or expose this listener. Logout revokes the session and leaves the
saved workspace intact.
Use the existing Settings to issue and revoke explicit read-only or
writable MCP tokens for a local client at `/api/mcp`. Those separate
bearer grants expire after 24 hours and remain independent of browser
sessions. The local server has no OAuth discovery or callbacks for cloud
clients. Do not forward the local port to the Internet.

### Local program memory

The local server reads `WATT_STUDIO_PROGRAM_MEMORY_BYTES` once at startup.
Omit it to keep the 8 MiB Wasmi allowance. A positive decimal byte count
up to 4,294,967,295 applies to each fresh program store for both the UI
and MCP. For example, to allow one 64 KiB page, run

```sh
WATT_STUDIO_PROGRAM_MEMORY_BYTES=65536 node studio/local/server.mjs serve "$HOME/.watt-studio-local" target/studio-local 8787
```

An invalid value or an incompatible staged runtime stops startup before
the server opens the database or listens. Restart to change the allowance.
Requests cannot raise it. The [separate tool limits](../README.md#program-memory-grant)
stay in effect. The optional native adapter accepts only memoryless programs.

### Opt in to supervised local runs

The default server uses Wasmi 0.46.0. An operator can select the native
adapter for a [limited set of pure runs](NATIVE-RUN-ACCEPTANCE.md).
Use the verified non-spawning WATT binary from the same sealed stage.
Keep that installation immutable. Create an empty, owner-only scratch
directory separate from the installation, server state and stage.

Pass the port and an owner-only JSON file to the server at startup.

```sh
node studio/local/server.mjs serve "$HOME/.watt-studio-local" target/studio-local 8787 --native-config "$HOME/.watt-studio-native.json"
```

All nine settings are required. The file must have a single hard link,
no symlink components and owner-only permissions. Use mode `0600` and absolute paths.
Choose positive integer limits for your host. These settings apply to
the entire local listener. A missing, invalid or mismatched configuration
supplied with the flag prevents startup.

| Key | Meaning |
| --- | --- |
| `executable` | Path to the pinned WATT CLI |
| `sha256` | Lowercase SHA-256 of that file, equal to `watt_sha256` in the stage |
| `scratch` | Private directory for per-run input |
| `inputBytes` | Maximum module size, also subject to the existing invocation limit |
| `outputBytes` | Combined stdout and stderr budget in bytes |
| `timeoutMs` | Deadline in milliseconds, at most 2,147,483,647 |
| `fuel` | Wasmtime 48.0.12 fuel, at most 1,000,000 |
| `active` | Concurrent native admissions across all clients |
| `retained` | Completed receipts to retain in memory, oldest evicted first |

For example, the Studio shell can select the native profile for
`run answer.wasm` when the saved module is eligible. The shell command
`run answer.watt` includes a compilation step and stays on Wasmi.
The direct editor Run action also stays on Wasmi. MCP can select a
native run for saved source compiled with the bundled compiler.

For a selected `main() -> i32` run, both the UI response and MCP result
include `executionProfile` with the engine, version, effective fuel and
unit. A lower host limit wins. The two engines count work differently.
Wasmi retains 2,000,000 of its own fuel units. A native refusal, timeout,
trap or fuel error ends the request. The server never retries it with
another engine. Unsupported modules keep the ordinary interpreter path.
No shared memory or remote execution is enabled.

### Cancellation boundary

The local listener discards a pending UI or MCP workspace batch if it
**observes** a disconnect before the SQLite transaction begins. An active
transaction completes atomically or rolls back on failure. Reload the
workspace revision before retrying an interrupted write. A completed
save, a separate statement or an earlier quota charge is outside this guard.

Wasmi 0.46.0 executes synchronously. A guest may finish before Node observes
the disconnect. A selected native run uses a supervised child.
A disconnect or server shutdown requests cancellation. A terminal
cancellation requires confirmed child exit and pipe closure. The run
does not publish workspace changes or artifacts. The
local [native job commit guard](job.mjs) records one terminal receipt per
job. A cancellation waits for the supervisor to confirm teardown. SQLite
publication and the success receipt occur in one synchronous turn. The
guard expects a supervised worker whose successful exit and output have
already been verified before publication. The normal listener still uses Wasmi.

The [local native job registry](jobs.mjs) binds a server-generated random
ID to the initiating owner, credential and workspace. Status, cancellation
and publication checks require the original owner and starting session or
bearer grant to remain authorized. Publication also requires the pinned
workspace head. An authorized client may still cancel a stale job. The
registry is process-local. The [native service](native-service.mjs) uses it on
the existing authenticated UI and MCP routes. Job identifiers stay on
the server. The [test adapter](job-service.mjs) exercises explicit
status and cancellation without adding a public method.

The trusted writer checks the original grant and workspace before staging
and again before the SQLite transaction. Losing authorization, a stale
revision or a failed write ends that attempt. A later disconnect or cleanup
failure cannot undo a successful commit. During shutdown the test host
rejects new jobs and waits for all admitted jobs to settle before closing
the database. It reports any unconfirmed teardown.

The local [supervisor proof](supervisor.mjs) accepts a trusted leaf that
cannot spawn other processes. The host fixes the executable, arguments,
one-byte fixture ticket, output checker and limits before admission.
The child has only its private pipes and a bounded set of numeric settings.
Closing a request, stopping a job or reaching a deadline blocks publication.
The supervisor targets its own child handle and requires observed exit and
pipe closure before confirming teardown. A failed launch has no child.
Success also requires checked output and the original workspace guard at
commit. The [blocking fixture](fixtures/native-wait.mjs) tests supervision
without opening a listener. The proof does not provide a sandbox for
arbitrary executables, support orphaned descendants or enable native
execution in the service.

The [native runner](native.mjs) uses an operator-pinned WATT
executable with a closed, memoryless module and a single `main` export.
Only verified result text leaves its private directory. The request cannot
choose executable paths, arguments or module bytes. The operator must keep
the installation immutable. This tests a direct child and a bounded result.
It does not establish process-tree supervision or OS-level isolation.
The Sites request path uses its existing D1 transaction handling.

### Check saved source from a local MCP client

Use a read-only token and call the `check` tool with a saved `.watt` or
`.wat` path relative to `/home`:

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"check","arguments":{"path":"main.watt"}}}
```

A successful call returns `passed: true` and an `OK` message with the
compiled module size. On failure, read the diagnostic from the tool result.
The check does not run the program, save an artifact or change the disk
revision. It uses the same compute budget as `build`, `run` and `test`.
This tool is available through the local server.

Provider requests remain available only under their existing explicit
user confirmation and saved-key policy. Normal workspace, sign-in and
execution do not contact an external service for authentication or hosting.

## Current tests and remaining acceptance

Run the small targeted local-host fixture without a compiler build or
staged UI:

```sh
node --test --test-concurrency=1 studio/local/test.mjs
node --test --test-concurrency=1 studio/local/supervisor.test.mjs
node --test --test-concurrency=1 studio/local/job-service.test.mjs
```

To include the real native fixtures, set `WATT_NATIVE_TEST_EXECUTABLE` to
the absolute path of a reviewed local WATT binary and set
`WATT_NATIVE_TEST_SHA256` to its independently verified digest. For the
listener checks, also export `WATT_NATIVE_TEST_STAGE` with the absolute
path of the sealed local stage and `WATT_NATIVE_TEST_STAGE_SHA256` with
the SHA-256 of its `local-stage.json`. Use a matching clean checkout
and keep these variables out of the server startup configuration.

```sh
node --test --test-concurrency=1 studio/local/native*.test.mjs studio/local/job-service.test.mjs
node --test --test-concurrency=1 studio/local/check-engine-fuel.mjs
```

The startup check boots the actual server on loopback with the interpreter,
then restarts it with the same disk and an explicit native configuration.
The other checks cover stale results, shared UI and MCP quotas, disconnects,
deadline expiry and confirmed shutdown during execution.

The test exercises the actual shared service for persistent authenticated
workspace reads/writes, stale revision denial, explicit MCP read scope and
revocation, D1 rollback and migration history, port-bound session security
and a real loopback HTTP listener with database close/reopen and logout.
The additional focused controls verify normal-host nobody-UID denial,
qualified namespace/private-anchor checks, unsafe ancestor/link/sidecar
denial, dirty or hidden input rejection, complete sealed frontend receipts and denied
changed, extra, missing or linked assets with tiny synthetic Wasm and
frontend files. They do not execute the real Wasm runtime or compile the
production UI. There is no mock Cloudflare service in these tests.

## Package verification

On 29 December 2026 independent QA exercised a clean, local-only installation
on Linux x86-64 with Node 24.24.0 and Chrome 159.0.8154.112. The guest ran in
the server's Wasmi 0.46.0 interpreter. No cloud login or cloud database was
used. The comparison used an offline Sites package and the shared Worker
tests. It makes no claim about a deployed revision.

| Input or output | Tested revision or SHA-256 |
| --- | --- |
| Local host | `453a535` |
| Offline Sites package and C0 staging CLI source | `7e1a87a` |
| Staging CLI | `9e62e0c5e3efef93003a19e3ad141d91f769ab5161aee5105f25d2d858c43a85` |
| Local UI lockfile | `7f847ed44dba3a1ddfb9d5477159f13d4a3a95a7c204029638af87f9137065cd` |
| Local input manifest | `929e25a85e87d27ecb9897e2fe3b583b84f2389a0c73a1b35eb4a01d2fe229d6` |
| Sealed UI manifest | `71defd8da86ac1fa09c7d522812c0890fa9521ac238160e1f1d0e2d4e0b65319` |
| Guest compiler | `58a12773d2a2cbf08a9ac2be29740e53edcc0226874f63a107f40ff56e831b86` |
| Runtime | `238e83cf4b4d7f76deee199b5e80f720992d7c98f0715705d63d569340930081` |
| Tool catalog | `943771b421c2bc03dcb51c1afb775881fa533c51322eaba100c02ff88130b85f` |

The compiler, runtime, UI sources and shared site inputs were unchanged
between the two test revisions. The local listener and database adapter
changed, so QA repeated the local staging and end-to-end checks at
`453a535`. All 54 shared files matched byte for byte, including nine Wasm
modules. The local package contained 63 inputs and the Sites package 62.
Each used the same five SQL migrations. The local seal covered all ten
built UI files. Regenerate both manifests after changing the checkout.

- **Offline Sites.** Nine checks exercised identity and origin requirements,
  shared revisions, traps, imports, token scope and revocation, per-owner
  and global quotas, directories and storage. Sites retains its own
  authentication, hosting metadata and D1 binding. Its MCP tool list
  remains unchanged. The additional saved-source MCP `check` is local.
- **Local installation.** Five focused checks covered migrations, rollback,
  sessions, source pins and the sealed UI. The loader verified all nine
  modules and ten UI files. The browser and MCP produced identical 86-byte
  builds, returned 169, passed both tests and reported the same sample
  coverage of one of two lines. A type mismatch near byte 306 preserved
  the saved revision. Restart preserved revision four. A second editor
  could not overwrite revision five with a stale save.
- **Local denials.** Separate installations rejected foreign cookies and
  bearer grants. A SQL failure after the head update left both the head
  and parts unchanged. Ten shell checks and ten MCP checks consumed the
  same owner's full minute allowance. The next MCP run returned `-32029`
  and the UI received HTTP 429. In a separate fresh installation, check
  and build accepted modules importing `wasi_snapshot_preview1.path_open`
  or `sock_accept`. Both execution routes rejected those imports at link
  time, kept the revisions intact and ran a subsequent program returning 42.

## Remaining checks

Exercise backup and restore, invalid or partial migrations, busy databases
and malformed requests when changing persistence. Keep the Worker and
Wasmi line and function coverage requirements, include the local adapter
and its fixtures in the coverage matrix, and preserve the original assertions.
The [accepted local adapter](../../CHANGELOG.md) handles memoryless runs only.
Sharing memory in Studio would require a separate acceptance decision.
