# WATT decisions outside the freeze

These ideas require an owner decision. They have no implementation assignment. To accept an item, move its existing ID to [PLAN.md](PLAN.md) and add a concrete TODO at the responsible source boundary. The original proposals and test details remain in Git at `075430b`. Earlier portability notes from `bf9ad83` are still unresolved. Moving them here does not indicate completion.

Each source link identifies the boundary to review. The previous status describes available evidence, without implying approval. The checks are conditional on acceptance. See the [changelog](CHANGELOG.md) for completed work referenced by these proposals.

### WATT-008 · Parser agreement

Ambiguous syntax could pass only one compiler. Compare the three cases before deciding whether to narrow acceptance or document a profile difference. **Dependency** — Confirmed compiler disagreement. [Source](scripts/compat.sh) · study at `075430b`.

**If approved**, compare mixed `(local i32 $x i32)` and folded `(i32.add i32.const 1 i32.const 2)` with valid forms under C0, C3 and WABT. Test quoted `offset=` in [field operands](scripts/check-field-memargs.mjs) against a numeric WAT control. Record acceptance, rejection bytes and prior output preservation. Add confirmed invalid WAT to [the corpus](tests/compat-invalid.txt).

### WATT-009 · Typed coverage after expansion

Typed macros cannot currently use line coverage. Choose original call mapping or keep explicit rejection. **Dependency** — A reviewed ownership rule for expansion origins. [Source](src/compiler.rs) · partial at `075430b`.

**If approved**, extend [macro coverage](tests/qa_regressions.rs) using [typed profile origins](tests/measure.rs) as a reference for an entry containing two calls. Report the unexecuted call at its original line, cover both when reached, reject changed dependencies and preserve release and suite bytes.

### WATT-010 · Branch coverage

Shared lines can hide missed paths. Choose separate edge counters or maintain line coverage with targeted case assertions. **Dependency** — A portable report format and cost bound. [Source](src/source/coverage.rs) · open at `075430b`.

**If approved**, expose stable file and branch identifiers and original lines alongside [line coverage](scripts/check-cr-coverage.mjs). Omit the final match in a four-way early-return selector without an else. Both one-line and multiline layouts must show the missed edge. Restoring the case must catch a corrupt return, a deleted guard and a changed bound without altering production Wasm.

### WATT-011 · Linked diagnostics

Multi-file failures can obscure the responsible import. Choose related locations or retain the entry-only fallback. **Dependency** — A shared dependency map. [Source](src/source/tools.rs) · partial at `075430b`.

**If approved**, compare C0, WATTLE and Studio on [missing imports](scripts/check-missing-import.mjs), a second import after a valid one, type-only chains and a broken open dependency. Require the original entry span, dependency path and cause even for long names. A corrected draft must clear both locations without writing.

### WATT-012 · Nominal import errors

Equal spellings can refer to unrelated types. Choose richer origin details or current scalar adapter guidance. **Dependency** — A cross-module error example. [Source](scripts/check-name-resolution.mjs) · partial at `075430b`.

**If approved**, extend the direct-call checks to [linked signatures](bootstrap/types.md). Two unrelated same-spelled distinct types must fail with both module paths, function, expected and actual types, original import location and scalar adapter guidance. A compatible alias and explicit scalar adapter must run and match the reference bytes.

### WATT-013 · Late case metadata

Repeated scans could raise fuel use. Retain the current position cursor unless measurements justify indexing. **Dependency** — Profiles for early and late cases. [Source](scripts/check-name-resolution.mjs) · study at `075430b`.

**If approved**, use `exerciseLocations` with 47 cases early and late. Compare production bytes across layouts. Within each layout compare suite bytes and `--cases` spans before and after. Measure fuel and time repeatedly, also with reordered specializations. Establish whether [the position cursor](bootstrap/compiler.watt) already avoids repeated scans.

### WATT-014 · Compiler limits

A limit can be hard to identify. Choose structured demand reporting or keep a short resource error. **Dependency** — Reliable demand counters. [Source](scripts/check-capacity.mjs) · partial at `075430b`.

**If approved**, inventory remaining [guest arenas](bootstrap/README.md). Require valid identical Wasm at each inclusive limit. At the first excess, `checkDiagnostic` must identify phase, resource, units, demand, limit and the original location when known. Mark lower bounds on early termination. Preserve previous output and omit trap traces.

### WATT-015 · Budget parity

Hosts can report different constraints. Decide whether to align grants or document intentional differences. **Dependency** — A supported host and command matrix. [Source](scripts/check-resource-settings.mjs) · partial at `075430b`.

