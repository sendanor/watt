# Rust seed compiler and development checks

## Build C0

Use the Rust toolchain in [rust-toolchain.toml](../rust-toolchain.toml) with a native linker. Rustup selects the pinned version automatically. Build from the repository root.

```sh
cargo build --locked
watt=target/debug/watt
"$watt" build examples/hello.wat -o target/hello.wasm
"$watt" run target/hello.wasm                 # 42
"$watt" run examples/link/src/main.watt      # 8
"$watt" test examples/bytes.watt             # five passing tests
```

The [square example](../examples/square/square.watt) includes an expectation in the function body.

```watt
(module
  (func $square (export "square") (param $x i32) (result i32)
    (test (args 5) (expect 25))
    local.get $x local.get $x i32.mul))
```

Build production code and the [reusable suite](https://wattlang.site/docs/test-artifacts) separately. Reuse the same suite bytes with three targets.

```sh
src=examples/square/square.watt
"$watt" check "$src"
"$watt" build "$src" -o target/square.wasm
"$watt" test "$src"
"$watt" test --emit-wasm "$src" -o target/suite.wasm --report target/tests.json
"$watt" test target/suite.wasm --target examples/square/a.wat
"$watt" test target/suite.wasm --target examples/square/b.wat
"$watt" test target/suite.wasm --target examples/square/bad.wat  # intentional failure, exit 1
```

`watt check SOURCE --root DIR` checks source modules and standalone suites inside the same workspace boundary. The entry must resolve inside the root directory before the CLI reads it.

C0 accepts up to 1,024 cases by default. Set [`WATT_TEST_CASES`](mvp2.md#configure-host-command-budgets) to a positive unsigned 32-bit count when building or running a suite. C0 rejects suites above the configured limit or with a test export longer than 512 UTF-8 bytes before writing artifacts. It checks output paths against the entry and imported sources. On Unix it also rejects existing output files with multiple hard links.

The suite imports `target.square` and exports `test_square`. A test returns 1 for equality and 0 for inequality. The CLI exits 0 on success, 1 on failed expectations and 2 on invalid input, setup errors or traps. Missing and incompatible bindings have separate diagnostics.

Change the expectation while keeping production bytes identical.

```sh
sed 's/expect 25/expect 26/' "$src" > target/changed.watt
"$watt" test --emit-wasm target/changed.watt -o target/changed.wasm --compare target/tests.json
"$watt" build target/changed.watt -o target/production.wasm
cmp target/square.wasm target/production.wasm
```

The comparison identifies the edited test and reports suite and implementation changes separately. The JSON report records the generator version, SHA-256 digests for the suite, production module and available pre-guard code and tests in source order. Each test depends on one exported target function. Its record includes the name, ABI, arguments, expectation and source span. Lines and columns start at 1. Byte ranges are zero-based and end-exclusive. The stable case ID is separate from the positional Wasm export. See [report comparisons](contracts.md#compare-results-and-revisions).

## Verify a contract

Use [offline proof checking](proof.md) for stateless i32 functions. The CLI can check a certificate directly against final Wasm. With `--require-verified` the build writes its output only if all declared binary claims are proved.

## Measure execution

Use [benchmarks and profiles](measure.md) to time exported functions, compare workloads and map runtime samples and memory growth back to source. C0 and the WATT compiler both extract benchmark suites. Both shells run workloads with a shared WATT driver. All three commands can recheck saved measurements and compare baselines. The Rust CLI also instruments a private copy for profiling.

## Draft a source change

The [optional authoring agent](agent.md) runs for `index`, `explain`, `generate` and `optimize`. These native commands and the full CLI test suite need Node.js 24. Both WATT shells also provide a [guest index](agent.md#index-saved-sources) that runs without Node. Accepted source builds offline with C0 alone.

## Self-hosting

Run `scripts/bootstrap.sh` after building C0. It produces `target/bootstrap/c1.wasm`, `c2.wasm` and `c3.wasm`, compares the second and third generations, and checks shared fixtures with Wasmtime, WABT and Node.js 24. See the [guest profile and manual commands](README.md) for the supported subset and trusted inputs.

Use `watt run --wasi [--root DIR] COMMAND.wasm -- [ARGS...]` for WASI Preview 1 commands. The optional directory grants read and write access at `/home`. The default grants no directories. Arguments after `--` go directly to the guest.

## Offline workspace

Create a new directory disk with the compiler, shell, tools and examples. The guest sees `my-disk/files/` as `/home`. The following example links two source files, runs a separate test suite and prints 8.

```sh
scripts/workspace.sh --dir my-disk
target/debug/watt run --shell --disk my-disk shell.wasm -- test src/main.watt main.wasm cases.wasm
target/debug/watt run --shell --disk my-disk shell.wasm -- run main.wasm
```

Edit ordinary files under `my-disk/files/` between runs. Git can track the entire disk including the version marker. No metadata database is needed. Use `scripts/workspace.sh my-disk.wdisk` for one binary image. Use `watt disk create --dir DIR` or `watt disk create IMAGE` to start empty.

Run `watt run --shell --disk my-disk shell.wasm --` to read commands from stdin. Finish with `exit` or EOF to publish the session. A failed command discards session writes. Grant the loader only to a trusted shell. See the [commands, disk formats, host ABI and limits](mvp2.md).

## Typed projects

The CLI builds plain WAT and the bootstrap compiler with the Rust seed. Cargo assembles the bundled WATT compiler and source tool in `build.rs`. If any reachable source needs [semantic checking](types.md), the CLI passes the source graph to the embedded compiler on a private RAM disk. This preserves semantic signatures through linking. The toolchain can be built from source offline.

The native CLI uses Cranelift's low-cost JIT setting for the bundled compiler and source tool. These short-lived commands benefit from faster native compilation. The host checks the executable against the embedded Wasm bytes and applies the same validation, fuel and deadline grants. Other modules use the normal JIT setting.

The RAM disk contains only reachable source files and private build artifacts. The CLI rejects workspace escapes and dependency paths that resolve through symlinks. The host validates the resulting Wasm. When the entry has tests, the CLI reads the guest's case metadata and emits its own suite and report.

## Source tools and bootstrapping

[The source tools](source-tools.md) run in the Rust CLI. C0 expands macros and pipelines before linking. Its WAT frontend handles local source imports and inline tests. For semantic types the CLI runs the WATT compiler on a private disk.

The initial build must work from source. [compiler.watt](compiler.watt) remains a self-contained WAT module so the assembler can process it on its own. Using source imports in that file would require dependency linking during the initial build. Using semantic types in the initial compiler would require an earlier implementation of their checker.

## C0 profile

- **Source** — One UTF-8 text module per file. Use explicit WAT signatures. The lexer handles line comments, nested block comments and string escapes. Parenthesis nesting is limited to 256 levels.
- **Core** — The validator enables direct and indirect tail calls and [extended constant expressions](compatibility.md#extended-constant-expressions) alongside WebAssembly 2.0. It supports i32, i64, f32, f64, v128, stable fixed-width SIMD, functions, locals, globals, structured control flow, tables, memory32, data segments and bulk memory. C0 accepts up to 100 [memory declarations](../tests/multi-memory/README.md) per module across both widths, including imports. Instructions without an explicit memory operand use memory zero. Plain WAT can also use nullable `funcref` and `externref`, typed `select`, multiple tables and [table operations](../tests/references/dispatch.wat). The [WATT-061](compatibility.md#typed-function-references) also accepts concrete function references, nullable branches, `call_ref` and `return_call_ref`. The [byte buffer example](../examples/bytes.watt) parses decimal integers, copies UTF-8 bytes and encodes unsigned LEB128. The C0 build target includes relaxed SIMD, shared memory and atomics, GC and table64. Components remain unsupported. Target validation grants no permission to instantiate a module.
- **Branch hints** — The native source linker accepts [branch hints](../tests/branch-hints.md) on `if` and `br_if`. Use `(@metadata.code.branch_hint "\01")` for likely taken or `"\00"` for unlikely taken. Alternatively, supply one `(@custom "metadata.code.branch_hint" (before code) "...")` with offsets in the original module. C0 remaps hints for linking, coverage and native source profiling.
- **Custom sections** — For ordinary WAT, C0 keeps each explicit [`@custom` declaration](../tests/custom-sections.wat.txt) with its original payload bytes. Named placements require the corresponding section in the source module. Records at the same placement retain declaration order. Linking emits the records of each runtime dependency once, followed by those of the entry at the same placement. C0 omits generated debug names. Only known branch hints have their offsets remapped. Offsets inside opaque data may be stale after a rewrite. See the [guest profile](compatibility.md) for explicit sections and branch hints.
- **Build and execution profiles** — Native `build` and `check` accept [memory64](../tests/memory64/README.md) and [standard exception handling](compatibility.md#exception-handling) in ordinary WAT. A guest compiler can emit these modules directly via WASI. Ordinary native execution and typed builds still require the deterministic runtime profile. The optional [local operator executable](../docs/relaxed-simd-profile.md) selects one extra feature per run. Its permissions never transfer to `watt`, WATTLE, Studio or MCP.
- **Linking** — An ordinary `import` stays in the binary even if its module name looks like a path. [`import-source`](https://wattlang.site/docs/modules) resolves relative to the importing file. The entry and resolved files must be inside `--root DIR` (default current directory). C0 checks canonical paths, rejects cycles and links each runtime dependency once per build in depth-first declaration order. The import depth limit is 64 modules. Libraries may define functions and import other local functions. Only the entry may own state, initialization or host imports. Signatures must match exactly. C0 links all functions of runtime source dependencies and exposes only entry exports. A [type-only import](compatibility.md#local-bindings) checks the function signature without linking its implementation.
- **Tests** — Write `(test (args ...) (expect value))` directly inside an exported function. The [C0 test guide](contracts.md) covers numeric types, traps, standalone suites, contracts and coverage. C0 checks all declarations and emits only the entry file's tests. For multiple exports of one function the lexicographically first name is the binding. Test libraries by passing them as entries.
- **Execution** — `run` calls a zero-argument i32 export named `main` or selected by `--invoke NAME`. Use .wasm for binaries and .wat or .watt for text. Pure invocations and test targets receive no WASI or native imports. Each invocation or test gets fresh instances and 1,000,000 fuel units. The native operator can set `WATT_MEMORY_BYTES` for the [combined size of distinct program memories](mvp2.md#configure-host-command-budgets) and `WATT_TABLE_ELEMENTS` per table. When unset, the Wasm module, Wasmtime and available host resources determine the limits. A native store permits two tables in total. The [native build](../Cargo.toml) uses Wasmtime 48.0.12 LTS with `gc-drc` to store opaque `externref` values. The deterministic native profile and the [private GC operator](../docs/gc-native-operator.md) support typed calls. The relaxed SIMD, exception and memory64 profiles exclude them. Only an explicit pure GC run can use Wasm GC instructions. The CLI supplies no reference arguments. Use trusted local sources and modules.

## Verify and rebuild

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
scripts/verify.sh
scripts/bootstrap.sh
scripts/compat.sh
scripts/disk.sh
scripts/environment.sh
scripts/mcp.sh
scripts/agent.sh
# Set WATT_COVERAGE_INVENTORY and WATT_COVERAGE_INVENTORY_SHA256
# to the independently reviewed full ordinary test inventory.
# Set WATT_COVERAGE_SHARDS and CARGO_BUILD_JOBS within the actual reservation.
export RUST_TEST_THREADS=1 RAYON_NUM_THREADS=1
export WATT_COVERAGE_EVIDENCE_DIR="$(mktemp -d)/receipt"
scripts/coverage.sh
# On current four-mode revisions, the initial call exits 2 pending
# exact feature case-list review. Resume with its retained work/receipt,
# then finalize with the independently reviewed exact mapping digest:
# scripts/coverage.sh --resume WORK RECEIPT PLAN PLAN_SHA256
# scripts/coverage.sh --finalize WORK RECEIPT DELTA_SHA256
# Only after final successful completion:
(
  set -eu
  cd "$WATT_COVERAGE_EVIDENCE_DIR"
  test -f COMPLETE
  sha256sum -c SHA256SUMS
  (cd jit && sha256sum -c SHA256SUMS)
  test "$(cat ordinary.status)" = 0
  test "$(cat jit.status)" = 0
  grep -Fx 'coverage_gate_exit=0' outcome.txt
)
```

Run the coverage gate from a clean Git checkout on Linux. Use a new absolute receipt path outside the tracked sources. Keep this directory private because logs may include local paths. The gate requires `sha256sum`, matching `llvm-cov` and `llvm-profdata` for rustc, and the [private JIT check prerequisites](../docs/ephemeral-jit-cache-experiment.md). Install the LLVM tools with `rustup component add llvm-tools-preview` or put matching tools on PATH.

The ordinary build must cover every ordinary Rust line and function. The [four-mode coverage gate](../docs/native-profile-coverage.md) separately checks the private JIT guard, native operator and fixed shared-memory pair, with independent object/profile sets and exact case/producer inventories. The current gate refuses a missing or unreviewed scope. Review the actual optional inventories and resume on the same retained artifacts; finalization verifies the reviewed mapping and all four statuses without repeating the original suites. Enabling coverage instrumentation has no effect on the shipping CLI.

Read `outcome.txt`, `ordinary.status` and `jit.status`. Both statuses must be zero. A `COMPLETE` marker records the end of evidence collection. A completed receipt can document a coverage miss. An interrupted attempt can leave incomplete evidence. Verify the checksums in both the receipt and its `jit` directory. Preserve the exact executables and profiles for diagnosis. Run `scripts/test-coverage-evidence.sh` for the focused retention regression.

For an offline coverage run, populate Cargo's locked dependency cache first, set `CARGO_NET_OFFLINE=true` and invoke `scripts/coverage.sh` without arguments. The extracted source bundle has separate offline checks below.

The regular Cargo tests require 100% executable line coverage of the compiler, shell and tools under `bootstrap/`. They instrument test-only modules in memory and record executed instruction locations on an extra page. Structural delimiters and data declarations have no executable instructions. The coverage targets exclude dependencies, examples, tests and verification scripts. The [MCP server](mcp.md) has a separate Node.js 24 check in `scripts/mcp.sh`. It enforces full line and function coverage in `scripts/mcp/`. The authoring adapter has the same line and function requirements in `scripts/agent.sh`. Branch coverage is informational.

`scripts/environment.sh` uses Git, WABT and `sha256sum` to check offline rebuilds and restarts on both disk formats. Supply `WATT_SEED=path/to/seed.wasm` to use an existing seed.

The independent check in `scripts/verify.sh` needs WABT (`wat2wasm`, `wasm-validate`) and Node.js. It assembles reference modules, validates C0 output, checks imports and exports and runs the same suite in a second engine. The expected results are `1,1,0`. Set `WATT` to an absolute executable path to check another build. The earlier check used Rust 1.98.1, Wasmtime 25.0.3, WABT 1.0.41 and Node.js 24. Repeat it with the [current engine pins](../Cargo.toml) before accepting the migration.

## Verify the offline distribution

Use Git and Python 3.11 or newer to audit a specific commit with `scripts/seed.sh --audit HEAD`. This read-only check lists the exact Git commit and frozen commands, checks direct pins, committed public inputs, literal Rust includes and inline Markdown destination paths, and needs no Cargo or registry access.

The distribution gate runs as a regular Linux user. Put the installed Rust toolchain from [rust-toolchain.toml](../rust-toolchain.toml), Cargo, a C compiler and linker, Git, Python, Node.js 24, `sh`, `mkfifo`, `unshare` and `ip` on a trusted PATH. Use the actual toolchain binaries so changing HOME cannot trigger a toolchain download. The test scripts also require an executable `/bin/sh`. On Nix, keep the system `/bin/sh` link and include the approved `sh` on PATH.

The host must provide `/proc`, nested unprivileged user namespaces, private network namespaces and executable scratch storage. The build service tests use both pathname and Linux abstract Unix sockets with peer credentials. Keep the [shared host reservation](../docs/build-tools.md) for all children. Keep `RUST_TEST_THREADS=1` and `RAYON_NUM_THREADS=1`. Every limit defaults to one.

Only on an explicitly reserved worker, check the available memory, disk, process limits and pressure for the whole process tree before opting in. Set `CARGO_BUILD_JOBS` for compilation and `WATT_SEED_TEST_THREADS` for test execution independently. Each must be a positive integer within the inherited CPU affinity. Keep the reservation through verification.

Cargo runs one test executable at a time. For the ordinary `ai`, `cli`, `environment`, `guest_coverage`, `measure` and `source_tools` targets, the runner takes the smaller of the requested thread count and the reviewed case count. Their cases have private mutable workspaces and can share immutable setup in the same process.

The ordinary `build_cache` target uses two test threads when `WATT_SEED_TEST_THREADS` is at least three and the inventory contains at least two cases for that target. Each case owns its cache. One case launches two writers, so a second case can bring the number of simultaneous CLI processes to three.

The ordinary `lint_stdin` target runs at most two cases at once. It stays serial unless both the reservation and the case count allow a pair. Each case uses its own project, disk and CLI processes. Each shell invocation has its own stdin pipe and writer.

For parallel tests the runner adds `--test-threads=N --show-output --color never` and checks the complete terminal success list as well as executed names and totals. Other invocations stay serial with no arguments.

### Prepare immutable dependency sources

Set `CARGO_HOME` to an existing Cargo home with the locked crates.io archives and sparse index. Choose a private, absolute directory outside the checkout for `STORE`. Use a single writer. These checks do not build WATT.

```sh
umask 077
mkdir -m 700 "$STORE"
scripts/seed.sh --prepare-vendor "$STORE"
```

Preparation checks each compressed archive against Cargo.lock, then copies only the verified archives and matching index entries into a fresh Cargo home. It runs `cargo vendor --frozen --quiet --versioned-dirs vendor` and verifies every package, file list and file digest against the lock and Cargo checksum files. The read-only result lives under `$STORE/<Cargo.lock SHA256>/`. Retain the printed `vendor_manifest_sha256` independently as `VENDOR_SHA256`. Any lock change requires fresh preparation. A previous source manifest or a working registry cache cannot establish a passing distribution.

### Test a candidate

Set `INVENTORY` and `INVENTORY_SHA256` from the independently reviewed ordinary [test inventory](../scripts/coverage-shards.py) for the exact final Git tree. Its JSON fields are `tree`, `targets` (target names mapped to sorted, unique case names) and `total`. Keep the absolute scratch path short for Unix sockets. Use a private path without whitespace or ancestor Cargo configuration. The optional smoke command checks the namespace, both shell paths, FIFO creation and both Unix socket forms before Cargo. Its two-test dependency-free fixture also invokes the freshly built executable. With `WATT_SEED_TEST_THREADS` above one, two additional cases must overlap, including direct output and an expected panic.

```sh
scratch=$(mktemp -d /tmp/ws.XXXXXXXX)
python3 -IB scripts/test-seed-package.py --smoke "$scratch"
```

At the authorized packaging gate, start in a clean checkout of the reviewed commit. Keep the same reservation and use a private scratch directory as above.

```sh
scripts/seed.sh --vendor "$STORE" --vendor-sha256 "$VENDOR_SHA256" \
  --inventory "$INVENTORY" --inventory-sha256 "$INVENTORY_SHA256" \
  --scratch "$scratch"
```

The script verifies the store again and packages committed public blobs and dependency **sources**. It extracts the candidate into an empty directory outside the checkout. The build, tests and descendants share a new network namespace with only loopback for local fixtures. The runner verifies the namespace, routes, user mapping and effective capabilities. It starts with empty home, Cargo home, cache, temporary and target directories. Each newly built test executable must list the reviewed cases and then run all of them once with no filters, ignored cases or failures. The optional integrations run separately.

Cargo supplies the matching local CLI to integration tests. The runner excludes host CLI overrides, agent credentials and endpoints, cache settings, compiler wrappers, coverage settings and external test executables. The agent tests use scripted responses and local fixtures. The separate coverage and adapter gates still require their own evidence.

Every extracted file must match the manifest before and after the tests. The script rechecks the archive hash before replacing `target/watt-c0.tar.gz`. Failures preserve the private scratch and the previous archive. On success, keep the private `target/seed-evidence-*/` directory with its platform, command logs, status, timings, inventory, per-command product and test executable digests and `SHA256SUMS`. The retained `plan.json` records `affinity` (CPU IDs), `build_jobs`, `seed_test_threads` and `parallel_targets` (ordinary target to applied count above one). The `test_threads` string in `platform.json` records the serial environment default. Each `<mode>/<target>.json` contains `names` (sorted), `binary_sha256`, `argv` (absolute executable and any flags), `threads`, `elapsed_ns` (execution only) and `exit`. Compare the archive digest in `result.json` before using the archive. This local check grants no release or deployment authority.

### Build from the extracted archive

`OFFLINE-SCOPE.md` identifies full-checkout links to Studio, CI, PLAN.md, BACKLOG.md, CHANGELOG.md and CONTRIBUTING.md. The archive includes the MIT C0 sources and each dependency under its own license. Studio retains its separate license. The full Git coverage gates above remain separate.

Extract in an empty directory. Compare the `commit` in `SEED-MANIFEST.json` to the full Git commit from the audit. The manifest also records source and payload hashes, exact dependency pins, features and the frozen test inventory. The gate runs the following commands. For independent reproduction, use the same local-only network isolation, installed tools and fresh directories described above. Cargo's frozen flag alone cannot isolate subprocesses.

```sh
cargo --config scripts/vendor.toml --config profile.dev.package.cranelift-codegen.opt-level=1 --config profile.dev.package.sha2.opt-level=3 --config profile.dev.package.regalloc2.opt-level=1 build --frozen
cargo --config scripts/vendor.toml --config profile.dev.package.cranelift-codegen.opt-level=1 --config profile.dev.package.sha2.opt-level=3 --config profile.dev.package.regalloc2.opt-level=1 test --frozen
# If SEED-MANIFEST.json lists native-operator-profiles:
cargo --config scripts/vendor.toml --config profile.dev.package.cranelift-codegen.opt-level=1 --config profile.dev.package.sha2.opt-level=3 --config profile.dev.package.regalloc2.opt-level=1 test --frozen --features native-operator-profiles --test native-operator-profile
# If SEED-MANIFEST.json lists native-threads:
cargo --config scripts/vendor.toml --config profile.dev.package.cranelift-codegen.opt-level=1 --config profile.dev.package.sha2.opt-level=3 --config profile.dev.package.regalloc2.opt-level=1 test --frozen --features native-threads --test native-thread-pair
```

WATTLE compiles guest modules in fresh processes. Build workers read and hash the full compiler file at each identity check. The four frozen commands share one build of the host dependencies. They use Rust optimization level 1 for `cranelift-codegen` and its register allocator `regalloc2`, and level 3 for `sha2`. Each digest is still computed from the current file. WATT keeps its normal development profile, debug assertions and overflow checks. Guest compilation settings stay unchanged, JIT caching stays disabled and the build starts with an empty target directory.

Use a fresh Cargo home for an independent distribution proof. Run the [operator companion](../docs/relaxed-simd-profile.md) and [Linux thread pair](../docs/threads.md#explicit-native-pair) tests separately whenever the corresponding features appear in the manifest. Each of the four [named process tests](../tests/native-thread-pair/verify.rs) must pass exactly once with no filters or ignored cases. The ordinary CLI keeps its default permissions. These commands leave the private development JIT cache disabled.

For the optional [host AI adapter](ai.md), run `cargo test --locked --test ai` and `scripts/agent.sh`. The latter also checks the provider bridge with synthetic credentials. Use `cargo test --locked --test ux` for help, diagnostics and disk previews.

The Rust dependencies belong to C0 and its host. Generated modules need only a compatible WebAssembly host and any explicit native bindings.
