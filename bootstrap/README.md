# C1 bootstrap profile

[compiler.watt](compiler.watt) is a single-file WATT compiler. It reads text from a WASI directory, scans nested lists, resolves function signatures before bodies, checks the numeric operand stack and emits WebAssembly binary sections. It has no assembler, compiler or process imports. It can compile its own source.

An unresolved function or global name reports its namespace, identifier, source path and zero-based UTF-8 byte offset. For example, `call $absent` produces `compiler: unknown function $absent near byte …`. The guest decodes quoted identifiers and displays each byte of a control character or Unicode line or paragraph separator as `?`. A failure in a source dependency also reports the entry import location. Numeric index errors remain separate.

WATTLE and Studio accept up to 1,024 bytes of diagnostic text after removing the final newline. The compiler keeps messages that fit intact. For longer messages it can replace long identifiers and library path components with `...` while keeping the entry path and byte offsets. When a duplicate test would repeat a long entry path, the shorter message gives the previous byte first and ends at the rejected test.

Two exports with the same decoded name conflict even when both refer to the same function. The guest points to the first byte inside the later name’s quotes, including when a separate export precedes an inline export in the source. For ordinary WAT the native validator points to the opening parenthesis of the conflicting `(export …)`.

An inline test needs a function export. Both an inline export and a separate module export work. If the export is missing, the compiler points to the opening parenthesis of the test in its source file. The diagnostic includes the function identifier when present. An anonymous function has no identifier, even if its test has a name.

An unrecognized instruction emits an `unknown operator` line before the existing file and byte location on stderr. The source tool uses that line to distinguish instruction errors and maps the generated position to the original source for editors.

## Reproduce the fixed point

From the repository root, run `cargo build --locked` and `scripts/bootstrap.sh`. The script needs WABT and Node.js 24 with `node:wasi` enabled. Node may print an experimental WASI warning. Use only trusted compiler inputs for the independent Node check.

