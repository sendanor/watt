# WATTLE — WATT Light Environment

WATTLE is the WebAssembly development environment for WATT. Its name plays on the sound of “rattle” and the connection between watts and light. “Light” also describes the design goal of a fast, lightweight environment. The same WATT shell runs locally and in [WATT Studio](https://studio.wattlang.site/).

The [MVP 2 roadmap](https://wattlang.site/docs/mvp) describes an offline workspace. The trusted host supplies Wasm execution, standard streams, file operations and an explicit module loader. The [compiler](compiler.watt) resolves and links source imports. The [shell](shell.watt) parses commands, builds programs and orchestrates tests. The [file utilities](tools.watt) list, display and copy files. The [source utilities](source.watt) format files and check style. The [library command](library.watt) searches the public source catalog and installs files or folders. Each runs as a WATT program.

## Shared CLI and shell

[The CLI](shell.watt) is written in WATT. The workspace builder installs the same guest bytes as `watt.wasm` and `shell.wasm`. The latter name keeps older commands working. [Studio](../studio/README.md) runs the same guest with a different host. Each host supplies the disk, stream operations, a module loader and a set of permitted services.

The WATT CLI handles command input, quoting, help, dispatch and the sequence of compiler and test launches. Running it requires the WATT host imports below in addition to WASI Preview 1. The native Rust CLI has its own parser and supports a wider set of developer tools.

## Start a workspace

Build the host with `cargo build --locked`. Choose a new path in a trusted directory. Use a location outside `target/` for work that should survive `cargo clean`.

```sh
scripts/workspace.sh --dir my-disk
target/debug/watt run --shell --disk my-disk watt.wasm -- <<'COMMANDS'
ls
cat src/main.watt
test src/main.watt linked.wasm tests.wasm tests.json
run linked.wasm
build hello-wasi.wat hello.wasm
exec hello.wasm
exit
COMMANDS
```

Look for `PASS test_main (1)`, `8` and `Hello world!`. Edit `my-disk/files/src/main.watt` directly between commands. Run the same shell again to use the edited source. To use one binary image instead, create it with `scripts/workspace.sh my-disk.wdisk` and pass that path to `--disk`.

Without arguments after `--`, the shell reads standard input until EOF or `exit`. Each line contains an optional `watt` prefix, a command and its arguments. Single and double quotes preserve spaces. An unclosed quote fails the command. The shell performs no variable expansion, command substitution or pipelines. To execute a single command, supply its arguments after `--`.

For `fmt`, `doc`, `lint`, `query` and `review`, options may precede or follow the file. Omit the file to check `main.watt` in the working directory or the open file in Studio. For example, `lint --strict` fails if the file triggers a warning.

Development disks include the [editor session module](source-tools.md#portable-field-sessions) as `editor.wasm`. It has no imports or filesystem grant. Each session belongs to one source snapshot.

Mode 3 accepts `lsp` without operands. Each session instantiates the bundled WATT editor independently. The host copies each header line, including its line ending, to offset 65536 and calls `header(size: i32) -> i32`. The WATT editor keeps the pending length in the session. Zero requests another line, a positive result gives the body size after the blank line, and -1 rejects the session. The host limits cumulative header reads to 8192 bytes by default. The editor accepts a single line up to the transfer page size (65536 bytes). The host checks [both frame budgets](source-tools.md#portable-language-server) before reading JSON. For replies, `envelope(action: i32, failed: i32) -> i32` returns a 256-byte record address. An order byte precedes three NUL-terminated UTF-8 fragments. Use the action from `request` and set failed to one for errors or zero for success. Insert the JSON-encoded request ID and payload between fragments, ID first for order zero and payload first for order one. Initialization uses an empty second insert. Diagnostics use the encoded URI and diagnostics array instead. Error payloads are encoded message strings. The editor supplies the protocol version, capabilities and error codes. The host checks the total length and writes the five slices in order without copying them into guest memory.

`reply(size: i32) -> i32` takes the serialized body length in bytes and returns the first byte of a header ending just before offset 65568. The host writes that range followed by the body.

The host instantiates the same import-free editor a second time for request decoding. This keeps the input apart from open documents, even when both use their full 8 MiB quotas. The decoder shares no memory with the session. Its session budget is one billion fuel units. The host checks UTF-8 and writes each complete frame body at 196608. Call `decode(size: i32) -> i32` before reading any fields. A malformed message traps and ends the session before dispatch. The decoder checks JSON syntax, including ignored subtrees, escapes and surrogate pairs. At most 127 containers may be nested. Later duplicate keys replace earlier ones, including all fields of a replaced parent.

Read ten eight-byte records starting at 12000. The decoder unescapes text directly in the frame and combines UTF-16 surrogate pairs into UTF-8. Replacements never extend past the original escape. The adapter borrows the resulting slices only until the next decode.

| Slot | Field | Little-endian representation |
| --- | --- | --- |
| 0, 8 | Request ID, patch | Raw JSON byte address and length, both i32 |
| 1, 2, 4, 5, 9 | Method, URI, open text, final replacement text, selector | Decoded UTF-8 byte address and length, both i32 |
| 3 | Version | Signed i64 |
| 6, 7 | Line, character | Unsigned i64 |

A zero address means absent. Empty strings have a nonzero address. Check the i32 flags at 12100 before using numbers. Bits 1, 4 and 5 indicate a valid version, line and character respectively. The decoder rejects out-of-range values, negative zero, fractions and exponents as integer fields. The host checks slice bounds against the current frame and deserializes the ID and patch as JSON.

The return value is -2 for absent or non-array changes, -1 for a rejected batch, zero for an empty batch or the one-based index of the last full replacement. Only use the replacement after successful routing. The decoder applies `change(offset, count) -> i32` while visiting the array. This helper accepts up to 65536 change shapes at 65536, one byte each. Bit 0 indicates a non-null range and bit 1 a string text field. An invalid entry rejects the whole batch.

Stage the decoded method at 65536 in the session instance. The editor's `request(size, flags, handle, newVersion, selected) -> i32` replaces the earlier `route` export. Version is signed i64. All other arguments are i32. Flag bits 0 through 6 report a non-null ID, signed integer version, string open text, change array, unsigned line, unsigned character and absent or non-string method respectively. Request errors -2 through -13 select NUL-terminated messages at `11520 + 32 * (-status - 2)`. A zero handle denotes a closed document. The editor checks the version stored in the active record. A positive result selects the corresponding one-based method in the editor table. Method 11 requests a read-only `watt/patch` preview. The adapter calls the editor export `preview(planned, stale, compiled)` with three i32 booleans. Only result 1 authorizes returning a checked preview. Results 0, -1 and -2 indicate planner rejection, a stale revision and a failed source check respectively. The source tool plans the edit against the open buffer and the active compiler checks it with reachable dependencies. Open documents override saved sources. A saved entry may use its virtual disk snapshot for unopened dependencies. The [session workspace](source-tools.md#portable-language-server) is a temporary overlay of up to 64 sources per compilation. No URI grants disk access. Zero suppresses a reply. Negative results signal early exit or a protocol error. Headers are limited to 8 KiB, messages and aggregate document storage to 8 MiB each, and open documents to 256.

The WATT editor indexes URIs by their exact spelling. The editor owns 256 records of 24 bytes each starting at offset 16384. Each holds a little-endian i32 body pointer, body length and URI length, an i32 lookup progress counter and an i64 version. A zero pointer marks an unused record. The editor packs each UTF-8 body followed by its URI from offset 196608 in the memory used for field transactions in separate instances.

`reserve(handle, uriBytes, textBytes, version)` accepts three i32 values and an i64. A zero handle allocates a record. A positive return value identifies its address. Results -1 and -2 reject a full table or an excessive byte count before mutation. The host immediately copies the decoded text and URI into the reserved range or discards the session on failure. `close(handle)` frees a record and compacts the remaining bodies. Handles stay stable until close. Body addresses must be read again after every mutation. No handle crosses the JSON-RPC boundary.

`lookup(total, offset) -> i32` compares exact URI bytes. Starting at offset zero, copy up to 65536 bytes of the key to address 65536 and call once per chunk, including one call for an empty key. Both arguments count bytes as i32 values. Fill each chunk except the last. Finish the sequence before another lookup or mutation. Only a complete match returns a positive handle. Intermediate calls and misses return zero.

For symbols, diagnostics and formatting, `position(handle: i32, offset: i32) -> i64` converts a zero-based byte offset to a zero-based UTF-16 position. The high word holds the line and the low word holds the character. Offsets past EOF clamp to the end. An offset inside a UTF-8 scalar rounds down to its start. The editor reuses the last position for ordered lookups in the same open body. Always reserve before changing text, even when the new byte length matches.

The trusted editor exports `item(action, handle, start, end, relatedStart, relatedEnd, codeBytes) -> i32`. Arguments are i32 and spans are zero-based, half-open byte ranges. Use -1 for an absent related start. Stage the first page of the diagnostic code at 65536 and pass its full byte length. The editor checks the exact code before reusing that address for the output. The return value counts bytes in a record of at most 512 bytes. Read it before the next editor operation.

| Action | Record | JSON values inserted at successive byte-1 markers |
| --- | --- | --- |
| 4 | Diagnostic, optionally with a related location | Code, message, then URI when related |
| -4 | Failed source snapshot at the start of the document | Message |
| 7 | Function symbol with matching selection and declaration ranges | Name |
| 9 | Whole-document replacement | Formatted source |

Only record bytes are scanned for markers. Insertions are separately JSON-encoded and may exceed the transfer page. The adapter rejects invalid UTF-8, missing or surplus markers and item arrays over 8 MiB before writing the frame. This bounds repeated URI expansion across related diagnostics.

For hover, the WATT editor's `cursor(handle, line, character)` converts UTF-16 coordinates to a one-based byte position. The internal `source.wasm query FILE --hover POSITION` request returns a snapshot with zero or one symbol. The editor uses `source.wasm query FILE --hover-text POSITION` to request the final JSON payload directly. The WATT source tool formats the effective function signature and documentation values in declaration order. It returns `null` for a miss. Once the request fields have been consumed, the host reuses the isolated decoder's input at 196608 for the UTF-8 reply. Call `hover(size: i32) -> i32` with at most 8 MiB. The WATT decoder accepts only `null` (returns -1) or one `contents` object with exactly one `kind` of `plaintext` and one string `value`, in either order. For text it returns the decoded byte count at 196608. Action 10 supplies the plaintext response template and the host inserts only the JSON-encoded text. A null result uses the ordinary envelope. A malformed reply traps in the decoder and fails that request without changing open documents.

Mode 0 accepts `source.wasm tool SOURCE PROGRAM WRITE FORMAT [DISK]`. The host queries the saved source and runs PROGRAM against its fields. A selector lookup runs the WATT source tool against the same single-file snapshot and checks the revision before handing the field ID to the session. Only the resulting proposal enters the patch workflow. The program has no disk or WASI imports.

Mode 0 accepts `source.wasm patch SOURCE REQUEST WRITE FORMAT`. WRITE is empty or `--write`. FORMAT is empty or `--json`. The host runs `source.wasm patch-plan SOURCE REQUEST [--json]` with just the two saved inputs and no write grant. The first output line is a JSON string containing the candidate. The remaining bytes are the preview. The host prepares the candidate and reachable imports as for a saved query, validates on a disposable disk and releases the preview only after successful compilation. Only WRITE authorizes replacing SOURCE in the current transaction. The patch file, temporary artifacts and imports are never published as part of the edit.

Mode 0 accepts `source.wasm expand FILE ROOT FORMAT` for fused pipelines and `source.wasm staged FILE ROOT FORMAT` for `--unfused`. An empty ROOT uses the disk source set. FORMAT is empty for text or `--json` for the complete record. The source guest reads the entry in isolation with `expand FILE` or `staged FILE` and returns JSON containing `text` and `origins`. For entries with source imports, the guest prefixes this JSON with the same newline-terminated `D` header as `query-input` below. The host strips the header, prepares the listed dependencies recursively and compiles the result in a temporary source snapshot. Only the entry text or its JSON record reaches the caller. Diagnostic replays omit the header. On rejection it repeats the same source operation with the bounded compiler message as a final argument. The guest uses the original input to reconstruct the map and report call and definition locations. No writes or executable artifacts escape the snapshot.

For a [draft query](source-tools.md#inspect-an-unsaved-buffer), use a single-command invocation when piping source. In Studio, the Worker checks the revision and the single read-only launch before requesting the current draft.

For single-file JSON lint, the shell passes `lint` as the first rendering option to `inspect2`. The checked renderer keeps the original symbols and returns status 1 with an `INVALID_SOURCE` diagnostic on compiler rejection, even without `--strict`. External documentation and style checks retain their separate validation paths.

Mode 0 accepts `source.wasm inspect2 FILE ROOT STREAM [OPTIONS...]` for JSON queries. An empty ROOT grants the current disk's source files. A named directory confines both the entry and its imports. STREAM is empty for a saved file or `--stdin` for a draft. The host overlays the prepared text on a disposable compiler snapshot, builds once after successful preparation and discards all writes. It never runs the result. The renderer receives only the selected source and `source.wasm checked-query FILE MESSAGE [OPTIONS...]`. For a new draft the compiler sees only that file. The renderer receives `isolated-query` in place of `checked-query` and reports a workspace requirement for source imports. MESSAGE is empty on success. A rejected build supplies a diagnostic of at most 1024 bytes with a generic fallback. A linked token error can end with a second line giving the entry import location. The renderer reads the final location only when the file matches the entry. Older `inspect` requests skip preparation so existing disks can use their pinned tools. For `inspect2`, the source guest prepares the compiler input with `query-input FILE` or `isolated-input FILE` for a new file. Both see only the selected source. For a saved entry, preparation may prefix its result with `D`, a JSON array of relative source import names and a newline. For example, `D["lib.watt"]` followed by a newline and no body keeps the original entry and requests preparation of `lib.watt`. The host walks these lists breadth first on the scoped snapshot, calling `dependency-input FILE` with one file at a time and the same response format. It prepares each path once, with a limit of 64 files including the entry. For a dependency preparation error, the host appends a newline and `via import-source #N` to the message. N is the one-based index of the direct entry import whose traversal reached the failing file. The source guest looks up the original declaration, bypassing generated offsets. The compiler still checks missing imports and cycles. The following rules apply to the body after the optional header. Empty output keeps the original bytes. A leading `T` supplies expanded bytes. A leading `E` supplies a lowering diagnostic and skips compilation. Unknown tags fail the command. The renderer always reads the original source. After expansion it uses `mapped-query` for compiler errors and reconstructs source positions before collecting symbols. A lowering error uses `rejected-query` with an original byte offset. Both commands follow the `checked-query` argument layout.

The shell still uses `source.wasm query FILE [OPTIONS...]` for raw source. That path reads `--stdin` from fd 0 through EOF and skips compilation.

```sh
target/debug/watt run --shell --disk my-disk watt.wasm -- cp src/main.watt "backup file.watt"
```

| Command | Effect |
| --- | --- |
| `[watt] --compiler FILE.wasm COMMAND` | [Try a candidate](../docs/develop-toolchain.md) for a source build, check, test, run, benchmark or profile. The next command returns to the default. |
| `help [COMMAND]`, `-h`, `--help` | Show the overview or one topic. Try `help disk cat` or `build -h`. Help flags before `--` stop the command before launch. A spelling suggestion never runs a command. |
| `--version`, `-V` | Print the WATT CLI version. |
| `pwd`, `cd [DIR]` | Show or change the working directory. Start at `/home`. Use `cd` to return there. |
| `mkdir DIR`, `rmdir DIR` | Create a directory or remove an empty directory outside the current path. |
| `disk list [DISK] [--json]` | List every file on the mounted disk in path order, including nested files and artifacts. The optional JSON array contains absolute virtual paths. |
| `disk create IMAGE [SOURCE...]` | Pack saved files into a new image. The guest orders entries by basename and streams the version 1 body. The host appends its SHA-256 digest before publication. Duplicate names, missing inputs and existing destinations fail. |
| `disk create --dir DEST [SOURCE...]` | Create a directory disk under a new path. Edit the copies under `DEST/files/`. |
| `disk put [DISK] DEST SOURCE [--dry-run] [--revision SHA256]` | Create or replace a file in the selected disk from a saved workspace file. Preview the change and pin it to the printed revision. |
| `disk snapshot [DISK]` | Print a JSON object with a revision token and sorted pairs of relative source paths and UTF-8 contents. Includes all mounted sources regardless of the working directory. |
| `disk cat [DISK] FILE` | Read a path relative to the selected disk root, or the working directory when DISK is omitted. Studio displays source text and saved JSON reports. |
| `ls [DIR]` | List immediate children with a trailing slash for directories. |
| `library orgs`, `library projects [ORG]`, `library list [FILTER]`, `library search TEXT`, `library show PATH`, `library export`, `library install PATH [--disk /home]` | Access the host's bundled sources. Installation is always rooted at `/home` on the mounted disk. |
| `cat PATH` | Write raw file contents to stdout. |
| `cp SRC DST` | Copy in 32 KiB chunks. Reject identical paths. |
| `fmt [FILE] [--root DIR] [--check\|--write]` | Preview formatting, check for changes or save the reformatted file. The shell checks a saved change before committing the transaction. |
| `generate TASK --output NEW.watt [--use FILE] [--suite FILE]` | [Preview a program](ai.md#preview-a-tested-program) and check it against an independent suite or inline tests. |
| `optimize [FILE] [--use FILE] [--suite FILE]` | Test a candidate against the original suite and compare Wasm sizes. |
| `explain [FILE] [--lines N or N-M] [--question TEXT] [--json] [--mcp-port PORT]` | [Explain raw saved text](ai.md#explain-selected-lines) with a host grant. The port option confirms a local MCP endpoint. Studio uses its own profile settings. |
| `profile SOURCE [--invoke NAME] [--arg VALUE]... [--iterations N] [--no-sampling] [--json] [--root DIR] [--report FILE.json] [--pprof FILE.pb]` | [Count instructions and memory growth](measure.md#portable-instruction-counters) and optionally save JSON and pprof together after success. Local WATTLE accepts one [numeric argument](../docs/measurement-values.md) per parameter. |
| `index [FILE[@SHA256]...] [--root DIR] [--claims FILE] [--benchmark FILE] [--json]` | List saved sources or [check the selected sources](agent.md#index-saved-sources) and print symbols, digests and optional JSON. |
| `review [FILE] [--root DIR]` | List [acceptance rules and dependencies](source-tools.md#review-test-changes) separately from the implementation digest. As in the Rust CLI, `--root` has no effect because review never opens dependencies. |
| `lsp` | Read a [framed editor session](source-tools.md#portable-language-server) from stdin. No disk writes. |
| `tool PROGRAM.wasm SOURCE [--disk DISK] [--write] [--json]` | Run an [isolated field editor](source-tools.md#portable-field-sessions) on the current disk or a named image or directory disk. |
| `patch SOURCE REQUEST [--write] [--json]` | Preview a [field patch](source-tools.md#preview-a-precise-change) against a saved revision. Use `--write` to save it. |
| `expand [FILE] [--root DIR] [--unfused] [--json]` | Inspect [macros and pipelines](source-tools.md#inspect-expansion) and source locations. |
| `query [FILE] [--stdin] [--root DIR] [--symbol NAME] [--select EXPR] [--format json\|source]` | Inspect [source fields](source-tools.md#preview-a-precise-change) without running the module. |
| `doc [FILE] [--root DIR] [--external FILE] [--json\|--format markdown\|tasks\|json] [--strict]` | Check the file on a disposable disk and render [function comments](source-tools.md#read-a-function) or list tasks with source locations. |
| `lint [FILE] [--root DIR] [--external FILE] [--style] [--json\|--format markdown\|tasks\|json] [--strict]` | Check documentation tags, unused named locals and redundant additions. With `--style`, replace tag checks with checks for missing descriptions and inline tests. |
| `build SRC [--root DIR] [-o] OUT.wasm [--strip-custom]` | Run `compiler.wasm build SRC -o OUT.wasm`. The default output is `out.wasm`. [Omit all custom sections](../docs/cli.md#omit-custom-sections-from-one-build) only on explicit request. |
| `test SRC`, `check SRC [--root DIR]` | Build and test or compile a source on a disposable disk snapshot. |
| `test SRC --coverage` | Measure [executable lines](compatibility.md#line-coverage) in a temporary copy. Works with `--suite` and source targets. |
| `test SRC --suite CHECKS.watt` | [Combine inline and external tests](compatibility.md#combined-tests) on the current disk. Add `--suite` to the artifact forms below to keep the combined suite. |
| `test SRC OUT.wasm SUITE.wasm [REPORT.json]` | Build the module, suite and optional [report](compatibility.md#guest-reports) together. Run the tests and keep the artifacts on success. |
| `bench FILE [--suite FILE] [--iterations N] [--samples N] [--seed N] [--max-ns N] [--json] [--report FILE.json]` | [Run a workload](measure.md#save-a-harness-in-studio-or-the-virtual-shell) against source or Wasm. Use `bench HARNESS.wasm --target FILE` to replay it. |
| `bench FILE --baseline OLD.json [--baseline-target FILE]` | [Compare measurements](measure.md#recheck-or-compare-in-either-shell). Add the old target to rerun both workloads after a change. |
| `bench --recheck FILE.json --max-ns N [--report NEW.json] [--json]` | Evaluate a new limit from saved observations without running guest code from the disk. |
| `bench SOURCE [--suite FILE] --emit-wasm -o HARNESS.wasm` | [Save a reusable workload](measure.md#save-a-harness-in-studio-or-the-virtual-shell) with no clock or runtime imports beyond the target functions. |
| `test --emit-wasm SRC -o SUITE.wasm [--report FILE.json]` | Save the suite and optional report without running any tests. |
| `test SUITE --target TARGET`, `test SUITE --impl TARGET` | Run just the selected suite against another implementation. Either path may point to source or a saved `.wasm` binary. Compile source on a disposable snapshot. |
| `check SUITE.wasm TARGET.wasm` | Run a saved suite against a compiled implementation. |
| `repl [EXPR]` | [Evaluate numeric instructions](source-tools.md#evaluate-a-line) once or enter a session. Use `:check` to validate without calling the function, `:doc MODULE` to inspect a draft and `:quit` to leave. |
| `run FILE [--root DIR] [--invoke] [EXPORT] [ARGS...]` | Run a pure Wasm module or build a source first on a disposable snapshot. Defaults to `main`. Named exports accept scalar arguments. Use `--invoke EXPORT` once, before or after the file. The same ordering works with `--disk`. |
| `run --disk DISK MODULE.wasm [--invoke EXPORT] [ARGS...]` | Call a scalar export (default `main`) without filesystem access. |
| `test --disk DISK SUITE.wasm --target MODULE.wasm` | Read both binaries from the same disk. Accepts `--impl` as an alias for `--target`. |
| `run --wasi [--root DIR \| --disk DISK] COMMAND.wasm [-- ARGS...]` | Run a WASI command with standard streams. Optionally grant read and write access to one folder or virtual disk. |
| `exec COMMAND.wasm [ARGS...]` | Start a local WASI child with access to the mounted disk and inherited standard streams. |
| `exit` | Finish successfully and publish pending writes. |

Use relative paths or absolute paths under `/home`. Omitting the file in a source command selects `main.watt` locally or the current editor file in Studio. Each shell invocation is one transaction except for explicit [AI session reservations](ai.md#retry-a-rejected-draft). A successful child updates the shell's working copy. A failing command stops the supplied shell, discarding pending changes. An explicit AI checkpoint survives command failure. Exit 1 indicates a failed expectation, exit 2 a usage, validation or runtime error. A child can return another status. Stream output is immediate. The shell can overwrite programs, including itself. Keep a clean copy of trusted tools.

## Limit source imports

Use `check --root src src/main.watt`, `run src/main.watt --root src` or `build src/main.watt --root src -o app.wasm` to compile only from the `src` tree. Paths remain relative to the shell working directory. The entry and all imported sources must be under the selected folder. The output and a compiler selected with `--compiler` may live elsewhere. A failed build leaves the previous output intact. A scalar run on an existing binary has no source imports.

The same grant applies to `doc` and `lint` validation. With [`--external FILE`](source-tools.md#resolve-external-declarations-in-watt), the shell resolves the named documentation file separately from compiler imports. Try `doc --root src src/main.watt --json` or `lint src/main.watt --root src --style`. The formatter can preview or check text without resolving imports. With `fmt --write --root src src/main.watt`, the shell validates the staged edit under the selected root before publishing it. A missing or out-of-scope import leaves the original bytes intact.

For `explain`, the host sets the mutable i32 export `watt_explain_bytes` before `_start`. The selector counts the encoded prompt without its line range header. The host checks it again before sending. Neither the grant nor the selected text changes the permissions of child commands.

The selector reads the question and saved file through a 64 KiB window. It retains only the question and selected lines. A range stops at the LF after its last line, so later bytes do not count against the prompt. It joins split UTF-8 sequences before validation. Retained text and the encoded record share one growing memory. A large grant alone allocates nothing. The selector can grow beyond its initial 16 MiB memory on the native host, subject to available resources. Increase `WATT_MEMORY_BYTES` only if an explicitly configured cap prevents that growth. Studio has separate tool memory limits. The host allows room for the line range in the private record. The shell and unrelated commands keep their own output budgets.

The source tool exports the mutable i32 global `watt_lint_diagnostics`. Set it before `_start` to supply the [lint display budget](source-tools.md#limit-lint-output). Older custom binaries retain their own behavior. The shell can combine `--style`, `--strict` and `--json`.

For source builds the shell appends `--root DIR` to the five launch arguments in modes 0, 4, 8 and 12. The host consumes the grant before invoking the compiler. It preserves workspace-relative paths in the filtered source snapshot and publishes only the requested output. Modes 4 and 12 keep it temporary. The grant expires at the end of the command.

For an explicit production build only, modes 0 and 8 may append `--strip-custom` after the optional root grant. The host consumes the marker. It grants the compiler the same source snapshot as a rooted build, checks the complete output including branch hint locations and strips custom sections before publishing the one named module. Older compilers receive their ordinary five arguments. Temporary builds and test extraction never carry this marker.

## Run a WASI command

Use `run --wasi hello.wasm` or `run hello.wasm --wasi` for a compiled command with an exported `_start`. Pass arguments after `--`. For example, `run --wasi probe.wasm -- 'two arg' --help` sends two arguments after the program basename. The shell preserves quotes as argument boundaries. The [shared test command](../tests/wasi-command.wat) checks that fd 3 has no directory, echoes the first argument and stdin to stdout, writes the second argument to stderr and exits with status 7.

Mode 9 resolves the module on the current virtual disk and starts a fresh instance without a preopened disk, loader, network or AI grant. The local host inherits standard streams and propagates the command's exit code. A nonzero status aborts the local shell batch. The Studio shell action accepts an optional UTF-8 `stdin` string up to 64 KiB and returns `stdout`, `stderr`, `status` and a combined text display. The terminal supplies EOF by default. Studio uses interpreter role 5 with 10 million fuel units, a 16 MiB memory limit, a 128 KiB module limit and a 1 MiB result frame. The response frame contains two length-prefixed byte streams followed by one unsigned status byte. No output file or launch requests are permitted. Current Studio WASI stream calls accept one iovec per operation.

### Grant one folder

Use `mkdir project` followed by `run --wasi --root project hello.wasm` to run a workspace program with only the contents of `project` mounted at `/home`. Both the folder and the executable resolve from the shell's working directory. The folder needs no disk marker. Use `--root .` for the working directory. At the top level this grants access to the whole workspace.

Mode 11 takes a directory, a workspace command and its arguments. The host supplies the executable separately from the directory snapshot. On success it publishes file changes under the selected prefix. Traps, nonzero exits and failed publication discard changes. The same restrictions on imports and resources apply as for mode 10. The shell rejects combining `--root` and `--disk`.

### Grant one disk

Store a command and its inputs together. The following example assumes you have already built `hello.wasm`.

```sh
disk create --dir sandbox hello.wasm
run --wasi --disk sandbox hello.wasm
disk list sandbox
```

The disk selector resolves from the working directory. The command path resolves inside that disk, even when a file with the same name exists in the outer workspace. Use a directory disk or a disk image. The special selector `/home` grants the entire current workspace. A program with this grant may overwrite sources and tools. Use a separate disk for an unfamiliar program.

Mode 10 takes the disk selector, command and arguments. Only the selected files are preopened as `/home` on fd 3. No loader, directory listing extension or AI grant is inherited. A trap, nonzero exit or failed publication discards the command's writes. Local shell edits also remain subject to batch rollback. Studio checks the owner revision and storage limits before committing the changed files. A successful image update returns the new image for download.

Studio interpreter role 6 adds the selected files and directory names to the role 5 request. It allows up to 64 open file descriptors. File paths are relative to fd 3. The interpreter appends length-prefixed UTF-8 path and raw data pairs to a successful response. The host checks these paths again on publication. The 1 MiB request and response bounds include the input snapshot and returned changes respectively. Studio source files must remain valid UTF-8 text. See the [shared disk fixture](../tests/wasi-disk.wat) for a copy and read-back example.

## Create a nested directory disk

Run `disk create --dir demo main.watt lib/add.watt` in the virtual shell or Studio. The shell launches `tools.wasm tree DEST [SOURCE...]` with resolved paths. WATT sorts the basenames, rejects duplicates, writes the version 1 marker `demo/.watt-disk` and copies the files into `demo/files/`. An empty disk still has a `files/` directory. The host checks each output against its input and commits the entire tree together. Save Studio edits first. The private tools interpreter can return up to 64 named outputs within its existing byte limit.

Use `cd demo/files` to work on the copies. This leaves the current mount and its permissions unchanged. If the outer disk is a local directory named `dev`, exit the shell before opening the nested disk with `watt disk list dev/files/demo`. The outer checkout supplies Git policy. Guest commands cannot create Git control files, so only native top-level creation installs `.gitignore` and `.gitattributes`.

## Inspect a saved disk

Select a disk for one read. For example, after creating `demo` above, try the following commands.

```sh
disk list demo --json
disk cat demo /home/main.watt
disk snapshot demo
```

The selector resolves from the working directory on the current mount. A path inside the selected disk starts at its root. Use `/home` as the selector to read the original mount from its root after `cd`. An inner path cannot traverse `..`. The shell never changes its working directory or switches toolsets during a read.

The WATT shell requests `tools.wasm mount DISK OP [ARG]`. The host checks the image checksum and entry table or the directory marker and `files/` subtree. It supplies the existing WATT file tool with a disposable view and discards writes. A nested `tools.wasm` is data. The local host disconnects standard input and withholds AI grants. Studio supplies only the selected names or requested file bytes to the tool and renders output as text. Image snapshots use the same revision as the native CLI. Studio directory revisions bind the saved workspace revision and directory path.

## Copy a saved file safely

Run `disk put draft.watt main.watt --dry-run` in the shell. Read the action, destination and old and new byte counts. To apply the copy, replace `--dry-run` with `--revision` followed by the printed 64-character token. If the disk changed, inspect the new preview first. Omitting both options writes immediately. The destination comes first, as in the native disk command.

With two paths, both resolve from the working directory. Use absolute `/home/...` paths to work from the root and create parent directories first. The explicit `/home` selector keeps this behavior.

With three paths, the first selects an image or directory disk, the second is relative to that disk's root and the third selects a saved file in the current workspace. For example, `disk put demo src/main.watt main.watt --dry-run` previews a copy into the directory disk created above. A named destination may include new parent directories. The revision pins the destination disk. Check the source again if it may have changed since preview.

The shell appends the disk selector to the existing `tools.wasm put SOURCE DEST PIN` or `preview` request. The host checks the selector and pin and gives the guest a temporary input distinct from the target. It verifies the returned bytes and checks the updated disk against storage limits before publication. Previews and unchanged copies leave the revision alone. The Studio terminal offers a new download when an image changes.

Studio requires saved edits and keeps artifacts separate from source files. A copied artifact must keep its extension. On a local persistent disk, use the native command below to import external files.

## Git and ordinary files

Use [the CLI walkthrough](../docs/cli.md) to list paths as JSON, preview a replacement with `disk put --dry-run` and apply it against a specific revision.

`watt disk create --dir DIR [HOST_FILE...]` creates a dedicated root. Omit `--dir` to create a binary image. Creation requires a new path and imports regular files by basename. Use the same CLI for both formats.

```sh
watt=target/debug/watt
"$watt" disk create --dir sources examples/hello.wat
"$watt" disk put sources src/main.watt examples/link/src/main.watt
"$watt" disk list sources
"$watt" disk cat sources /home/src/main.watt
git init sources
git -C sources add .watt-disk .gitignore .gitattributes files
git -C sources status --short
```

| Native path under DIR | Purpose |
| --- | --- |
| `files/` | Guest `/home`. Each file contains its ordinary bytes. |
| `.watt-disk` | Version marker and advisory lock. Track it in Git. |
| `.gitignore`, `.gitattributes` | Ignore staging, allow tracking Wasm and preserve exact bytes. Review content before committing. |
| `.watt-revision` | Optional 64-byte binding between the published metadata and its staged token. Ignore it in existing Git disks. |
| `.watt-stage/` | Temporary numbered files and a JSON publication plan. Keep this out of Git. |

The file tree is authoritative. On Unix, opening a disk checks names, types, sizes, device and inode numbers and nanosecond modification and change times. It reads no file contents unless a journal needs recovery. WATT repeats the metadata walk at publication to detect external changes anywhere in the checkout and enforce whole-disk quotas. This costs time proportional to the entry count. Use a local filesystem with reliable change times. Hosts without Unix change times still read and hash the tree. A directory token is local to the checkout. Reopen old previews after upgrading or moving the tree. A fresh checkout needs no database, cache or import step. External additions, edits and deletions between commands are visible on the next open. A WASI read transfers at most 64 KiB. Each uncached read rechecks the descriptor version before and after the transfer. Host requests for a complete file can share its immutable bytes across snapshots. Writes detach the edited file. Tokens for pending shell changes bind to the published tree via a disposable metadata file. Loss of that binding can invalidate a preview.

Use a trusted local Linux filesystem with case-sensitive paths, file locks and atomic rename. Keep the disk root and its parent under your control. Stop WATT before external edits, Git operations or backups. Guest paths cannot address the Git directory, marker or staging area. Components are limited to 255 bytes. Symbolic links, hard links and Git control names such as `.git` and `.gitattributes` are rejected in the file tree. File permissions and timestamps are outside the virtual format. Empty directories persist on the checkout. Git does not track empty directories, so they disappear on a fresh clone.

WATT takes an exclusive marker lock during snapshot reads and publication. It rechecks the full starting revision before committing. Conflicts fail without retrying the command. The journal records directory creation and removal as well as file updates. It replays directory operations idempotently. Changed files are prepared and synced in staging. Renaming the plan to `pending` commits the batch. WATT verifies the old and new digests and publishes individual files by rename, shrinking files first to respect quotas. On interruption, the next open discards uncommitted preparations or finishes the committed plan. If a staged file is damaged or the destination was edited, resolve the conflict before retrying. Do not delete a committed plan. External readers can see a partially published batch. Use the WATT disk interface for a consistent snapshot. Recovery covers process interruption. Power-loss durability and hostile concurrent changes to native paths are outside this model.

## Share source with an MCP client

In the shared shell, `disk snapshot` selects the current mount. Its `files` array includes only `.wat` and `.watt` files. Treat the output as private. On a local disk the revision matches the native snapshot, including earlier changes in the same shell transaction. Studio hashes the owner, revision and unique commit stamp to identify a saved manifest. Starter and legacy disks retain the token over the revision and ordered source pairs until the next save. Tokens are local to the backing store. Save editor changes before requesting a snapshot. A snapshot omits binary artifacts and cannot restore a whole disk.

The [sandbox MCP server](mcp.md) uses either disk format. `watt disk snapshot DISK` returns JSON containing a revision and a sorted array of UTF-8 WAT and WATT path and text pairs. All files contribute to the revision. Use `watt disk put DISK GUEST_PATH HOST_FILE --revision SHA256` to reject changes since a snapshot. The existing publication check still runs. Use `--paths` for names alone or `--select FILE...` for a subset. Missing files are omitted. Use `--project FILE...` to include source imports, or `--preview FILE HOST_FILE` for the saved entry with dependencies of a proposed replacement. These native snapshot options retain the whole-disk revision. An unfiltered snapshot is an explicit full source export.

## Indexed images

Use the native host to create or migrate a disk for repeated work.

```sh
watt disk create --indexed active.wdisk examples/hello.wat
watt disk migrate active.wdisk compact.wdisk
watt disk snapshot compact.wdisk --select hello.wat
```

Migration accepts a folder or an image and requires a new destination. It reads all live files once. Verify the destination before switching agents. Keep the original as a backup. A version 2 image is a top-level native mount. Use version 1 for portable nested images and older tools.

The nine-byte magic is `WATTDISK` and byte 2. Two 88-byte head records start at offsets 4096 and 8192. Each contains little-endian u64 generation, manifest offset and length, a SHA-256 manifest digest and a SHA-256 digest of the first 56 bytes. After offset 12288 the host appends changed file data and a JSON manifest of names, extents, SHA-256 digests per 64 KiB block and explicit directories. It syncs the data before switching the alternate head. Open selects the highest intact generation. A torn head leaves the previous generation available. A corrupt selected manifest fails closed. Block contents are checked on access. Listing does not certify every block. Checksums detect corruption, not malicious replacements.

Readers keep an open file descriptor for their immutable extents. A writer locks the file and checks the starting generation and manifest identity even for identical output. Repeated puts and guest builds with unchanged contents leave the image and generation intact. A mixed batch reuses unchanged extents and appends only changed data and the new manifest. Never edit or replace the underlying file during a command. Logical disk quotas apply to the live manifest. The file retains obsolete bytes and can grow beyond those quotas. Migrate into a fresh image to reclaim space or before sharing. Protect old copies as private data.

## Binary images

The default version 1 image is a deterministic sorted snapshot. `disk put` creates or replaces one path. `disk list` and `disk cat` read the image without extracting it. Publishing writes a new sibling ending in `.writing`, checks the starting digest, syncs the file and renames it over the image. A killed writer can leave a reservation. Confirm the writer has stopped before removing it.

| Field | Encoding |
| --- | --- |
| Header | Eight ASCII bytes `WATTDISK`, version byte 1, little-endian u32 file count |
| Record | Little-endian u16 path byte count, little-endian u32 data byte count, UTF-8 path, raw bytes |
| Optional directory table | ASCII `DIRS`, little-endian u32 count, then a little-endian u16 path byte count and relative UTF-8 bytes for each explicitly created directory. Omitted when empty. |
| Trailer | SHA-256 of all preceding bytes for corruption detection. Anyone with write access can replace the checksum. |

Older images remain readable. Hosts predating the directory table reject images containing it. File paths still imply their parents. Both backends count distinct directories, including parents implied by file paths. The root is free.

Both backends use relative, case-sensitive UTF-8 paths up to 512 bytes. Empty components, `.`, `..`, control characters, backslashes and colons are invalid in stored names. Files cannot be parents. The host checks these limits before committing an image or directory batch.

### Disk budgets

The native CLI and WATTLE use the following host environment settings for each disk, including temporary compiler workspaces. Use positive decimal integers.

| Setting | Default | Scope |
| --- | ---: | --- |
| `WATT_DISK_FILES` | 1024 | File count |
| `WATT_DISK_DIRECTORIES` | 1024 | Directory count |
| `WATT_DISK_FILE_BYTES` | 4194304 | Single file payload |
| `WATT_DISK_BYTES` | 16777216 | Combined file payloads |

For example, set `export WATT_DISK_FILE_BYTES=8388608 WATT_DISK_BYTES=33554432` in the host shell to allow 8 MiB per file and 32 MiB total. Keep these settings for subsequent commands. Reopening an oversized disk fails without discarding data. Restore a sufficient grant to read it or resume a committed directory journal. A failed preview never stages a change.

The on-disk u32 fields bound counts and individual file lengths. The combined data plus maximum metadata must fit in the host address space. The journal has its own metadata allowance derived from the entry counts. Changing settings leaves the format and revisions unchanged. Studio has separate service quotas.

## Host contract

Use the [compiler command profile](README.md#limits-and-host-boundary) for plain WASI commands. The disk adapter supplies fd 3 at `/home`, with the two preopen queries, relative `path_open`, `fd_read`, `fd_write` and `fd_close`. It supports read and write rights, creation, exclusive creation and truncation. Each command has up to 64 open file handles. Transfers accept at most 1,024 vectors and use up to 64 KiB from the first nonempty vector. Guests must resume partial transfers. Disk commands share an 8 MiB stdout and stderr allowance per invocation.

The loader requires `run --shell --disk DISK`. It accepts validated disk binaries only. Standard WASI mode cannot request the loader. No native command, network socket, host directory, external assembler or nested shell capability is provided.

For read-only binary lookup, mode 3 accepts `disk-run DISK MODULE [EXPORT ARGS...]` and `disk-test DISK SUITE TARGET`. Select `/home` for the workspace or a disk image or directory disk relative to the current directory. Binary paths start at the selected root, including paths prefixed with `/home/`. Only the requested bytes enter the interpreter. Missing files never fall back to the outer workspace.

For numeric expressions, mode 3 accepts `eval value SOURCE` or `eval type SOURCE`. The WATT shell supplies one complete module with a zero-argument `main` export. It checks nesting outside comments and quoted tokens and rejects embedded newlines. A newline before the closing delimiters terminates any trailing line comment. Only the disk's `compiler.wasm` and that source enter a new scratch disk. Studio uses its bundled compiler. The runner receives the resulting bytes without filesystem, AI or loader imports. The host prints a JSON record. A bad expression yields a diagnostic and the session continues. Each evaluation and each `repl enter` or `repl leave` notification counts toward the local shell's launch limit. When started with `-- repl`, the guest stops reading at `:quit`. In a shell script, `:quit` returns to the shell.

Mode 3 accepts `eval doc SOURCE` for a one-line module. The local host starts `source.wasm repl repl` on a temporary disk containing the source tool and the supplied text. The child has no shell input or loader permission. Studio supplies the text to its bundled source tool. Neither host saves changes from this command.

For a disk transfer, mode 0 launches `tools.wasm put SOURCE DEST PIN` or `tools.wasm preview SOURCE DEST PIN`. An empty pin allows the current revision. The host resolves both paths and validates the pin before execution. The `name` slots 0 through 3 supply the revision, old and new decimal byte counts, and a comparison result. An empty result means absent, `0` means different and `1` means identical. The guest checks the pin again and copies through WASI. A preview exercises the same quota checks on a disposable copy. The host verifies the output against the input and publishes only the requested destination for a successful write.

Mode 3 accepts `index MODE ROOT SELECTION`. The shell packs the relative names and optional pins into one LF-separated argument. An empty selection uses `list` mode. For `text` and `json` the compiler can read only the named files under the selected root. The host validates each scratch build and discards it. Each `source.wasm index-entry FILE MODE PIN` invocation reads one file, with an empty final argument for an unpinned revision. The host buffers up to 4 MiB of records. In JSON mode, `source.wasm index-join parts` reads alternating pin and entry lines from a temporary file. No child receives terminal input, an AI grant or a persistent output path. Update the shell, compiler and source tool together.

The private `source.wasm index-entry FILE meta PIN` mode avoids sending
the selected source back to a host that already holds its exact bytes. It
performs the same pin check and analysis as `json`. Both output lines end in
LF. The pin line is unchanged. On the entry line the top-level field
`"source":STRING` becomes `"source":null,"sourceBytes":N` immediately before
`"rules"`. The decimal count covers the original UTF-8 bytes, including
any CR and LF bytes. All other fields retain their original encoding.

Use this mode only with the matching bundled source tool. Check the
canonical root-relative path and SHA-256 on both lines, the requested
pin when present and the byte count against the selected input. Reject
any mismatch. Before counting public report bytes or joining entries,
restore the quoted source in place of both private fields. Escape quotes
and backslashes with a backslash and bytes below 32 as lowercase
`\u00xx`. Leave other UTF-8 bytes unchanged. The public JSON, its limits
and the original `json` mode for older private tools remain unchanged.

For `lint --duplicates FILE FILE ... --json`, mode 3 receives
`index duplicates . SELECTION`. The host mounts only the selected saved
sources for `source.wasm duplicates SELECTION`. Paths are LF-separated,
unique and unpinned. The guest sorts paths by byte order and hashes each
path and source in turn, prefixing each with its little-endian u64 byte
length. This binds the revision to the compared files regardless of
argument order. The guest compares full keys within hash buckets and
orders occurrences by path and byte position. Only the JSON report leaves
the guest on success. No disk changes are committed.

For selected inputs containing `import-source`, the host requests a
[bound build](compatibility.md#guest-import-identities) from the guest
compiler. Only selected sources are visible during linking. The host
validates each successful module and mounts it as `FILE.bound` in the
temporary analysis disk. User artifacts and previous builds are excluded.
The source tool reads the final custom section before parsing each file.
A matched import contributes `[1, libraryPath, definitionOrdinal]` to the
call key. This separates shared definitions from module-local slots.
If linking fails, the source tool skips functions using unresolved calls.
Generated modules are excluded from the revision and never executed.

The private `index-entry FILE duplicates PIN` mode returns a JSON object with
`functions` in declaration order and a `skipped` count. Each record contains
the original `symbol` (or zero-based `#N`), a half-open UTF-8 byte `span`
with one-based line and column, a `shape` array and a `values` array.
Shape strings preserve scalar declarations, folded parentheses and operation
order. Numbers after local operations identify parameter and local slots. Each scalar
constant instruction consumes one raw spelling in `values`, in order.
Compare both arrays for an exact match and just the shape for a possible
parameterization. The index omits comments, exports and inline tests.
A missing binding or unsupported operation discards the entire function.
Each function shares its `signature` across its `blocks` array. Every outer
folded `block`, `loop` or `if` has its own `span`, `shape` and `values`.
Compare the signature as well as the region shape. A nested region remains
inside its enclosing region because a branch may target an outer label.
Numbers after `br` and `br_if` are relative depths. A named target resolves
to the nearest enclosing definition. An unresolved target or a depth past
the outermost region excludes the function.

Use the canonical path of each selected file as `FILE`. For calls, globals
and memory accesses, the key includes a pair `[path, slot]` in the relevant
namespace. Imports occupy slots before local definitions. A load or store
without a memory selector uses slot zero. The opcode retains the access
width and sign. Explicit `offset` and `align` values are normalized as
unsigned integers, so `offset=0x4` and `offset=4` match.

A scalar alias resolves to its original type. A distinct type contributes
`[path, declarationByte]` to the signature and to `wrap` or `unwrap`.
Identically named types in different files remain separate. The private single-file index has no dependency snapshot and skips
functions that call an `import-source` binding.

Mode 3 profiling uses a ten-string header in this order. The operation comes first, followed by the optional compiler, input, export, decimal repetitions, format (`json` or empty), source root, JSON path, pprof path and sampling override (empty or `--no-sampling`). Without `--arg`, the shell sends the original `profile` header alone. With one or more arguments, it sets the operation to `profile2` and appends the original argument values in order, one string per parameter. The distinct operation prevents hosts expecting only a header from running the program without its arguments. The public command remains `profile`. The local host infers types from the export and also supports the older six-, eight- and nine-field scalar `profile` requests in counter-only mode. Both hosts reject unknown values in the tenth field before running a target. The host reports its own sampling capability to the [profile pass driver](measure.md#profile-pass-abi). Shell arguments cannot enable a different sampler.

Mode 3 with `library` runs `library.wasm` with the compact UTF-8 output of `watt library export` on stdin. The guest accepts up to 4 MiB of canonical catalog data. It searches paths and code using ASCII and the case pairs in the current catalog. Quote a search containing spaces. For `install`, fd 3 accepts only exclusive creation of listed paths with write rights. The host checks for conflicts and publishes one transaction. Other commands have no file access. The argument `--disk /home` names the existing mount. Use the native CLI to select a different disk.

Mode 3 accepts `git status`, `git diff [--cached]`, `git add FILE...` and `git commit -m MESSAGE` with `--allow-git` on the local host. The disk must be a saved directory disk at its Git worktree root. Guest paths resolve under `/home`. Only the checked-out branch and changes under `files/` can enter the commit. The guest has no transport, direct Git metadata access or inherited Git credentials. See [the worktree Git guide](../docs/develop-toolchain.md#use-git-from-wattle).

Mode 3 accepts `architecture PATHS APPROVAL PORT`. PATHS contains at least two LF-separated virtual paths in selection order. Empty approval requests a local preview. Only `--allow-ai mcp --ai-command architecture` grants the local shell this operation. The host resolves paths relative to the mounted working directory and supplies the disk revision. Studio uses profile credentials and rejects a port override. See [architecture review](../docs/architecture-review.md#review-from-wattle-or-studio).

Mode 3 accepts `explain PATH RANGE QUESTION FORMAT PORT`. Empty range, question and port arguments mean omitted. Format is `text` or `json`. Only `--allow-ai PROVIDER --ai-command explain` authorizes this operation locally. The trusted host runs `source.wasm explain input RANGE question` over two scratch files without a loader or provider import. Its stdout contains the normalized line interval, LF and the UTF-8 prompt. The host applies the one-call limit and publishes the reply. Studio confirms the file, optional range and model in the UI before requesting an answer.

Mode 3 also accepts `generate PATH TASK SUITE LIMIT SESSION OP LIBRARY...` and `optimize PATH TASK SUITE LIMIT SESSION OP LIBRARY...`. Empty suite and session arguments mean absent. The optimization task is empty. The total limit is 1 to 32 and OP is `start` or `resume`. The bundled source tool builds one `index-entry` record per selected input. The host gives `source.wasm author parts VERB PATH SUITE task` the private records and task as separate files. The guest emits one bounded prompt. The host enforces the matching request allowance or returns the prompt offline. After a reply, `source.wasm draft reply` unwraps a single code block or raw text. Only the bundled compiler and named inputs enter the disposable test workspace. Saving a preview requires a separate action.

The [retry protocol](ai.md#retry-a-rejected-draft) calls `source.wasm turn prompt PROVIDER_DIGEST LIMIT OP` on a private disk. The first call uses `start` or `resume`. A rejected draft selects `retry` and a successful preview selects `pass`. Each transition returns the next checkpoint, LF and an optional prompt. An empty prompt ends the loop. The guest checks the canonical JSON checkpoint from `state` against the original prompt and provider digest. Only `retry` reads `reply`. A saved session is a regular JSON file on both disk formats. A reservation must be committed separately before a provider call, with the original revision still current and no pending writes.

An optional [host text request](ai.md#use-the-virtual-shell) requires both `--allow-ai PROVIDER` and `--ai-command CHILD.wasm` in shell mode. Only that exact child at its original revision can import `watt_ai_v1.generate`. All launches share one call. Grant it only on disks whose contents you are willing to send. There is no disk format change.

| Import | Contract |
| --- | --- |
| `watt_host_v1.launch(mode, argc, argv) -> status` | Shell only. All fields are i32. Pass a memory32 array of little-endian pointers to NUL-terminated UTF-8 strings. Modes 0, 1 and 2 start with a module name. Mode 0 runs a WASI command. Mode 1 invokes a scalar export. Mode 2 takes suite and target paths. Mode 3 requests a host operation by name and arguments. Modes 4, 5 and 6 repeat the first three operations on a disposable snapshot. Mode 6 accepts an optional third path to an instrumented copy. Mode 9 runs an isolated WASI command with standard streams only. Mode 10 grants one virtual disk to a WASI command. Mode 11 grants one workspace folder to a separately loaded WASI command. Modes 8 and 12 request a candidate compiler on the working or temporary disk. A temporary compiler build starts a new snapshot. Modes 20 and 28 add bit 4 to modes 4 and 12 to start a fresh snapshot for suite extraction against a saved target or measurement after a persistent build. Bad requests trap. |
| `watt_host_v1.name(index, out) -> length` | WASI children only. Copy the zero-based directory entry into the guest buffer without a terminator. For `tools.wasm list`, supply all file paths relative to the mount in UTF-8 byte order, without directory entries. The guest adds `/home/` and handles JSON quoting. For `tools.wasm snapshot`, index zero contains the 64-byte revision token. Subsequent indices contain sorted paths to valid UTF-8 sources. Read each with a read-only descriptor on fd 3. Reserve 513 bytes for a full path component plus a possible directory slash. Return zero at the end. |

Mode 3 accepts `bench COMPILER FILE TARGET SUITE ITERATIONS SAMPLES SEED LIMIT FORMAT REPORT BASELINE PREVIOUS RECHECK ROOT`. A local host accepts the earlier eleven fields with the last four omitted. An empty string omits an optional path or limit. The shell supplies decimal counts and seed, plus `text` or `json`. Only a successful command with an explicit report path can persist JSON. For `--root DIR --emit-wasm`, format `emit` selects a harness output at the report slot. The root filters compiler inputs without changing the working directory.

The driver accepts `reset` and `record(f64)` for saved samples. `remember` caches the previous range and resets the current series. `comparison` selects which workloads need a rerun or can be paired. `verdict` checks disjoint ranges only after results and checksums agree. No saved report can request access to a module. Only an explicit `--baseline-target` authorizes cross-runs.

The host compiles temporary inputs on disposable snapshots. The bundled [measurement driver](measure.watt) receives one typed function through slot zero of its private `workload` table. The target receives no disk, clock or host imports.

An inline source test needs two launches. The first runs `compiler.wasm test --emit-wasm SRC -o SUITE --module OUT` with an optional `--report FILE`. An optional final `--suite FILE` on the compiler command adds a read-only input. The second launch runs the suite against that exact output. A saved suite and saved target need only the second launch. For `test checks.watt --impl math.watt`, the shell uses `target math.watt -o TEMP.wasm` to preserve the implementation's coverage minimum, extracts the independent suite and runs it against that target. The two compiler launches share a temporary snapshot. Each binary operand skips one compiler launch. Update the shell and compiler together when rebuilding an older development disk.

For an automatic measurement, modes 2 and 6 accept `SUITE TARGET COMPILER cover SRC -o COPY`. An empty compiler argument selects the active compiler. The runner requests this private build only when either input carries a coverage minimum. The compiler receives a disposable snapshot and cannot launch children. A saved suite with a minimum requires implementation source, even if it specifies zero percent.

With `--coverage`, the shell launches `cover SRC -o COPY` before the suite runner. It reserves a scratch name distinct from the suite, production and compiler paths. Only the original program, suite and optional compilation report can persist. The measurement appears in terminal output.

Each synchronous launch gets a fresh store. A shell can make 32 launches with up to 64 arguments and 3,584 string bytes including terminators per launch. The line reader accepts at most 75 words to allow 64 index paths plus options. Commands have 500 million fuel units and a 30-second Wasm deadline each. An AI-enabled shell has 30 seconds plus 95 seconds per host-authorized request. A single authorized child has up to 125 seconds. Blocking I/O and native compilation can delay interruption. Pure invocations and each test have one million fuel units. Suites default to a limit of 1,024 test exports. Each name can use up to 512 bytes. Pure targets receive no disk or loader. No additional host memory-size or table-size cap is imposed unless the operator configures one. Wasm, Wasmtime and available host resources still bound both.

### Configure host command budgets

A native program and its submitted test suite share one memory grant. Multiple imports or exports of the same memory count once. A denied grow returns −1 and leaves the remaining grant intact. A failed initial allocation discards the store. Only the host's embedded [measurement driver](measure.watt) gets a separate 62-page scratch allocation at instantiation. The program grant applies to the target, including calls made through the driver's workload table. These rules describe native Wasmtime execution. Studio has its own operator settings.

Set positive decimal integers in the environment of the native WATT process. Guests do not receive the host environment. A command that exports a mutable i32 global named `watt_test_cases` receives the case limit in that global before `_start`. Older compilers without this export keep their own limit. A project file, shell argument or MCP request cannot change them.

| Host setting | Default | Scope |
| --- | --- | --- |
| `WATT_COMMAND_FUEL` | 500000000 | Each Wasmtime command, including a direct `run --wasi` |
| `WATT_COMMAND_TIMEOUT_MS` | 30000, with the AI allowance described above when granted | Elapsed time per command in milliseconds |
| `WATT_SHELL_LAUNCHES` | 32 | WATTLE child launches per shell, as a positive unsigned 32-bit count |
| `WATT_COMPILER_FUEL` | Inherits command fuel | Typed CLI compilation and compiler invocations inside WATTLE |
| `WATT_COMPILER_TIMEOUT_MS` | Inherits the command timeout | The same compiler invocations |
| `WATT_MEMORY_BYTES` | Unset (no additional cap) | Combined initial allocation and successful growth across distinct program memories in a native Wasmtime store. The setting accepts 1 through 4294967296 bytes, subject to the host address space |
| `WATT_TABLE_ELEMENTS` | Unset (no additional cap) | Per Wasmtime table, including growth. Maximum 4294967295 elements |
| `WATT_RUN_FUEL` | 1000000 | Each pure scalar run and REPL expression |
| `WATT_TEST_FUEL` | 1000000 | Each test in a fresh store, including the target and harness |
| `WATT_EXPLAIN_REPLY_BYTES` | 32768 | Built-in explanation reply bytes before display, 1 to 9,007,199,254,740,991 (largest safe integer shared with Studio). Transport limits still apply. |
| `WATT_EXPLAIN_BYTES` | 8192 | Encoded explanation prompt bytes, positive unsigned 32-bit grant. The range header is separate. |
| `WATT_LINT_DIAGNOSTICS` | 100 | Warnings displayed by lint. Positive unsigned 32-bit grant |
| `WATT_TEST_CASES` | 1024 | Cases per suite during compilation and execution. Positive unsigned 32-bit grant. The test table grows within available memory |

A module whose minimum memory or table size exceeds the configured allowance cannot start. A later guest growth request beyond the allowance fails with the normal Wasm growth result.

On fuel exhaustion, the diagnostic gives the exhausted store's effective limit and the host setting that controls it. A compiler launched inside WATTLE reports `WATT_COMPILER_FUEL` even if it inherited its limit from `WATT_COMMAND_FUEL`. Running the same file directly with `run --wasi` uses the command setting.

The local WATTLE shell counts each request to its child loader, including unsuccessful launches. A single command can request multiple launches. Configure the count in the host environment before starting the shell. Exhaustion stops the session with status 2 and rolls back its disk changes. Earlier output may be visible. A new session starts with a fresh count.

For example, `WATT_COMPILER_FUEL=750000000 watt build main.watt -o main.wasm` grants the typed compiler more instructions. A nested compiler runs inside a shell with its own deadline. Set the command timeout as well if a long-running shell needs more time. Pure exports and individual test invocations keep their separate execution limits. Zero, signs, whitespace and values outside the unsigned 64-bit range are errors. No value disables metering.


## Offline acceptance

Run `scripts/environment.sh` after building the host. It needs Git, WABT and `sha256sum` for setup and independent checks. Set `WATT_SEED` to an existing trusted compiler Wasm to skip C0 entirely. By default C0 creates the initial seed. The script records the seed and source digests in `target/mvp2-inputs.sha256`. Review seed provenance before use. The [native manifest](../Cargo.toml#L53) and [lockfile](../Cargo.lock) pin Wasmtime and `wasmtime-wasi` to 48.0.12 LTS. The host uses WASI Preview 1 (`p1`) with the existing workspace grants. The [guest feature set](README.md#supported-input) includes core memory32, numeric operations, tables and bulk memory.

Both backends start with only the seed and sources. The guest rebuilds the compiler twice with an empty tool search path. The script checks C2 and C3 byte equality and validates compiler and tool binaries. The new shell rebuilds all five programs and compares their bytes, links a local dependency, runs pure and WASI programs and checks extracted suites against good and bad implementations. The shell also builds the [record example](../examples/types/records.watt), writes its JSON report and runs its layout and field access tests. The script repeats the workflow in fresh processes from a copied image and a checkout reconstructed from Git's index. Final file contents must match.

## Offline source editing

`watt tool PROGRAM.wasm FILE --disk DISK` reads both paths from the disk. Only this command provides the [source editing imports](source-tools.md#write-a-tool-in-watt). The program sees one source snapshot through handles. It has no WASI filesystem access and cannot publish changes. The host checks a proposed edit on a private copy using the WATT compiler. Pass `--write` to publish the checked source through the existing disk transaction. Both disk formats retain their current layout.

A candidate runs with a copy of the source files and its own binary. It cannot consume shell input, launch programs or inherit AI permissions. Only the requested Wasm modules and optional JSON report can return to the parent. The host validates each binary. Use a separate output path. On a local disk, ordinary `exec` and the default disk tools have broader access. Retain the trusted binaries on that disk.

## Keep a compiler warm

Feed successive commands to one shell on stdin. Each host thread keeps up to 16 compiled modules with a combined 32 MiB budget for input bytes and compiled images. A cache hit needs the same engine and identical Wasm bytes. Rebuilding the compiler at the same path takes effect on the next launch. Every call gets fresh memory, globals, handles, grants, fuel and a deadline. This module cache is specific to one process. The native CLI can separately [cache successful typed build artifacts](../docs/cli.md#reuse-a-typed-build) across CLI invocations.

To measure two optimized host binaries against one unchanged development disk, run `python3 scripts/runtime-bench.py BEFORE AFTER DISK bootstrap/compiler.watt > timings.csv`. The script takes 15 samples per operation and reports median milliseconds. A cold sample starts a process. Warm samples include a `pwd` acknowledgement after each command and exclude the first command in each session. The formatter runs in a new process each time.
