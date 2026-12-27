# Multi-file review

The native CLI, WATTLE and Studio support offline duplicate detection. Existing `watt review FILE` inspects local test
contracts. Ordinary lint, builds and tests never contact a model.

## Find repeated code offline

```sh
watt lint --duplicates ui.watt command.watt --json
```

Compare scalar functions and outer folded blocks, loops and conditionals.
The checker resolves aliases in declaration order. Each `distinct` type
retains its defining file and declaration, including through `wrap` and
`unwrap`. Check the units and intent before sharing an implementation.

Within one file, named and numeric references to the same global, memory
or direct call target can match. The comparison preserves load and store
width, offset, explicit alignment and instruction order. Ordinary host
imports and memory remain specific to each module.

In WATTLE and Studio, select at least two saved files by relative path without revision pins. The guest skips functions with unsupported instructions or unresolved calls. An empty list means no matches among the code compared. It does not guarantee every function was checked.

To compare calls through `import-source`, select the shared library and
its transitive dependencies alongside the callers.

```sh
watt lint --duplicates ui.watt command.watt prices.watt rates.watt --json
```

WATTLE and Studio use the guest compiler to link each caller against
the selected files. If a caller fails to compile, the report omits its
functions that depend on source imports. Local functions can still match.
Re-exports of imported functions are unresolved in this mode. The native
CLI links pure C0 libraries independently using the selected files only. A local name, numeric index or alternate export can identify the
same function. The caller must declare a matching inline signature.
The checker skips calls through missing, cyclic or stateful dependencies
and cannot equate re-exports through different library entry points.

Functions with unsupported instructions, unresolved references or inherited
signatures are skipped. Equivalent code in different syntactic forms can
also go undetected. The comparison does not validate the source. Run
`watt check FILE` separately.

Select at least two different files. The revision covers each path and
its exact source bytes in path order. Alternate spellings of the same
file are rejected. On Unix this includes hard links.

The report lists groups in source order. Each group has a `kind` of
`exact` or `parameterizable`, a `unit` of `function` or `block`, and at
least two occurrences. An empty `groups` array means no matches were found.

```json
{"path":"ui.watt","symbol":"$allowed","start":143,"end":427,"startLine":8,"endLine":19}
```

Line numbers start at one and include both endpoints. Byte offsets start
at zero and exclude the end byte. Use the offsets to distinguish blocks
on the same line.

The comparison ignores comments, exports, inline tests and benchmarks.
It resolves local names to indices and folded branch labels to relative depths.
Instruction order and operand reuse matter. A parameterizable group
has the same structure with different scalar literals. A square and a
sum of two squares differ structurally. No files are rewritten.

## Review a selected architecture

Use the native CLI with a trusted local MCP server. Start it with
`--allow-ai openai --allow-architecture` and configure the model and key
on the server. Use the [loopback connection](../bootstrap/mcp.md) for the client.
Only grant this capability to clients trusted to authorize model calls.
Inspect the destination, ordered selection, local evidence and omissions,
then copy the preview revision into the second command if you agree.
Restarting the server invalidates previous approvals.

```sh
watt review --architecture ui.watt command.watt contracts.watt --json
watt review --architecture ui.watt command.watt contracts.watt --json --approve "$revision"
```

Both commands use relative virtual disk paths. Supply `--mcp-port PORT` or
set `WATT_MCP_PORT` and set `WATT_MCP_TOKEN` in the client environment.
For example, start the server with the model and credentials configured
in its environment.

```sh
node scripts/mcp/server.cjs --disk my-disk --http 8787 --timeout 55000 \
  --allow-ai openai --allow-architecture --ai-calls 3
```

The first command makes no provider request. Its JSON shows the ordered
`files` and their SHA-256 hashes, local `analysis` including tests and
contracts, `omitted` dependencies and scope limitations, the `destination`
(provider, endpoint and model), and a `revision`. Imports never expand the
selection. Check for sensitive content yourself. The service rejects known
provider credentials and the MCP token, but cannot recognize every secret
you might have embedded in a source file.

On approval, the server checks a fresh snapshot against the revision,
including file order, source bytes, analysis, policy and destination.
A changed selection requires a new preview. The model receives the selected
sources and local reports as untrusted input. It has no tools or write access.
The review asks about dependency cycles, memory ownership, competing
responsibilities and inconsistent state transitions. For example, compare
expiry checks in UI, command execution, automation and restore paths.
Check whether tests use an independent oracle or repeat the same decision.

The result includes the preview metadata and `findings`. Each finding has
a concrete `scenario`, `impact`, `uncertainty`, a minimal proposed `change`
and a `falsificationTest`. Its `evidence` must reference at least two selected
files by path and inclusive one-based line range. Invalid replies fail the
request. The server checks the references. Evaluate the reasoning independently.
An empty list is valid. Run `node tests/architecture-qa.cjs` to exercise the
protocol with synthetic sources and a local recording provider. If the test host is
slow, set `WATT_QA_ARCHITECTURE_TIMEOUT_MS=55000` to extend its per-tool
deadline. The live server keeps its own timeout settings.

## Review from WATTLE or Studio

For WATTLE, mount the same disk as the local MCP server. Set
`WATT_MCP_PORT` and `WATT_MCP_TOKEN` on the host. Start a trusted shell
with a dedicated grant.

```sh
watt run --shell --disk my-disk --allow-ai mcp --ai-command architecture shell.wasm
```

In Studio, configure your own OpenAI key and model in Settings and save
your edits. Run this command in either terminal.

```sh
review --architecture ui.watt command.watt --json
```

Check the ordered files, omissions and destination. To send that selection,
repeat the command with `--approve` followed by the preview's `revision`.
Studio also asks for confirmation before spending your API quota. Studio
uses the bundled analysis tool even with a private toolset. A change to
your profile credentials, model or disk invalidates the Studio preview.
The result is read-only. Studio MCP clients cannot invoke this billed action.
