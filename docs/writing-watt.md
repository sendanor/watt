# Writing clear WATT

Use this guide when adding or reviewing WATT. Keep the public API small. Show how a function behaves at its boundaries with tests. Choose a language feature when it makes a specific invariant, data layout or dependency easier to see.

## Choose the compiler first

| Destination | What to use | How to check it |
| --- | --- | --- |
| Ordinary application or library | The [shared WAT profile](../bootstrap/compatibility.md), local bindings, typed WATT and inline tests | Build the entry and test each library separately. |
| Rust CLI tests | [Contracts and generated tests](../bootstrap/contracts.md) | Name boundary cases. Use an independent oracle. Test a faulty implementation with the same suite. |
| [Offline proofs](../bootstrap/proof.md) | Stateless i32 functions with explicit contracts | Keep the guarantee independent of the body. Check final Wasm. Preserve a failing example alongside the passing one. |
| [Benchmarks and profiles](../bootstrap/measure.md) | Export a deterministic i32 function and keep its input range explicit. Use a standalone suite across compiler generations. | Check fixture results first. Compare identical workloads. Report changes to limits separately. |
| [Agent drafts](../bootstrap/agent.md) | Index local exports and reuse compatible functions with `import-source`. Keep checks in a separate suite. | Review tests, contracts, workloads and limits individually. Rebuild accepted source offline. |
| Rust CLI source tools | [Macro expansion, pipelines and source edits](../bootstrap/source-tools.md) | Inspect `watt expand --json`. Pass expanded source to a guest compiler. |
| [Shell](../bootstrap/shell.watt) and [disk utilities](../bootstrap/tools.watt) | Features understood by the guest compiler, its WASI host and the coverage harness | Rebuild and restart both disk formats with `scripts/environment.sh`. |
| [Compiler seed](../bootstrap/compiler.watt) | WAT that the initial assembler and subsequent WATT generations can both compile | Run `scripts/bootstrap.sh`. C2, C3 and the independent WASI rebuild must agree byte for byte. |

