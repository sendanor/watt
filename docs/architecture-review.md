# Proposed multi-file review

These commands are planned. Existing `watt review FILE` inspects local test
contracts. Ordinary lint, builds and tests never contact a model.

## Find repeated code offline

```sh
watt lint --duplicates ui.watt command.watt --json
```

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

```sh
watt review --architecture ui.watt command.watt contracts.watt --json
watt review --architecture ui.watt command.watt contracts.watt --json --approve "$revision"
```

Both forms use relative virtual disk paths and the loopback connection
settings of `explain`, including optional `--mcp-port PORT`. The first
form reads only selected files and makes no provider request. Show
`revision`, `files` (path and hex SHA-256 per file), `omitted` (known missing
dependencies and scope limitations), and `destination` (provider, public
endpoint and model). Never follow imports to expand consent. Show which
contracts, tests and local analysis results are included. Treat source text
as untrusted data and exclude credentials, environment and unrelated history.

Require server flags `--allow-ai openai --allow-architecture` for OpenAI and explicit approval. The provider returns only an object containing `findings`. Bind the revision
to the owner, disk, ordered paths, exact bytes, analysis, prompt version
and destination using unambiguous length framing. Recompute from a fresh
snapshot and reject stale approvals before transport. Send only the checked
snapshot. Disable tools, writes and redirects. A disk grant alone cannot
authorize model use.

Check dependencies, records, memory ownership, cycles and state transitions.
For example, compare permission checks in UI, command execution, automation
and restore paths. Ask whether tests use an independent oracle or repeat
the same decision. Allow separate implementations with different obligations.

Return the preview metadata plus `findings`. Require nonempty text for
`scenario`, `impact`, `uncertainty`, `change` (smallest justified change) and
`falsificationTest` (an experiment that could disprove the claim).
Require `evidence` entries with path, startLine and endLine from at least
two selected modules. Validate exact fields and line ranges against the
snapshot. Reject malformed replies. An empty findings array is valid.
Test the full protocol with synthetic files and a recording mock provider,
including zero sends on preview, denial, edits and destination changes.
