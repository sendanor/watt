# WATT — WebAssembly Typed Text

WATT lets you write tests next to WebAssembly Text (WAT) functions, link local source files and compile them to standard WebAssembly. You can run the same tests against different implementations. The production module contains no test code.

[Visit the WATT website](https://wattlang.site/) · [Try WATT in the browser](https://wattlang.site/playground)

## Try it in the browser

Open the [Playground](https://wattlang.site/playground) and select **Compile & run**. The [square example](examples/square/square.watt) checks that five squared equals 25.

```watt
(module
  (func $square (export "square") (param $x i32) (result i32)
    (test (args 5) (expect 25))
    local.get $x local.get $x i32.mul))
```

Change `i32.mul` to `i32.add` and run again. The function returns 10. The test still expects 25, so it fails.

This example uses one file and a pinned guest compiler. Some Playground demos also include a `control.watt` library. Build locally for general multi-file projects and the latest features.

For a persistent workspace, [open WATT Studio](https://studio.wattlang.site/) and sign in with ChatGPT. Edit files, run tests and download Wasm, or [connect an MCP agent](studio/README.md#connect-an-agent). Use your optional OpenAI API key to [chat with the Assistant](studio/README.md#assistant) or [explain, generate and optimize code from the terminal](studio/README.md#optional-openai-settings).

## Run locally

Clone the repository. You need Git, Rust with Cargo and a native linker. Rustup reads the [pinned toolchain](rust-toolchain.toml). The first build downloads dependencies unless you use the [offline bundle](bootstrap/seed.md#verify-the-offline-distribution). The public C0 archive contains MIT sources and vendored crates, not the full Git project. Links to Studio, CI, PLAN.md, BACKLOG.md, CHANGELOG.md and CONTRIBUTING.md require a full checkout; the archive labels each such reference in `OFFLINE-SCOPE.md` and records its exact source and dependency manifest in `SEED-MANIFEST.json`.

```sh
git clone --branch develop https://github.com/sendanor/watt.git
cd watt
cargo build --locked
target/debug/watt test examples/square/square.watt
```

Expect `PASS test_square (1)`. The 1 means the test passed.

After [owner review](.github/ci/README.md#before-the-first-tag), a new protected lightweight version tag on a reviewed commit from `develop` triggers [six native builds, tests and CLI package checks](.github/ci/README.md#automatic-develop-tag-tests). All six jobs use the tagged commit even as development continues. Ordinary develop commits and pull requests do not start these builds. Successful jobs retain [verified CLI packages for seven days](.github/ci/README.md#artifact-policy). Signed-in GitHub readers can download them.

For versions containing the [GitHub release workflow](.github/ci/README.md#promotion-to-main), the owner's fast-forward of protected `main` to the exact tested tag commit authorizes publication. Two jobs verify the original packages before the workflow publishes the six CLI archives and their checksums on GitHub. It never rebuilds them or publishes to npm. The workflow at `v0.1.5` only verifies packages.

With repository write access, you can start a manual check for native Windows x64 and ARM64. Open **Actions → Verify Windows on develop → Run workflow** and select `develop`. The [Windows check](.github/workflows/windows-native.yml) includes CLI smoke tests. The separate [macOS and Windows check](.github/workflows/validate-platforms.yml) tests the CLI, command output, virtual disks and WATTLE shell. Both workflows run only on request for the current `develop` commit. [Check the result against the live branch](.github/ci/README.md#read-a-result) before using it.

For suites larger than 1,024 tests, set the host budget, for example `WATT_TEST_CASES=4608 target/debug/watt test main.watt`. See [compiler limits](bootstrap/README.md#limits-and-host-boundary).

Run `target/debug/watt --help` to find a command. Try `target/debug/watt help test` or `target/debug/watt disk put --help` for examples. The [CLI guide](docs/cli.md) walks through a safe first edit and shows how to use the output in scripts.

The local toolchain accepts [fixed-width SIMD](bootstrap/compatibility.md) in standard WAT syntax. The [vector example](tests/simd.watt.txt) keeps its test interface scalar. Run it with `target/debug/watt test tests/simd.watt.txt --suite tests/simd-suite.watt.txt`.

Native builds preserve instruction order by default. For deep, independent SIMD chains, try [instruction interleaving](docs/interleave.md) with `watt build program.wat --interleave=auto -o program.wasm`. Compare compilation and execution against `--interleave=off` on your target engine. Verified builds keep the original order.

Use [extended constant expressions](bootstrap/compatibility.md#extended-constant-expressions) in integer globals and segment offsets. Run `target/debug/watt run tests/extended-const-closed.wat.txt` to check wrapping arithmetic and initialization. It prints `42`. A separately deployed Studio or pinned compiler can have a different feature profile.

Use `return_call` for direct tail recursion and `return_call_indirect` for dispatch through a function table. The [tail-call example](tests/tail-calls.watt.txt) runs both forms for 20,000 steps. Try `target/debug/watt test tests/tail-calls.watt.txt`.

The [typed function reference profile](bootstrap/compatibility.md#typed-function-references) adds `call_ref` and `return_call_ref` to C0 and the guest compilers. In the [dispatch example](tests/typed-references/calls.wat.txt), the direct, table, typed and tail calls all return `42`. The deterministic profile runs typed calls on native Wasmtime with fuel enabled. WATT Studio's Wasmi interpreter cannot run them.

Build [GC](tests/gc/tree.wat.txt), [relaxed SIMD](tests/relaxed-simd/README.md) and [wide table](tests/memory64/README.md#table64-build-targets) modules as portable artifacts. For example, run `target/debug/watt build tests/gc/tree.wat.txt -o tree.wasm` to compile the tree fixture without instantiating it. A receiving host still checks its own execution policy.

On Linux with procfs, an authorized operator can compile a local `.wat` or `.watt` program in the C0 GC profile and run an import-free module’s `() -> i32` export in one command. See the [recursive struct and array example](docs/gc-native-operator.md#try-a-source-program-on-linux). The private companion also runs saved `.wasm` modules. Ordinary `watt`, WATTLE and WATT Studio keep GC execution disabled.

The [native C0 compiler](bootstrap/seed.md#c0-profile) and the [guest compiler](bootstrap/compatibility.md) preserve explicit custom sections in ordinary WAT and remap [branch hints](tests/branch-hints.md) when linking. Other well-formed WAT annotations act as whitespace. Use [`build --strip-custom`](docs/cli.md#omit-custom-sections-from-one-build) to omit all custom sections from one validated production module.

The native and self-hosted compilers can build [standard exception handlers](bootstrap/compatibility.md#exception-handling) for an external engine. Try `target/debug/watt build tests/exceptions.wat.txt -o target/exceptions.wasm`. For a local pure call or a prebuilt WASI Preview 1 command, use the [operator-authorized exception profile](docs/relaxed-simd-profile.md#standard-exception-operator-profile-watt-066). Ordinary execution, WATTLE and Studio decline these modules. On Linux, the separate [native thread pair](docs/threads.md#explicit-native-pair) can run two selected exports against one fixed shared memory.

C0, C1 and C3 can compile [shared memory and atomic instructions](docs/threads.md#candidate-compiler-check). Building a module grants no execution rights. The ordinary runtime still declines these modules.

## Use the CLI written in WATT

[**WATTLE**](bootstrap/mvp2.md) stands for **WATT Light Environment**. It’s the WebAssembly development environment where you can edit, build and test WATT programs, including the compiler itself. Run it locally or open [WATT Studio](https://studio.wattlang.site/) for a browser terminal and editor.

Both use the same [CLI written in WATT](bootstrap/shell.watt). It runs as `watt.wasm` and handles single commands and interactive shell input. The local Rust executable or Studio provides the runtime and virtual disk.

After building locally, create a fresh workspace and run the WATT CLI inside it.

```sh
scripts/workspace.sh --dir my-disk
target/debug/watt run --shell --disk my-disk watt.wasm -- run square.watt --invoke square 9
target/debug/watt run --shell --disk my-disk watt.wasm -- <<'COMMANDS'
mkdir demo
cd demo
cp ../square.watt main.watt
test main.watt
run main.watt square 9
exit
COMMANDS
```

Both calls to `square` return 81. In Studio, try `watt run main.watt --invoke square 9` on the starter file. The virtual shell and Studio also accept `watt run --invoke square main.watt 9`.

In WATTLE, omitting the export selects the same scalar call as `--invoke main`, including for saved binaries on `--disk`. The [native C0 runner](bootstrap/seed.md#c0-profile) expects a zero-argument function returning `i32`.

For larger workspaces, adjust the [disk budgets](bootstrap/mvp2.md#disk-budgets) in your host shell before opening the disk.

Run `scripts/wattle.sh issue-123 ../watt-123` to [create or reopen a worktree and start its WATTLE shell](docs/develop-toolchain.md#open-a-wattle-shell-in-a-git-worktree). For parallel work, give each agent a separate Git folder disk or [indexed image](bootstrap/mvp2.md#indexed-images). Use `watt disk migrate old.wdisk new.wdisk` to copy a portable image into an indexed one. The original stays intact.

To [develop the compiler in WATTLE](docs/develop-toolchain.md), try `watt --compiler next.wasm test main.watt` or activate a private toolset in Studio Settings. For parallel development, [create a separate Git worktree, WATTLE disk and MCP connection per ticket](docs/develop-toolchain.md#compare-two-tickets).

Type `help` in either shell for an overview, `help run` or `run -h` for one command and `watt --version` for the CLI version. Help works without running the command. Both shells support `patch`. Use the native Rust CLI for `prove` and `verify`. See [command support](studio/PORTABILITY.md).

### Check a file in either shell

Use Studio’s starter `main.watt`. In a new local shell session on the disk created above, run `cd demo` first.

```sh
watt fmt main.watt --check
watt doc main.watt
watt query main.watt --symbol square
watt review main.watt
watt index main.watt --json
watt lint main.watt --strict
watt lint main.watt --style
watt test main.watt
```

For a large typed build, the host can [configure compiler fuel and timeouts](bootstrap/mvp2.md#configure-host-command-budgets) without changing the project's source or its Wasm output.

Reuse typed builds and inline-test artifacts across native CLI invocations with the opt-in [local build cache](docs/cli.md#reuse-a-typed-build). The native CLI also supports a separate opt-in [passing test result cache](docs/cli.md#reuse-compiled-test-results) for compiled suites and targets. Use `--no-cache` to force a fresh run.

Check several files in one native CLI process with `watt lint --batch --strict -- first.watt second.watt`. Add `--json` before the separator for one report per line. The [batch command](bootstrap/source-tools.md#lint-several-files-from-the-native-cli) continues after a failed check and returns the highest file status.

Find repeated scalar code offline in the native CLI, WATTLE and Studio with `watt lint --duplicates first.watt second.watt --json`. Include shared libraries and their dependencies to compare calls through `import-source`. The [offline report](docs/architecture-review.md#find-repeated-code-offline) distinguishes exact copies from candidates that differ in constants.

To compare decisions across modules, [preview an architecture review](docs/architecture-review.md#review-a-selected-architecture) with `watt review --architecture ui.watt command.watt --json` in the native CLI, WATTLE or Studio. Configure the provider first. The local CLI needs an authorized MCP server. The virtual shell also needs `--allow-ai mcp --ai-command architecture`. In Studio, use your profile settings. Check the selected disk paths and destination before approving a model call. Ordinary `watt review FILE` stays offline.

Still writing a module that calls missing functions? Use `watt lint main.watt --style --source-only` or `watt doc main.watt --format tasks --source-only` to review that file in isolation. Run `watt check main.watt` to validate the complete program.

Use `fmt main.watt` to preview changes and `fmt main.watt --write` to save a validated edit. Read a function’s comments with `doc main.watt` or list outstanding tasks with `doc main.watt --format tasks`. In Studio, omit the filename to use the open file.

Use `query main.watt --symbol square` to inspect the function’s signature, tests and source locations as JSON. In Studio, `query` reads your unsaved editor text without saving it. The query checks macros and pipelines in the selected file and follows its `import-source` declarations, including nested imports. Symbols and locations refer to your original text. If a library fails during expansion or compilation, follow the highlighted import and check the library location in the message. For an error in a generated helper, look for `INVALID_SOURCE` at the call and `related` at the definition. Use `query --root src src/main.watt` to limit imports to `src`. Save a new file once before querying its imports. From a local terminal, try `printf '(module $draft)' | watt query draft.watt --stdin`. Try `repl :doc (module (func $price (result i32) i32.const 5))` to inspect a draft without saving it. See [source queries](bootstrap/source-tools.md#preview-a-precise-change) for selecting a single operand.

[`assert`](bootstrap/types.md#assertions) checks constant invariants during compilation and lowers dynamic function conditions to Wasm branches. Use `(runtime-assertions off)` in the entry module to omit eligible dynamic checks from production builds.

Use `query FILE --type NAME` to see a record’s size, alignment, field offsets and original source spans in the CLI, WATTLE or Studio. See [record layout queries](bootstrap/source-tools.md#inspect-a-record-layout).

In the native CLI, use `query FILE --parameter-hints` to see which parameters receive the literals in a folded call. The native language server shows the same names as editor inlay hints. Use `fmt FILE --parameter-hints` for a comment preview. See [parameter hints](bootstrap/source-tools.md#show-call-parameter-names).

Use `patch main.watt edit.patch.json` to preview a [field edit](bootstrap/source-tools.md#preview-a-precise-change) in the CLI, virtual shell or Studio. Get the revision and field IDs from `query`. Add `--write` to save a checked edit, then run `test main.watt` to check its behavior.

Run `lsp` in the virtual shell to inspect unsaved documents over standard input. You can set separate [header and body limits](bootstrap/source-tools.md#portable-language-server) on the host. Studio accepts a [framed session](bootstrap/source-tools.md#portable-language-server) in one shell request. Both use the same WATT editor to hold unsaved documents, check versions and route requests for hover, document symbols, formatting and `watt/query`. Hover over a call target to see its signature and documentation. Use `watt/patch` to compile a proposed edit and preview the diff without changing the open document. For a saved project, open the entry under `file:///home/`. Imports use open edits first and fall back to the virtual disk. Compiler errors and lint warnings appear as you edit. A broken import points to the declaration in your file. For an unknown instruction in a macro, follow the link from the call to its definition. The [native language server](bootstrap/source-tools.md#native-language-server) also uses unsaved edits to existing imported files in your workspace.

To write a custom editor, start with [edit.watt](examples/source/edit.watt) and the [tool interface](bootstrap/source-tools.md#write-a-tool-in-watt). Editors can find a field by ID or by a unique `query --select` expression. In Studio or the virtual shell, preview changes with `tool edit.wasm main.wat`. Add `--write` to save a validated edit. Use `--disk demo.wdisk` to read both files and save changes inside a named disk.

Try `expand main.watt` in the virtual shell or Studio to inspect private macro calls and pipelines. The command checks nested source imports and prints only the selected module. Add `--json` for the [source map](bootstrap/source-tools.md#inspect-expansion). Use `expand main.watt --unfused` to keep filtering, mapping and reduction separate when a stage has side effects or can trap.

Use [`review main.watt`](bootstrap/source-tools.md#review-test-changes) to inspect test declarations, coverage requirements and benchmarks without running the program. The native CLI can also review contracts. Both MCP servers allow `query` and `review` with read access. Studio’s read-only connections also allow sandboxed builds, tests and runs. The local MCP server requires a separate execution grant.

Run `index` in either shell to list saved sources and their SHA-256 digests. For a [checked index](bootstrap/agent.md#index-saved-sources), name the files and every imported source. Try `index main.watt math.watt --json`. The report includes full source text, symbols and test rules. It stays local to the workspace and needs no model key.

Run `lint --strict` to check parameter and return annotations, unused locals and redundant additions. Run [`lint --style`](bootstrap/source-tools.md#check-documentation-and-inline-tests) separately to find missing function descriptions and inline tests. Add `--json` for source locations and the number of omitted warnings. [Adjust the display limit](bootstrap/source-tools.md#limit-lint-output) to see more than 100 warnings.

In the native CLI, WATTLE and WATT Studio, `watt lint FILE` can suggest [trying SIMD interleaving](docs/interleave.md#review-a-source-window) with the advisory code `SIMD_INTERLEAVE`. The suggestion leaves the strict verdict and the program unchanged. Use the native CLI to compare builds with `--interleave=off` and `--interleave=auto`.

Run [`watt lint FILE --simd-hints`](bootstrap/source-tools.md#review-simd-opportunities) to review vectorization opportunities. Each suggestion ends with the original UTF-8 byte range `[start,end)`. Add `--json` to read those offsets in `span.start` and `span.end`.

## Copy a working example

In Studio, open **Library** and select **watt/examples/link/**. Copy the folder and run `main.watt`. It imports a function from a sibling directory and returns 8.

The CLI bundles the source library from its build for offline use. The [live Studio catalog](https://studio.wattlang.site/library.json) can correspond to a different revision. From the repository root, try the following in a fresh directory.

```sh
watt="$PWD/target/debug/watt"
mkdir demo && cd demo
"$watt" library projects watt
"$watt" library search square
"$watt" library install watt/examples/link
"$watt" run watt/examples/link/src/main.watt
cd ..
```

Install an entire project with `watt library install watt/bootstrap` to read the compiler, shell, file tools, formatter, linter and [library command](bootstrap/library.watt). In Studio and the virtual shell, use the same commands to install under `/home` from any working directory. If any file already exists, the entire import is cancelled. Run `disk list --json` to see files across the mount or `disk cat /home/watt/bootstrap/shell.watt` to read the installed shell. Use `disk snapshot` for JSON containing every saved WAT and WATT source and a revision token. The output may include private code.

Try a [WASI command](bootstrap/mvp2.md#run-a-wasi-command) in either shell from `/home`. This example prints `Hello world!`. The command receives standard streams and no disk access.

```sh
library install watt/examples/hello-wasi.wat
cd /home
build watt/examples/hello-wasi.wat hello.wasm
run --wasi hello.wasm
```

To run a saved program without granting file access, use `run --disk sandbox math.wasm`. Replay its tests with `test --disk sandbox suite.wasm --target math.wasm`. Both files come from the selected disk.

To read documentation from a second file in Studio or the virtual shell, use `doc main.watt --external docs.watt`. Add `--format tasks` for the combined task list or `--json` for a structured report. The [source tool](bootstrap/source-tools.md#resolve-external-declarations-in-watt) checks signatures and reports conflicting comments with both locations. Use `lint` with the same options to include code warnings.

To limit source imports in Studio or the virtual shell, use `build src/main.watt --root src -o app.wasm`. The entry and its dependencies must be inside `src`. [The same option](bootstrap/mvp2.md#limit-source-imports) works with `check`, `run`, `doc`, `lint` and `fmt --write` on source files. Formatting previews and `fmt --check` inspect only the text.

To share one folder, use `mkdir project` and then `run --wasi --root project hello.wasm`. The program runs from your workspace and sees only the contents of `project` at `/home`. It can create or replace files there. Changes are saved only on success.

To grant a WASI command access to one disk, put the program and its inputs on that disk. Try `disk create sandbox.wdisk hello.wasm` followed by `run --wasi --disk sandbox.wdisk hello.wasm`. The program can read and replace files on the selected disk. Changes are saved only if it exits successfully. Use `--disk /home` only for programs you trust with your whole workspace.

Run `disk create demo.wdisk main.watt` in either shell to pack saved files into a new portable disk image. Studio also offers the image for download. Use different filenames for files from different folders. The image stores each file at its root.

Inspect the saved image with `disk list demo.wdisk --json`, read a file with `disk cat demo.wdisk main.watt`, or print its source snapshot with `disk snapshot demo.wdisk`. The same commands accept a directory disk. Each read leaves your working directory unchanged.

To add a copy under a different name, preview `disk put demo.wdisk src/main.watt main.watt --dry-run`. Check the destination and byte counts. Apply it with `disk put demo.wdisk src/main.watt main.watt --revision TOKEN`, replacing `TOKEN` with the printed revision. Read the result with `disk cat demo.wdisk src/main.watt`.

For an editable directory disk, run `disk create --dir demo main.watt`, then `cd demo/files`. Run `test main.watt` there. The shell keeps the original file in place.

To copy a saved file in either shell, preview the destination first with `disk put draft.watt main.watt --dry-run`. Check the byte counts. Then use `disk put draft.watt main.watt --revision TOKEN` with the printed token. The command refuses the copy if the disk has changed. See the [Studio guide](studio/README.md#source-library) for project names and virtual disks.

## Catch mixed-up IDs

A user ID and a file ID can both fit in an `i32`. Declare them as distinct types to catch a mix-up before running your program.

```watt
(module
  (distinct $UserId i32)
  (distinct $FileId i32)
  (func $get (param $id $UserId))
  (func $caller (local $user $UserId)
    local.get $user
    call $get))
```

Save this as `ids.watt` and run `target/debug/watt check ids.watt`. Change the local's type to `$FileId` and check again. The call now fails with `TYPE_MISMATCH`. Both types still compile to plain `i32`.

Try `target/debug/watt test examples/types/records.watt` for a memory example. The [types and memory guide](bootstrap/types.md) covers interfaces, generics, natural and fixed record layouts, and immutable values.

## Reuse a test suite

Build the production module and its tests separately. Run the tests against the original and an [alternative implementation](examples/square/b.wat).

```sh
watt=target/debug/watt
src=examples/square/square.watt
"$watt" build "$src" -o target/square.wasm
"$watt" test --emit-wasm "$src" -o target/tests.wasm --report target/tests.json
"$watt" test target/tests.wasm --target target/square.wasm
"$watt" test target/tests.wasm --target examples/square/b.wat
```

Both runs pass. The [JSON report](bootstrap/seed.md#build-c0) records the inputs, expected values, source locations and hashes of the suite and original implementation.

In [Studio](https://studio.wattlang.site/) or the [virtual shell](bootstrap/mvp2.md), produce both files and run the tests in one command. With a tested `main.watt`, try the following.

```sh
test main.watt app.wasm tests.wasm report.json
test tests.wasm --target app.wasm
```

The first command compiles the source once. The second runs the saved Wasm pair without recompiling the source. To save only the suite, use `test --emit-wasm main.watt -o tests.wasm`.

You can also keep tests in their own file. From `/home` in either shell, copy the [addition example](examples/agent) and run its two tests.

```sh
library install watt/examples/agent
cd /home/watt/examples/agent
test checks.watt --impl math.watt
```

Try changing `i32.add` to `i32.sub` in `math.watt`. Run the same command to see both tests fail. The [guest test format](bootstrap/compatibility.md#combined-tests) supports integers, floating-point values and expected Wasm traps.

To run the tests in a module **and** the separate file, use `test math.watt --suite checks.watt`. Try it with Studio’s starter module from the same directory.

```sh
test /home/add.watt --suite checks.watt
```

You should see three passing tests with an unmodified starter file. Identical cases run once. Conflicting expectations stop the build.

## Test a boundary case

Give a case a name so you can recognize it in the output. This test passes only when division by zero raises the expected Wasm trap.

```watt
(test $zero (args 8 0) (expect (trap integer-divide-by-zero)))
```

Try the [complete example](examples/contracts/numbers.watt) in Studio. It uses ordinary tests with expected values and traps. It has no `requires` or `ensures` clauses. From `/home`, run `library install watt/examples/contracts/numbers.watt`, then `test /home/watt/examples/contracts/numbers.watt`. Look for `PASS test_div@zero`. Change the second argument to `1` and save. The division now returns normally and the test fails.

## See which lines ran

In [Studio](https://studio.wattlang.site/), try `test /home/main.watt --coverage`. The starter tests call `square` but skip `main`. The result lists line 10 as missing. Add `(test (args) (expect 144))` inside `main` before its call, save and try again. Both lines should now be covered.

The same option works in the virtual shell and the native CLI. Try `watt test examples/types/branches.watt --coverage` in the repository. The WATT compiler builds a separate [instrumented copy](bootstrap/compatibility.md#line-coverage). The runner checks that the original and the copy agree on every test.

To require full coverage, put `;; @coverage lines >= 100%` on its own line in the source. Run `test main.watt` in Studio or the virtual shell. The [clamp example](bootstrap/contracts.md#enforce-line-coverage-offline) shows how one extra test reaches a missing branch. A saved suite keeps the minimum. Replay it with the source, for example `test cases.wasm --target main.watt`.

## Catch a faulty implementation

Use the native Rust compiler (C0) for `requires`, `ensures`, `effects` and `property` declarations. The self-hosted WATT compiler supports ordinary tests and line coverage but cannot compile these declarations.

The [percentage tests](examples/contracts/percentage-tests.watt) generate inputs from seed 42 and compute the expected answers independently. Run the same suite twice with the native CLI.

```sh
watt=target/debug/watt
dir=examples/contracts
"$watt" test "$dir/percentage-tests.watt" --impl "$dir/percentage.watt"
"$watt" test "$dir/percentage-tests.watt" --impl "$dir/faulty.watt" --report target/failure.json
```

The first run passes. The second exits 1 and saves the failing inputs. See [contracts and generated tests](bootstrap/contracts.md) to replay failures, check effects and enforce line coverage offline.

## Prove an identity for every i32 input

The [identity function](examples/proof/identity.wat) adds zero. Its [contract](examples/proof/identity-spec.watt) requires the original input back. Generate a certificate and check the final Wasm before writing it.

```sh
watt=target/debug/watt
src=examples/proof/identity.wat
spec=examples/proof/identity-spec.watt
"$watt" prove "$src" --claims "$spec" -o target/identity.cert
"$watt" build "$src" --claims "$spec" --require-verified --certificate target/identity.cert -o target/identity.wasm
```

Look for `wasm identity proved`. The [offline proof guide](bootstrap/proof.md) shows how adding one invalidates the certificate and gives a counterexample. The native checker covers a small, stateless i32 subset. An unsupported or open claim is `unknown`. A checked counterexample can disprove a claim. A verified build requires a certificate for the final Wasm.

## Measure a function

Run the [square benchmark](examples/measure/square.watt), then profile a [function that grows memory by one page](examples/measure/profile.watt) before starting a million-iteration loop.

```sh
target/debug/watt bench examples/measure/square.watt --report target/bench.json
target/debug/watt profile examples/measure/profile.watt --report target/profile.json --pprof target/profile.pb
```

The native CLI, local WATTLE and Studio built from this checkout accept [one profile argument per parameter](docs/measurement-values.md). Try `target/debug/watt profile tests/measurement-args.wat.txt --invoke sum --arg 42 --arg -1 --json` in the checkout. Its signed i64 result is 41, reported as `0x0000000000000029`.

Use `watt profile app.wasm --json` to inspect a compiled binary by instruction offset. For source lines, profile the original WATT file. See [profiling budgets](bootstrap/measure.md#profile-typed-source-and-binaries).

For each benchmark case, WATT checks the fixture (42² or 43²) before timing that case’s batches of varied inputs. The profile shows which lines ran a million times and where memory grew by one page. With Go’s pprof installed, run `go tool pprof -top -lines target/profile.pb`. The [measurement guide](bootstrap/measure.md) shows how to compare implementations and inspect memory growth.

The native CLI also measures [fixed numeric tuples](bootstrap/measure.md#repeat-a-fixed-input-in-the-native-cli). Try `target/debug/watt bench tests/measurement-args.wat.txt --suite tests/measurement-bench.wat.txt --iterations 2 --samples 1 --json` to see the two signed inputs and the exact 64-bit sums.

In Studio or the virtual shell, run `library install watt/examples/measure` from `/home`, then `bench /home/watt/examples/measure/square.watt --json`. You can [save and replay a Wasm harness](bootstrap/measure.md#save-a-harness-in-studio-or-the-virtual-shell) with the same workload in either shell. If the clock does not advance, Studio reports missing timings for v1 benchmarks and any requested time limit fails. It rejects fixed or mixed v2 measurements with a stalled sample. [Compare runs or recheck a limit](bootstrap/measure.md#recheck-or-compare-in-either-shell) with `bench --baseline` or `bench --recheck`. Run `profile main.watt --no-sampling --json` on a closed program exporting a zero-argument `main` returning i32. Both shells show [instruction counts and memory growth](bootstrap/measure.md#portable-instruction-counters). Omit `--json` for terminal rows showing hits and pages added per instruction. Omit `--no-sampling` to request stack samples. Check `cpu.samples` before interpreting sampled costs. The JSON report identifies the original and instrumented binaries by SHA-256. Add `--report counts.json` to save a successful run or `--root DIR` to restrict source lookup. Add [`--pprof counts.pb`](bootstrap/measure.md#export-a-counter-profile) for a binary profile. Source profiles show [file, line and byte column](bootstrap/measure.md#guest-source-map) for mapped instructions, including generated bounds checks. The local virtual shell samples CPU stacks by default. Both shells time the original and instrumented runs when the clock advances. Studio samples direct and indirect calls at interpreter pauses when the clock advances. See [sampling limits](bootstrap/measure.md#studio-stack-sampling). The WATT measurement module can [add counters to a private Wasm copy](bootstrap/measure.md#portable-instruction-counters) and [encode pprof reports](bootstrap/measure.md#portable-pprof-encoder).

## Read and edit source

Generate documentation from [a function with an inline test](examples/source/docs.watt), check its parameter names and try an expression.

```sh
watt=target/debug/watt
"$watt" doc examples/source/docs.watt
"$watt" lint examples/source/docs.watt --strict
printf '%s\n' '(i32.add (i32.const 5) (i32.const 3))' | "$watt" repl
```

The REPL returns `8` in the JSON `value` field. Try the same expression in [Studio](https://studio.wattlang.site/) or the [virtual shell](bootstrap/mvp2.md) with `repl (i32.add (i32.const 5) (i32.const 3))`. Type `repl` on its own for a session, then `:quit` to leave. You can annotate a calculation with `;;` or name a local with spaces. Try the [one-line examples](bootstrap/source-tools.md#evaluate-a-line).

Change `@param cents` to `@param missing` in a copy of the example. The linter points to `missing` with `UNKNOWN_DOC_PARAM`. The program and its test still compile to the same bytes.

The [source tools guide](bootstrap/source-tools.md) shows how to format a file, connect an editor and preview a patch from a WATT program.

To check WATT's own compiler, shell, file tools and examples, build the debug CLI and run `node scripts/check-watt.cjs` with Node.js 24. See [which tests run and how coverage is measured](bootstrap/source-tools.md#check-the-repository).

## Preview a program in Studio

In the [Studio terminal](https://studio.wattlang.site/), configure your optional API key and try either command with the starter files.

```sh
watt generate "Double an i32 and test it" --output double.watt
watt optimize main.watt
```

Review the selected files before confirming. Studio runs the tests and shows a draft for you to save or discard. An optimization must pass the original tests. The byte counts compare module sizes. Use a benchmark to measure speed.

The default is one request. To let the model correct a rejected draft, use `watt optimize main.watt --iterations 2 --session work.json`. Read [how to resume](bootstrap/ai.md#retry-a-rejected-draft) before increasing the limit. Each model call can incur charges.

The [virtual shell](bootstrap/ai.md#preview-a-tested-program) supports the same commands. To inspect a request without a key, start the local shell with `--allow-ai echo --ai-command generate` or `--allow-ai echo --ai-command optimize`.

## Preview an agent edit offline

With Node.js 24, try the optional coding agent using a scripted response. The [local library](examples/agent/math.watt) already implements addition.

```sh
target/debug/watt generate "Reuse add" --root examples/agent \
  --use math.watt --suite checks.watt --output answer.watt --mock reuse.json
```

Look for `import-source` and `Preview passed`. WATT checks two sums against [independent tests](examples/agent/checks.watt). The preview needs no key and leaves the project unchanged. To use your ChatGPT login, run `codex login` and replace `--mock reuse.json` with `--provider codex`. Both `generate` and `optimize` can ask for a new draft when checks fail. The [agent guide](bootstrap/agent.md) covers permissions, limits and saving an edit.

The host can [set provider deadlines, response sizes and output budgets](bootstrap/ai.md#local-provider-limits). Use `--provider openai` for the OpenAI API or a [configured compatible server](bootstrap/ai.md#configure-an-openai-compatible-server). Live providers receive selected sources and checks and can consume quota.

## Connect an external coding agent

Give an MCP client access to a [private WATT workspace](bootstrap/mcp.md). The host can [configure timeouts, message sizes and session limits](bootstrap/mcp.md#configure-the-local-mcp-host). With Node.js 24 and a local build, create a new disk and start a read-only server over standard input and output.

```sh
scripts/workspace.sh --dir mcp-disk
node scripts/mcp/server.cjs --disk mcp-disk
```

Add `--write` to allow a client to preview and apply checked edits. The client controls approval. Grant `--execute` separately for builds, tests and pure runs. These tools need no model API key.

## Ask about unfinished code

In Studio, try `explain main.watt --lines 2-7 --question "How does square work?"`. Review the file, lines and model before confirming. This requires [your optional API key](studio/README.md#optional-openai-settings).

To see exactly what the [virtual shell](bootstrap/ai.md#explain-selected-lines) would send, use the offline echo provider with a development disk. The command prints the prompt without contacting a model.

```sh
target/debug/watt run --shell --disk my-disk --allow-ai echo --ai-command explain \
  watt.wasm -- explain src/main.watt --lines 2-5 --question "Where does add come from?"
```

For the native CLI, [enable explanations on a loopback HTTP MCP server](bootstrap/mcp.md#explain-code-without-compiling-it) and configure `WATT_MCP_PORT` and `WATT_MCP_TOKEN` on the host. Ask about selected lines on the server’s disk. The command works even when the file cannot compile.

```sh
target/debug/watt explain src/main.watt --lines 2-5 --question "Where does add come from?"
```

WATT sends the excerpt and question to the configured provider. It leaves the source alone. The server owner can choose a Codex login, the OpenAI API, a compatible server or a local echo for testing.

Wasm programs can also [ask for text through the host](bootstrap/ai.md). To try the buffer exchange offline, run the [example](examples/ask.watt).

```sh
target/debug/watt build examples/ask.watt -o target/ask.wasm
printf 'Hello\n' | target/debug/watt run --wasi --allow-ai echo target/ask.wasm
```

Expect `Hello`. The program gets one request. Credentials stay on the host.

## Explore the tools

- **Write clear WATT.** The [writing guide](docs/writing-watt.md) shows how to choose types, name bindings and document memory ownership.
- **Link files.** Run `target/debug/watt run examples/link/src/main.watt`. The [example](examples/link/src/main.watt) imports a local function and prints `8`.
- **Build WATT with WATT.** The [Rust seed](bootstrap/seed.md) builds the first [WATT compiler](bootstrap/compiler.watt). Run [the bootstrap check](bootstrap/README.md#reproduce-the-fixed-point) to verify that two successive self-builds produce identical bytes.
- **Work offline.** The [workspace guide](bootstrap/mvp2.md) shows how to run the shell, compiler and tests on a disk image or ordinary files tracked by Git.
- **Check compatibility.** The [feature guide](bootstrap/compatibility.md) lists supported WAT forms and limits.

WATT is experimental. Check [what this checkout supports](bootstrap/milestones.md). The [WebAssembly feature checks](docs/wasm-features.md) describe the baseline and how to verify planned extensions. In a full Git checkout, the [implementation plan](PLAN.md) lists remaining commitments, the [backlog](BACKLOG.md) collects proposals awaiting a decision and the [changelog](CHANGELOG.md) records verified results. The [public roadmap](https://wattlang.site/docs/mvp) describes the longer-term milestones.

## Feedback

We welcome bug reports and improvement proposals through [GitHub Issues](https://github.com/sendanor/watt/issues). The WATT development team handles all implementation. We do not accept external code or pull requests. See [Contributing to WATT](CONTRIBUTING.md) for how to share an idea, including one you have tried in your own fork.

## License

The WATT toolchain, examples and source library use the [MIT license](LICENSE). Sendanor licenses the [Studio application](studio/) under [FSL-1.1-MIT](studio/LICENSE.md). Each Studio version becomes available under MIT two years after its release.

© 2026 Sendanor