The [roadmap](https://wattlang.site/docs/mvp) names the temporary Rust compiler C0 and the next three generations C1, C2 and C3. C0 emits C1. C1 reads the same source to emit C2. C2 repeats this to emit C3. The script compares the last two files byte for byte. C0 uses a different binary encoding. The guest uses fixed-width five-byte unsigned LEB128 for lengths patched after emission. Ordinary production modules omit paths, clocks and custom sections. A [benchmark harness](measure.md#save-a-harness-in-studio-or-the-virtual-shell) uses minimal section lengths and a separate `watt.bench.v1` declaration so the native runner can reproduce its exact bytes.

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
- `check SOURCE -o TEMP.wasm` emits a disposable module or standalone numeric suite for the [source index](agent.md#index-saved-sources). The host validates the bytes and discards them. WATTLE uses the same command for `check SOURCE`.
- `target SOURCE -o TEMP.wasm` builds an implementation for independent tests. It retains any required coverage minimum. The shell uses this command only for temporary builds.
- `bound SOURCE -o COPY.wasm` appends [source import identities](compatibility.md#guest-import-identities) for offline analysis. Ordinary builds omit them.
- `mapped SOURCE -o COPY.wasm` appends a [source map](measure.md#guest-source-map) for profiling. Ordinary builds omit the map.
- `cover SOURCE -o COPY.wasm` adds [line probes](compatibility.md#line-coverage) for the test runner. For a complete measurement, use `test SOURCE --coverage` in the shell.
- `test --emit-wasm SOURCE -o SUITE.wasm [--module OUT.wasm] [--report JSON | --cases JSON] [--suite FILE]` emits a separate numeric suite and an optional [test report](compatibility.md#guest-reports). Add `--module` to retain the production module from the same compilation. Use the host's `watt test SUITE.wasm --target MODULE.wasm` to execute it. If the suite has a minimum, supply the source with `--target SOURCE` instead.
- Use `--cases JSON` instead of `--report JSON` for the bare array of validated cases. The native typed compiler uses this to validate identities without hashing two extra artifacts. Extraction reuses the declaration ranges saved during validation. Source spans count byte offsets and one-based Unicode scalar columns. This array is not a report. Use `--report` for digests and comparisons.
- The seed uses the private `assert-plan SOURCE` command with an isolated module containing only assertions. It checks each constant condition and returns one byte per assertion (`C` for constant, `D` for dynamic). The seed erases passing constant assertions before assembling raw WAT. The guest checks and lowers dynamic conditions in their function context.
- Tools use the private `record-layout SOURCE NAME` command to read record descriptors and declaration spans from the original entry. It prints a JSON object or null and writes no files. The checked source query validates bodies and imports separately.
- A [standalone test source](../examples/agent/checks.watt) declares an interface and a test suite. Use the same extraction command without `--module`. In either shell, `test checks.watt --impl math.watt` builds both inputs temporarily and runs only the external tests.

Use `--suite checks.watt` after the output options to [combine tests](compatibility.md#combined-tests) from the entry and an independent suite. Inputs share the source and token arenas. The compiler finishes the production module before reusing the function table for the external interface. During extraction, two unused section buffers hold the case index and temporary ID input. Section eight holds the trap map until the compiler copies it into the [suite metadata](compatibility.md#combined-tests).

The compiler requires exactly this argument order. Use workspace-relative paths or absolute paths under `/home/`. Command arguments reject empty components, `.` and `..`. The compiler reads the source and checks test declarations before opening the output. Use distinct regular files. Native directory writes truncate the output in place. Disk mode publishes changes only on success. A normal return succeeds. Errors go to stderr with exit status 2. Source diagnostics use zero-based byte offsets.

## Supported input

The [shared profile](compatibility.md#shared-source-profile) lists supported module fields, scalar types, instructions and validation limits. C0 remains available for the wider [seed profile](seed.md#c0-profile).

The guest resolves [`import-source`](https://wattlang.site/docs/modules) against the importing file. Relative imports may use `.` and `..` within the workspace. Runtime dependencies link once per normalized path in depth-first declaration order. [Type-only imports](compatibility.md#local-bindings) check an exported signature in isolation. The guest rejects cycles, missing exports and incompatible signatures. Function names and indices are local to each module. Libraries can declare types, define functions and import local functions. Only the entry supplies native imports, state, public exports and suite cases. Compile libraries as entries to run their tests. Ordinary WAT imports retain their exact module and item names.

The parser checks its own subset and does not implement every WAT validation rule. Validate binaries independently before execution.

If a local import is missing, the compiler names the requested path and the byte offset of its declaration. For a nested import it also reports the entry's import location so editors can highlight the dependency edge in the open file. If the spelling exceeds the diagnostic space, the message retains its locations.

## Limits and host boundary

The guest shares 4,096 declaration slots between source types and tag signatures.
It allocates six pages on demand for [GC type records](compiler.watt#L1610)
and up to 20,480 field bindings across the source graph. The maximum
supertype chain has 63 edges. These limits describe compiler storage.
They grant no heap or execution capability to a compiled program.

The CLI and WATTLE host accept `WATT_TEST_CASES` as a positive unsigned 32-bit count (default 1,024). The compiler counts inline declarations and external cases before allocating the test table. The smaller of this count and the grant determines its size. Duplicate checks run after allocation. Raising the grant for a small suite requires no extra pages, even with large function bodies or an external suite. Large suites also need enough memory, output space and execution fuel. Hosts can set the compiler’s exported mutable i32 global `watt_test_cases` before `_start`. This grant belongs to the compiler instance. Production modules gain no exports. Older compilers keep their own limit.

The guest starts with 210 memory pages (13.125 MiB). The last initial page holds [semantic types and lexical bindings](types.md#limits). The first 64 KiB hold arguments, constants and scratch space. Up to 64 modules share 983,039 bytes of source. Each normalized path fits in 512 bytes. The 2 MiB token arena holds 131,069 usable 16-byte slots and three reserved slots. Each parenthesis and atom costs one slot. Reading and scanning stop at the first excess byte or token. The diagnostic reports the minimum demand across the project, the limit and the zero-based byte offset in the offending file. A final entry location points to the import when a dependency fills the arena. List nesting is limited to 128 levels. Structured control and indirect calls share a separate limit of 128 active frames. Production symbol namespaces have 4,096 slots. Generated test exports use a separate table. Each 128-byte slot holds case identity data, a merged export name view and a pending index address. Those fields use independent indices. The compiler reserves additional pages before any report spill. Function aliases and globals have separate 4,096-entry lookup caches. An index hint is used only when its current spelling and visibility match. Collisions fall back to the same reverse search used for shadowed labels. A signature holds up to 126 parameter and result types combined. Each section has 256 KiB. The production module and suite share a 4 MiB output arena. With `--module`, the suite starts immediately after the production bytes. Each report digest covers only its own module. Test reports start in the retired 256 KiB table section. Larger reports move to new 64 KiB pages after the initial memory, subject to the host memory grant (`WATT_MEMORY_BYTES` on Wasmtime). The compiler moves the pending suite digest with the report. If growth fails, compilation stops before opening any output. A 1 MiB copy of the entry text preserves source positions across string decoding. The argument string buffer is 3,584 bytes including terminators.

The trusted inputs are the source tree, pinned Rust seed toolchain and dependencies, Wasmtime and its WASI Preview 1 adapter, and the host's workspace grant. The [command ABI](https://wattlang.site/docs/bootstrap) uses memory32 exports `memory` and `_start` with no arguments or results for the latter. The host supplies the module basename at argv[0], the arguments after `--` unchanged, and stdin, stdout and stderr. Either `--root DIR` or `--disk DISK` grants a preopen at fd 3, named `/home`, with read and write access. The two options are mutually exclusive.

Allowed imports under `wasi_snapshot_preview1` are `args_sizes_get`, `args_get`, `fd_prestat_get`, `fd_prestat_dir_name`, `path_open`, `fd_read`, `fd_write`, `fd_close` and `proc_exit`. No network, process launch or native build tools are exposed. The host validates modules with wasmparser and limits command execution to 500 million fuel units and a 30-second Wasm deadline. By default, memory and table sizes are constrained by Wasmtime, the Wasm module and available host resources, not additional WATT caps. Operators can configure `WATT_MEMORY_BYTES` and `WATT_TABLE_ELEMENTS` for tighter limits. Blocking host I/O and native compilation fall outside that deadline.

Commands explicitly launched with `--allow-ai` can import [one host text function](ai.md#guest-abi). Their deadline is 125 seconds. The bootstrap process never requests this capability.

## Acceptance checks

The bootstrap script uses an empty tool search path for guest rebuilds. WABT validates compiler generations and fixture binaries. Node checks compiler imports and exports, runs every square suite against targets from every generation, and independently rebuilds C3 with Node’s WASI host. It also uses the instrumented compiler to reproduce C3 and the instrumented copy byte for byte. The Node check caps transfers at 257 bytes to exercise short reads and writes. All 16 generation pairs must produce 1, 1 and 0 for the two correct implementations and the mutant. The same malformed sources must fail across generations. Cargo integration tests also edit the compiler source, check output changes and exercise argument boundaries, workspace isolation, resource limits and test extraction.

The byte comparison demonstrates reproducibility for these inputs. It does not prove compiler correctness. See the [MVP 2 disk workflow](mvp2.md) for persistent storage and the guest shell and tools.
