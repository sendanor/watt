# C1 bootstrap profile

[compiler.watt](compiler.watt) is a single-file WATT compiler. It reads text from a WASI directory, scans nested lists, resolves function signatures before bodies, checks the integer operand stack and emits WebAssembly binary sections. It has no assembler, compiler or process imports. It can compile its own source.

## Reproduce the fixed point

From the repository root, run `cargo build --locked` and `scripts/bootstrap.sh`. The script needs WABT and Node.js 24 with `node:wasi` enabled. Node may print an experimental WASI warning. Use only trusted compiler inputs for the independent Node check.

The [roadmap](https://watt-lang.jheusala.chatgpt.site/docs/mvp) names the temporary Rust compiler C0 and the next three generations C1, C2 and C3. C0 emits C1. C1 reads the same source to emit C2. C2 repeats this to emit C3. The script compares the last two files byte for byte. C0 uses a different binary encoding. The guest uses fixed-width five-byte unsigned LEB128 for lengths patched after emission. It omits paths, clocks and custom sections.

For a minimal manual run, use a dedicated directory. Only grant write access to files the guest may change.

```sh
watt=target/debug/watt
mkdir -p target/bootstrap
cp bootstrap/compiler.watt examples/hello-wasi.wat target/bootstrap/
"$watt" build target/bootstrap/compiler.watt -o target/bootstrap/c1.wasm
"$watt" run --wasi --root target/bootstrap target/bootstrap/c1.wasm -- build compiler.watt -o c2.wasm
"$watt" run --wasi --root target/bootstrap target/bootstrap/c2.wasm -- build compiler.watt -o c3.wasm
cmp target/bootstrap/c2.wasm target/bootstrap/c3.wasm
"$watt" run --wasi --root target/bootstrap target/bootstrap/c3.wasm -- build hello-wasi.wat -o hello.wasm
"$watt" run --wasi target/bootstrap/hello.wasm
```

The last command prints `Hello world!` and a newline.

## Guest commands

- `build SOURCE -o MODULE.wasm` emits production code.
- `test --emit-wasm SOURCE -o SUITE.wasm` emits a separate integer suite. Use the host's `watt test SUITE.wasm --target MODULE.wasm` to execute it.

Both commands require exactly this argument order. Use workspace-relative paths or absolute paths under `/home/`. Command arguments reject empty components, `.` and `..`. The compiler reads the source and checks test declarations before opening the output. Use distinct regular files. Native directory writes truncate the output in place. Disk mode publishes changes only on success. A normal return succeeds. Errors go to stderr with exit status 2. Source diagnostics use zero-based byte offsets.

## Supported input

The bootstrap compiler implements the subset needed for its own source and shared fixtures. C0 remains available for the wider [seed profile](../README.md#c0-profile).

- One anonymous text module per file with function imports, functions, one optional memory32, mutable i32 globals and active data segments at constant offsets. Function and memory exports use one inline `(export "name")` per declaration. Imports precede function definitions.
- Explicit i32 and i64 parameters, locals and at most one result. Use named or numeric references. Functions can call later definitions. Use one name per named parameter or local declaration.
- Flat or folded scalar instructions from the opcode table in the source. Use folded `block`, `loop` and `if` without result values. Each arm leaves the stack at its entry height. End a block immediately after an unconditional transfer. Use integer loads and stores with optional `offset=N`, and `memory.copy`.
- Signed or unsigned decimal and hexadecimal integers, line and nested block comments, UTF-8 bytes and common string escapes including hexadecimal byte escapes.
- Inline `(test (args ...) (expect N))` declarations before the first instruction of an exported function. Multiple tests share a target binding. The same test ABI applies across generations.

The guest resolves [`import-source`](https://watt-lang.jheusala.chatgpt.site/docs/modules) against the importing file. Relative imports may use `.` and `..` within the workspace. Each distinct normalized path loads once in depth-first declaration order. The guest rejects cycles, missing exports and incompatible signatures. Function names and indices are local to each module. Library files may only define functions or import other source functions. Only the entry supplies native imports, state, public exports and suite cases. Compile libraries as entries to run their tests. Ordinary WAT imports retain their exact module and item names.

The guest lacks floating point, tables, the general WAT grammar and JSON reports. The parser checks its own subset and does not implement every WAT validation rule. Validate binaries independently before execution.

## Limits and host boundary

The guest uses 192 memory pages (12 MiB). The first 64 KiB hold arguments, constants and scratch space. Up to 64 modules share 983,039 bytes of source. Each normalized path fits in 512 bytes. Tokens occupy 16 bytes each in a 2 MiB arena. Nesting is limited to 128 levels. Each namespace has 4,096 slots. A signature holds at most 120 parameters. Each section has 256 KiB and the final module has 4 MiB. The argument string buffer is 3,584 bytes including terminators.

The trusted inputs are the source tree, pinned Rust seed toolchain and dependencies, Wasmtime and its WASI Preview 1 adapter, and the host's workspace grant. The [command ABI](https://watt-lang.jheusala.chatgpt.site/docs/bootstrap) uses memory32 exports `memory` and `_start` with no arguments or results for the latter. The host supplies the module basename at argv[0], the arguments after `--` unchanged, and stdin, stdout and stderr. Either `--root DIR` or `--disk DISK` grants a preopen at fd 3, named `/home`, with read and write access. The two options are mutually exclusive.

Allowed imports under `wasi_snapshot_preview1` are `args_sizes_get`, `args_get`, `fd_prestat_get`, `fd_prestat_dir_name`, `path_open`, `fd_read`, `fd_write`, `fd_close` and `proc_exit`. No network, process launch or native build tools are exposed. The host validates modules with wasmparser and limits command execution to 500 million fuel units, a 30-second Wasm deadline, 16 MiB per memory and 10,000 elements per table. Blocking host I/O and native compilation fall outside that deadline.

## Acceptance checks

The bootstrap script uses an empty tool search path for guest rebuilds. WABT validates compiler generations and fixture binaries. Node checks compiler imports and exports, runs every square suite against targets from every generation, and independently rebuilds C3 with Node’s WASI host. The Node check caps transfers at 257 bytes to exercise short reads and writes. All 16 generation pairs must produce 1, 1 and 0 for the two correct implementations and the mutant. The same malformed sources must fail across generations. Cargo integration tests also edit the compiler source, check output changes and exercise argument boundaries, workspace isolation, resource limits and test extraction.

The byte comparison demonstrates reproducibility for these inputs. It does not prove compiler correctness. See the [MVP 2 disk workflow](mvp2.md) for persistent storage and the guest shell and tools.
