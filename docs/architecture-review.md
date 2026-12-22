# Multi-file review

The native CLI supports both commands. Existing `watt review FILE` inspects local test
contracts. Ordinary lint, builds and tests never contact a model.

## Find repeated code offline

```sh
watt lint --duplicates ui.watt command.watt --json
```

The current comparison handles scalar functions and outer folded blocks, loops and conditionals. It skips functions with unsupported instructions, calls, module state, inherited signatures or nominal types. It can miss equivalent code written in different syntactic forms. A match is a review candidate. Check the units and intent before sharing an implementation.

Return a deterministic revision and a list of groups. Each group has a
`kind` of `exact` or `parameterizable`, a `unit` of `function` or `block`,
and at least two occurrences. An occurrence identifies the enclosing
function and inclusive one-based lines, for example
`{"path":"ui.watt","symbol":"$allowed","startLine":8,"endLine":19}`.
Use an empty groups array for no matches. Sort by path and source position.

Compare parsed functions and substantial contiguous instruction sequences.
Ignore comments and normalize local names by binding, preserving shadowing
and repeated references. Resolve imports, nominal type origins, units,
global identities and branch targets before declaring an exact match.
Preserve instruction order, effects, memory identity, offsets and alignment.
A candidate with differing scalar literals needs evidence that substituting
those literals suffices. A square and a sum of two squares differ structurally.
Keep unresolved bindings out of exact matches. Never rewrite a match.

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
protocol with synthetic sources and a local recording provider.
