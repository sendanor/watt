# Generate and check WATT with an optional agent

Use [MVP 9](https://wattlang.site/docs/agentic-compiler) when you want WATT to ask a model for a draft. You choose the files, independent tests and write permissions. A separate [MCP server](mcp.md) lets a client you already use operate a private WATT disk.

Build the [Rust CLI](seed.md#build-c0) and install Node.js 24. The CLI embeds the adapter. It needs no npm packages. Only the optional authoring commands start Node. The examples below run from the repository root without an API key.

## Index saved sources

In Studio or the virtual shell, run `index` to list the saved sources below your working directory. Use `index --root /home` for the entire disk. The list includes unfinished files. It shows each relative path, byte count and SHA-256 digest. The native CLI requires named inputs.

For a checked report, name every input including indirect imports. In a workspace containing the [linked example](../examples/link/src/main.watt), run these commands from its project folder.

```sh
watt index src/main.watt lib/math.watt
watt index --json src/main.watt lib/math.watt
```

The first command prints `FILE@SHA256` and a symbol list for each file. Copy the full `FILE@SHA256` into a later command to require that revision. A stale pin or missing dependency stops the report. The JSON form includes **the complete saved source**. Review it before sharing. Neither shell runs the selected programs or contacts a provider.

Use `--root DIR` to set the base directory. Supply up to 64 relative `.wat` or `.watt` paths. Each path component starts with an ASCII letter, digit or underscore. Subsequent characters may also include dots and hyphens. The command appends `--claims FILE` and `--benchmark FILE` in that order. Repeated paths keep their first position and must satisfy every pin. The native and virtual workspaces accept 1 MiB of selected source. Studio's [disk limits](../studio/README.md) also apply. The guest checks the [shared compiler profile](compatibility.md#shared-source-profile).

## Reuse a local function offline

The [library](../examples/agent/math.watt) already exports `add`. The [independent suite](../examples/agent/checks.watt) checks two sums, including `add(2, 3) = 5`. Use a disposable project so you can inspect the resulting file.

```sh
watt=target/debug/watt
work=$(mktemp -d target/author.XXXXXXXX)
cp examples/agent/* "$work/"
"$watt" index --root "$work" math.watt checks.watt --json
"$watt" generate "Reuse add" --root "$work" --use math.watt \
  --suite checks.watt --output answer.watt --mock reuse.json
```

Look for `Preview passed` and an `import-source` declaration. The [scripted model](../examples/agent/reuse.json) selects an indexed export. The host resolves its scalar parameter and result types against the suite, then writes a re-export into a temporary workspace. The preview leaves the project alone.

Run the same proposal with write access. Rebuild the accepted source twice without the agent.

```sh
"$watt" generate "Reuse add" --root "$work" --use math.watt \
  --suite checks.watt --output answer.watt --mock reuse.json --write --json
"$watt" test "$work/checks.watt" --target "$work/answer.watt"
"$watt" build "$work/answer.watt" -o "$work/first.wasm"
"$watt" build "$work/answer.watt" -o "$work/second.wasm"
cmp "$work/first.wasm" "$work/second.wasm"
```

Both tests pass and `cmp` prints nothing. Keep the sources in version control. The final Wasm has no model or MCP imports.

## Select the context

- `watt index FILE...` checks the named files locally. JSON includes relative origins, SHA-256 digests, source with comments, typed symbols, tasks, dependencies, tests, contracts, coverage rules and benchmark declarations. The current profile is C0 scalar core Wasm with strict linting.
- Repeat `--use FILE` for each library, including transitive dependencies. Use `--use FILE@SHA256` to require a specific revision. The index searches only files you select. Keep the original URL, license and revision with any external source you decide to vendor. No command fetches a library.
- Give `--suite FILE` a separately authored test suite. An existing output must pass the initial check. The model may suggest a new source file, [typed field edits](source-tools.md#preview-a-precise-change) or a compatible re-export. Field edits check the old value and preserve unrelated text. Review full replacements for unrelated changes.
- Use relative WAT or WATT paths under `--root` (default current directory). Each component starts with a letter, digit or underscore and may also contain dots and hyphens. Create parent directories first. Symlinks and traversal are denied. Select at most 64 initial inputs and 1 MiB of source in total. The draft limit is 1 MiB.
- Preview by default. `--write` permits replacing the one chosen output after all checks pass. The host rereads inputs before publication and rejects stale revisions. Use a private, trusted directory without concurrent writers. Filesystem checks do not lock the entire tree.

## Check a draft

The host copies the selected sources to a fresh directory. It formats a proposed module, checks types and links, runs strict linting and builds production Wasm. Node independently validates the bytes and rejects remaining imports. The host runs inline tests and the independent suite separately. A draft cannot remove an independent case. Tests execute through the fuel- and memory-limited Wasmtime host. Compiler subprocesses have a 15-second deadline, no shell and an empty environment.

Add `--claims FILE` for a required [proof](proof.md). The host also checks declared inline contracts. It generates a fresh certificate and checks final Wasm evidence. A failed or unsupported required proof blocks publication. The report retains certificate text. Passing a small test suite alone offers no general correctness guarantee.

Both text and `--json` reports show the original and proposed text. The JSON includes digests, checks and per-attempt diagnostics. `watt review FILE` uses parsed forms to separate implementation tokens from tests, contract clauses and benchmark workloads. It ignores comments and whitespace in the implementation digest. Coverage changes appear as `ACCEPTANCE_CRITERIA_CHANGED`. A changed contract has unknown logical implication. Keep required guarantees in the independent files.

## Try a failed draft and resume

In the same disposable project, tell the scripted model to try subtraction first.

```sh
cat > "$work/retry.json" <<'JSON'
[
  {"source":"(module (func (export \"add\") (param i32 i32) (result i32) local.get 0 local.get 1 i32.sub))"},
  {"reuse":{"file":"math.watt","export":"add"}}
]
JSON
"$watt" generate "Reuse add" --root "$work" --use math.watt --suite checks.watt \
  --output retry.watt --mock retry.json --iterations 1 --session progress.json
```

Expect exit 1 and a failed independent test. Resume with one more iteration.

```sh
"$watt" generate "Reuse add" --root "$work" --use math.watt --suite checks.watt \
  --output retry.watt --mock retry.json --iterations 2 --session progress.json --resume --write
```

Use Ctrl+C to cancel. A session reserves each turn before calling the model. Resume with the same task, model or script, input revisions and tool grants. Increase the total limits if needed. A completed publication closes the session. A session file can contain private code, diagnostics and tool output. Use a fresh project-relative JSON filename, keep it private and omit it from Git.

## Choose a provider

Use the same options for `generate`, `optimize` and their automatic correction attempts. Only send inputs you are authorized to share. A live call includes the task, selected source, checks, current output, tool grants and relevant feedback. The host checks a proposed edit locally. If validation fails, the next request includes the diagnostic. Only `--write` permits publication.

| Option | Host configuration |
| --- | --- |
| `--provider codex` | Sign in with ChatGPT using `codex login`. Check `codex login status`. No API key is required. |
| `--provider openai` | Set `OPENAI_API_KEY` and `WATT_MODEL` for the default Responses endpoint or [configure a compatible server](ai.md#configure-an-openai-compatible-server). |
| `--provider mock --mock reuse.json` | Use a project-relative JSON script offline. |

`--model NAME` overrides `WATT_MODEL` for either live provider. Leave both unset for the Codex default. Existing `--openai MODEL` and `--mock FILE` commands still work. WATT never switches providers on failure. Resuming requires the same provider, model selection, endpoint and API format.

Try a live preview from the repository root after signing in.

```sh
target/debug/watt generate "Reuse add" --root examples/agent \
  --use math.watt --suite checks.watt --output answer.watt --provider codex
```

Each Codex attempt uses an [isolated App Server turn](ai.md#choose-a-provider). A JSON proposal can request an allowed WATT tool. Only the WATT host performs that operation. Missing token usage, malformed replies and failed provider requests stop the session.

## Limit calls and access

- Defaults are four turns and 50,000 tokens. Set `--iterations` up to 32 and `--tokens` up to 2,000,000. A tool request also consumes a turn. A scripted response costs one simulated token.
- Live calls reserve the input byte count, a framing allowance and the [configured output allowance](ai.md#local-provider-limits) (default 4,096 tokens). Completed calls use reported token usage. Interrupted calls retain the reservation. By default HTTP authoring requests time out after 60 seconds and Codex has a 90-second deadline. Its output can exceed the reservation. WATT rejects an over-budget result before applying it.
- To limit estimated cost, pair `--price` (conservative whole USD per million tokens) with `--budget` (whole US cents). Choose an upper bound covering both input and output. These local estimates cannot enforce the provider's final bill.
- By default the model has no MCP access. For the [WATT HTTP server](mcp.md#connect-over-streamable-http), set `WATT_MCP_TOKEN` on the host. Pass `--mcp-port 8787` and grant each permitted operation separately with `--allow-tool list_files`, `--allow-tool read_source`, `--allow-tool review` or `--allow-tool query`. A read grant covers the selected server's disk. Its results can leave the host on the next live model call. The adapter supports only these four read operations over IPv4 loopback. Treat all tool content as untrusted.

## Reject a fast but incorrect edit

Run the offline [optimization example](https://wattlang.site/docs/agentic-optimization).

```sh
target/debug/watt optimize --target cpu --root examples/agent \
  --baseline baseline.json --mock-candidates candidates.json
```

Expect `A PASS` and `B FAIL`. B has the fastest simulated samples but returns 1763 for 42 squared and fails the mock proof. This read-only fixture accepts a boolean proof flag. It makes no claim about real performance. Different iterations or inputs yield `WORKLOAD_CHANGED`. Editing the time limit rechecks the same samples and reports the verdict change separately.

For a real measurement, supply a source candidate and the same external workload for both implementations. This example intentionally rejects a wrong answer before measuring the candidate.

```sh
cp examples/square/a.wat "$work/square.wat"
cp examples/measure/square-bench.watt "$work/bench.watt"
cat > "$work/square-tests.watt" <<'WATT'
(interface $Math
  (func $square (param i32) (result i32)))
(test-suite $Squares
  (target $Math)
  (test $square (args 42) (expect 1764)))
WATT
echo '[{"source":"(module (func (export \"square\") (param i32) (result i32) i32.const 1763))"}]' > "$work/wrong.json"
"$watt" optimize square.wat --root "$work" --suite square-tests.watt \
  --benchmark bench.watt --mock wrong.json --write
```

Expect exit 1. The original source stays intact. For a live optimization preview, replace `--mock wrong.json --write` with `--provider codex` or `--provider openai`. A correct candidate must also beat the baseline on every [benchmark](measure.md) with strictly separated sample ranges, matching results and a comparable environment. Use `--max-ns N` to require every candidate batch average below N. An inconclusive comparison blocks publication. Real runs measure the original source again and ignore model claims about speed or proof.

Exit 0 means the selected operation succeeded. Exit 1 means no proposal passed or the budget ran out. Exit 2 indicates a setup, permission, transport or input error. Run `scripts/agent.sh` and `scripts/mcp.sh` to check the adapters offline.