Check the actual build path. Cargo assembles the bundled compiler and source tool as plain WAT before embedding them in the native CLI. The compiler source must remain self-contained until the seed supports linking that source graph. The guest coverage harness also parses the bootstrap sources directly as WAT. Update and verify every consumer before introducing syntax it cannot read. The [roadmap](https://wattlang.site/docs/mvp) includes proposals.

## Start with one visible behavior

```watt
(module
  ;; Limit a requested byte count to the available space.
  ;; @param requested Unsigned byte count supplied by the caller.
  ;; @param available Unsigned capacity in bytes.
  ;; @returns {i32} The smaller byte count.
  (func $bounded_count (export "bounded_count")
    (param $requested i32) (param $available i32) (result i32)
    (test (args 3 8) (expect 3))
    (test (args 8 8) (expect 8))
    (test (args -1 8) (expect 8))
    (if (result i32) (i32.lt_u (local.get $requested) (local.get $available))
      (then (local.get $requested))
      (else (local.get $available)))))
```

Name a boundary case when its purpose is easy to miss. For example, `(test $unsigned_limit (args -1 8) (expect 8))` gives the last case a stable name. For [expected traps](../examples/contracts/numbers.watt), specify the exact Wasm trap and add a nearby input that returns normally.

The last case checks unsigned comparison. The bit pattern of `-1` represents the largest unsigned `i32`. Save this example as `target/bounded.watt` after building the CLI. Run the checks below from the repository root.

```sh
watt=target/debug/watt
"$watt" fmt target/bounded.watt --check
"$watt" lint target/bounded.watt --strict
"$watt" test target/bounded.watt
"$watt" build target/bounded.watt -o target/bounded.wasm
```

## Organize by responsibility

- Give each file one cohesive job. Keep memory, tables, mutable globals, initialization and native imports in the entry module. Put reusable calculations in a function library. Keep memory-dependent operations close to the module that owns the bytes.
- Bind a local function with [`import-source`](../examples/link/src/main.watt). Use a [type-only binding](../examples/compat/type-only.watt) when only the signature is shared. Keep paths relative and inside the workspace. An ordinary `import` requests a runtime capability.
- Export the smallest useful interface. Give functions, parameters, locals and labels names such as `$copy_stream`, `$remaining` and `$read_byte`. Use `$PascalCase` for types. Preserve established external names and ABI order. Numeric indices are useful in small fixtures that specifically exercise index resolution.
- Put declarations before bodies. Within a function, place exports and the signature first, then tests, locals and value bindings, then executable code. Keep one logical operation per line when it has its own effect, trap or branch.
- Use two spaces per nesting level. Prefer folded expressions for short calculations and calls. Use flat sequences when their stack flow is easier to read. Name an intermediate if readers must mentally reconstruct a deep expression. Use `local.tee` when the saved and immediately consumed values are intentionally identical.
- Give loops a descriptive label, a visible stop condition and an update that makes progress. Keep each branch's stack shape explicit. Use a result-bearing `if` when both arms produce a value. A `select` evaluates both candidates, so avoid it when either candidate can trap or has effects.
- Write comments in English. Explain ownership, byte units, signedness, bounds, observable ordering and failure behavior. Put documentation immediately before its declaration. Use `@param` without the leading dollar sign and check `@returns` with `watt doc FILE --strict` in the native CLI, virtual shell or Studio. Verify the rendered names and types, especially on anonymous exports and type references.

## Choose a representation

| Need | Use | Review |
| --- | --- | --- |
| Another name for the same scalar | [`alias`](../examples/types/identity.watt) | Both spellings should be interchangeable. |
| Two values that must never mix | [`distinct`, `wrap`, `unwrap`](../examples/types/branches.watt) | Convert at a deliberate boundary. Keep the semantic type through calls and branches. The Wasm ABI erases it. |
| A required export or record shape | [`interface` and `implements`](../examples/types/interfaces.watt) | Check missing members, signatures and write permission. |
| A repeated algorithm over multiple types | [`generic` and `specialize`](../examples/types/generics.watt) | Use the narrowest useful constraint. Test each distinct specialization and reuse an existing instance for aliases. |
| A structured byte layout | [`record`, `sizeof`, `alignof`, `offsetof`](../examples/types/records.watt) | Name fields. Confirm alignment, exclusive end and little-endian representation against an independent reader. |
| A borrowed region | [`with-object`, `object.at`, `object.addr`](../examples/types/points.watt) | Use literal offsets for known positions and checked dynamic offsets otherwise. Keep the address inside its lexical scope. Use `readonly` for readers. Other aliases may still write. |
| Fixed immutable data | [`value`, `append`, `value.get`, `value.len`](../examples/types/immutable.watt) | Check that appending preserves the original and evaluates each initializer once. Use memory for variable-sized streams. |
| Repeated expression with an argument that must run once | [A private macro](../examples/source/macro.watt) | Prefer a regular function when it expresses the same intent. Check argument order, traps and caller-local isolation after expansion. |
| Filtering, mapping and reducing integer literals | [A pipeline](../examples/source/pipeline.watt) | Compare with `--unfused`. Keep stages total and free of effects when fusing. |

See the [types and memory guide](../bootstrap/types.md) for precise lifetime and layout rules.

## Make system code auditable

Draw the memory map in a comment beside the memory declaration. Identify which routines own each range and which may reuse it. Give every shared buffer a unit, capacity and lifetime. Explain the origin of ABI constants, especially offsets, flags and rights. Validate lengths before pointer arithmetic. Check that the entire access fits. Use unsigned comparisons for sizes and addresses. Distinguish invalid data, traps and host errors.

The [shell](../bootstrap/shell.watt) keeps shell arguments live while constructing the child argument vector. Reading one byte at a time lets the child inherit unread standard input. The [file tools](../bootstrap/tools.watt) separate opening a file, copying a stream and retrying short writes. Zero bytes read mean EOF. Zero bytes written with pending data mean failure. Check return codes and close every owned descriptor on success. Never grant a loader, directory or network capability implicitly.

## Review the result

1. Read the diff and run `watt fmt FILE --check`, `watt lint FILE --strict` and [`watt lint FILE --style`](../bootstrap/source-tools.md#check-documentation-and-inline-tests). Check every missing test against the actual suites. Document each implementation immediately above its declaration. Review naming, ownership, branching and signedness yourself.
2. Run examples at both boundaries. Include failures, overflow, exhausted space and traps when relevant. Derive expected values independently. Keep the old tests when fixing an implementation. Explain changed expectations and thresholds separately.
3. Exercise the exported ABI with a second implementation or host. Compare release bytes before and after a test-only edit. Keep tests and instrumentation out of production Wasm.
4. For a tool that edits WATT, query the current revision, preview the smallest field patch, then reparse and type-check before writing. Retain all unrelated text. See [the editing API](../bootstrap/source-tools.md#preview-a-precise-change).
5. Follow the [repository checks](../AGENTS.md) for release, compatibility, offline builds and coverage. Keep the README examples runnable.
