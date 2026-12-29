# WATT-059 and WATT-069 metadata checks

The [native CLI tests](branch_hints.rs) cover source linking, fold order,
padded lengths and rejection before output. The [custom section tests](custom_sections.rs)
check payloads, ordering and policy-name collisions. Two private-copy tests inspect
the rewritten hint payloads after inserting coverage and profile counters.

```sh
cargo test --locked --test branch_hints --test custom_sections
cargo test --locked --bin watt branch_hints_follow
```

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

The full suite also specifies pending unknown-annotation behavior.
It needs Node.js 24 and WABT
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

## Integration points

The baseline was `390fb86c7f1395d2ab7776cddd5a609cf9648075f2db8e66d6344da77621bc2c`.
The [source adapter](../src/source/hints.rs) and [binary remapper](../src/compiler/hints.rs)
cover native hints. The [custom section adapter](../src/source/custom.rs)
retains declarations in the native ordinary WAT path. The guest collects
explicit sections at their original placement, then emits them into the
module buffer. The guest also resolves instruction hints as each branch is
emitted. Unknown annotations still need separate support.

* [Source parsing](../src/source.rs#L235) rejects other annotations. Check the
  [lexical rules](https://webassembly.github.io/spec/core/text/lexical.html#annotations)
  before discarding trivia. Require adjacent `(@` and balance unknown
  annotations before inspecting imports and tests. Preserve original spans
  in both parsing modes. Collect explicit module-level `@custom` records in
  [source order](../src/source.rs#L761) with placement, UTF-8 name and raw
  byte chunks. Keep their origin separate from generated debug information.
* [Native linking](../src/compiler.rs#L1377) recognizes the hint section.
  Collect each runtime dependency once. Validate raw hints against each
  unlinked body. Use the actual emitted function index, `native_count +
  code.len()` before adding the body. Contract wrappers can redirect calls
  to a different index. In ordinary and [coverage](../src/source/coverage.rs#L107)
  paths, pair `reader.original_position() - body.range().start` before decoding
  with `function.byte_len()` after probes and before emitting the opcode.
* [Guest scanning](../bootstrap/compiler.watt#L804) and
  [linking](../bootstrap/compiler.watt#L5492) preserve the original tokens.
  The guest tracks call and type operand widths relative to the unlinked
  guest encoding and excludes inserted probes when checking raw offsets.
  In [each body](../bootstrap/compiler.watt#L4222), the locals vector starts
  at `mark + 5`. The [branch recorder](../bootstrap/compiler.watt#L6336)
  captures each output position after folded operands and probes, before
  the actual instruction. Pages for rows are allocated on demand.
  Type-only dependencies validate their hints without emitting records.
* [Native emission](../src/compiler.rs#L1470) and
  [guest assembly](../bootstrap/compiler.watt#L1725) must order records
  around actual section anchors. A named anchor must be present and
  nonempty. Data count precedes code. Emit validated, ordered branch
  records before code. Reject invalid known hints at the source declaration
  before publishing any output. Preserve opaque bytes by default without
  interpreting their contents or promising that embedded offsets still
  apply. Keep production records out of the [suite extraction](../bootstrap/compiler.watt#L5117).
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
