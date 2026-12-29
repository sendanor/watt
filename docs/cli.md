# Find a command and preview a disk change

Start at the repository root after [building WATT](../bootstrap/seed.md#build-c0). Set `watt=target/debug/watt` or put that directory on your PATH. The examples below use the latter.

```sh
export PATH="$PWD/target/debug:$PATH"
watt --version
watt --help
watt help disk
watt disk put --help
```

Help and version work without a project, credentials or a running server. Use `watt help COMMAND` or `watt COMMAND -h`. The virtual shell accepts `help`. For the MCP server run `node scripts/mcp/server.cjs --help`.

## Omit custom sections from one build

The native CLI, WATTLE and the Studio shell keep custom sections by default.
To omit them from one production module, add `--strip-custom` to `build`.

```sh
watt build examples/hello.wat -o hello.wasm --strip-custom
```

The compiler first builds and checks the full module. The host then omits
every custom section, including `name`, `metadata.code.branch_hint` and
opaque user sections. All other section bytes stay intact. A malformed
branch hint still fails the build and leaves an existing output untouched.
The option applies only to that output. It does not change tests, coverage
artifacts or subsequent builds.

The native cache stores complete modules. `--verify-cache` compares the
complete bytes before filtering. The native CLI rejects `--strip-custom`
with proof options such as `--require-verified` because certificates bind
the exact final bytes.

## Reuse a typed build

Create a private local cache directory outside the source workspace. On
Linux and macOS, for example:

```sh
mkdir -p "$HOME/.cache/watt"
export WATT_BUILD_CACHE_DIR="$HOME/.cache/watt"
watt build examples/types/records.watt -o target/records.wasm
watt build examples/types/records.watt -o target/records.wasm
```

The native CLI reports `build cache: miss` and `build cache: hit` on stderr.
It reads the entry and all local imports before looking up a build. Editing
a file can invalidate the entry even when its size and timestamp stay the
same. Identical worktrees can reuse an entry because paths are relative to
the selected source root. The key includes the compiler bytes, host build
version, settings such as compiler fuel, and the original source, including
any runtime assertion setting. Cache hits verify the artifact before use.

Use `--no-cache` to compile fresh without reading or writing the cache.
Use `--verify-cache` to compile fresh and compare against a cached artifact.
A mismatch fails before replacing the requested output. WATT tries to
invalidate the stale entry before saving the corrected artifact. If there
is no usable entry, verification reports a miss and builds a fresh artifact.

If verification reports a mismatch and a storage error, use `--no-cache`
for fresh builds or inline-test compilations. Clear `watt-build-v1` while
WATT is idle before allowing hits again. Restoring write access alone can
leave a stale entry in place.

The reserved `watt-build-v1` subdirectory holds the cache. Use an existing
absolute path on a trusted local filesystem. Ordinary hits require writable
cache storage. The default budget is 64 MiB. Set `WATT_BUILD_CACHE_BYTES`
to change it. Entries are charged at
least 4 KiB each. Writes evict older entries when making room and publish
whole files atomically. Removing the subdirectory when WATT is idle clears
the cache. Seed builds, proof builds, coverage and profiling continue to run
fresh. WATTLE and Studio use their own execution paths.

### Reuse artifacts when running inline tests

With `WATT_BUILD_CACHE_DIR` configured, the native CLI can reuse the suite
and target for a typed source file with inline tests.

```sh
watt test examples/types/records.watt
watt test examples/types/records.watt --verify-cache
```

The suite and target are saved together from one source snapshot. Each run
still executes the tests and prints the current result. The artifact cache
only applies to ordinary inline tests on closed targets. Coverage, reports,
comparisons, external suites, explicit targets and suite export compile
fresh. Use `--no-cache` to force a fresh compilation of inline tests.

## Reuse compiled test results

The native CLI can also remember a passing run for an existing Wasm suite
and target. Set `WATT_TEST_CACHE_DIR` to an existing absolute private
directory outside the source workspace. This uses a separate
`watt-test-v1` subdirectory. You can use the same parent directory as for
the build cache.

```sh
export WATT_TEST_CACHE_DIR="$HOME/.cache/watt"
watt build examples/square/square.watt -o target/square.wasm
watt test --emit-wasm examples/square/square.watt -o target/square-tests.wasm
watt test target/square-tests.wasm --target target/square.wasm
```

A hit prints the ordinary PASS lines and reports `test cache: hit` on
stderr. The key includes the exact suite and implementation bytes and
host test settings. Changing an expectation or generated input changes
the suite. Set `WATT_TEST_CACHE_BYTES` to change the default 4 MiB budget.
Use `--no-cache` to force a fresh run or `--verify-cache` to rerun and
check a saved pass.

If verification reports `could not discard cached pass`, the fresh test
failed and the old pass may still be on disk. Use `test --no-cache` until
you can remove the `watt-test-v1` subdirectory while WATT is idle. Leave
the parent directory and any separate build cache intact.

The cache accepts suites that import only target functions and targets
with no imports. Floating-point operations and memory or table growth
always run fresh. Source-based tests always execute, including on an
artifact hit. Coverage, reports and comparisons also run fresh. Failures
and traps outside expected passing tests are never saved as results.

## Use caches during development

The [build cache](../src/build_cache.rs#L145) and [test cache](../src/test_cache.rs#L121)
both include the full `Cargo.lock` in their keys. Rebuilding with Wasmtime
48.0.12 invalidates hits from the 25.0.3 build. Older entries can stay on disk.

Build the native CLI from the current worktree before using the helper. If
you build with a separate Cargo target directory, point `WATT` to that
worktree's current executable.

```sh
cargo build --locked
scripts/dev-watt.sh build examples/types/records.watt -o target/records.wasm
scripts/dev-watt.sh test examples/types/records.watt
scripts/dev-watt.sh --fresh test examples/types/records.watt
```

Use this launcher for routine native work across worktrees. It enables
caches only for its child process. The default is `$XDG_CACHE_HOME/watt`
or `$HOME/.cache/watt`. The launcher verifies ownership and private
permissions before enabling this directory. Set `WATT` to use another
local CLI executable. Explicit `WATT_BUILD_CACHE_DIR` and
`WATT_TEST_CACHE_DIR` settings take precedence, including empty values
that disable either cache.

Use `--fresh` before the command for releases, QA, coverage, proof and
benchmarks. It disables both caches even when the parent environment sets
cache directories. Call the native
CLI directly with the cache variables unset for fresh repository checks.
Treat a cached result as an iteration aid and collect fresh results for
acceptance.

## Make one change

Choose an unused disk name. This example creates an image in the build directory.

```sh
watt disk create target/guide.wdisk
watt disk list target/guide.wdisk --json
```

An empty disk returns `[]` and exits 0. If the disk cannot be opened, the diagnostic goes to stderr and the command exits 2.

```sh
watt disk put target/guide.wdisk /home/demo.wat examples/hello.wat --dry-run
```

Look for `Create`, the guest path, the size change in bytes and `No changes saved`. To require the same disk state, append `--revision` and the printed digest to the write command.

```sh
watt disk put target/guide.wdisk /home/demo.wat examples/hello.wat
watt disk list target/guide.wdisk --json
watt disk cat target/guide.wdisk /home/demo.wat
watt disk put target/guide.wdisk /home/demo.wat examples/hello.wat --dry-run
```

The list now returns `["/home/demo.wat"]`. The last preview says `Unchanged`. A different file at that path gives `Replace`. An unguarded write replaces the current file. A stale revision prevents a write. Review a new preview before retrying. The preview checks the path, contents, quota and revision in memory. Publication also requires permission to write on the host.

## Recover from an error

```text
$ watt buidl
error: unknown command "buidl". Did you mean 'watt build'? See 'watt build --help'.
$ watt build examples/hello.wat -o target/hello.wasm
$ watt run target/hello.wasm
42
```

The suggestion never executes. If formatting fails a check, run `watt fmt FILE` to see the proposed source, then `watt fmt FILE --write` to save. The [editing tools](../bootstrap/source-tools.md) also preview edits before writing. To ask about incomplete source, use [explain](../bootstrap/mcp.md#explain-code-without-compiling-it) on a configured disk.

## Use the output in a script

- Read results from stdout and diagnostics from stderr. WATT adds no terminal color codes. Program output and raw files may contain arbitrary bytes.
- In the native CLI, a reader closing the stdout pipe early (for example, `head`) ends output quietly. A successful command returns 0. Failed tests and rejected checks still return 1. Other stdout write or flush failures return 2. A closed diagnostic stream alone leaves the command status unchanged.
- `disk list` prints one full guest path per line. With `--json` it prints an array of the same strings sorted by path in UTF-8 byte order. A listed path works with `disk cat` and `disk put`.
- `disk snapshot` returns JSON with a string `revision` and an array `files` of relative path and source text pairs. It includes WAT and WATT source. Keep snapshots private.
- Exit 0 means success. Exit 1 indicates a negative result such as a formatting difference, failed test or missed coverage limit. Exit 2 indicates incorrect usage, setup or execution failure. WASI returns the command's own status.
- When native `build` or `check` finds an unclosed parenthesis in an imported source, the diagnostic identifies its file and the opening parenthesis. Lines and Unicode columns start at one. Byte ranges start at zero and exclude the end.
- Use `watt lint --batch --strict --json -- first.watt second.watt` to check several files in one native CLI process. Files run in argument order, even after failures. Each produced report occupies one JSON line. File errors go to stderr, and the highest file exit status becomes the batch status.
- Pass arguments to a guest after `--`. For example, `watt run --shell --disk my-disk shell.wasm -- --help` prints the guest shell's help.
- Supply a filename after `-o`, `--report` or `--pprof`. To write a file whose name starts with a dash, give an explicit path such as `./--coverage`. This keeps a following flag from becoming an output file.

## Lint a WATTLE stdin batch

Start the local shell with `--lint-batch` to collect the results of several
`lint` lines in one read-only session.

```sh
printf '%s\n' \
  'lint first.watt --style --source-only --strict --json' \
  'lint second.watt --style --source-only --strict --json' \
  'exit' |
  watt run --shell --disk my-disk watt.wasm -- --lint-batch
```

The shell prints the same results and diagnostics as running those commands
separately. It continues after a child returns a failed check or input
status. At EOF or `exit` it returns the highest status. Empty lines are
allowed. Other commands, malformed shell syntax and host traps stop the
session.

The local host grants 32 child launches per shell by default. For example,
prefix the host command with `WATT_SHELL_LAUNCHES=155` to check 155 files
with one source-only lint per line. A lint that validates the source and
renders a separate report can use more than one launch. The fuel and time
limits still apply. Use smaller batches to stay within those limits.

When the launch budget is exhausted, the shell stops with status 2. Earlier
reports remain on stdout. Stderr identifies the first skipped launch and
the host setting. Treat the results as partial if that diagnostic appears.

The regular shell still stops on a failed command and discards disk changes
from that session.

## Compare selected files

- `watt lint --duplicates ui.watt command.watt --json` compares selected local files offline. In WATTLE and Studio, use saved paths relative to the current directory. Include shared libraries and their dependencies in the selection to compare imported calls.
- `watt review --architecture ui.watt command.watt --json` previews selected paths on the local MCP disk. Check the files, omissions and destination before adding `--approve REVISION` to send the selection to the model. The MCP server must grant `--allow-ai openai --allow-architecture`.

See [multi-file review](architecture-review.md) for setup and report formats.
