# WATT-059 and WATT-069 metadata checks

The [native CLI tests](branch_hints.rs) cover source linking, fold order,
padded lengths and rejection before output. The [custom section tests](custom_sections.rs)
check payloads, ordering and policy-name collisions. The private-copy tests
inspect rewritten hints after inserting coverage and profile counters.
The [multi-memory check](../src/measure/probes.rs#L284) verifies that both
page samples read memory one around `memory.grow 1`. The branch moves from
offset 5 to 42 while the profile still reports the original instructions.

```sh
cargo test --locked --test branch_hints --test custom_sections
cargo test --locked --bin watt branch_hints_follow
cargo test --locked --test build_cache stripped_typed_output
cargo test --locked --test environment guest_strip_custom
cargo test --locked --manifest-path studio/runtime/Cargo.toml strip_custom_checks_hints
```

The [strip fixture](strip-custom.wat.txt) combines a branch hint, a name,
repeated opaque sections and a user section named `watt.tests.v1`.
The [replacement compiler](strip-compiler.wat.txt) returns a structurally
valid module whose hint points to an instruction immediate. Both WATTLE
and Studio must reject that result before replacing the output.

For explicit guest custom sections, use Node.js 24 and the compiler under
test. The C3 path is optional. This check covers both extraction outputs,
the final map and binding trailers, source library anchors, name collisions
and malformed records. The second command adds WABT disassembly checks for
branch offsets, widened indices, nested conditions and coverage probes.
Use either command according to whether `wasm-objdump` is available.

```sh
node tests/branch-hints.mjs --custom target/bootstrap/c1.wasm target/bootstrap/c3.wasm
node tests/branch-hints.mjs --guest target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

For the [guest profile copies](profile-branch-hints.mjs), supply a current
build of [measure.watt](../bootstrap/measure.watt) to Node.js 24 with
WABT's `wasm-objdump` available.

```sh
node tests/profile-branch-hints.mjs path/to/measure.wasm
```

The hand-encoded target has 129 functions. In the trace copy, a tick import
moves function 127 to 128 and adds a byte to the direct call in function 128.
The test checks all 40 probe records against original instruction positions,
including the growth flag. It disassembles both copies, checks the empty
row, opaque sections and export names, exercises both outcomes, then checks
rejection and recovery on the same driver instance.

The full suite needs Node.js 24 and WABT
1.0.41 (`wat2wasm` and `wasm-objdump`). The first command checks the reference
fixtures alone. The second runs them and checks C0, C1 and C3 from a matching
checkout.

```sh
node tests/branch-hints.mjs --reference
WATT="$PWD/target/debug/watt" node tests/branch-hints.mjs target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

## What the fixtures establish

[Instruction annotations](https://webassembly.github.io/spec/metadata/code/text.html)
and the equivalent raw `@custom` payload must describe the same
[binary records](https://webassembly.github.io/spec/metadata/code/binary.html).
Offsets count from the first byte of the locals vector. Disassemble the code
and match exact opcode boundaries. Both `04` and `0d` also occur as immediates
in [the input](branch-hints.wat.txt).

| Function | Standalone index | Linked index | Standalone offsets | Linked offsets |
| --- | ---: | ---: | --- | --- |
| `classify` | 127 | 128 | 11, 20 | 11, 20 |
| `route` | 2 | 129 | 10 | 11 |

The ordinary host import remains at 0. The call to `classify` changes from
index 1 to 128, adding one operand byte before the final `if`. The suite also
checks guest coverage probes, both branch outcomes, malformed records,
preservation of the previous output and exact code without metadata.

[Custom annotations](https://webassembly.github.io/spec/core/appendix/custom.html#custom-annotations)
define separate sections even for repeated names. The [opaque fixture](custom-sections.wat.txt)
checks exact payload bytes, an explicit `name` section, absence of generated
debug names and only the declared export. WABT 1.0.41 rejects `before first`
and `after last` and appends the remaining sections. The reference check omits
those two directives for byte extraction and places the sections independently.
It disables WABT's code metadata option for this step because that option
drops `metadata.code.vendor`. Swapping, dropping and duplicating sections
must fail the checker.

The [lexical rules](https://webassembly.github.io/spec/core/text/lexical.html#annotations)
require an adjacent `(@` opener and a nonempty bare ID or a quoted
[name](https://webassembly.github.io/spec/core/text/values.html#names).
The pinned `wast` 217.0.1 lexer exposes `@""` as an annotation token but
`Token::annotation` rejects the empty name. C0 accepts this specific quoted
spelling as an unknown annotation. Bare `(@)` remains invalid. Both
compilers ignore nested imports, tests, custom declarations and coverage
directives inside unknown annotations. The tests compare the production
bytes with the plain program, including a real user `name` section and a
recognized branch hint. They also check the original UTF-8 byte position
of a rejected hint after multiline annotations.

## Integration points

The baseline was `390fb86c7f1395d2ab7776cddd5a609cf9648075f2db8e66d6344da77621bc2c`.
The [source adapter](../src/source/hints.rs) and [binary remapper](../src/compiler/hints.rs)
cover native hints. The [custom section adapter](../src/source/custom.rs)
retains declarations in the native ordinary WAT path. The guest collects
explicit sections at their original placement, then emits them into the
module buffer. The guest also resolves instruction hints as each branch is
emitted.

* [Native lexing](../src/source/hints.rs) retains each unknown annotation
  as one span of whitespace. The formatter copies that span verbatim.
  [The encoder input](../src/source.rs) replaces it with spaces at the same
  byte positions while keeping CR and LF. Explicit user sections stay
  separate from generated debug information.
* [Native linking](../src/compiler.rs#L1407) recognizes the hint section.
  Collect each runtime dependency once. Validate raw hints against each
  unlinked body. Use the actual emitted function index, `native_count +
  code.len()` before adding the body. Contract wrappers can redirect calls
  to a different index. In ordinary and [coverage](../src/source/coverage.rs#L107)
  paths, pair `reader.original_position() - body.range().start` before decoding
  with `function.byte_len()` after probes and before emitting the opcode.
* [Guest scanning](../bootstrap/compiler.watt#L547) skips opaque annotations
  before token allocation. [Linking](../bootstrap/compiler.watt#L5741)
  retains source locations.
  The guest tracks call and type operand widths relative to the unlinked
  guest encoding and excludes inserted probes when checking raw offsets.
  In [each body](../bootstrap/compiler.watt#L4464), the locals vector starts
  at `mark + 5`. The [branch recorder](../bootstrap/compiler.watt#L6593)
  captures each output position after folded operands and probes, before
  the actual instruction. Pages for rows are allocated on demand.
  Type-only dependencies validate their hints without emitting records.
* [Native emission](../src/compiler.rs#L1523) and
  [guest assembly](../bootstrap/compiler.watt#L1802) must order records
  around actual section anchors. A named anchor must be present and
  nonempty. Data count precedes code. Emit validated, ordered branch
  records before code. Reject invalid known hints at the source declaration
  before publishing any output. Preserve opaque bytes by default without
  interpreting their contents or promising that embedded offsets still
  apply. Keep production records out of the [suite extraction](../bootstrap/compiler.watt#L5359).
* [Native profiling](../src/measure/probes.rs) and
  [guest measurement](../bootstrap/measure.watt) remap hints after inserting
  probes. Each driver copy retains original report positions. A malformed
  hint traps before a copy length is returned. The compiler reports source
  locations. For saved binaries the [native caller](../src/measure/profile.rs)
  validates records against the affected bodies before execution.
  The [Studio caller](../studio/site/worker/pprof.mjs) waits for interpreter
  validation and checks the counter rewrite before invoking the export.
  It reads the offending payload byte offset from the
  [measurement driver](../bootstrap/measure.md) on failure.
* [Native tests](../src/host/policy.rs) distinguish source policy, disposable
  targets, saved targets and saved suites. A saved target carrying
  `watt.tests.v1` is ambiguous. A saved suite needs the suite ABI and a
  unique valid record that refers to its own imports and tests. The
  [Studio host](../studio/runtime/src/lib.rs) checks the selected target
  role separately from the contents of user-controlled sections.
