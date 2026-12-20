# MVP 3 compiler compatibility

[The roadmap](https://watt-lang.jheusala.chatgpt.site/docs/mvp) calls for agreement between C0 and the guest compiler. This page tracks the shared profile and remaining gaps. Full WAT conformance is still open.

## Reproduce the comparison

Build C0, then run these checks from the repository root with WABT and Node.js 24 on PATH. The [offline build](../README.md#verify-and-rebuild) uses the same scripts after vendoring.

```sh
cargo build --locked
cargo test --locked
scripts/bootstrap.sh
scripts/compat.sh
scripts/environment.sh
```

- The CLI tests check successful compilation, invalid syntax, type mismatches, bad imports and preservation of existing output on compilation errors.
- The bootstrap check rebuilds the compiler through C3, compares C2 and C3 byte for byte and repeats the last rebuild in Node's WASI host. It checks passing and failing implementations across generations.
- The compatibility check rebuilds C3 with an empty guest tool search path. It feeds unchanged [WAT fixtures](../examples/compat) to C0, C3 and WABT. WABT validates the binaries. Node executes them and checks values, memory, initialization, table calls and traps. For WATT inputs it checks native imports, re-exports, report contents, SHA-256 digests and both directions of suite reuse.
- The environment check repeats the guest rebuild and shell tests on an image and a Git-backed directory. It exercises report generation on both disks and after both restarts.

## Shared source profile

| Area | Supported guest input |
| --- | --- |
| Source | One anonymous UTF-8 text module. Line and nested block comments, common string escapes and hex byte escapes. |
| Functions | Explicit function types, named or numeric type uses, parameters, locals and zero or one result. Numeric types are i32, i64, f32 and f64. Use one declaration per named parameter or local. |
| Bindings | Native function imports and local source imports before functions. Forward calls, separate exports, multiple function aliases and re-exports. One optional start function with no arguments or results. |
| Control | Flat or folded scalar instructions. Folded `block`, `loop` and `if` with no parameters and up to one result. Named and numeric block labels, `br`, `br_if`, `br_table`, `return`, `unreachable`, `nop`, `drop` and untyped `select`. End a sequence after an unconditional transfer. |
| Numbers | Core scalar arithmetic, comparisons, conversions, reinterpretation, sign extension and saturating truncation. Decimal and hexadecimal literals, separators, exponents, infinities and NaNs with optional payload. The guest rounds ratios directly to the target precision with ties to even. Limit floating literals to 768 mantissa digits and exponent magnitudes to 4096. |
| State | Mutable and immutable numeric globals with matching constant initializers. One optional memory32 and one optional funcref table with minimum and optional maximum. Use at most one inline export per state declaration. |
| Memory | Scalar loads and stores, optional `offset=N` then `align=N`, size, growth, copy, fill, active data at constant i32 offsets, passive data, `memory.init` and `data.drop`. |
| Table | Active element segments with a constant i32 offset and function indices. Indirect calls use an explicit `(type ...)` on table zero. |
| Tests | Inline integer tests in exported entry functions, separate Wasm suites and JSON reports. Tests precede instructions. The lexicographically first export names the binding. |

See the [guest limits](README.md#limits-and-host-boundary) for resource bounds. The [C0 profile](../README.md#c0-profile) is wider. Outstanding work includes multi-value signatures, flat structured control, general unreachable-code validation, non-function native imports, more WAT abbreviations and the broader conformance corpus. Keep validating generated modules independently.

## Local bindings

The [module model](https://watt-lang.jheusala.chatgpt.site/docs/modules) separates local source lookup from runtime imports. The shared type-only form below is a project convention. It checks a named function export and introduces a local WAT function type.

```watt
(module
  (import-source "library.watt" "inc" (type $step (func (param i32) (result i32))))
  (func $double (export "double") (type $step)
    local.get 0 i32.const 2 i32.mul))
```

Both compilers check the library, including the exact parameter and result types. This edge contributes no runtime function, import or export. Check [type-only.watt](../examples/compat/type-only.watt) for the same check through a re-export. A type-only check can read a file again when another edge links its code.

[bindings.watt](../examples/compat/bindings.watt) uses the same module and item strings for two different bindings. The `import-source` function resolves through [reexport.watt](../examples/compat/reexport.watt) to the local increment function. The ordinary `import` stays in the binary. The test host supplies a doubling function for it. With input 3 the two bindings return 4 and 6.

## Guest reports

After the bootstrap check, run the following in a fresh workspace.

```sh
watt=target/debug/watt
work=$(mktemp -d target/reports.XXXXXXXX)
cp examples/compat/*.watt "$work/"
"$watt" run --wasi --root "$work" target/bootstrap/c3.wasm -- build type-only.watt -o main.wasm
"$watt" run --wasi --root "$work" target/bootstrap/c3.wasm -- test --emit-wasm type-only.watt -o tests.wasm --report tests.json
"$watt" test "$work/tests.wasm" --target "$work/main.wasm"
cat "$work/tests.json"
```

The guest writes `generator` as `watt-guest/1`. Its `tests` records follow the [C0 report format](../README.md#try-it). Each digest covers the bytes produced by that compiler. Different valid Wasm encodings can yield different hashes. Use C0 for `--compare`. The shell accepts `test SRC OUT SUITE REPORT` to build both artifacts, write the report and run the suite in one disk session.