**If approved**, compare native, WATTLE and Studio default, low and sufficient fuel and deadline settings where supported for typed builds, tests, direct WASI and nested compilation. Reject zero, malformed and overflowing grants. A project, guest or MCP request cannot raise them. Check the responsible setting, unchanged outputs and real traps against [host policy](studio/site/worker/policy.mjs).

### WATT-016 · Resource inventory

Configuration may be confused with representation ceilings. Choose a shared table or maintain per-host references. **Dependency** — Agreement on the owner of each limit. [Source](studio/site/worker/policy.mjs) · open at `075430b`.

**If approved**, inventory memory, tables, compiler arenas, test and report storage, source tools, disk, editor, measurements and authoring in the [environment guide](bootstrap/mvp2.md). Give units, default, owner and fixed format ceiling. Exercise both sides of each configured limit on both hosts without granting an override for a fixed ceiling.

### WATT-017 · Adjustable arenas

Fixed capacities restrict some programs. Keep the current sizes or approve bounded host configuration. **Dependency** — WATT-016 and an explicit host policy. [Source](scripts/check-capacity.mjs) · deferred at `075430b`.

**If approved**, after WATT-016 and approval of a host policy, compare smaller, default and larger arenas in both hosts. Check non-overlap, the first rejected byte and token and actual configured limits. Keep the existing default [capacity tests](scripts/check-capacity.mjs) and require identical accepted modules.

### WATT-018 · Documentation parity

Formats and linked stubs can diverge. Choose full format parity or retain the current documented subset. **Dependency** — Representative linked examples. [Source](src/source/tools/doc.rs) · partial at `075430b`.

**If approved**, run [external declarations](tests/external-docs.json), [comments](scripts/check-cr-comments.mjs) and [source fixtures](tests/source_tools.rs) with `--root`, `--external` and applicable `--source-only` modes. Match Markdown, tasks, JSON, warning order, file, spans and strict status. Missing and malformed stubs must fail without writes.

### WATT-019 · Formatter parity

Different previews can lead to different saved text. Choose one shared formatter or retain checked separate implementations. **Dependency** — A stable formatting corpus. [Source](src/source/tools.rs) · partial at `075430b`.

**If approved**, compare preview, `--check` and `--write` across [tracked inputs](scripts/check-watt.cjs) and malformed controls. The second pass must be byte-identical. An invalid edit, escaped root or preview leaves the disk unchanged.

### WATT-020 · Cross-file duplicate analysis

Incomplete imports may hide matches. Choose linked resolution or conservative skipping. **Dependency** — Explicit binding and ownership evidence. [Source](src/source/tools/duplicates.rs) · partial at `075430b`.

**If approved**, extend [duplicate tests](tests/duplicates-qa.cjs) with re-export chains, missing callees, partially linked peers and differing literals. Match exact groups, parameter positions and skip counts across hosts and input orders. Never combine unrelated memory owners or nominal types.

### WATT-021 · Query identity

Different selectors can produce inconsistent edits. Decide between a common identity protocol and per-host validation. **Dependency** — Shared editor fixtures. [Source](src/source/tools.rs) · partial at `075430b`.

**If approved**, run [import queries](tests/query-imports.json) and [selector edits](scripts/check-selector-sequences.mjs) with numeric exports, escaped names, ambiguous IDs and malformed buffers. Require matching source bytes, JSON fields, types, revisions, warnings and failure spans. Reverting an edit must restore the original IDs.

### WATT-022 · Expansion equivalence

Changes to expansion can alter evaluation order. Choose additional differential checks or maintain existing fixtures. **Dependency** — An accepted macro and pipeline corpus. [Source](src/host/loader.rs) · partial at `075430b`.

**If approved**, run [nested macros](scripts/check-nested-macro-origins.mjs) and [pipeline cases](scripts/check-cr-macro.mjs) on saved and draft sources. Compile fused and `--unfused` outputs. Compare values, effects, traps, argument order and original call and definition locations, including a rejected capture.

### WATT-023 · Parameter and layout hints

Guest editors lack native context. Choose portable hints or keep the native-only view. **Dependency** — A budgeted editor protocol. [Source](src/source/tools/hints.rs) · partial at `075430b`.

**If approved**, replay `parameter_hints_*` in [source tests](tests/source_tools.rs) through both shells and the language server. Show names, documented units, unambiguous offset fields and the corresponding expanded WAT. Omit unknown or shadowed bindings. A wrong argument must identify the call, operand, actual and expected types. Preserve source and release bytes.

