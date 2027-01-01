# Source tools

Use the local CLI after [building C0](seed.md#build-c0). Commands below run from the repository root. They work offline. Both shells run the [WATT formatter, documentation generator, linter and query tool](source.watt). The native CLI also checks for compilation errors during queries and provides editing and language server features. You can also [write a transformation in WATT](#write-a-tool-in-watt).

## Check documentation and inline tests

Run `watt lint FILE --style` for text diagnostics. Add `--strict` to fail on a finding. This mode works offline with the same WATT checker in the native CLI, the virtual shell and Studio. The native CLI accepts the file outside the virtual disk and passes an isolated copy to the checker.

### Review a file before linking

When a unit still refers to missing functions or imports, run these commands in the native CLI, WATTLE or Studio.

```sh
watt lint main.watt --style --source-only
watt doc main.watt --format tasks --source-only
```

Both commands read one file with the WATT source tool. They do not compile the program, load dependencies or save edits. The input must still be readable by the source parser. Combine either command with `--strict` to fail on warnings. Omit `--source-only` for normal compiler diagnostics. The isolated mode rejects `--external` and `--root`.

### Style findings

- `MISSING_DOC` requires a description in the adjacent comment group above a function or its generic wrapper. Empty comments and task lines do not count as descriptions. A blank physical line breaks the group. Describe the behavior, units, ownership or failure conditions that a caller needs to know.
- `NO_INLINE_TEST` flags a function with an inline export or a generic function that declares a result and lacks an inline test or property. Check separate suites before adding a duplicate test. Standalone export declarations and external suites are outside this rule.
- `UNUSED_LOCAL` points to a named local without a `local.get`, `local.set` or `local.tee` reference in its function. The checker counts decimal and hexadecimal indices after all parameters and preceding unnamed locals. Type aliases and generic type parameters can start an unnamed group. In drafts, separators must occur between digits. For example, `0x0_0` refers to slot zero. Incomplete operands such as `0x` and `0_` leave the warning visible and do not resolve to a call target on hover.
- `REDUNDANT_ADD_ZERO` identifies the flat sequence `i32.const 0 i32.add` inside a body, including nested blocks.

In either shell, `lint --strict FILE` runs the last two checks and validates [parameter and return tags](#read-a-function). Options also work after the file. Omitting `FILE` selects the editor buffer after saving, or `main.watt` in a local shell. Diagnostics use one-based line and column numbers. A UTF-8 character counts as one column.

### Limit lint output

By default, lint displays 100 warnings per command. The checker continues counting findings after reaching the display limit. Text output ends with a summary when warnings were omitted. The host can set `WATT_LINT_DIAGNOSTICS` to a positive unsigned 32-bit count. Output buffers and execution budgets still apply. The limit does not suppress compiler errors or change the exit status.

```sh
WATT_LINT_DIAGNOSTICS=200 watt lint main.watt --style --source-only --json
```

`lint --style --json` returns a `diagnostics` array and the exact `omitted` count, including zero. Style findings point at the function's opening parenthesis. Regular `lint --json` keeps the source snapshot and adds `omitted` only when the list is incomplete. Add `--strict` to return status 1 on warnings while keeping the report. The setting does not change `doc` or `query` output.

The WATT checker's index holds 196,608 lists and atoms and up to 32,768 locals per function. It reuses the formatter's output buffer. Formatting alone skips indexing. The comment index supports up to 65,536 comment spans and 32,768 functions. For external comments use `lint FILE --external STUB`. Neither pass runs your tests or measures coverage.

For a second opinion in a configured Studio session, use `explain main.watt --question "Review the public contracts, memory ownership and missing boundary cases. Cite lines and suggest tests."` This sends the selected source to the configured provider. Review the advice locally. The offline checks never trigger a model call.

## Read a function

```sh
watt=target/debug/watt
src=examples/source/docs.watt
"$watt" doc "$src"
"$watt" doc "$src" --format json
"$watt" doc "$src" --format tasks
"$watt" query "$src" --symbol double
"$watt" lint "$src" --strict
```

In Studio or the virtual shell, use `doc FILE` for Markdown and `doc FILE --format tasks` for the task list. Both commands validate the source with the guest compiler. Add `--strict` to fail on a warning. Use `doc FILE --json` or `lint FILE --format json` for a source snapshot with diagnostics. Both spellings work for both commands. Style checks support text and JSON. Use [`--root DIR`](mvp2.md#limit-source-imports) to limit imports during validation. Use `--external STUB` to include external comments in regular documentation and lint reports.

An explicit `--root DIR` must be an existing directory containing the source file. A scope rejection returns status 2 before opening the file or emitting a report. A lint batch continues with later files and returns the highest status. The native source tools limit each source and documentation file to 4 MiB and stop reading at the first excess byte. Use `query --stdin` to inspect a draft from standard input.

A local `doc --json` report keeps the revision, symbols and documentation of a parseable source when compiler validation fails. It includes an `INVALID_SOURCE` diagnostic and returns status 1, with or without `--strict`. Compiler details can differ between hosts. Usage and file access errors return status 2 without a report.

`doc` accepts Markdown, JSON or task output. `--json` is an alias for `--format json`. Repeating the same output format keeps the same report. Selecting different output formats in a single command returns status 2 before any source or stub is opened.

[The example](../examples/source/docs.watt) doubles a price in cents. Place consecutive `;;` comments or a `(; … ;)` block immediately before a function. Leave a blank line to detach the comment. Put each tag on its own line. Lines inside nested block comments are ignored.

- `@param cents Price before doubling.` documents `$cents`. Add an optional type before the name, as in `@param {i32} cents`. For a quoted name, include the complete identifier, as in `@param {i32} $"net fee" Fee in cents.`. An unknown name produces `UNKNOWN_DOC_PARAM` at that name. A mismatched type produces `DOC_PARAM_TYPE`.
- `@returns {i32} Twice the price.` checks the result type. Use space-separated types in braces for multiple results. `@return` also works. A mismatch or a return tag on a void function produces `DOC_RETURN_TYPE`.
- Use `@example`, `@since`, `@deprecated`, `@internal` and `@see` for context. Examples are text. Inline tests are executable.
- Start a comment line with `TODO`, `FIXME`, `@todo` or `@fixme` to include it in the task report.

Named types in `@param` and `@returns` use WAT identifier rules. For example, `$"A\67e"` and `$Age` match in both inline and external documentation. A quoted name can contain a space or a closing brace. Result order matters, and `$i32` is distinct from the scalar `i32`. The JSON report preserves the spelling in the retained tag.

A standalone `;; @coverage lines >= N%` sets test policy. Source tools omit it from documentation and reserve its former description number so existing edits still address the same prose. Change the minimum directly in the source.

To add external documentation, save this signature stub as `target/prices-docs.watt`.

```watt
(module $prices
  ;; @since 1.0
  ;; @todo Document rounding.
  (func $double (param $cents i32) (result i32)))
```

Run `"$watt" doc "$src" --external target/prices-docs.watt`. Both files must name the same module. Each external function must resolve uniquely and match the parameter names, types and results. WAT identifier escapes are decoded for this comparison. For example, `$"co\70y"` matches `$copy` or the export `"copy"`. A literal quote in an export name remains part of that name.

A conflicting field leaves the original in place and reports both locations with `DOC_CONFLICT`. If two declarations in the external file refer to one function by its name and export alias, both locations can point into that file. [The alias fixture](../tests/external-docs.json) shows the exact spans. The external file supplies documentation only. Merged JSON fields carry the external path in `file`. Tasks contain the tag, text, span and source path in that order.

When two `@param` tags resolve to the same declared parameter, their descriptions are compared even if their WAT identifier spellings differ. The retained field keeps its original ID.

A stub declaration such as `$$tax` has the name `$tax`. It resolves to an implementation with that name or an export with that exact spelling. Two different matching implementations are ambiguous.

An anonymous stub must have an export. Its first export selects the implementation. Generated names such as `#0` and suffixes added to distinguish field IDs remain visible in queries but do not participate in this lookup. A declared `$#0` or an explicit export `"#0"` can still match a stub.

### Resolve external declarations in WATT

In the virtual shell and Studio, try these commands with an implementation and a matching declaration file.

```sh
doc main.watt --external docs.watt
doc main.watt --external docs.watt --format tasks
lint main.watt --external docs.watt --strict
lint main.watt --external docs.watt --format json
```

By default, `doc` prints Markdown and `lint` prints warnings. Both support `--format tasks` and `--json`. Both files resolve from the shell's working directory. The compiler validates the implementation. The documentation file only needs declarations. Use `--strict` to fail on warnings while keeping the report. Style checks use local comments only and support text and JSON output. With an external file, the lint limit keeps the first warnings in report order. Implementation warnings precede conflicts, followed by warnings from the external declarations.

The report keeps the implementation revision, executable fields and inline documentation. A new documentation field carries the external filename and span. Matching values and types appear once. Conflicts preserve the first value and report both locations. The tasks array retains tasks from both files, including conflicting tags. If the compiler rejects a parseable implementation, `doc` still renders the merged Markdown, task list or JSON snapshot and returns status 1. The CLI writes `INVALID_SOURCE` to stderr for Markdown and tasks, or includes it in the JSON snapshot. A missing or incompatible stub returns status 2 without a report.

The internal `source.wasm doc-bind ENTRY STUB` operation reads two files on the same virtual disk. It returns a JSON array of canonical implementation names in stub declaration order. The [alias fixture](../tests/external-docs.json) returns `["f","f"]`. In the local virtual shell, use `exec source.wasm doc-bind main.watt docs.watt` after saving both sources. Studio runs the same module in its interpreter tests.

Both modules must have the same explicit name. The operation matches each declaration against function names and decoded exports, including numeric export references. It compares parameter names, effective types and results. Missing, ambiguous or incompatible matches fail before any array is written. The operation does not compile either file or write to disk.

The guest reuses its syntax index between files. Declaration names, signatures, staged fields, temporary comparisons and the result share a 4 MiB buffer. Selectors containing a NUL byte are rejected. Text reports stage external comments and warnings before rendering so a failed signature check cannot emit a partial report.


The linter checks the program before reporting unused named locals and redundant flat `i32.const 0 i32.add` pairs. For a parseable file, `lint FILE --json` keeps the source snapshot and compiler diagnostic on failure in the native CLI, WATTLE and Studio. The compiler generations can report different locations. Warnings cause exit 1 with `--strict`. Compilation errors cause exit 1 even without it. Invalid arguments, unreadable files and malformed source trees cause exit 2.

### Review SIMD opportunities

The native CLI, WATTLE and WATT Studio include
[`SIMD_INTERLEAVE`](../docs/interleave.md#review-a-source-window) in
ordinary checked lint. It looks for independent SIMD assignments whose
order might change with `watt build FILE --interleave=auto`. This build
option is native only. The default preserves the original order. Style,
external documentation, source-only and tasks reports omit the advisory.

Run `watt lint FILE --simd-hints` on a checked source. Each hint starts
with the file, line and column and ends with `[start,end)` in zero-based
UTF-8 bytes of the original file. The end is exclusive. Add `--json` for
an ordered `hints` array with the same ranges in `span`. Ordinary
lint omits `hints` unless the interleaving review has a suggestion or a
directive to report. Suggestions leave the source, warning budget and `--strict`
status unchanged. Compiler rejection gives an empty array. Use this option
separately from style, external documentation and source-only checks.

`SIMD_I32_QUAD` identifies four adjacent folded `local.set` expressions at
function entry. Each adds two named i32 parameters and writes a different
i32 local. Packing the inputs into vectors permits one wrapping
`i32x4.add`. Measure the complete path including packing and extraction
before changing the program. The detector skips dependencies between
lanes, numeric or quoted operands, calls, memory accesses and reductions.
It neither rewrites the source nor predicts a speedup.

`SIMD_I64_PAIR`, `SIMD_F32_QUAD` and `SIMD_F64_PAIR` recognize two i64, four
f32 or two f64 additions with the same independent bindings. The function
must return each lane directly in assignment order. A reduction, reorder or
an intervening operation stays scalar. `i64x2.add` keeps each lane's wrapping
arithmetic. Consider `f32x4.add` or `f64x2.add` only if NaN payload bits are
unobservable, including at the caller. Preserve the lane mapping, operand
order and signed zero. Keep operations separate to avoid reassociation.

`SIMD_I32_LOAD_QUAD` identifies four adjacent folded `i32.load` operations
at function entry, each reading into a different local. All use the same
base parameter and consecutive four-byte offsets in a single unshared
memory32. Consider `v128.load` only with the original base and first offset.
A wrapping `i32.add` to compute the address could change which accesses
trap. Check [the scalar example](../tests/simd-reads.wat.txt) with aligned,
unaligned and end-of-memory addresses.

`SIMD_I32_STORE_QUAD` requires four consecutive stores of independent i32
parameters in one unshared memory32. The constant base and all four offsets
must fit in the initial allocation. The [example](../tests/simd-writes.wat.txt)
fills the last 16 bytes of a page. Shifting the base one byte higher makes
the fourth store trap after the first three have changed memory. A single
`v128.store` would trap before writing anything, so the linter skips that case.

`SIMD_I8_STORE_GROUP` and `SIMD_I16_STORE_GROUP` apply the same proof to
sixteen consecutive `i32.store8` or eight `i32.store16` operations. The
folded stores must read named i32 parameters and use the same literal base
with offsets increasing by one or two bytes, respectively. All 16 bytes
must fit in the initial allocation of a single unshared memory32. Pack the
low bits in address order with `i8x16.replace_lane` or `i16x8.replace_lane`.
If every value is the same, use the matching `splat`. These operations keep
the scalar stores' modulo truncation. Saturating narrowing changes bytes for
some inputs. Keep the original base and first offset in `v128.store`, and
include packing when measuring the cost.

`SIMD_I32_ARRAY_ADD` recognizes a folded in-place i32 update loop at
function entry. The function initializes one named i32 local with a
four-byte-aligned literal address. The loop loads and stores that address,
adds one nonzero i32 literal with wrapping arithmetic, and advances the
cursor by four. The only branch compares the updated cursor to a literal
exclusive end with `i32.lt_u` and repeats the same loop. The matching loop name
or numeric depth zero resolves the branch. The nonempty range must
fit in one unshared memory32's initial allocation and have no partial
16-byte group. The optional final read returns the cursor. Keep this final
value and the byte range if using `v128.load`, `i32x4.add` with a splatted
increment, and `v128.store`. Measure the whole loop with the same input.

`SIMD_BYTE_EQUAL` identifies a descending, fixed-length byte equality loop
with three named i32 parameters and one unshared memory32. It requires the
same decremented index in both byte addresses, exits only for mismatch or
exhaustion, and rejects shadowed exit/loop labels, extra instructions,
memory selection or offset.
Consider `v128.load`, `i8x16.eq` and `i8x16.all_true` only for complete
16-byte chunks proven in bounds for both ranges without address wrap.
The scalar tail and original-order fallback are necessary: preloading a
chunk with an invalid lower address can turn an earlier mismatch into a
trap. Overlap is harmless for these read-only accesses; unaligned loads
are permitted. Do not infer this hint for NUL scans, writes or recurrent
hashes. Measure actual input lengths and mismatch distributions before
changing the program.

`SIMD_ENDIAN32_BLOCK` identifies a function's initial 64-byte endian-word
conversion loop with an exact one-argument pure byte-reversal helper,
zero-initialized named induction local, stride four and fixed destination
range inside initial memory. Consider `v128.load`, `i8x16.shuffle` and
`v128.store` for four 16-byte groups only under a widened complete-range
bounds and non-wrapping check and a disjoint source/destination proof.
Keep the final induction value 64 and original scalar loop on guard
failure, including partial writes and trap order. This neither matches the
recurrent SHA schedule and rounds nor predicts an implementation speedup.

For the optional rules, the native CLI passes checked source bytes to
the bundled source tool. Its private `simd-review` record contains the
optional findings and the directive audit. The native CLI matches
interleaving windows itself. WATTLE and WATT Studio use the shared
[source tool](source.watt) for both kinds of advice.

### Dismiss one reviewed advisory finding

When a measured result or a program-specific constraint makes a SIMD
suggestion a false positive, place a standard WAT line comment directly
before the first instruction of that particular suggested span:

```wat
;; @lint-ignore SIMD_I32_STORE_QUAD: Packing and extraction cost more for this call.
(i32.store (i32.const 65520) (local.get $a))
```

A directive requires the exact stable rule code, a colon and a nonempty
reason (trimmed WAT whitespace). The reason must contain ordinary visible
Unicode text, not just Unicode whitespace, default-ignorable code points,
common combining-only ranges or blank fillers. Invalid UTF-8, C0/C1/DEL controls other than tab, Unicode
bidi formatting controls, and Unicode line/paragraph separators are malformed
wherever they occur. Legitimate international text may retain joiners and
variation selectors beside visible text. This explicit policy does not attempt
to determine glyph rendering or the linguistic quality of a reason. The
comment must be followed by the proposed first token with only whitespace
in between. It does not apply to a function, file, comment group, arbitrary
range or later finding. A different rule, a moved target or an intervening
comment/token cannot consume it. Consecutive directives for the same next
site are ambiguous and cannot dismiss any finding. This is an ordinary WAT
comment, not new WATT syntax, and the formatter preserves its binding.
Nested block comments, quoted strings, and ordinary prose do not enable it.
It is not counted as source documentation.

The shared allowlist contains `SIMD_I32_QUAD`, `SIMD_I32_LOAD_QUAD`,
`SIMD_I32_STORE_QUAD`, `SIMD_BYTE_EQUAL`, `SIMD_ENDIAN32_BLOCK`,
`SIMD_I64_PAIR`, `SIMD_F32_QUAD`, `SIMD_F64_PAIR`, `SIMD_I8_STORE_GROUP`,
`SIMD_I16_STORE_GROUP`, and `SIMD_I32_ARRAY_ADD`. Other
lint codes are not silenced. The target span covers the complete original
block or loop for the three loop rules, or exactly two, four, eight, or sixteen
adjacent operations as appropriate to the reported rule. The active `hints` array omits a dismissed finding; if a directive
was found, `lint_ignores` records its exact original code, reason, comment
`span`, file, and status (`suppressed`, `unmatched`, `unknown`, `malformed`,
or `duplicate`). When a code contains malformed bytes or disallowed characters,
its audit code may be empty; its exact attempted spelling remains at the
comment span. Unsafe or invisible-only reason text is omitted from the audit
rather than echoing control bytes to a terminal. A suppressed entry also contains the original finding's
half-open `target` span. The text report shows the same audit information
and the target location. This audit is informational, independent of the
warning budget and strict verdict; there is no audit field when no directive
was found. An unmatched directive is reported only when its advisory rules
actually ran. After compiler rejection the mechanism does not suppress or
report advisory findings. Without `--simd-hints`, only the
`SIMD_INTERLEAVE` rule and its own directives can produce an advisory report. Compiler validation,
ordinary lint diagnostics, source/test coverage, execution and artifacts are
unchanged.

The source tool parses directive comments for all three environments.
Each interleaving detector binds directives to its own source ranges.
Extend the allowlist only
with independently reviewed, implemented advisory findings and their exact
span calculation. The byte-equality and endian-block rules are included here together with
their respective matchers and exact block/loop spans; unimplemented future
rules are not pre-authorized. A separate approval and tests are needed for any ordinary
lint diagnostic rule; compiler errors and acceptance checks are never eligible.

### Lint several files from the native CLI

```sh
watt lint --batch --style --source-only --strict --json -- src/a.watt src/b.watt
```

Put common lint options before the separator and paths after it. The CLI
checks every path in argument order, including after a warning, compiler
rejection or read error. Each file uses the usual lint checks, source
locations and diagnostic limit. A produced JSON report occupies one line.
A file that cannot produce a report still emits its usual error on stderr.
Exit status is the highest individual result. It is 0 for success, 1 for a
failed check and 2 for an input, usage or execution error. The WATTLE shell
still runs individual lint commands with its usual stop-on-error behavior.

## Show call parameter names

The native CLI can label explicit arguments in direct named calls. Use
`watt query FILE --parameter-hints` to add a `parameterHints` array to the
JSON snapshot. Each item names the callee and parameter, gives the one-based
argument number and includes the argument's half-open UTF-8 byte range
(`start`, `end`). The order follows the source. With `--symbol NAME`,
the report includes hints only inside the selected symbol.

Clients that advertise LSP inlay hints can request
`textDocument/inlayHint` from the native language server. Labels appear before
their arguments in the requested range. Both query and the editor omit hints
when the compiler rejects the source and keep the usual diagnostics.

Use `watt fmt FILE --parameter-hints` for a formatting preview with comments
such as `(; width: ;) (i32.const 640)`. The preview skips names with
block-comment delimiters. Query and the language server can still display
those names as text. Use the preview on its own, without `--write` or
`--check`.

Hints require a folded call with a numeric literal for every parameter.
Unnamed slots keep their positions and receive no labels. An imported alias
uses names declared on its local signature. Calls that draw arguments from
the stack, use computed expressions or have unresolved bindings receive no
hints.

## Preview a precise change

```sh
cp examples/source/main.wat target/main.wat
"$watt" run target/main.wat
"$watt" query target/main.wat --format source | cmp - target/main.wat
"$watt" query target/main.wat --select '(select (export "main") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))'
```

In either shell, use `query FILE` to inspect symbols, signatures, exports, tests, documentation and editable fields. Omit the file to inspect the current source. Use `--symbol NAME` for a unique function or export. You can combine that filter with `--select`. Use `--format source` for the original text. For an omitted inline signature, the query follows the function type by name or index, including a function inside `sub`. Each member of a [recursive group](../tests/references/recursive-signature.wat) has its own type index, including structs and arrays. The WATT guest examines a single parsed file. Use `check` to validate it before relying on its types.

A standalone function export resolves the identifier after WAT string
escapes are decoded. For example, `(export "velocity" (func $"speed"))`
belongs to `$speed`. The query still uses the original source for symbol
spelling, field IDs and byte spans.

### Inspect a record layout

Use `query FILE --type NAME` in the native CLI, WATTLE or Studio to inspect a
record declared in that source. The name is case-sensitive and may include
the leading `$`. For example, `watt query coast.watt --type Coast` reports the
layout of `$Coast`. A named record in another file must be queried in its
defining file.

The JSON response contains `revision`, `file`, `diagnostics` and `type`. A valid
`type` contains the name, span, byte size, alignment and ordered fields. Each
field has its name, span, byte offset, size, alignment and read-only flag.
These values come from the compiler’s layout rules. Spans refer to the
original file or draft, with half-open UTF-8 byte ranges and one-based lines
and scalar columns.

A missing record is a query error. A compiler rejection returns the regular
query diagnostic with a null layout. Use `--type` alone or with `--format json`,
`--root` or `--stdin`. Function and field selectors keep their existing formats.
For an open editor document, use `watt/query` with
`select: '(type "Coast")'` to get the same report.

### Inspect an unsaved buffer

For a checked JSON query, an explicit `--root DIR` must name an existing directory containing the selected path. The parent of a new draft must exist. A scope error stops the query before it produces a snapshot. Compiler errors for sources inside the root still appear in the snapshot.

Querying a standalone test suite checks its declarations without running the tests or building a production module. A validity error points to the original source location when the compiler supplies one.

In Studio, edit a file and run `query` or `query --symbol NAME`. The report revision identifies the editor text. The disk revision and saved file stay unchanged. Querying another file reads its saved contents and leaves the editor alone. The Studio limit is 320 KiB per source, subject to the request size limit.

With the native CLI or the virtual shell, pipe UTF-8 text to `query --stdin`. The file argument labels the report. Try the second command with a development disk containing `watt.wasm`, `compiler.wasm` and `source.wasm`.

```sh
printf '(module $draft)' | watt query draft.watt --stdin
printf '(module $draft)' | watt run --shell --disk my-disk watt.wasm -- query draft.watt --stdin
```

Local tools read up to 4 MiB through EOF. Empty or malformed input never falls back to a saved file. The native CLI, virtual shell and Studio resolve imports against saved sources when the draft replaces an existing file. Use `--root DIR` to limit those imports. A new file has no workspace, even with an explicit root. Save it before checking its dependencies. A parseable module with an invalid instruction keeps its symbols and reports `INVALID_SOURCE`. The span covers one Unicode character in the original text or an empty range at EOF. If the compiler supplies no recognizable entry location, the span starts at byte zero. An incomplete syntax tree can still fail the query. For example, the native lexer can reject a malformed string escape before building a snapshot. When WATTLE can still render the snapshot, its compiler diagnostic identifies the offending escape byte. Guest messages and locations can differ from C0, especially for imported files. Use `--format source` to read the original text without a build.

With current shell and source tools, JSON queries automatically [expand](#inspect-expansion) private macros and fused pipelines in the selected file and its reachable source imports. For a saved file or a draft over that file, paths resolve relative to each importing file within the granted root. The query prepares each file once, up to 64 files including the entry. Unrelated files are skipped. When the guest compiler rejects a token in a library, it reports the failing location followed by the entry import that led to it. The editor highlights that import even for a nested dependency. If preparation fails before compilation, the message names the dependency and the entry import number, counting from one. The highlight follows that import in the original text. For a shared dependency, preparation uses the first path reached in breadth-first order. Older tools without location data can still highlight the beginning of the file. The compiler checks the expanded bytes on a temporary disk. Symbols, fields, selectors and the revision still describe the file you supplied. If a generated helper fails, inspect the diagnostic's `span` for the first call and `related` for the file and definition span. A rejected fusion points to the pipeline. Inspect the separate stages with `expand --unfused`. Older pinned shells keep their original query behavior until you update the shell and source tools together.


The program returns 3. The selector finds the right operand of the addition. It requires a unique match. It accepts flat and folded numeric `add`, `sub` and `mul` expressions with an immediate constant operand. Operand indices are unsigned decimal numbers. Use `0` for left and `1` for right. A leading plus and zeros are allowed. Hexadecimal indices and separators are invalid. Matching uses the literal spelling. An unsupported stack operation clears the operand history.

Inside a block, loop or conditional arm, the selector follows instruction order and starts a fresh operand history. The returned constant uses the same ID and source span as the full query snapshot.

An explicit function specialization occupies a function index, including when it shares its body with another specialization. Exports of specialized functions have no independent source body for an operand selector. A record specialization leaves function indices unchanged.

The JSON response supplies the revision, field ID, value, type and span. The revision is the SHA-256 digest of the original UTF-8 bytes. Spans use zero-based byte offsets with an exclusive end and one-based lines and Unicode character columns. Resolve the ID again on each new revision.

In the virtual shell or Studio, save the JSON below as `edit.patch.json` beside a copy of [main.wat](../examples/source/main.wat). In Studio use **New file** and replace the empty patch template. Check the revision with `query main.wat` if you copied the source manually. A trailing newline changes the digest.

```sh
patch main.wat edit.patch.json
patch main.wat edit.patch.json --json
patch main.wat edit.patch.json --write
```

The WATT tool reads saved inputs, resolves fields in the original revision, rebuilds the source in byte order and checks the updated fields. It compiles the result on a temporary disk. Only the last command updates the source. The virtual shell uses the current mount as its import boundary. Studio accepts editable request files ending in `.patch.json`. The WATT report arena holds up to 4 MiB including the request records, temporary field index and output. Smaller host limits still apply.

To apply an edit with the native CLI, use the unchanged example and save this patch as `target/edit.json`.

```json
{
  "revision": "bd17f143f3e5a8a547e6f7b86006af873d599cf67b9aa9fa85be3990b86faf86",
  "edits": [
    {"id": "main/code/const/1", "old": "2", "value": "3"}
  ]
}
```

```sh
"$watt" patch target/main.wat target/edit.json --json
"$watt" patch target/main.wat target/edit.json --write
"$watt" run target/main.wat
```

Only the digit changes. The new result is 4. Reusing the patch fails with `STALE_REVISION`. A stale value, ambiguous target, overlapping edit or failed type check also prevents writing. The CLI checks a temporary snapshot in the original workspace, reserves a sibling `.writing` file, checks the original bytes again and renames the completed file. Use `--root DIR` to set the workspace for the selected source and its imports.

The diff groups `code`, `doc` and `test` edits separately. For example, edit `double/doc/returns`, `double/test/0/arg/0` or `double/test/0/expect` in the price example. Patches replace existing single-line documentation fields and numeric literals. A patch can contain 1 to 256 edits. Passing type checks does not imply the revised tests pass. Run `watt test` to check behavior.

## Write a tool in WATT

[edit.watt](../examples/source/edit.watt) reads the same operand, checks the old byte and proposes a replacement. Run it on a fresh directory disk.

```sh
work=$(mktemp -d target/source.XXXXXXXX)
"$watt" build examples/source/edit.watt -o "$work/edit.wasm"
"$watt" disk create --dir "$work/disk"
"$watt" disk put "$work/disk" edit.wasm "$work/edit.wasm"
"$watt" disk put "$work/disk" main.wat examples/source/main.wat
"$watt" tool edit.wasm main.wat --disk "$work/disk" --write
"$watt" disk cat "$work/disk" main.wat
```

For host files use `"$watt" tool "$work/edit.wasm" examples/source/main.wat` to preview. The tool exports `memory` and `edit() -> ()`. The host supplies only these `watt_source_v1` imports. Every argument and return value is an `i32`. Pointers and lengths refer to UTF-8 bytes in the tool's memory.

| Import | Behavior |
| --- | --- |
| `find(ptr, len) -> handle` | Resolve a field ID or a selector starting with `(select `. Return a positive handle scoped to this snapshot. |
| `read(handle, ptr, capacity) -> len` | Copy the complete field value to the caller's buffer. |
| `replace(handle, ptr, len)` | Propose an edit using the snapshot's old value. |
| `release(handle)` | Invalidate the handle. All remaining handles expire on return. |

A failed lookup, a short buffer, an invalid handle or a trap aborts the transaction. The tool gets one million fuel units, 256 lookups and 256 proposals; the native host can optionally cap linear memory with `WATT_MEMORY_BYTES`. Input strings are limited to 64 KiB. Only the host can grant `--write`. A disk edit must pass the [guest compiler's limits](README.md#limits-and-host-boundary).

### Portable field sessions

[editor.watt](editor.watt) implements the handle table for a single editing session. The virtual workspace builds it as `editor.wasm`. Both shells run the bundled session in isolation. Save [main.wat](../examples/source/main.wat) and [edit.watt](../examples/source/edit.watt) in the same folder and run these commands.

```sh
build edit.watt -o edit.wasm
tool edit.wasm main.wat
tool edit.wasm main.wat --write --json
```

The example checks that the second constant is 2 before proposing 3. Repeating it on the changed file traps and leaves the file intact. The editor can pass an exact field ID or a complete `(select ...)` expression to `find`. Try the expression with `query --select` first. Both shells run the same WATT query on the saved source. A missing match, multiple matches or a different revision aborts the edit. Repeating a selector reuses the resolved ID within this call and issues a new handle. Pending replacements never change the lookup.

To edit a separate copy, start with the original files and run `disk create --dir demo main.wat edit.wasm`, then `tool edit.wasm main.wat --disk demo --write`. Inspect the result with `disk cat demo main.wat`. Omit `--dir` to use an image. Both operands and source imports resolve inside the selected disk. The compiler and field engine stay on the parent. Each editor receives one million fuel units and only the four field imports. A start function, invalid handle, trap or failed validation cancels publication.

A trusted adapter starts a fresh instance with no imports and stages UTF-8 bytes in two 64 KiB windows at 65536 and 131072. The editing program has its own memory and never receives either window. All lengths and pointers below are unsigned 32-bit integers in bytes.

| Session export | Adapter contract |
| --- | --- |
| `define(idSize, valueSize)` | Load the original ID and value from the two windows. Finish registering fields before lookup. |
| `find(idSize)` | Match one ID from the first window. Handles start at one and are never recycled. Resolve selectors through the source guest before lookup. |
| `read(handle, capacity)` | Copy the original value into the second window and return its size. Each call consumes the size plus one byte from a 4 MiB read budget. |
| `replace(handle, size)` | Copy the replacement from the second window. The original remains readable. |
| `release(handle)` | Revoke the handle. Earlier proposals survive. |
| `finish()` | Seal the session and return the nonzero proposal count. |

Discard the entire session on any trap. Field and replacement storage each have a separate 4 MiB limit. The proposal table starts at 2048. Each 12-byte record contains the original field pointer, replacement pointer and size in little-endian order. A field starts with the exclusive end pointer, ID size and value size, followed by both strings. The adapter must check every returned range and UTF-8 string before forwarding proposals. Only the checked patch workflow can publish a change.

## Format and connect an editor

`watt fmt FILE` prints a preview. It adjusts spacing and indentation while retaining line breaks, comment bodies, strings and instruction spelling. Flat `block`, `loop` and `if` bodies indent one level. The matching `else` and `end` align with the opener. See the [mixed flat and folded example](../examples/compat/multivalue.wat). `--check` returns 1 for a file that would change. `--write` validates and saves the result. It accepts modules and standalone test or benchmark suites. A second pass produces identical bytes.

### Portable language server

The native CLI, WATTLE and Studio read two host environment settings. Both count bytes per incoming message. Use positive decimal integers.

| Setting | Default | Maximum | What it counts |
| --- | ---: | ---: | --- |
| `WATT_LSP_HEADER_BYTES` | 8192 | 65536 | All header lines and the final blank line |
| `WATT_LSP_BODY_BYTES` | 8388608 | 8388608 | UTF-8 bytes declared by `Content-Length` |

The upper bounds match the editor's transfer page and decoder arena. A smaller body budget rejects an oversized declaration before reading the body. For example, `WATT_LSP_BODY_BYTES=1048576 watt lsp` allows messages up to one MiB each. Studio's overall request budget still applies to the whole transcript.

Run `lsp` directly as a virtual shell command. Send JSON-RPC messages on standard input. In Studio, send a complete transcript as the shell request's `stdin` and read the framed replies from `output`. Each message starts with `Content-Length: N` followed by two CRLF pairs and exactly N bytes of UTF-8 JSON. The editor accepts one case-insensitive length header per message. Use decimal digits without signs. By default the complete header including the blank line can occupy 8,192 bytes. A missing, duplicate or invalid length terminates the session. Extension headers need a name and a colon. Keep at most 256 documents open and their combined text and URI sizes within 8 MiB. Use the same URI spelling for every request. The editor compares UTF-8 bytes without percent decoding or normalization. Closing a document releases its space. A stale change cannot edit a new document that reuses the space. The [shared transcript](../tests/lsp.json) contains the unframed requests in order.

Both hosts support initialize, full document open/change/close, hover, document symbols, formatting, `watt/query` with optional `select`, shutdown and exit. Supply a signed integer version when opening a document and increase it on each change. Send a nonempty `contentChanges` array of full replacements. The last text wins only if every entry has string text and no non-null range. A rejected batch leaves the previous version and text intact. The WATT router ignores stale notifications and rejects stale requests. Send `shutdown` before `exit`. Each invocation starts empty and discards all open text on return. URIs identify buffers only. A URI never grants access to the host filesystem. The active compiler checks the current buffer and its reachable dependencies. Diagnostics map errors in expanded code back to the original source and can include a related macro definition. When compilation succeeds, the WATT linter reports unused named locals and redundant additions of zero alongside documentation warnings. The next valid edit replaces those diagnostics.

The native language server resolves imports for existing saved files inside its working directory. File URIs outside that workspace and URIs for unsaved files get isolated source checks, like untitled buffers. A dependency can use an open buffer whose file URI has an in-workspace parent component such as `sub/../lib.watt`. A direct URI takes precedence. If multiple parent-path buffers refer to the same dependency without a direct URI, the checker uses the saved source.

If you see `unclosed parenthesis`, check for an unfinished list. Parentheses in strings and comments do not close a list. The editor keeps the incomplete text so you can correct it with the next full document change.

For a multi-file edit, open `file:///home/lib/math.watt` first and then `file:///home/src/main.watt`. A relative `import-source "../lib/math.watt"` in the second document sees the first document's current text. After changing or closing a dependency, send `watt/query` for the entry document to refresh its diagnostics. Patch previews check the same snapshot. If the entry path exists on the virtual disk, closing a dependency restores its saved version for the next check. Open text takes precedence even if it is empty or invalid. The disk snapshot stays fixed throughout the session. A new entry without a saved copy can use only open dependencies. An untitled buffer remains isolated.

For example, with both files saved you can open only `file:///home/src/main.watt`. Its import resolves to the saved `lib/math.watt`. Open the library with different text and query the entry again to try that change without saving either file.

Only canonical `file:///home/` URIs ending in `.wat` or `.watt` participate. Use at most 512 bytes after the prefix and ASCII letters, digits, dots, underscores or hyphens in each path segment. Empty segments, `.`, `..` and percent escapes in the URI leave the buffer isolated. Relative imports may traverse parent directories within the virtual root. Each compilation receives at most 64 sources including the entry. The session never grants access to the host filesystem.

Send `watt/patch` with `params.textDocument.uri` and a `params.patch` object containing the revision and edits from a field patch. The server compiles the candidate and returns `{text, diff}`. On `STALE_REVISION` (error code `-32602`), repeat `watt/query` and rebuild the edits against the current text. A rejected plan returns `patch rejected`. A planned edit that fails compilation returns `invalid or unsupported WAT`. Both use error code `-32602`. The preview changes neither the buffer nor the disk. Send the accepted text in a new `textDocument/didChange` notification with a higher version.

Send `textDocument/hover` with a zero-based line and UTF-16 character position. The WATT source tool resolves the operand of `call`, `return_call` or `ref.func` by identifier or function index. Other positions inside a function show the enclosing declaration. A missing target or a position outside any declaration returns `null`.

An unknown instruction in a macro highlights the original call and links to the definition. Import failures highlight the entry document's failing `import-source` form, even when a nested dependency failed. The message names the workspace-relative dependency. The query diagnostic's `file` is the editor URI.

For a direct call with a mismatched argument, the editor highlights the instruction that produced the value. The message names the argument and both types. The byte offset in `watt/query` counts UTF-8 bytes from the start of the document. Use the zero-based UTF-16 range from `textDocument/publishDiagnostics` for the editor selection, especially after non-ASCII text.

A macro name must be a WAT identifier, even if the macro is unused. Quoted names must decode to nonempty UTF-8. For example, `$fee` and `$"f\65e"` identify the same macro. When a macro name is defined twice, the diagnostic points to the second identifier.

### Native language server

`watt lsp` speaks JSON-RPC over standard input and output with `Content-Length` framing. Start it in the workspace root. Send full text on open and change, increasing the document version on each change. Diagnostics use zero-based lines and UTF-16 columns. The server supports hover, document symbols and whole-document formatting. Existing local file paths use workspace resolution. For imports, the linker checks that the file exists inside the workspace before consulting open editor text at its canonical path. This includes transitive imports and typed libraries. Closing a dependency restores the disk version on the next check. Use `watt/query` on the entry to refresh diagnostics after editing a library. Untitled buffers cannot import local source files. Hover on a call resolves its target. The last full replacement in a change notification supplies the current text. Send `shutdown` before `exit` for a successful exit.

- `watt/query` takes `textDocument.uri` and an optional `select` string.
- `watt/patch` takes `textDocument.uri` and a `patch` object. It returns checked text and a diff. The editor decides whether to apply it.

## Check the repository

After [building C0](seed.md#build-c0), run this command from the checkout with Git and Node.js 24.

```sh
node scripts/check-watt.cjs
```

The [script](../scripts/check-watt.cjs) reads the working copies of all tracked `.watt` and `.wat` files. It checks formatting, compilation, strict lint and documentation, then runs `query` and `review`. It compares the parsed JSON from both implementations of `query`, `review`, `doc` and `lint` for each tracked file, checks both formatters and linters and runs the WATT style checker in strict mode on every bootstrap program. It also builds a local index of the compiler, shell, file tools and source tools. Set `WATT` to select another CLI binary.

The script runs inline tests and pairs external suites with their passing targets. It requires every measured example to cover all executable lines in its entry file. This includes the selected typed examples. The guest compiler produces a separate instrumented module for them. Run `scripts/compat.sh` for the [native binding fixture](../examples/compat/bindings.watt), which needs a host import. Use `scripts/coverage.sh` for the full compiler, shell and file tools under their hosts. See the [offline checks](seed.md#verify-and-rebuild) for prerequisites.

## Evaluate a line

Start `watt repl` and enter one expression per line.

```text
(i32.add (i32.const 5) (i32.const 3))
:check i64 (i64.const 42)
:doc (module (func $price (result i32) i32.const 1))
:quit
```

The first expression returns 8. Prefix a line with `i64`, `f32` or `f64` to change the default result type of `i32`. Each expression runs in a fresh module without imports, with one million fuel units. The JSON result distinguishes values, type checks, diagnostics, traps and exhausted budgets. Non-finite floating point values appear as the strings `nan`, `inf` and `-inf`. A failed line leaves the next evaluation independent.

The [WATT shell](mvp2.md) and [Studio](../studio/README.md) accept `repl` as a session or `repl EXPR` for one line. Both use the guest compiler. Try these commands in the shell.

```text
repl :check f64 unreachable
repl
i64 i64.const -1
(i32.div_s (i32.const 1) (i32.const 0))
i32.const 7
:quit
```

Expect a type record for `f64`, the value `-1`, a trap and the value `7`. The guest accepts balanced numeric instructions up to 3,500 bytes within the shell argument limits. Use `;;` to comment on the rest of the line or `(; ... ;)` to annotate part of an expression. Block comments can nest.

Try these lines in a REPL session. The first returns 7 and the second returns 11.

```text
(i32.add (i32.const 5) (; fee ;) (i32.const 2)) ;; total
(local $"item count" i32) i32.const 11 local.tee $"item count"
```

A quoted name starts with `$` and follows WAT string escaping rules. The value still needs a numeric type. For example, `i32.const "5"` is a diagnostic. Quotes and parentheses in comments have no effect on the expression. Close each string, block comment and instruction on the same line. A second function is never part of a numeric expression.

Use `:doc MODULE` for the full symbol snapshot of a one-line draft. The shell preserves quotes and internal whitespace after the command. The source tool sees the text as a temporary file named `repl`. It can read comments and strings here. It never runs the draft. A malformed line leaves the session open.

## Inspect expansion

In the virtual shell and Studio, run `expand main.watt` to print a checked module or `expand --json main.watt` to inspect its text and source map. Use `--root DIR` to limit compiler imports. As with `query`, the guest prepares reachable source imports on a temporary disk. Only the entry appears in the output and source map. The input files stay unchanged. Nested calls and forward references work in private macros. Macro calls and pipeline stages resolve quoted names by their decoded WAT identifiers. Numeric function references resolve against the original module. This applies to calls, exports, the start function and table elements. The guest checks the expanded module before showing either result. For an error in a generated helper, the guest reports the original call and definition alongside the compiler message when the message identifies an entry-file byte offset. Pipeline validation errors identify the pipeline in the input. The JSON report, including escaped text and mappings, must fit in 4 MiB.

The source map lists a macro's first direct call from a function when one exists. If the macro is called only from other macros, the map uses the first call inside a macro body. An unused macro points to its definition.

Run `expand pipeline.watt` to see the fused loop or `expand pipeline.watt --unfused` to inspect the separate stages. Both forms support `--root` and `--json`. Use the native CLI for the following commands with host file redirection.

```sh
"$watt" test examples/source/macro.watt
"$watt" expand examples/source/macro.watt --json
"$watt" expand examples/source/pipeline.watt > target/fused.watt
"$watt" expand examples/source/pipeline.watt --unfused > target/staged.watt
"$watt" run target/fused.watt
"$watt" run target/staged.watt
```

A [macro](../examples/source/macro.watt) has a function signature and body. C0 turns each folded invocation into a call to a private helper. Arguments evaluate once from left to right. The helper has its own locals. The example returns 917, encoding the square 9, one call and the caller's unchanged local 7. The JSON source map records generated byte ranges, call sites and definitions. Shared helper errors point to the first call and the definition.

The [pipeline](../examples/source/pipeline.watt) filters positive integers, squares them and sums the results from zero. Both versions return 10. The staged version keeps intermediate values in locals. Fusion uses one loop over 1 to 64 signed decimal `i32` literals. Filter and map each take one `i32`. Reduce takes two. All return one `i32`. Fusion accepts only local reads, constants and a small set of total integer operations. Calls, observable effects and potentially trapping operations produce `UNSAFE_FUSION`. Use `--unfused` to inspect the staged program.

The expander keeps generated local names distinct from declared [type names](types.md). For example, if the module declares `(alias $acc i32)`, the helper can use `$_acc` for its accumulator. It adds only as many leading underscores as needed for all of that helper's bindings. Stage calls still use the names in your source.

C0 expands these forms automatically. To compile them directly with C3, pass the expanded files. The [compatibility checks](compatibility.md#source-tools) also compare their results with WABT.

## Review test changes

Run `watt review FILE` in the native CLI, the virtual shell or Studio. The JSON report lists tests, properties, contract clauses, benchmarks, source dependencies and the required coverage percentage. The command parses one file without opening imports, compiling the program or running tests. It also accepts standalone test and benchmark suites. Their targets resolve to the decoded names of their interfaces.

Try this in the Studio terminal from `/home`.

```text
library install watt/examples/measure
review watt/examples/measure/square.watt
review watt/examples/measure/square-bench.watt
```

The first report has one test and two benchmarks. The second has the two benchmarks in a separate suite. Edit an expectation and run the first review again. Look for a change in `tests` or `workloads`. The `implementation` field should stay the same. Change `i32.mul` to `i32.add` and the implementation digest changes too.

The digest covers the remaining source tokens after removing checks, workloads, whitespace and comments. Each token carries its UTF-8 byte length as a little-endian 64-bit prefix. An import path contributes to the digest, but edits inside an imported file require reviewing that file separately. Use the `revision` from `query` to detect any change to the original bytes. Review does not establish that the module is valid or that the tests pass.
