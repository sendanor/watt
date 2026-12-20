# WATT

WATT extends WebAssembly Text (WAT) with semantic types, inline tests, and contracts. It targets standard WebAssembly without requiring a language runtime.

This repository includes a Rust seed compiler (C0) and a [self-hosted compiler written in WATT](bootstrap/README.md) for [MVP 1](https://watt-lang.jheusala.chatgpt.site/docs/mvp). Both emit core WebAssembly and separate integer test suites. C0 also links local source functions. Semantic types, contracts and the virtual development environment remain future work.

## Try it

Use the Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml) with a native linker. Rustup selects the pinned version automatically. Build from the repository root.

```sh
cargo build --locked
watt=target/debug/watt
"$watt" build examples/hello.wat -o target/hello.wasm
"$watt" run target/hello.wasm                 # 42
"$watt" run examples/link/src/main.watt      # 8
"$watt" test examples/bytes.watt             # five passing tests
```

The [square example](examples/square/square.watt) includes an expectation in the function body.

```watt
(module
  (func $square (export "square") (param $x i32) (result i32)
    (test (args 5) (expect 25))
    local.get $x local.get $x i32.mul))
```

Build production code and the [reusable suite](https://watt-lang.jheusala.chatgpt.site/docs/test-artifacts) separately. Reuse the same suite bytes with three targets.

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

The suite imports `target.square` and exports `test_square`. A test returns 1 for equality and 0 for inequality. The CLI exits 0 on success, 1 on failed expectations and 2 on invalid input, setup errors or traps. Missing and incompatible bindings have separate diagnostics.

Change the expectation while keeping production bytes identical.

```sh
sed 's/expect 25/expect 26/' "$src" > target/changed.watt
"$watt" test --emit-wasm target/changed.watt -o target/changed.wasm --compare target/tests.json
"$watt" build target/changed.watt -o target/production.wasm
cmp target/square.wasm target/production.wasm
```

The comparison identifies the edited test and reports suite and implementation changes separately. The JSON report records the generator version, two SHA-256 digests and tests in source order. Each test depends on one exported target function. Its record includes the name, ABI, arguments, expectation and source span. Lines and columns start at 1. Byte ranges are zero-based and end-exclusive. IDs use the export name and occurrence within that function. Inserting a test before another test in the same function can renumber it.

## Self-hosting

Run `scripts/bootstrap.sh` after building C0. It produces `target/bootstrap/c1.wasm`, `c2.wasm` and `c3.wasm`, compares the second and third generations, and checks shared fixtures with Wasmtime, WABT and Node.js 24. See the [guest profile and manual commands](bootstrap/README.md) for the supported subset and trusted inputs.

Use `watt run --wasi [--root DIR] COMMAND.wasm -- [ARGS...]` for WASI Preview 1 commands. The optional directory grants read and write access at `/home`. The default grants no directories. Arguments after `--` go directly to the guest.

## C0 profile

- **Source** — One UTF-8 text module per file. Use explicit WAT signatures. The lexer handles line comments, nested block comments and string escapes. Parenthesis nesting is limited to 256 levels.
- **Core** — The validator uses the WebAssembly 2.0 feature set without SIMD or the reference-types extension. It supports i32, i64, f32, f64, functions, locals, globals, structured control flow, tables, memory32, data segments and bulk memory. The [byte buffer example](examples/bytes.watt) parses decimal integers, copies UTF-8 bytes and encodes unsigned LEB128. C0 strips custom sections, including debug names. Annotations, threads, GC, memory64 and components are unsupported.
- **Linking** — An ordinary `import` stays in the binary even if its module name looks like a path. [`import-source`](https://watt-lang.jheusala.chatgpt.site/docs/modules) resolves relative to the importing file. The entry and resolved files must be inside `--root DIR` (default current directory). C0 checks canonical paths, rejects cycles and links each file once per build in depth-first declaration order. The import depth limit is 64 modules. Libraries may define functions and import other local functions. Only the entry may own state, initialization or host imports. Signatures must match exactly. C0 links all library functions and exposes only entry exports.
- **Tests** — Write `(test (args ...) (expect integer))` directly inside an exported function. Use i32 or i64 parameters and exactly one integer result. C0 checks all declarations and emits only the entry file's tests. For multiple exports of one function the lexicographically first name is the binding. Test libraries by passing them as entries.
- **Execution** — `run` calls a zero-argument i32 export named `main` or selected by `--invoke NAME`. Use .wasm for binaries and .wat or .watt for text. Pure invocations and test targets receive no WASI or native imports. Each invocation or test gets fresh instances and 1,000,000 fuel units, with 16 MiB per memory and 10,000 elements per table. These limits apply to guest execution. Use trusted local sources and modules.

## Verify and rebuild

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
scripts/verify.sh
scripts/bootstrap.sh
```

The independent check in `scripts/verify.sh` needs WABT (`wat2wasm`, `wasm-validate`) and Node.js. It assembles reference modules, validates C0 output, checks imports and exports and runs the same suite in a second engine. The expected results are `1,1,0`. Set `WATT` to an absolute executable path to check another build. Tested with Rust 1.98.1, Wasmtime 25.0.3, WABT 1.0.41 and Node.js 24.

Run `scripts/seed.sh` with registry access once to vendor the locked crates, test the vendored build and create `target/watt-c0.tar.gz`. The generated vendor tree and archive stay outside Git. Transfer the archive to a machine with the pinned Rust toolchain and a native linker. In a fresh directory, extract it and run these commands without registry access.

```sh
cargo --config scripts/vendor.toml build --frozen
cargo --config scripts/vendor.toml test --frozen
```

The Rust dependencies belong to C0 and its host. Generated modules need only a compatible WebAssembly host and any explicit native bindings.