### WATT-024 · Field edits

Mismatched previews can apply unintended edits. Choose shared patch validation or keep host-specific paths. **Dependency** — Identical revision semantics. [Source](src/host/loader.rs) · partial at `075430b`.

**If approved**, apply [the patch fixture](tests/fields.patch.json) to saved sources and drafts. Compare text and JSON previews with the explicit write. A stale revision, overlap, invalid selector or out-of-grant destination must leave every file and revision unchanged.

### WATT-025 · Editing tools

Differences between mounts can complicate recovery. Decide between one guest tool driver and narrow host adapters. **Dependency** — A handle lifetime contract. [Source](src/host/loader/editor.rs) · partial at `075430b`.

**If approved**, run one [field tool](src/source/tools/tool.rs) on image and directory mounts and in Studio. Check the same valid patch and expired handles, denied imports, malformed output, traps and exhaustion. No failed request may change a source or leak a handle into the next session.

### WATT-026 · LSP parity

Transport differences complicate clients. Decide between broader guest support and documented subsets. **Dependency** — WATT-001 and a cross-host transcript. [Source](src/source/tools/server.rs) · partial at `075430b`.

**If approved**, after WATT-001 replay [the LSP transcript](tests/lsp.json) against saved and diskless sessions. Compare initialization, edits, symbols, diagnostics, hover, close, shutdown and exit after URI mapping. Check malformed frames and interleaved clients for stale or shared state.

### WATT-027 · Architecture evidence

Reviewers need reproducible evidence. Choose shared selection in WATT or verified host-side filtering. **Dependency** — Recorded fixtures and consent rules. [Source](scripts/mcp/evidence.cjs) · partial at `075430b`.

**If approved**, run [architecture cases](tests/architecture-qa.cjs) against both hosts with recorded responses. Match selected dependencies, omissions and checked evidence. Reject invented paths, changed source spans and unapproved calls before transmission. Credentials, quotas and consent stay on the host.

### WATT-028 · Output combinations

A wider option matrix can protect saved files. Choose a shared parser or keep targeted checks in each command. **Dependency** — A supported option inventory. [Source](src/main.rs) · partial at `075430b`.

**If approved**, compare `build`, `check` and `test` options with [CLI regressions](tests/qa_regressions.rs) and [guest suites](scripts/check-shell-suite.mjs). Check duplicate flags, imported inputs, symlink aliases, invalid suites and late failures in paired writes. Preserve prior outputs. Production exports must exclude all probes, helpers and test code.

### WATT-029 · Portable contract cases

Generated cases currently depend on native tooling. Choose a guest generator or maintain explicit native support. **Dependency** — A reproducible generator specification. [Source](src/suite/generate.rs) · open at `075430b`.

**If approved**, replay [contracts](tests/contracts.rs) with inline and standalone cases. Compare seeds, limits, source order, property IDs and the first counterexample with C0. Reject contradictory contracts, missing independent oracles and excess cases before saving a suite.

### WATT-030 · Portable replay

Inconsistent replay could report a false pass. Choose equivalent validation or continue rejecting unsupported metadata. **Dependency** — WATT-029 and matched runner behavior. [Source](studio/runtime/src/lib.rs) · open at `075430b`.

**If approved**, after WATT-029, cross-run source and saved suites in both directions. Compare [effect checks and failure replay](src/host.rs), instance isolation, trap identity and actual values. Reject altered metadata, undeclared effects and incompatible targets. Retain the current rejection until these checks work.

### WATT-031 · History comparison

Saved results may be difficult to compare across hosts. Choose a guest comparator or retain native comparison. **Dependency** — A stable report identity scheme. [Source](src/suite/command.rs) · open at `075430b`.

**If approved**, using [the report regressions](tests/qa_regressions.rs), distinguish changed code, policy, seed, expectation, addition and removal. Repeating an identical contract must produce no change. Reject duplicate historical IDs without consuming the current case budget or replacing the saved report.

### WATT-032 · Bounded verification

Guest builds lack native proof checks. Choose an independently verified guest kernel or maintain native verification. **Dependency** — A reviewed evidence format and execution bound. [Source](src/proof.rs) · open at `075430b`.

**If approved**, cross-check inline and independent [proof fixtures](tests/proof.rs), both scopes, certificates, JSON, comparisons and a real counterexample. Exhaustion and unsupported claims stay unknown. Changed code, scope or evidence must fail verification. `build --require-verified` must preserve the prior binary on failure.

### WATT-035 · Disk administration

