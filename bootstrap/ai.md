# Ask a model from a Wasm command

Use the [example command](../examples/ask.watt) to send one line of UTF-8 text and print the reply. The host chooses the service and handles authentication. The guest gets a single function. There is no HTTP listener for guest calls.

## Try it offline

Build the [CLI](seed.md#build-c0). The offline echo provider runs in the local host. Install Node.js 24 on the host's trusted PATH for OpenAI, Codex or MCP.

```sh
watt=target/debug/watt
"$watt" build examples/ask.watt -o target/ask.wasm
printf 'What is 6 times 7?\n' | "$watt" run --wasi --allow-ai echo target/ask.wasm
```

Expect the original question. `echo` checks the entire buffer exchange without contacting a model. Omit `--allow-ai echo` to see the host reject the import.

## Choose a provider

| Host grant | Setup | What receives the prompt |
| --- | --- | --- |
| `--allow-ai echo` | No credentials | Local echo adapter |
| `--allow-ai codex` | Install the Codex CLI. Run `codex login` with ChatGPT on the host. Check `codex login status`. | A fresh Codex App Server turn using the signed-in account |
| `--allow-ai openai` | Supply `OPENAI_API_KEY` from the host secret manager and set `WATT_MODEL` to a Responses model ID. | OpenAI Responses API |

Only use a live provider with inputs you may send. A model call can consume account quota or incur charges. The call limit counts attempts, not tokens or money. The host never retries or switches providers. Set provider-side limits appropriate to the account.

For example, after signing in to Codex, run this from the repository root.

```sh
printf 'What is 6 times 7?\n' | target/debug/watt run --wasi --allow-ai codex target/ask.wasm
```

[Codex App Server](https://developers.openai.com/codex/app-server) uses private stdio pipes and a temporary working directory. Codex manages its [own login](https://developers.openai.com/codex/auth). WATT checks the account type and requests an ephemeral thread with `isolatedDynamicTools`, no tools, no environments, no approvals and a read-only sandbox without network access for tools. Before sending the prompt it checks the server's isolation acknowledgement, sandbox policy and absence of inherited instruction sources. The host rejects server requests and only returns the completed answer for the matching thread and turn. Leave `WATT_MODEL` unset for the Codex default. An API-key login is rejected in this mode.

Isolation uses an experimental protocol feature. The startup handshake was checked with Codex CLI 0.179.0. A server that omits the acknowledgement cannot receive the prompt. Trust the installed executables, account, provider configuration and host. Use a dedicated Codex profile for a shared service. An ephemeral thread does not guarantee that the host or provider retains no logs.

The direct [OpenAI text adapter](https://developers.openai.com/api/docs/guides/text) posts to `https://api.openai.com/v1/responses` with `store: false`, a default 1,024 output-token limit and redirects disabled. Only this backend receives the API key. The Rust host passes it to the embedded Node adapter via a private input pipe. It never appears in guest arguments, guest environment or virtual disk. Keep credentials out of prompts and mounted files. The adapter returns completed assistant text and suppresses raw provider errors.

## Configure an OpenAI-compatible server

Wasm commands, MCP explanations and the [authoring agent](agent.md#choose-a-provider) share the same OpenAI adapter. Configure the process running the command or MCP server. The provider stays `openai`. WATT uses the selected protocol without probing or switching endpoints.

| Variable | Meaning |
| --- | --- |
| `WATT_OPENAI_BASE_URL` | API root including any version prefix. Defaults to `https://api.openai.com/v1`. Use HTTPS, or HTTP on loopback. Omit credentials, query strings and fragments. |
| `WATT_OPENAI_API` | `responses` (default) appends `/responses`. `chat` appends `/chat/completions`. |
| `WATT_MODEL` | Model ID served by that endpoint. |
| `OPENAI_API_KEY` | Required when the base URL is unset. |
| `WATT_OPENAI_API_KEY` | Optional bearer credential for an explicitly configured base URL. Without it WATT omits authorization, even when `OPENAI_API_KEY` is set. |

For a local Chat Completions server, replace the port and model ID with the values from your server.

```sh
export WATT_OPENAI_BASE_URL=http://127.0.0.1:8080/v1
export WATT_OPENAI_API=chat
export WATT_MODEL=my-model
printf 'What is 6 times 7?\n' | target/debug/watt run --wasi --allow-ai openai target/ask.wasm
```

The server must return a completed assistant message. Authoring also requires JSON object output and a positive `usage.total_tokens` count. Responses requests set `store: false`. Check the server's own retention policy before sending source code.

## Use the virtual shell

Start with a [development disk](mvp2.md#start-a-workspace) named `my-disk`. Build the program before granting the capability.

```sh
watt=target/debug/watt
"$watt" disk put my-disk ask.watt examples/ask.watt
"$watt" run --shell --disk my-disk shell.wasm -- build ask.watt ask.wasm
printf 'Hello\n' | "$watt" run --shell --disk my-disk \
  --allow-ai echo --ai-command ask.wasm shell.wasm -- exec ask.wasm
```

The example prints `Hello`. The host pins the selected child's exact path and SHA-256 at shell startup. A renamed copy or a replacement cannot use the grant. The shell can launch the authorized child but cannot call the provider itself. All launches share one request. A new host invocation creates a new grant. If the disk changes between runs, review the new bytes before granting access again.

A granted program can send any text it can read, including disk contents and stdin. Use a dedicated disk and trusted command. Avoid mounting unrelated files. Native `--root` mounts cannot be combined with AI. Pure runs, tests, builds and the MCP execution tools have no grant. A failed disk transaction cannot undo a request already sent. Treat replies as untrusted text.

## Explain selected lines

The WATT shell has a separate, one-use grant for `explain`. Use a trusted shell on a [development disk](mvp2.md#start-a-workspace). The shell chooses the file and range. The host supplies its bundled WATT selector, even when a developer has replaced `source.wasm` on the disk. The selector only sees a copy of the requested text and question. It has no provider capability.

```sh
target/debug/watt run --shell --disk my-disk --allow-ai echo --ai-command explain \
  watt.wasm -- explain src/main.watt --lines 2-5 --json
```

`echo` prints the encoded prompt for inspection. Replace it with `openai` or `codex` to request an answer using the host configuration. A separate [MCP configuration](mcp.md#explain-code-without-compiling-it) lets the operator authorize explanations on an existing loopback server. A grant for `explain` does not authorize `exec ask.wasm` or any other child. A grant for a child does not authorize `explain`.

Choose one `.wat` or `.watt` file, with `main.watt` as the default. Use `--lines 4` for one line or `--lines 4-6` for an inclusive range. LF, CRLF and bare CR each end one line. Line endings within the selected range keep their original bytes. Without `--lines` the whole file is selected. Ask a specific question with `--question "What does this return?"`. The provider receives instructions, question, first line number and selected text. The encoded request defaults to an 8 KiB limit. Set `WATT_EXPLAIN_BYTES` on the host to change it. The limit includes instructions and JSON escapes. With `--lines`, text outside the selection does not use this budget. Use [disk and memory settings](mvp2.md) for larger saved sources. Set `WATT_EXPLAIN_REPLY_BYTES` to change the built-in response limit (default 32 KiB). A reply over budget consumes a call and is discarded. The guest ask ABI keeps its own buffer size. See [host settings](mvp2.md) for the output buffer capacity. An empty selection or invalid range fails before any provider call. The text may be unfinished. There is no compilation, execution or edit of the selected source. Treat a provider response as untrusted text.

`--json` includes `path`, `revision`, `lines` and `explanation`. The revision identifies the whole snapshot including earlier changes in the same shell batch. A direct request can send unpublished text. An MCP request also requires a matching server revision. Ending a shell session with an error cannot undo a provider call.

## Preview a tested program

On a [development disk](mvp2.md#start-a-workspace), inspect the request offline first. The shell can use a library in another directory on the same disk.

```sh
target/debug/watt run --shell --disk my-disk --allow-ai echo --ai-command generate \
  watt.wasm -- generate "Use add to sum three i32 values" --output src/sum.watt --use lib/math.watt
target/debug/watt run --shell --disk my-disk --allow-ai echo --ai-command optimize \
  watt.wasm -- optimize src/main.watt --use lib/math.watt
```

Replace `echo` with `openai` or `codex` to request one draft. The grant names one operation and defaults to one request, including a failed call. A child command cannot use it. Use a trusted shell. Studio asks for consent before sending the selected files to the model configured in your profile.

- `generate TASK --output NEW.watt` requires an unused destination. Without a separate suite the proposed module must contain passing inline tests.
- `optimize [FILE]` tests the candidate against the original inline tests. The default is the open file in Studio or `main.watt` in the current virtual directory. The report compares Wasm sizes. Measure execution time separately.
- Repeat `--use FILE` for up to eight libraries including indirect imports. Append `@SHA256` to a library path to require the revision shown by [index](agent.md#index-saved-sources). Add `--suite FILE` to test against independent examples. Each selected file must be distinct.
- The model receives the task, destination, suite path and indexed entries with complete source text, digests, symbols and test rules. The whole prompt must fit in 8 KiB. Only named files and the draft are available during compilation.

The local command prints a tested preview. Only an explicit session file is saved. Studio offers **Save draft** and **Discard**. Review the code yourself. Passing those tests does not establish correctness for all inputs. For proof checks and timed optimization, see the [native agent](agent.md).

### Retry a rejected draft

Start with one request. Add `--iterations N` to allow up to 32 attempts in total. Only a rejected draft triggers another request. A network error stops the command because the previous request may already have incurred a charge. A retry uses the same inputs and asks for a correction. The rejected answer is included as quoted data when it fits in the 8 KiB prompt. The selected inputs are never truncated.

In Studio, try the following on the starter disk. Confirm the selected paths, model and attempt limit before sending. Each call counts against the [Studio quotas](../studio/README.md).

```sh
optimize main.watt --iterations 2 --session work.json
cat work.json
```

If both attempts fail, allow one more attempt with the same inputs.

```sh
optimize main.watt --iterations 3 --session work.json --resume
```

On the local host, the default grant permits only one call across the entire shell invocation. To allow two requests, set the host ceiling **before** `watt.wasm` and the session limit after `--`. The WATT command cannot raise the host ceiling. This example uses the configured OpenAI-compatible provider and may incur charges.

```sh
target/debug/watt run --shell --disk my-disk --allow-ai openai --ai-command optimize \
  --ai-requests 2 watt.wasm -- optimize src/main.watt --use lib/math.watt \
  --iterations 2 --session work.json
```

A new session requires an unused `.json` path in an existing folder. Start it with no pending disk writes. The host saves the reservation before sending, so a failed command or an interrupted connection still consumes that attempt. On success the record is sealed with `"passed":true`, even if you discard the draft. Start a new session to try another solution. `echo` only previews the first prompt and never saves a reservation.

A checkpoint contains a request digest, the attempt count and the success flag when applicable. It contains no key, prompt, source or answer. Resuming checks the task, selection, source digests and provider configuration. Changed inputs, corrupt records and completed sessions are rejected. A resumed request starts from the original indexed context without a previous answer. This record is separate from the [native agent’s full history](agent.md#try-a-failed-draft-and-resume). Treat it as editable workspace data. The host grant and Studio quotas limit actual spending independently of the checkpoint.

## Local provider limits

Set these positive decimal integers on the host. The server and local CLI
read them before calling a provider. Guest programs cannot supply them.

| Variable | Default | Applies to |
| --- | ---: | --- |
| `WATT_AI_WIRE_BYTES` | 2097152 | Entire OpenAI response body or Codex JSONL stream, including notifications |
| `WATT_AI_TIMEOUT_MS` | 90000 | OpenAI text calls and the Codex App Server process |
| `WATT_AI_DRAFT_TIMEOUT_MS` | 60000 | Native OpenAI JSON authoring requests |
| `WATT_AI_OUTPUT_TOKENS` | 1024 | OpenAI text calls, including local WATTLE's text adapter and MCP explanations |
| `WATT_AI_DRAFT_OUTPUT_TOKENS` | 4096 | Native authoring reservation and OpenAI JSON output limit |

Codex reports usage after the turn. Its reservation cannot enforce a provider
output ceiling. A changed draft reservation requires a new authoring session.
Node timers must fit 2147483647 ms and wire limits must fit Node's maximum
string length. A shorter enclosing MCP or command deadline still applies.
Wire bytes include provider framing. Increasing the wire limit does not
change guest memory ranges, prompt limits or the response buffer below.
The guest ABI keeps its numeric error codes. Native authoring and MCP report
the observed lower bound and ceiling for oversized responses without
returning the response body.

## Guest ABI

```wat
(import "watt_ai_v1" "generate"
  (func $generate (param i32 i32 i32 i32) (result i32)))
```

Export a memory named `memory` and a WASI `_start` function. Arguments are the input address, input byte count, output address and output byte capacity. The input must be 1–8,192 bytes of UTF-8 and capacity must be 1–32,768 bytes. Both ranges must fit in memory. They may overlap. The result is a positive byte count with no trailing NUL. Negative results leave the output untouched.

| Result | Meaning | Next step |
| --- | --- | --- |
| `-1` | Invalid range, length or UTF-8 | Correct the input. The grant remains available. |
| `-2` | Reply too long | Use a larger buffer or ask for a shorter answer in a new run. |
| `-3` | Request already spent | End the session. A new request needs a new grant. |
| `-4` | Missing configuration, provider error, timeout or unsupported protocol | Check Node, provider settings and login on the host. |

The example maps negative results to positive exit statuses 1–4. The host reserves the call after input checks and before starting the provider. Provider timeout is 90 seconds. AI-enabled shell and command deadlines default to 125 seconds. A multi-request host grant allows 30 seconds plus 95 seconds per authorized request. Fuel and memory limits remain unchanged.

## Check the integration

Use `cargo test --locked --test ai`, `scripts/agent.sh` and `scripts/mcp.sh`. The tests cover the ABI, shell delegation, synthetic Responses requests, a scripted App Server process, rejected sessions and [read-only explanations](mcp.md#explain-code-without-compiling-it). They require no live credentials or model calls.

### Live Codex check

A separate manual check used Codex CLI 0.179.0 with a ChatGPT login and no API key. The Wasm example returned `437` for `19 × 23`. Two `watt explain` requests went through the authenticated MCP server.

- For [the compiler's `$same` function](compiler.watt), Codex counted two `$len` calls when lengths differ and three when they match. Only the matching path calls `$equal`.
- For an incomplete function ending in `local.get $x i32.const 2 i32.mul`, Codex correctly predicted `24` for `x = 12`.

Both replies identified the requested lines and disk revision. The virtual disk's SHA-256 digest stayed the same across both requests. This check covered only the Codex provider.
