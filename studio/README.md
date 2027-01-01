# WATT Studio

[Open Studio](https://studio.wattlang.site/) and choose **Continue with ChatGPT**. Your site account owns a persistent virtual disk. The editor, terminal, compiler and MCP tools work without an OpenAI API key.

## Run your first program

Open `main.watt` and select **Run**. The starter program returns 144. **Test** runs two checks on `square`. **Build** downloads the production Wasm without the tests. Try these commands in **Terminal**.

```sh
mkdir src
cd src
pwd
cp ../main.watt demo.watt
ls
run demo.watt square 9
test demo.watt
mv demo.watt ../demo.watt
cd ..
rmdir src
```

Expect `/home/src`, a listing containing `demo.watt`, the result `81` and two passing tests. The last three commands move your copy back to `/home` and remove the empty directory. Use `cd` to return home. The explorer and terminal share a working directory for the tab. The editor keeps its open file when you change directories. Type `help` for the other commands.

A revision keeps the existing 2,000,000-byte encoded quota across [D1 rows](https://developers.cloudflare.com/d1/platform/limits/). Sources, directories, artifacts and private tools share this space. JSON escaping, owner ID and revision metadata count toward the total. There is no separate file or directory count quota. A failed save keeps the previous revision. Browser imports and source writes through the editor or MCP accept requests up to 2,000,000 bytes. Other requests have a 400,000-byte limit. Compiler and execution budgets still apply independently. Use relative paths or paths under `/home`. Empty directories persist. Paths use letters, digits, underscores, dots and hyphens, with a letter, digit or underscore first in each component. If another client saved a change, copy your edits somewhere safe before reloading the disk.

Studio runs scalar exports with a fresh interpreter, a two-million-unit fuel budget and one [program memory grant](#program-memory-grant) of 8 MiB by default, shared by all distinct linear memories in the program and any submitted test or benchmark suite. Aliases count once. Initial allocations and successful growth consume the grant. If a valid growth request exceeds the remaining bytes, `memory.grow` returns `-1` and the remaining grant is unchanged. Each test case gets a fresh store. The host runs its trusted tools in separate stores. Test suites can import functions from `target`. The target's memory, globals and tables remain private to it. User programs have no host imports, network, OS shell or access to your settings. Use the [local toolchain](../README.md#run-locally) for programs that need other host capabilities.

## The shared WATT CLI

Studio sends one command at a time to the same [WATT program](../bootstrap/shell.watt) that runs on a [local virtual disk](../bootstrap/mvp2.md). Run, Test and Build use that command path too. The shell accepts single or double quotes and an optional `watt` prefix. The tab remembers your current directory and open file. Every successful disk mutation commits its own revision.

For a quick calculation, type `repl (i32.add (i32.const 2) (i32.const 3))`. Look for `"value":5`. Type `repl` alone for a [session](../bootstrap/source-tools.md#evaluate-a-line). At the `repl >` prompt, try `:check f64 unreachable` to validate the type without running the expression. Add `;;` and a note at the end of a calculation or try a quoted name with `(local $"item count" i32) i32.const 11 local.tee $"item count"`. Type `:quit` to return to the shell. Each expression uses a fresh interpreter with one million fuel units. The editor stays unsaved and your files stay unchanged.

Try these commands from `/home` with the starter program.

```sh
watt run main.watt --invoke square 9
test main.watt app.wasm tests.wasm report.json
check tests.wasm app.wasm
run app.wasm
cat report.json
```

Expect 81, two passing tests on both runs and a final program result of 144. The named artifacts survive a reload. Click a Wasm or JSON file in Explorer to download it. Use `rm FILE` and confirm to remove it. Compiled artifacts count toward disk quotas, including their base64 storage overhead. The default `build FILE` output is `out.wasm`. Rebuilding replaces that artifact. Short forms `run FILE.watt`, `test FILE.watt` and `check FILE.watt` leave no build files behind.

Quote an export name that contains spaces. For example, `run app.wasm --invoke "price 7"` calls the export named `price 7` with no arguments. The command `run app.wasm --invoke price 7` passes the number 7 to `price`. Quoting also preserves spaces within a single argument.

Try `test main.watt --coverage`. The [coverage summary](../bootstrap/compatibility.md#line-coverage) lists untested lines in the implementation. A saved suite works with a source target, for example `test tests.wasm --target main.watt --coverage`. Each pass runs in isolated interpreter instances. The instrumented copy stays in memory.

Add `;; @coverage lines >= 100%` on a separate line to require every executable line. The terminal, editor, MCP tests and AI draft checks then measure automatically. An optimization must meet the original suite's minimum even if the draft lowers it. Supply the implementation source when replaying a saved suite with a minimum. Rebuild older private compilers and shells together to use these checks.

The first test command creates both modules and the report in one compilation. To export just the suite, run `test --emit-wasm main.watt -o cases.wasm`. Replay it with `test cases.wasm --target app.wasm`. The shell accepts the flags before or after the file.

To [run a benchmark](../bootstrap/measure.md#save-a-harness-in-studio-or-the-virtual-shell), run `library install watt/examples/measure` from `/home`, then `bench /home/watt/examples/measure/square.watt --report run.json`. Read the report with `cat run.json`. Use `--emit-wasm -o cases.wasm` instead of `--report run.json` for a downloadable harness. A v1 run checks the workload even when timing is unavailable. With complete timings, try `bench --recheck run.json --max-ns 1000000`. Use [baseline comparisons](../bootstrap/measure.md#recheck-or-compare-in-either-shell) to identify changes to the implementation or workload. Studio leaves speed comparisons unresolved because the worker does not identify its CPU. Older profiles use the bundled shell for missing commands until you rebuild your tools.

For a saved fixed harness, run `bench cases.wasm --target numbers.wasm --iterations 2 --samples 1 --json`. A v2 run checks the target signature before starting the module and compares every expected result bit during the fixture, warmup and timed calls. Each timed batch must advance the clock. JSON output, including stdout alone, may use at most 2,000,000 UTF-8 bytes. Saving also requires room on the workspace disk for the encoded artifact. A failed run leaves the previous report intact. For a summary without retaining every result row, omit both `--json` and `--report`.

To test a separate implementation, run `library install watt/examples/agent` and `cd /home/watt/examples/agent` from `/home`. Run `test checks.watt --impl math.watt`. Both tests come from `checks.watt`. Export them with `test --emit-wasm checks.watt -o checks.wasm` and reuse them with `test checks.wasm --target math.watt`. Either input can be source or a saved Wasm file. To [combine tests](../bootstrap/compatibility.md#combined-tests), run `test /home/add.watt --suite checks.watt`. This includes the starter file's inline test and both external cases. Save all three with `test /home/add.watt --suite checks.watt --emit-wasm -o all.wasm`. Run `cd` to return to `/home`.

For [numeric cases](../examples/contracts/numbers.watt), run `library install watt/examples/contracts/numbers.watt` from `/home`. Then run `test /home/watt/examples/contracts/numbers.watt --coverage`. Expect seven passing cases and three covered lines. The saved suite retains trap expectations. Studio checks those expectations in the interpreter and rejects unsupported effects or generator metadata.

Use `help` for an overview, `help disk list` for a subcommand and `watt -V` for the CLI version. Try `generate --help` to inspect the syntax without sending a request to a provider. If you mistype a command, check the suggestion before entering it yourself.

Use `fmt main.watt` to preview a change. Check it with `fmt main.watt --check` or save it with `fmt main.watt --write`. Studio runs a validation build before committing the formatted file.

Run `query main.watt --symbol square` for a JSON snapshot of the starter function. Try `repl :doc (module (func $draft (export "try me")))` to inspect a one-line draft without saving. The [source tool](../bootstrap/source-tools.md#preview-a-precise-change) can also locate a specific operand with `query --select`. Rebuild older local tools from updated shell and source files to use these commands. Studio uses the bundled evaluation plan for profiles pinned before the shell supported quoted names and comments.

Run [`review main.watt`](../bootstrap/source-tools.md#review-test-changes) to inspect a file before running it. The JSON separates the tests, contracts, benchmarks and coverage threshold from the implementation digest. You can review a file with missing imports or inspect an independent suite.

Run `doc` to read the open file’s documentation or `doc --format tasks` to list tasks with line and column numbers. Use `doc --json` or `lint --json` to include source locations and diagnostics in one report. Run `lint --strict` to check parameter and return annotations, unused named locals and redundant additions. Use `lint --style main.watt` to include functions without descriptions or inline tests. The starter file's `main` function relies on the run example above. Try adding `(test (args) (expect 144))` before its call and run `test main.watt`.

Run `run --wasi COMMAND.wasm -- ARG` to execute a [WASI command](../bootstrap/mvp2.md#run-a-wasi-command) with standard streams only. Use `run --wasi --disk DISK COMMAND.wasm` to [grant one virtual disk](../bootstrap/mvp2.md#grant-one-disk). The command must be on that disk and may replace any of its files. The local host also supports `exec` for children that need the current disk. Studio runs bundled commands directly and custom tools inside a bounded interpreter. The editor, public catalog bytes and AI capabilities remain host services. The [portability checklist](PORTABILITY.md) records the remaining differences.

## Assistant

Save your OpenAI API key in **Settings** and choose a model that supports the
Responses API and function calling. Open **Assistant** to start a conversation.
OpenAI bills requests to your API account. A Studio API key is optional.

To include a file, save it in the editor and select **Attach current saved file**
in the Assistant. Repeat for other files. Review the attachment list before
sending. The assistant can read only the files on that list for the current
message. A disk change requires you to attach the files again. The deployment
setting `WATT_STUDIO_ASSISTANT_READS` controls the attachment limit (two by
default). The attachment count reserves one provider request for the final
reply. Each provider request uses the shared Studio AI quota. Review any
suggested changes and apply them in the editor when ready.

Drafts stay with their conversations while the Studio tab is open. Successful
messages and replies are saved to your profile. Tool responses are available
during the current turn. A reply can quote a file and those quotes become part
of the conversation. Delete a conversation from its menu, or use **Erase my
workspace** to remove all conversations along with your files and settings.

Deployment operators can tune the shared AI request quotas with
`WATT_STUDIO_AI_USER_PER_MINUTE` (3), `WATT_STUDIO_AI_SITE_PER_MINUTE` (30),
`WATT_STUDIO_AI_USER_PER_DAY` (25) and `WATT_STUDIO_AI_SITE_PER_DAY` (300).
To raise the attachment count, allow at least one more request than the
attachment limit in each quota. Earlier requests in the same window may still
consume the available quota.

| Assistant deployment setting | Default |
| --- | ---: |
| `WATT_STUDIO_ASSISTANT_THREADS` per profile | 32 |
| `WATT_STUDIO_ASSISTANT_MESSAGE_BYTES` | 8,000 |
| `WATT_STUDIO_ASSISTANT_SOURCE_BYTES` per file | 16,000 |
| `WATT_STUDIO_ASSISTANT_REPLY_BYTES` for visible text | 16,000 |
| `WATT_STUDIO_ASSISTANT_HISTORY_BYTES` per conversation | 64,000 |
| `WATT_STUDIO_ASSISTANT_CONTEXT_BYTES` during tool calls | 128,000 |
| `WATT_STUDIO_ASSISTANT_OUTPUT_TOKENS` per provider request | 2,048 |
| `WATT_STUDIO_ASSISTANT_RESPONSE_BYTES` per provider request | 1,048,576 |

## Use your own toolset

1. Select **Library → Copy WATT toolchain**. Edit and save the five sources under `watt/bootstrap`. [Try a compiler for one command](../docs/develop-toolchain.md) before changing the profile.
2. Open **Settings → WATT toolset → Use a local toolset**. Review the folder and choose **Build and activate**. The bundled compiler builds the five customizable tools. A failed build, failed startup check, stale revision or full disk leaves the previous selection intact.
3. Look for **Local tools** in the footer. The binaries are pinned to this disk and share its storage. Identical Wasm artifacts can share storage within one saved disk revision. Studio restores at most 128 KiB from duplicate references. Each path still counts toward the file limit and can be changed independently. A pinned compiler can also reference an identical saved artifact. Editing or deleting the artifact leaves the selected compiler unchanged. Rebuild explicitly after edits. Use **Restore bundled tools** at any time, including after a shell failure.

The profile covers the library command, shell, file tools, formatter, linter, documentation generator and compiler used for editor builds, runs, tests and MCP compilation. The bundled shell independently checks the exact launch sequence. A custom shell can change help and output. New host actions or different argument lists require a trusted host update. The REPL and AI draft checks retain the bundled compiler. The settings and provider controls remain on the host.

Older profiles keep their original two compiler calls until you update both `compiler.watt` and `shell.watt` and reactivate the toolset. The startup check requires the [paired test command](../bootstrap/README.md#guest-commands) for new profiles. An incompatible update leaves the previous selection intact.

Custom commands run in fresh interpreters. Tool binaries can use up to 128 KiB each. Each command receives a bounded input frame and has 16 MiB of guest memory, a 1 MiB output limit and an 8 MiB I/O budget that also charges for host calls. The compiler, library command and source tools get 200 million fuel units each. The shell and file utilities get 10 million each. Scalar programs use their own fuel and memory grants.

For [`build --strip-custom`](../docs/cli.md#omit-custom-sections-from-one-build), a pinned or explicitly selected compiler uses interpreter role 10. It accepts a single production build with one matching output and checks branch hint records after validating the full module. All compiler limits apply to the complete result. The Worker removes custom sections in the private result buffer before saving or offering a download.

The Worker supplies the bundled public catalog separately through `prepare_catalog(size)`, up to 4 MiB of UTF-8 JSON. Only the pinned library reader (role 4) receives those bytes on stdin. The reader, arguments and installation paths share the normal 1 MiB input frame. When a complete `library export` exceeds the result frame, a fresh interpreter with no file grants compares stdout in place against the immutable catalog and exactly one LF. Each byte must have been read before comparison. The interpreter reports the verified byte count as a little-endian u32 only after successful completion. The Worker then returns the bundled export. Comparison costs CPU but requires no second output buffer. The 8 MiB I/O budget charges the catalog once on input, every I/O call and the extra LF. Ordinary output, including installed files, still has a 1 MiB limit and counts against the I/O budget.

MCP clients with read access can call `review` with `{"path":"main.watt"}` or `query` with `{"path":"main.watt","symbol":"square"}`. The optional `select` string locates one constant operand. Results include the disk revision, path and a `report` object. These calls use the bundled WATT source tool on one file. They never run a user program, profile tool or AI request.

MCP clients can call `test` with `{"path":"add.watt","suite":"watt/examples/agent/checks.watt"}` after installing the example. Add `"coverage":true` to measure the implementation. The suite is an optional read-only input on the caller's disk. Both paths are relative to `/home`. Rebuild older pinned toolsets with current sources to use this option.

MCP clients can pass a `compiler` source path to `build`, `run` and `test` to try an alternative for one call. They cannot change the active toolset. Every folder on the same disk is readable by authorized clients. Use [separate local ticket disks](../docs/develop-toolchain.md#assign-one-disk-to-each-ticket) for independent access grants.

## Source library

Open **Library** to search paths and source text. Choose a project or folder in the first menu. **Copy file** copies the preview. The folder button shows the number of files it copies, including nested directories and files hidden by a search. **Copy WATT toolchain** installs all seven bootstrap sources. The measurement driver always runs from the trusted bundle.

Try the same operations in the terminal. The `watt` prefix is optional in Studio.

```sh
watt library orgs
watt library projects watt
watt library search square
watt library show watt/examples/link/src/main.watt
watt library install watt/examples/link/
watt run /home/watt/examples/link/src/main.watt
```

The program returns 8. Each name begins with `ORG/PROJECT`. Studio keeps that path under `/home` so two organizations can use the same project name. It saves the complete import in one disk revision. A path conflict, stale revision or quota error cancels the import. It opens a copied `main.watt` when available. Choose a smaller subtree to fit the available space.

Both the copy buttons and the terminal use the [WATT library command](../bootstrap/library.watt). Try `library list bootstrap` to list matching files and `library export` to view the complete public catalog. Quote multiword searches. The guest receives only public sources. If your private toolset includes `library.watt`, Studio checks its installation paths and bytes against the bundled command before saving. Existing profiles without this file use the bundled version.

The native CLI copies into the current directory. Use `watt library install watt/bootstrap --disk DISK` for an existing virtual disk. `watt library export` emits the [public JSON catalog](https://studio.wattlang.site/library.json) bundled with that CLI build. Each organization records its ID, owner and projects. Each project contains its ID and pairs of relative file paths and source text.

The [reviewed manifest](../src/library.rs) reserves `watt` for Sendanor. Its first projects are `watt/examples` and `watt/bootstrap`. New organizations and projects require a reviewed repository change. Writing to a private disk never publishes a file or claims a name. The catalog includes native examples that the guest compiler cannot run. See the [portability checklist](PORTABILITY.md) for command support.

## Connect an agent

Use the server URL `https://studio.wattlang.site/api/mcp` in a remote MCP client. Keep the same domain throughout authorization. The Sites integration has a separate platform-managed route at `/mcp`.

- **OAuth** — In a compatible ChatGPT or Claude client, select automatic registration. Sign in to Studio and review the permissions. Public clients must support authorization code exchange with S256 PKCE, the exact server URL as the resource and one of the [registered callback URLs](site/worker/oauth.mjs).
- **Bearer token** — In **Settings → MCP connections**, name the agent and choose **Create token**. Copy it once to the client's secure credential field. The client sends it as a bearer token in the Authorization header. Keep it out of prompts, URLs, source files and version control.

Every external connection can read **all files on your disk**, build modules, run exports and execute tests. Only grant write access to agents you trust to create and replace files, make directories and remove empty directories. Agents use `list_files` to get the revision for each change. They cannot manage credentials, delete source files or use your saved OpenAI key. Treat source and agent output as untrusted input.

You can have 12 active or pending connections. External access expires after 24 hours. Reconnect to renew. Reload the disk after connecting via OAuth. Choose **Revoke** next to a connection to block subsequent requests. Revocation cannot recall files already shared with a client.

## Optional OpenAI settings

Terminal AI commands stay off until you save your own key. You are responsible for API charges. Use a dedicated, restricted project key and monitor spending.

1. In **Settings → OpenAI**, enter your project key. Choose **Load models** to [list models](https://developers.openai.com/api/reference/resources/models/methods/list) without saving the key.
2. Select a model or type its ID. Studio suggests [GPT-6.2 Sol](https://developers.openai.com/api/docs/models/gpt-6.2-sol) (`gpt-6.2-sol`). Check that the selected model accepts text through the Responses API. Listing a model does not guarantee that it supports this operation.
3. Review the storage and billing terms. To opt in, check the box and select **Save encrypted key**. To change the model later, leave the key field empty and choose **Save model**.

Run these commands from `/home` with the starter files. Studio asks for confirmation before sending a prompt and selected source to OpenAI.

```sh
cd
watt models
watt model
watt explain main.watt --lines 2-7 --question "How does square work?"
watt generate "Write a tested function that doubles an i32" --output double.watt
watt optimize main.watt
```

Use `model ID` to change the selection. `ask "Question"` sends a question without a file. `explain` reads saved text, including incomplete code. It never compiles or edits the file. Omit the path to use the open file. Use `--lines 3` or `--lines 3-5` to select text. Without a range the entire file is selected. Add `--json` for the path, revision, line range and answer. Confirm the file, range and model before sending. The bundled WATT selector prepares the request even when a private toolset is active. The local `--mcp-port` option is unavailable in Studio. An external MCP client cannot spend your stored key.

Agent inputs default to 8 KiB including instructions. For `explain`, the Worker reads `WATT_EXPLAIN_BYTES` per request (1 to 4,294,967,295 UTF-8 bytes after JSON escaping). Set `WATT_EXPLAIN_REPLY_BYTES` independently for the UTF-8 reply before trimming (default 32 KiB). A rejected reply still costs a provider call. Both settings leave other commands unchanged. Select a smaller range for large files.

`generate` requires a new output path. For either command repeat `--use FILE[@SHA256]` for up to eight libraries, including all imports. A stale digest stops the request. The [shared WATT tools](../bootstrap/ai.md#preview-a-tested-program) send the task and selected index entries, including full source text, symbols and test rules. Draft compilation sees only the selected inputs and the proposed code. Both draft commands accept `--suite FILE` for inline tests in a separate module or a [standalone numeric test suite](../examples/agent/checks.watt). Studio runs tests before showing a preview. An optimization must pass the original tests. The preview compares Wasm byte sizes. Review the draft before saving.

Add `--iterations 2 --session work.json` to either command for [bounded retries](../bootstrap/ai.md#retry-a-rejected-draft). The default is one request. Every attempt checks your credentials and available quota. Run `cat work.json` to inspect the reservation. After two failed attempts, repeat the same command with `--iterations 3 --session work.json --resume` to allow one more. A completed preview closes the session. A transport failure stops automatic retries. Only the checkpoint survives a rejected draft. The source remains unchanged until you choose **Save draft**.

Use `lsp` with a [framed transcript](../bootstrap/source-tools.md#portable-language-server) in the shell request's `stdin`. Interpreter role 8 accepts the bundled editor, active source tool, active compiler, transcript and saved virtual source files in a 1 MiB frame. Each response fits the same limit. Use `file:///home/` URIs for projects. A saved entry can import other sources from your disk snapshot. Open documents override those files until closed. New entries can import only open documents. One invocation shares one fuel budget across source and compiler calls and cannot publish changes.

Run [a WATT field editor](../bootstrap/source-tools.md#portable-field-sessions) with `tool edit.wasm main.wat`. Select a saved image or directory disk with `--disk NAME` to keep the editor and source together. For a directory disk, Studio reads the marker, editor and target, then follows the proposed source’s imports inside that mount. A missing dependency cannot resolve to a file on the parent disk. Portable images still require full checksum verification. Add `--write` after reviewing the preview. Interpreter role 7 accepts an editor up to 128 KiB, the bundled field session, the active WATT source tool, a path and its saved text in a 1 MiB frame. The initial query and all selector lookups share 200 million interpreter fuel units. Each read-only query sees just this file. It returns proposal JSON without file writes or child calls.

Use `query main.watt` for field IDs and the saved revision. Create a file named `edit.patch.json` and fill in the [patch request](../bootstrap/source-tools.md#preview-a-precise-change). Save both files before running `patch main.watt edit.patch.json`. Review the changes, then repeat with `--write` to update the source. The shell checks the new module before publication. Run its tests separately.

Run `index` to list saved files and digests below the current directory. Use `index main.watt --json` for a [checked report](../bootstrap/agent.md#index-saved-sources) with source text, symbols and test rules. Name all imported files in the command. Unsaved editor changes stay out of the report. Indexing uses compute quota and works without an API key. Profiles pinned before this command use the bundled tools for indexing. Use the native CLI for CPU benchmarks, generated cases and contracts.

Checked indexing, duplicate analysis and custom section removal validate compiler products without running them. For the bundled compiler, the Worker copies one complete module into the private runtime buffer returned by `prepare_product(size)` (up to 4 MiB). The call `valid_product()` consumes that buffer and returns 1 for a valid target or 0 on rejection. Pinned compilers use the same validator before returning their existing bounded output. Neither route changes execution grants.

**Remove key** disables the AI commands. Revoke a compromised key separately at OpenAI. **Erase my workspace** removes stored files, directories, credentials and connections. Rate counters and provider backups may outlive deletion.

## Build and host a copy

For a loopback-only Node installation with persistent SQLite and local
owner authentication, see [Host WATT Studio locally](local/README.md).
The [package comparison](local/README.md#package-verification) covers
local execution and the offline Sites tests. Deployment is separate.

Apply [migration 0003](site/drizzle/0003_disk_parts.sql) before using the indexed Worker. Back up the database first. Existing one-row workspaces stay readable and convert on the first successful save. After conversion, older Workers cannot read those workspaces. Restore the matching backup if rolling back the Worker. Each owner has a manifest and separately addressed source, artifact and toolset rows. A transactional batch checks the expected head and replaces changed rows only. Erasure removes both tables' owner records.

The browser requests file names and one focused buffer. Studio reads saved sources at file granularity. The bundled shell handles help, navigation, directory edits and file names using metadata. Opening a file in the browser then requests that buffer. Builds follow imports within the selected root. The host checks the root before reading the entry or its dependencies, including for `query` and both expansion modes. A pinned shell must run to validate its launch plan, so even navigation reads its shell module. Other pinned tools have separate rows and load only when needed.

The manifest records artifact fingerprints and direct copy references. Rebuilding an identical output or finding an unrelated binary of equal size needs no artifact scan. If deleting or overwriting a backing file would break a copy or pinned compiler, the transaction preserves the old bytes for that consumer. The original split-row layout stores tools together. Its first save upgrades the artifact and tool metadata in one transaction. This can read all old artifacts and the combined toolset once.

A workspace request without a focus still exports all files for older clients. Source snapshots and LSP sessions read the source set. Directory-wide indexing reads the selected tree. A mounted WASI command can require every file in its granted mount. Nested portable images are read in full. Set `WATT_IO_TRACE=1` during the Studio tests to print the bytes returned from payload rows for the selective shell fixture. These counts exclude manifest metadata and database-internal I/O.

Start with a registered ChatGPT Sites Vinext Worker checkout at `target/sites/watt-studio` and install the starter dependencies there. Keep its identity helpers and deployment metadata in the private checkout. The [staging script](stage.mjs) overlays this directory's app, Worker and D1 migrations. Use a dedicated checkout because staging replaces files. Staging and tests use the executable selected by `WATT` when set. Select a build from the same revision as the bundled sources so the compiler and library agree.

From the WATT repository root, use Node.js 24 and the pinned Rust toolchain with the Wasm target, Clippy, rustfmt and LLVM tools.

```sh
rustup target add wasm32-unknown-unknown
rustup component add clippy rustfmt llvm-tools-preview
cargo build --locked
CARGO_TARGET_DIR="$PWD/target/studio-runtime" cargo build --locked --release \
  --manifest-path studio/runtime/Cargo.toml --target wasm32-unknown-unknown
node studio/stage.mjs target/sites/watt-studio
studio/check.sh
(cd target/sites/watt-studio && node node_modules/typescript/bin/tsc --noEmit)
```

To compare separate and paired compilation, run `node studio/bench-compiler.mjs > target/compiler-samples.csv` after staging. Each mode gets 15 fresh Node processes per example. The script compares the first invocation and the average time per compilation in a batch of 16 after six warmups. It checks both binaries against the other mode. Timings exclude process startup, loading the compiler, running the generated tests, storage and network requests.

The build bundles the [WATT compiler](../bootstrap/compiler.watt), the [WATT prompt command](../examples/ask.watt) and a [Rust interpreter adapter](runtime/src/lib.rs). The WATT compiler builds `watt.wasm`, `tools.wasm`, `source.wasm` and `library.wasm` from the workspace sources during staging. The browser UI and the Sites host adapter use TypeScript and JavaScript. The test gate measures executable lines and functions in the Rust adapter and Worker JavaScript modules. Provider tests use synthetic responses.

Apply the migrations in order to the `DB` binding. Preserve the Sites authentication boundary. Never expose a raw origin where callers can supply identity headers. Review the operator, contact details, privacy notice, allowed callbacks and [rate limits](site/worker/access.mjs) for your deployment. Start with a private audience. External OAuth clients need access to the discovery and MCP routes.

Set the Sites runtime secret `WATT_SETTINGS_KEY` to 32 random bytes encoded as 64 hex characters. Keep it separate from D1, source and build output. The host uses AES-256-GCM with a fresh nonce and authenticates the owner and model. The host can decrypt saved keys for explicit model listing and requests. A database copy alone cannot decrypt them. Protect deployment access as carefully as the master key. Replacing or losing it without re-encryption requires users to re-enter their keys. The server does not need a shared OpenAI API key.

## License

Copyright 2026 Sendanor <info@sendanor.fi>. The Studio code in this directory uses [FSL-1.1-MIT](LICENSE.md). Under its [terms](https://fsl.software/), each version is also licensed under MIT on the second anniversary of its first availability. The change applies to new Studio versions. Earlier MIT releases retain their terms.

The bundled WATT compiler, command sources, starter programs and library entries retain their [MIT license](../LICENSE). Third-party dependencies retain their respective licenses. The public deployment serves [Studio terms](https://studio.wattlang.site/STUDIO-LICENSE.txt) and [library terms](https://studio.wattlang.site/LICENSE.txt) separately.

## Interpreter inputs

The Worker calls the bundled interpreter's `execute(moduleBytes, suiteBytes, mode)` with three i32 values. The shared input buffer holds the module and optional suite followed by a payload. Mode 0 retains the whitespace-delimited MCP call or ordinary suite execution. Mode 1 supplies the coverage module. Mode 2 carries the trusted shell's scalar argument vector as UTF-8 words separated by NUL, starting with the export name. The shell excludes embedded NUL. The Worker supplies `main` only when the vector is empty. Stage the Worker and interpreter together.

Only a temporary `target` build may pass a line minimum with its implementation.
For that exact result the Worker sets mask `0x04` on mode 0 or 1. It recognizes
the bundled compiler and byte-identical copies. For a single `test --module`
extraction it sets mask `0x08` instead, only while both the suite and the
production module are the exact objects from that extraction. In this case
the suite carries the minimum and production custom sections stay opaque.
Coverage retries retain both identities. A saved target carrying a section named `watt.tests.v1` runs normally,
but a test pair using it fails before interpreting the section. Supply source
for an independent implementation. Only a selected suite with the expected
test interface can declare traps.

## Test suite budget

Set the Worker environment variable `WATT_TEST_CASES` to a positive unsigned 32-bit decimal integer. The default is 1024. The Worker passes the budget to fresh compiler and interpreter instances. Private compilers with the `watt_test_cases` global receive the same setting. The runner checks the actual suite independently. Memory, execution and artifact limits still apply.

## Program memory grant

The Worker operator can explicitly configure `WATT_STUDIO_PROGRAM_MEMORY_BYTES`
as a positive decimal integer up to 4,294,967,295 (the wasm32 host byte
representation). The default remains 8 MiB when this setting is absent.
Each fresh program, submitted suite, evaluation and measurement store
shares one aggregate allowance for distinct memory allocations and growth.
A large grant does not reserve memory or guarantee an allocation.
The separate private compiler, tool and editor limits remain unchanged.
A request or interpreted program cannot increase this host grant, including
an already running store. The Worker reads this value only from its own
configuration. The [local server](local/README.md#local-program-memory)
accepts the same setting when it starts.

## Editor input budgets

Use the Worker environment settings [WATT_LSP_HEADER_BYTES and WATT_LSP_BODY_BYTES](../bootstrap/source-tools.md#portable-language-server) to bound each incoming editor frame. The Worker initializes each new runtime with `set_lsp_limits(header, body)` before running the transcript. A request cannot override these settings.

## Lint output

The Worker reads `WATT_LINT_DIAGNOSTICS` once per request. The default is 100. Bundled tools and compatible private source tools receive this positive unsigned 32-bit limit in a fresh instance. Try `lint main.watt --style --json` for [structured diagnostics](../bootstrap/source-tools.md#limit-lint-output) and a count of omitted warnings.

### Accepted develop revisions

For each independently approved develop commit, the release owner records a Studio update under WATT-050. A temporary broken revision stays unpublished.

1. Stage the exact clean commit with its matching CLI and locked runtime as described above. Compare all staged sources, generated tools, embedded copies, catalog and public files with the existing Studio Work checkout and its deployed version. Include library comments in this check. If every deployed input and required provenance matches, record the comparison and live version without rebuilding identical artifacts.
2. Apply the reviewed files through the supported Sites Work sync for the existing installation. Preserve hosting configuration, audience, identity, D1 data and bindings, secrets, domains and callbacks. Stop on concurrent changes, missing secure access or unexpected schema changes. Run Studio checks, TypeScript checks and the Sites build. Require independent review before publishing the archive for the verified Work commit.
3. Verify the deployed version and URL at https://studio.wattlang.site/, the browser shell and privacy page, catalog digest and tool hashes. Distinguish archive evidence from public downloads. Check access boundaries without reading private workspaces. Record the approved revision, Work commit, version, hashes and any gaps. Report a blocked update with its last verified live version. Never substitute another project or export credentials.

#### Sites receipt and promotion check

Keep private evidence outside both checkouts. Redirect the Sites invocation of
`stage.mjs` to a new `stage.json` before Work sync. It records the clean commit,
tree, registered project and SHA-256 of every Wasm tool and the public catalog.
Confirm the overlay, embedded copies and build outputs against that record.
An updated source or changed artifact requires review again.

Use a single release owner. Immediately before promotion refresh the latest
independently accepted develop commit from QA and read the current project
and saved version from Sites. Record only the following public fields in
`observed.json`. Never save a raw project response or a credential.

- `approved` is the latest accepted commit. A newer broken development head
  has no approval. Stop if a newer accepted revision supersedes the candidate.
- `project`, `source`, `version` identify the existing project, the saved
  version's Work commit and its numeric version. `latest` is the project's
  current latest version number. Stop if this is no longer the selected version.

Run the first command from the approved clean checkout. Use the reviewed Work
checkout for `$work`. Promote only the exact saved version via Sites on success.
The check is an observation, not an atomic deploy lock. If anything changes
between review and promotion, stop and compare again. Never choose an older
version to resolve a conflict.

```sh
node studio/sites-receipt.mjs preflight "$records/stage.json" "$records/observed.json" "$work" > "$records/preflight.json"
node studio/sites-receipt.mjs published "$records/stage.json" "$records/live.json" "$work" > "$records/published.json"
```

For the second command refresh those fields, verify the saved version's
deployment ID against the successful Sites result, then add its `status`,
the canonical live `url` and the SHA-256 of the HTTPS catalog as `liveCatalog`
in `live.json`. Keep the actual deployment and smoke-test evidence with this
receipt. If a future deployment crosses [migration 0003](site/drizzle/0003_disk_parts.sql),
restoring a pre-conversion Worker requires its compatible backup. This workflow
neither applies migrations nor authorizes restoration.