Mount differences complicate migration. Choose shared virtual operations or keep management in host tools. **Dependency** — Defined mount permissions and restart behavior. [Source](src/disk.rs) · partial at `075430b`.

**If approved**, exercise image and directory formats with [disk tests](tests/disk.rs), including migration, snapshots, JSON, exact reads, dry runs, nested paths and revisions. Restart and compare all files. Reject stale or late-conflicting changes atomically.

### WATT-036 · Scoped execution

Host execution guarantees can differ. Choose common guest behavior or document explicit host restrictions. **Dependency** — A command capability matrix. [Source](src/host/loader.rs) · partial at `075430b`.

**If approved**, compare scalar calls, shell children and WASI on both mounts against [environment tests](tests/environment.rs). Include empty, quoted and signed operands, separate streams, exit codes, fuel, memory and deadlines. Denied actions cannot spend a grant or modify data. Keep native paths and local process access outside Studio.

### WATT-037 · Owner isolation audit

Cross-owner mistakes could expose unrelated data. Choose a broader fixture matrix or maintain existing isolation checks. **Dependency** — Two independent synthetic owners. [Source](studio/site/worker/service.mjs) · partial at `075430b`.

**If approved**, with two synthetic owners exercise terminal and [MCP requests](tests/mcp.cjs) on saved and pinned disks. Each may cross directories within its grant. Deny cross-owner reads and writes, stale tools, runtime state reuse and credential access. Check both owners’ revisions and bytes.

### WATT-038 · Resumable authoring

Interrupted proposals can lose history. Choose portable resumable state or retain host sessions. **Dependency** — Stable model, revision and grant identities. [Source](src/main.rs) · partial at `075430b`.

**If approved**, replay [scripted proposals](tests/agent.cjs) for `generate` and `optimize`. Match history, selected dependencies, diagnostics and token, cost and request budgets. Reject changed inputs, models and providers. Resumption after interruption must preserve accepted history and allowances.

### WATT-039 · Proposal validation

Bad drafts can pass partial review. Choose a shared proof and test workflow or keep user-led review. **Dependency** — WATT-032 and WATT-038. [Source](studio/site/worker/agent.mjs) · partial at `075430b`.

**If approved**, after WATT-032 and WATT-038 use [scripted drafts](tests/ai.rs) to verify original and independent tests, requested proofs and comparable workloads. An approved field edit must change only the requested field at the pinned revision. Reject changed expectations, unproved claims, misleading speedups and stale saves. Only explicit revision-bound approval may write a source.

### WATT-040 · Provider grants

A tool grant can be mistaken for provider consent. Choose common permission fixtures or maintain explicit provider policies. **Dependency** — Scripted transports with independent approval. [Source](src/host/ai.rs) · partial at `075430b`.

**If approved**, use [AI fixtures](tests/ai.cjs) for configured Codex, OpenAI-compatible and mock transports. Exercise synthetic success, quota exhaustion, interruption and refusal. An MCP grant alone must cause zero provider requests. No credential may enter a guest, prompt log or saved proposal.

### WATT-041 · Separate compilation

Current pure imports restrict reuse. Choose explicit entry ownership or keep source-level composition. **Dependency** — A demonstrated blocked workload and design review. [Source](src/compiler.rs) · decision at `075430b`.

**If approved**, document a real multi-file workload blocked by [pure function imports](bootstrap/seed.md). Compare prior linking designs. Define explicit function definitions, entry-owned memory and globals, object identity, incremental invalidation and original source locations. Resolve ownership and ABI questions before changing the compiler.

### WATT-042 · Separate units

Shared state can break module ownership. Compare an approved unit model with existing function imports. **Dependency** — WATT-041 and agreement on the ABI. [Source](src/compiler.rs) · deferred at `075430b`.

**If approved**, after WATT-041 approval compare clean and incremental builds, shared memory and global reads, a real unreachable body, missing and conflicting definitions. Replay `--emit-wasm` and `--target` against final modules with original coverage paths and lines. Preserve [ordinary and pure imports](scripts/verify.sh).

### WATT-043 · Layout reservations

Overlapping initializers can be intentional. Choose opt-in checking or retain WAT ordering alone. **Dependency** — An approved cross-unit design. [Source](src/compiler.rs) · deferred at `075430b`.

**If approved**, after an approved cross-unit design, expose active segment starts and decoded lengths at compile time. Check escaped payloads and named reservations. Three bytes at 64 overlap one at 66 only at byte 66. At 67 they are adjacent. Cite both sources and preserve default [WAT initialization order](bootstrap/compatibility.md).

### WATT-044 · Named scalar literals

