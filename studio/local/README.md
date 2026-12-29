# Host WATT Studio locally

**Implementation groundwork, 29 December 2026.** This is a separate local
hosting path for the existing Studio, not a remote execution service. The
local service and persistent storage/authentication fixtures pass; building
the actual local UI and verifying the staged runtime are still acceptance
work. Do not describe this as an accepted production deployment.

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
UI have their own [pinned lockfile](ui/package-lock.json). The local route
does not include a native Wasmtime runner: WATT-064's fixed shared-memory,
bounded and cancellable child execution, and any remote runner, require
their separate accepted implementation and tests. The default here is
the existing internal Wasmi interpreter.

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

When the local listener detects a disconnect, it discards a pending disk
write before SQLite starts its transaction. An active transaction completes
atomically. Reload the workspace revision before retrying an interrupted write.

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
```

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

Before marking local self-hosting complete:

- Build the local pinned UI and exact matching runtime/toolset in a clean
  candidate, then independently verify a real local browser against the
  same Studio component: login, editor, Build, Test, Run, Settings,
  library, artifact downloads, sign-out, restart and preserved sources.
  Compare authenticated MCP and UI command results, coverage, artifacts
  and previous revision on failure using the same inputs and pins.
- Verify old saved layouts and sequential migrations, D1-interface and
  SQLite transaction/rollback parity with the existing Worker fixtures;
  exercise backup/restore, invalid or partial migrations, busy database,
  session expiry/logout/revocation, host/origin/CSRF, private file access,
  process restart and malformed request denial.
- Keep the existing Worker and Wasmi full line/function coverage
  requirements, add this local adapter and its security fixtures to the
  required coverage matrix, preserve all original assertions and use
  targeted checks during iteration. At the next necessary gate measure
  affected combined coverage and independently compare Sites and local
  results. No repeated broad test solely for documentation or staging.
- Record exact source, frontend lock/build, compiler/runtime/catalog
  digests and current operator policy; independent QA verifies rollback
  and actual end-to-end behavior. Keep the existing public protections
  and separate WATT-064/remote-service approvals. No exposure or deployment
  is part of this groundwork.
