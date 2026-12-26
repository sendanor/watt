# Connect an MCP client to WATTLE

The [MVP 6.1 server](https://wattlang.site/docs/mvp#mvp-61--sandbox-mcp-server) lets an external coding agent edit, build and test a project in [WATTLE](mvp2.md), the WATT Light Environment, using a private virtual disk. The owner chooses the disk and permissions when starting the server. The default tools need no model API key. The server uses Node.js built-ins and the local Rust CLI. The server pins the host executable. An agent with execution permission can [try a guest compiler](../docs/develop-toolchain.md) from the selected disk.

## Try a local project

Use Node.js 24 and a [local build](seed.md). Run these commands from the repository root with a new disk path.

```sh
cargo build --locked
scripts/workspace.sh --dir my-disk
node scripts/mcp/server.cjs --disk my-disk --write --execute
```

The last command waits for newline-delimited JSON-RPC on standard input. Normally the MCP client starts it. In a client that accepts a JSON server configuration, substitute your own absolute paths.

```json
{
  "mcpServers": {
    "watt": {
      "command": "node",
      "args": [
        "/path/to/watt/scripts/mcp/server.cjs",
        "--disk", "/path/to/my-disk",
        "--write", "--execute"
      ],
      "env": { "WATT": "/path/to/watt/target/debug/watt" }
    }
  }
}
```

For read-only access omit both flags. You can grant either flag independently. Choose a dedicated project disk with no secrets. A client with read access can send source to its own model provider. A client with write access can change tests and compiler source stored on the disk. Review changes before using modified programs elsewhere.

## Use an API-key client

An external agent such as Dot can call OpenAI with its own API project key and use WATT MCP for workspace tools. This works without a ChatGPT login or subscription. Set `OPENAI_API_KEY` and the model in the agent's configuration. Give the MCP server only the disk and the permissions the agent needs. The server-side `--allow-ai` flag is for tools that make their own model requests, such as `explain`.

- For a local agent that supports stdio, use the configuration above.
- For an agent that supports Streamable HTTP, start the server with `--disk my-disk --write --execute --http 8787`. Configure `WATT_MCP_TOKEN` on the server and give the client `http://127.0.0.1:8787/mcp` and that separate bearer token. See [the HTTP transport setup](#connect-over-streamable-http) for a client running on another host.

The agent reads a file and its revision with `read_source`, runs `test`, and asks its model for an edit. It sends the proposed text and revision to `preview_edit`, checks the diff, and calls `apply_edit` with that preview ID when authorized. A second test verifies the change. The server executes the tools on its assigned disk. The agent's OpenAI key is only used on the client side and its MCP token is only used for the MCP connection.

## Reproduce a failure

Try this on a disposable disk. The [scripted client](../tests/mcp.cjs) performs the same round trip with no model or terminal tool.

1. Call `list_files` and `read_source` for `src/main.watt` and `lib/math.watt`. Run `test` on the entry. Save `suite_sha256`.
2. Call `preview_edit` with the library path, the disk revision and the full library text with `i32.add` changed to `i32.sub`. Read the diff and the separate changes to tests, contracts, coverage limits and benchmark workloads. A change to a benchmark input appears in `changes.workloads` with both versions.
3. Call `apply_edit` with the returned preview ID. Build and test the entry. The suite digest stays the same. Exit status 1 and `run.failures[0]` show that the test on line 5 expected 8 and got 2.
4. Read the new revision. Preview and apply the original library text. Test again. Use `build` and pass its artifact ID to `get_artifact`. Decode the `wasm` field from base64. Its SHA-256 digest is the artifact ID.
5. Restart with the same disk. Call `run` on `src/main.watt`. It prints 8.

## Tool reference

Every path is relative to the virtual home directory. Only UTF-8 `.wat` and `.watt` sources are available. Tools return structured results and an equivalent JSON text block.

`preview_edit` reports the first changed physical line as `diff.line`, starting at 1. If either version has a standalone CR line ending, the diff entries include their original line endings so a change between newline styles is visible.

| Permission | Tool | Arguments | Result |
| --- | --- | --- | --- |
| Read | `list_files` | None | Paths and current disk revision |
| Read | `read_source` | `path` | Source text and revision |
| Read | `review` | `path` | [Implementation digest and acceptance rules](source-tools.md#review-test-changes) |
| Read | `query` | `path`, optional `symbol` and `select` | [Syntax snapshot or selected field](source-tools.md#preview-a-precise-change) |
| Explain | `explain` | `path`, optional `lines`, `question` and `revision` | Model explanation of raw text at the selected revision |
| Architecture | `architecture` | ordered `paths`, optional `approve` revision | [Preview or request a cross-module review](../docs/architecture-review.md) |
| Write | `preview_edit` | `path`, `revision`, `text` | Checked replacement or new file, diff and single-use preview ID |
| Write | `apply_edit` | `preview` | Save the latest preview for this session |
| Execute | `build` | `path` | Build status, size and artifact ID |
| Execute | `test` | `path`, optional `suite` and boolean `coverage` | [Test results](contracts.md), failures and any required coverage |
| Execute | `run` | `path` | Pure zero-argument i32 `main` result on stdout |
| Execute | `get_artifact` | `artifact` | Most recent successful build in this session, up to 4 MiB |

Both `review` and `query` return `revision`, `path` and `report`. The outer revision identifies the disk. In a query, `report.revision` identifies the bytes in the selected file. These calls use the server checkout’s WATT source tool with a temporary copy of just that file. They inspect syntax even with unresolved imports and never execute a client module.

A preview uses the same WATT reviewer before and after the edit and checks the edited file with `watt check`. Test the entry again after changing a dependency. The host compares the revision of the entire disk before saving and at publication. A stale preview fails. Read again and review a new diff. A preview is an opportunity for review. The client can apply it without a separate human confirmation.

For `build`, `run` or `test`, set the optional `compiler` argument to a relative WATT source path. The server builds a disposable disk with its own trusted shell and compiler, compiles the candidate and runs it through `--compiler`. For `test`, include `suite` to combine inline tests and a [standalone numeric suite](compatibility.md#combined-tests) on the same disk. Read `exitStatus`, `stdout` and `stderr` for their results. Set `coverage` to `true` for a line summary. A candidate must implement the [cover command](compatibility.md#line-coverage). Both runners measure automatically when the source or suite declares a coverage minimum. Omit `compiler` for native reports and contracts. A compiler can change test results, so retain independent checks.

Use a [directory or indexed disk](mvp2.md#indexed-images) for on-demand reads. The portable version 1 image verifies its whole-file checksum on every open. `list_files` selects names only. `read_source`, `query`, `review` and `explain` select one source. A preview follows imports from the proposed text. Architecture review reads only the explicitly selected modules.

Builds and tests use a private temporary copy of the entries, selected suite, optional compiler and reachable source imports. They never publish changes. The host invokes fixed CLI operations without a shell or inherited credentials. Clients cannot request arbitrary WASI commands, host paths or command-line options. The server accepts one active tool per session. By default messages can contain up to 5 MiB and each tool has 10 seconds. Set `--timeout` in milliseconds within the host ceiling. The client can send `notifications/cancelled` with the request ID. Cancellation stops pending work. A disk publication that has already started finishes under the [disk transaction rules](mvp2.md). Read the revision after a lost response. As with the CLI, run the service on a trusted host and use operating system limits for compiler CPU and memory. Wasm fuel limits apply to guest execution.

To measure a cold nine-byte read on Linux, run `python3 scripts/disk-io.py target/debug/watt scripts/mcp/server.cjs` with Node.js 24 and `strace`. Each sample starts a fresh server. Directory counts cover files under `files/`. Image counts include headers and manifests. The peak is the maximum resident size reported by `wait4` in KiB, not the sum of concurrent processes.

## Configure the local MCP host

Set positive decimal integers in the server environment before startup.
For example, to allow a 90-second tool call on a slower machine, run

```sh
WATT_MCP_MAX_TIMEOUT_MS=90000 node scripts/mcp/server.cjs --disk my-disk --timeout 90000
```

| Variable | Default | Scope |
| --- | ---: | --- |
| `WATT_MCP_MAX_TIMEOUT_MS` | 60000 | Maximum tool deadline. Lower values also cap the default deadline. |
| `WATT_MCP_MESSAGE_BYTES` | 5242880 | One incoming UTF-8 JSON message on either transport, excluding the stdio newline |
| `WATT_MCP_REQUEST_TIMEOUT_MS` | 15000 | HTTP request receipt |
| `WATT_MCP_HEADERS_TIMEOUT_MS` | 10000 | HTTP header receipt. The default shrinks to fit the request deadline. |
| `WATT_MCP_CONNECTIONS` | 32 | Concurrent HTTP connections |
| `WATT_MCP_SESSIONS` | 8 | Active HTTP sessions per process |
| `WATT_MCP_SESSION_IDLE_MS` | 900000 | Idle time before a subsequent authenticated request can expire a session |

Explicit header deadlines cannot exceed the request deadline. Timer values
must fit Node's 2147483647 ms timer range. Idle expiry uses elapsed time
instead of a scheduled timer. The message ceiling cannot exceed the Node
string length limit. A rejected HTTP body reports the bytes observed so far.
Changing a transport limit grants no extra disk permissions or AI calls.

## Connect over Streamable HTTP

Start one process per owner and disk. Set `WATT_MCP_TOKEN` through the host's secret manager to a unique random token, for example 32 random bytes encoded as hex. Pass it to authorized clients through their secret settings. Keep it out of source, URLs and logs.

```sh
node scripts/mcp/server.cjs --disk my-disk --execute --http 8787
```

Use `http://127.0.0.1:8787/mcp` locally. For remote use, provide an authenticated encrypted tunnel or a trusted HTTPS gateway with the upstream Host set to `127.0.0.1:8787`. The server binds to IPv4 loopback, rejects browser Origin headers and checks the bearer token on every request. It provides no TLS termination or OAuth discovery. Each token grants the configured disk permissions to its holder. Use separate processes, disks and secrets for different users.

The server supports the JSON response option of [MCP Streamable HTTP](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports). Send a POST with `Authorization: Bearer …`, `Content-Type: application/json` and `Accept: application/json, text/event-stream`. Initialize first. Include the returned `Mcp-Session-Id` and negotiated `MCP-Protocol-Version` in subsequent POST requests, starting with `notifications/initialized`. Notifications receive 202. GET receives 405. DELETE ends a session. By default up to eight sessions can be active and sessions expire after 15 idle minutes. Previews and downloads are private to each session.

The [optional WATT authoring agent](agent.md#choose-a-provider) can connect to this server as a client. Its grants are limited to `list_files`, `read_source`, `review` and `query`, even if the server advertises other tools.

## Review decisions across modules

Grant `--allow-ai openai --allow-architecture` only to a trusted client.
Configure the endpoint, model and credentials on the server and use a
separate process for each client. The grant lets the client approve its
own preview. Require the operator to check the destination and file list
before submitting the revision. The server verifies the snapshot and
destination again. It cannot verify that a person read the preview.

The [native CLI workflow](../docs/architecture-review.md#review-a-selected-architecture)
uses the same loopback token and port as explanations. Preview is local.
Both tools spend the same process-wide `--ai-calls` allowance on submission.
Each selected source goes to the bundled WATT tool in isolation. Its
`architecture-entry` operation emits a trusted policy line followed by
the local JSON review. No disk program is executed. Review requires no
write grant and returns findings without applying them.

## Explain code without compiling it

The server owner grants explanations separately from read, write and execution. This lets a client send selected text to the owner's provider and consume the owner's quota. Use a dedicated process for each trusted client. Model-generated actions cannot request explanations.

For an offline check, start with the example disk above and configure the same private `WATT_MCP_TOKEN` in two terminals. Use the [HTTP setup](#connect-over-streamable-http) for token requirements. In the first terminal, run the server with a small process-wide budget.

```sh
node scripts/mcp/server.cjs --disk my-disk --http 8787 \
  --allow-ai echo --ai-calls 3 --timeout 55000
```

In the second terminal, ask about a relative path on that disk.

```sh
export WATT_MCP_PORT=8787
target/debug/watt explain src/main.watt --lines 2-5 --question "Where does add come from?"
target/debug/watt explain src/main.watt --lines 5 --json
```

`echo` shows the exact prompt offline. Restart the server with `--allow-ai codex` or `--allow-ai openai` for an answer. Configure [provider credentials](ai.md#choose-a-provider) only on the server. An MCP client can also call `explain` over stdio with the same grant and no HTTP setup.

To reach the same server from a [WATT shell](ai.md#explain-selected-lines), use the same disk and grant just the explanation command. The disk must contain `watt.wasm`. Set `WATT_MCP_PORT` and `WATT_MCP_TOKEN` on the host.

```sh
target/debug/watt run --shell --disk my-disk --allow-ai mcp --ai-command explain \
  watt.wasm -- explain src/main.watt --lines 2-5 --mcp-port 8787 --json
```

The guest can omit `--mcp-port` or confirm the host port. Only the host chooses the loopback destination and attaches the token. The shell sends a path, range, question and disk revision to the server. An MCP client may also supply `revision` from `list_files`. A stale revision fails before a provider call. Publish any pending disk edits before requesting a server explanation.

The tool reads raw UTF-8 from the disk snapshot. It skips source validation, linking, execution and edits. The provider receives only a fixed instruction, the optional question, first line number and selected text. Treat comments as potentially hostile and model output as untrusted. Lines start at 1. Supply a single number or an inclusive range as a string. Omitting `--lines` selects the whole file. The server setting `WATT_EXPLAIN_BYTES` defaults to 8,192 bytes. It counts UTF-8 bytes after JSON escaping, including the fixed instructions. An oversized selection fails before spending a call. When connecting from WATTLE, both hosts enforce their own settings.

The native CLI prints the explanation or, with `--json`, an object with four string fields. `path` is relative, `revision` identifies the snapshot, `lines` is the normalized range and `explanation` is the answer. On the native CLI, `--mcp-port` overrides `WATT_MCP_PORT`. The CLI only connects to IPv4 loopback. Missing permission, an invalid range, timeout or provider failure returns exit 2. Run `watt explain --help` for usage.

The default limit is ten valid requests across all sessions per server process. Failed or cancelled provider calls count. Reconnecting does not reset the limit. No quota check can reverse charges for a request already sent.

## Verify the server

After building the CLI, run `scripts/mcp.sh`. The tests use temporary images and directory disks, start a loopback listener, check permissions, stale edits, interruption and recovery, and require 100% line and function coverage in the server. Set `WATT` to select a trusted host binary.

For [architecture review in WATTLE](../docs/architecture-review.md#review-from-wattle-or-studio),
the shell host sends the mounted disk's `diskRevision`. The server compares
it with the snapshot before preview or approval and echoes it on success.
A WATTLE approval also binds that disk revision. After any disk change,
preview again even if the selected files have the same hashes.
The separate `revision` identifies the proposed model request.