Repeated values can obscure intent. Choose existing reusable WATT constructs or justify a new compile-time facility. **Dependency** — A reusable blocked case and design history. [Source](src/source/expand.rs) · decision at `075430b`.

**If approved**, compare existing functions, macros and [layout expressions](bootstrap/types.md) against a reusable blocked case and earlier language designs. Record a decision with flat and folded examples, missing, duplicate and wrong-type cases and a byte-for-byte reference. Exclude runtime globals and expression evaluation.

### WATT-045 · Nominal identity

Independent modules may need one declared unit. Choose qualified selection or explicit scalar adapters. **Dependency** — WATT-012 and a reviewed binding rule. [Source](src/source.rs) · decision at `075430b`.

**If approved**, after WATT-012 compare a module-qualified shared declaration with today’s scalar adapter. Document how [type-only imports](bootstrap/compatibility.md) treat the intended unit, wrong unit and independent same-name declarations. Require identical scalar lowering and explicit approval before a new binding rule.

### WATT-046 · Layout checks

Existing assertions may already cover the need. Compare independent byte checks with additional diagnostics. **Dependency** — A concrete residual layout example. [Source](scripts/check-assert-layout.mjs) · study at `075430b`.

**If approved**, compare [record assertions](bootstrap/types.md) against an independent byte reader for size, field positions and widths. Use [field operands](scripts/check-field-memargs.mjs) to check an unknown field, wrong width and shifted offset. Record which failures show the original line and expected and actual layout. Require zero emitted checks for passing constant assertions.

### WATT-047 · Surface inventory

Undocumented command differences confuse users. Choose a full parity audit or targeted documentation updates. **Dependency** — A maintained list of supported commands. [Source](src/help.rs) · open at `075430b`.

**If approved**, reconcile [native dispatch](src/main.rs), delegated parsers and help with [the shared shell](bootstrap/shell.watt) in WATTLE and Studio. Check option order, defaults, combinations, failures, exits and side effects. Trace each remaining difference or deliberate host restriction to a fixture and update [portability](studio/PORTABILITY.md).

### WATT-052 · Repeated trailing slashes

Repeated trailing slashes may exhaust the snapshot budget before the argument limit on a private install. This is a size estimate for an unusual spelling. Decide whether to retain the literal path or normalize redundant separators before dispatch. A change requires a decision on preserving the supplied spelling in messages. Compare [scope selection](bootstrap/library.watt) with [snapshot accounting](studio/site/worker/wasm.mjs). Check ordinary installation, the last fitting argument, usage failures and rollback if approved.

### WATT-169 · Verified builds must never execute the target

**Regression.** [Build policy](AGENTS.md) forbids target execution. At `043b5981`, [verified build dispatch](src/main.rs) enters the [certificate checker](src/proof.rs), which visits both IR and final Wasm. Matching counterexample evidence can reach [concrete replay](src/proof/replay.rs), instantiate the target and call an export before the build rejects the output. The restricted profile and fuel limit do not prevent execution. This is independent of WATT-032.

**Regression fixture.** In [the proof tests](tests/proof.rs), use [increment.wat](examples/proof/increment.wat) with [identity-spec.watt](examples/proof/identity-spec.watt). Keep the certificate generated by `prove` for input 0 and the previous valid output. With the retained native 0.1.0 CLI at `b2c9bb71`, `build increment.wat --claims identity-spec.watt --require-verified --certificate cert -o id.wasm` returned 1 and reported a replayed counterexample with actual value 1. The proof sources are unchanged at `043b5981`. Exit status and unchanged output alone miss the defect.

**Candidate fix.** Give build a proof-only check with no replay capability. Reject counterexample entries throughout the supplied bundle before checking either scope, including mixed evidence and IR evidence supplied to a final-Wasm build. Require a valid proof for every final-Wasm obligation before writing. Preserve concrete witness checks in explicit `prove` and `verify`.

**Acceptance**

- Instrument replay entry, target instantiation and export calls in tests. Require zero events for builds with final-Wasm, IR or mixed counterexamples, including a witness in a later entry. Reject missing, malformed, stale and forged evidence without replacing an earlier output or creating a new one.
- A complete valid final-Wasm proof must produce the ordinary build's exact bytes with zero execution. Check fresh inputs and a populated build cache, retain the rejection of `--verify-cache` with verified builds and confirm that no start function runs or host capability is resolved.
- Independently verify that explicit proof commands still reproduce the genuine witness as `disproved` and leave unverified claims `unknown`. A build must never claim a witness was replayed.
