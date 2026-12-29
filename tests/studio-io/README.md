# Offline Studio transfer checks

Run this [WATT-070 audit](../../docs/studio-capacity-audit.md#transfers-and-host-work)
from the repository root with Node.js 24 and a trusted, already staged site
from the same revision. The optional directory argument defaults to the path
shown. Use an independent timeout even though the guest loops are bounded.

```sh
timeout -k 2s 30s node tests/studio-io/check.mjs target/sites/watt-studio
```

Only the staged `worker/compiler.wasm` and `worker/runtime.wasm` run directly
in Node. The [Worker adapter](../../studio/site/worker/wasm.mjs) compiles
the fixtures in memory and passes them to the interpreter under the
[default grants](../../studio/site/worker/policy.mjs). Two synthetic files
and 30 directory names form the entire mount. No network, database or live
workspace is involved.

The script prints the Node version, both staged SHA-256 digests and one
line per check. Each line requires success one unit below and at the limit,
the exact error one unit above, then a fresh success at the limit. It checks
returned values, streams, status and proposed writes as applicable, and
compares the original mounted bytes after every attempt.

| Quantity | Last accepted | First check to reject |
| --- | ---: | --- |
| Program bytes including the UTF-8 call `π` | 1,048,576 | Worker invocation |
| Private tool bytes | 131,072 | Interpreter code limit |
| Snapshot bytes including four bytes per field | 1,048,576 | Worker snapshot |
| Tool log bytes plus two length fields | 1,048,576 | Tool result packing |
| Isolated stdout bytes plus nine framing bytes | 1,048,576 | WASI stream packing |
| Mounted file bytes plus 19 bytes for streams, status and the `λ` path/data pair | 1,048,576 | WASI change packing |
| Empty writes or stdin reads at EOF, tested separately | 8,190 each | I/O budget |
| Opens returning NOENT | 4,095 | I/O budget |
| Empty mounted reads after opening the file once | 4,094 | I/O budget |

The [guest](transfer.wat.txt) reads a 1,024-byte control record once.
The [interpreter](../../studio/runtime/src/candidate.rs) charges 1,024 units
for access plus the bytes read, leaving 8,386,560 units. Empty writes and
ordinary EOF reads cost 1,024 each. A mounted read at EOF also pays for
1,024 requested bytes. Each open pays for 32 entries at 32 units each on
top of access, even if the file is absent.

Existing checks cover [persistent mount rollback](../../studio/test.mjs#L1317),
[oversized snapshots](../../studio/test.mjs#L3670) and [EOF exhaustion
during catalog export](../../studio/runtime/src/tests.rs#L582). This probe
stops at the adapter. Publication, owner isolation, CPU cost and allocation
measurements remain separate [audit work](../../docs/resource-boundaries.md).

## Operator program memory grant

Use the exact new staged compiler and runtime after a reviewed build:

```sh
timeout -k 2s 30s node tests/studio-io/program-memory.mjs target/sites/watt-studio
```

This separate fixture checks the default and explicit host-owned grant at
one-byte boundaries, actual initial and growing memories, submitted suites,
evaluation, profile and benchmark stores, and the unchanged private tool
limit. It includes a forged guest capability, invalid settings and a
fresh invocation after denial. It logs the two staged artifact hashes.
The runtime source unit test separately checks aggregate budget semantics.
No server configuration, live environment, or deployment is changed.
