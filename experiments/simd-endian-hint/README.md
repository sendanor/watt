# Proposed conditional lint advisory: SIMD_ENDIAN32_BLOCK

**Independently reviewed specification, local shared-detector candidate; no production endian rewrite or performance claim.** Base `d05e788`. This is a separate narrow WATT-071 candidate following the byte-equality advisory. Use `SIMD_ENDIAN32_BLOCK` as a stable diagnostic only once its actual implementation and suppression behavior have passed independent QA; do not put it on the suppression allowlist beforehand.

## Evidence and priority

WATT query on `codex/watt-own-byte-equality` at `2d8be025` returned:

| Source | Revision prefix | Function | Original span (line:column / byte start–end) |
| --- | --- | --- | --- |
| bootstrap/source.watt | `c5066c47dd61` | be32 | 2376:3 / 129479–129684 |
| bootstrap/source.watt | `c5066c47dd61` | compress | 2381:3 / 129747–133389 |
| bootstrap/source.watt | `c5066c47dd61` | digest | 2439:3 / 133456–134830 |
| bootstrap/compiler.watt | `e3e375a02847` | be32 | 5689:3 / 333472–333677 |
| bootstrap/compiler.watt | `e3e375a02847` | compress | 5694:3 / 333740–337382 |
| bootstrap/compiler.watt | `e3e375a02847` | digest | 5753:3 / 337519–338893 |

At base `d05e788`, the original source compressor begins at 2359 and compiler compressor at 5694. `$snapshot` calls `$hash_input` for whole-input revision SHA-256, with further callers for implementation/token snapshots, patch and prompts. For unchanged input files of 360,628 and 401,801 bytes, the existing padding expression gives 5,635 and 6,279 message blocks, respectively. Their first loops execute 90,160 and 100,464 scalar endian-word iterations, once per complete digest. The possible corresponding vector groups number 22,540 and 25,116. This is a deterministic static count, **not an execution profile or measured bottleneck**. The schedule and SHA rounds remain dependent, so neither count nor vector-group reduction establishes an end-to-end speedup. Current WATT-071 CLI (`3ea12c62…`) returns no hints on the positive fixture; the existing implemented matcher covers other shapes.

The endian conversion is a better next *candidate for measurement* than JSON escaping: it has a fixed 64-byte hot-path invocation count per hash and both bootstrap implementations share the same arithmetic, whereas the real distribution of long/special-byte-free JSON fragments is not yet measured. Existing cold CLI profiling attributed all sampled CPU to native JIT, not guest SHA. Do not equate any guest optimization with that cold bottleneck.

## Exact narrow recognition

Recognize the first statement of a defined function, the loop shape below; only match checked source and exact syntax-tree operations and bindings, not a string search. Allow ordinary comments/whitespace and arbitrary distinct bare names; do not require specific spelling of function/local/label or destination constant.

```
(loop $words
  (i32.store offset=D (local.get $i)
    (call $reverse (i32.load (i32.add (local.get $p) (local.get $i)))))
  (local.set $i (i32.add (local.get $i) (i32.const 4)))
  (br_if $words (i32.lt_u (local.get $i) (i32.const 64))))
```

- Exactly one defined unshared memory32; reject imported, extra, shared, or memory64 declarations and explicit memory selection. The destination immediate D is a valid u32, and widened D+64 must be within its initial allocation. The load uses no extra immediate/offset. No extra loop instruction, call, load, store, control transfer or exception is permitted.
- Resolve `$i` to one explicit named i32 **local** declaration (not a parameter), initialized to 0 by function entry. This exact loop must be the first executable statement, so `$i` cannot have been assigned. Resolve `$p` to one explicit named i32 parameter and ensure distinct binding identities; it is unchanged in the loop. Validate named, distinct declarations and exact operands; reject numeric/quoted references and implicit type-use complications in the initial subset. The exact branch label refers to this loop, and no nested control/label scope can alter it. The loop executes 16 times, ends with `$i=64`; subsequent code may use that value (as the actual SHA schedule does). A proposed rewrite must leave it exactly 64.
- Resolve the **direct named** `$reverse` target to a distinct defined `func` of explicit `(param $v i32) (result i32)` signature with exactly the following complete, effect-free body. The helper is private to the checked module's definition (an imported function, indirect call or unproved definition never qualifies). Match numeric constants semantically as exact unsigned literals including supported decimal/hex spelling, and bind both reads to its sole parameter.

```
(i32.or (i32.and (i32.rotl (local.get $v) (i32.const 8)) (i32.const 0x00ff00ff))
  (i32.and (i32.rotr (local.get $v) (i32.const 8)) (i32.const 0xff00ff00)))
```

This proves exactly reversal of bytes within each i32, no floating-point, no external effect, no hidden dependency. No claim for recurrent SHA schedule/round computations. Independent lane loads/stores are not sufficient to claim vector safety because dynamic source can overlap the schedule destination or cross memory end.

## Conditional suggestion (never automatic)

Stable code `SIMD_ENDIAN32_BLOCK`, `op: "i32.load"`, `lanes: 4` (four i32 words, 16 bytes), `span` exact half-open original loop from `(` through its matching `)` (not the whole compressor/neighbor), `file` original path. Text and JSON use same stable code, exact original Unicode-aware line/column and rationale. Proposed message:

> Fixed 64-byte endian conversion of sixteen i32 words. Consider four v128.load / i8x16.shuffle / v128.store groups only if both complete ranges are in bounds, non-wrapping and disjoint. Preserve the final induction value 64 and original scalar loop on guard failure, including partial writes and trap order. Measure the complete digest before changing the source.

Use a widened unsigned check of `p+64` and D+64 against `u64(memory.size)*65536`, and check disjoint ranges `p+64<=D || D+64<=p`. Only then can each 16-byte source chunk use `v128.load` followed by a byte shuffle `3 2 1 0 7 6 5 4 11 10 9 8 15 14 13 12` of the same vector and `v128.store offset=D`. No alignment precondition beyond vanilla Wasm semantics (unaligned accepted). Reject speculative trap behavior entirely: if the full guard fails, execute original scalar loop in original load/call/store order, with unchanged partial writes and any trap. No eager bounds trap, no removed validation, no reordering across aliasing areas. Exact overlap may be safe for this particular conversion, but conservatively exclude it in the first conditional rule. Do not auto-rewrite or force this path. Guard costs and JIT/runtime support need measurement; the source tool module and compiler remain unchanged until QA and independent benefit evidence.

## Fixtures and acceptance gate

The original eleven plus nine added valid fixtures are independently checked WAT via the existing WATT C0 CLI (`lint --batch --strict --json -- *.wat`, 0 diagnostics in each). Positive files cover the current source/compile destination offsets and renamed identifiers, decimal masks, and a loop label sharing the local spelling in its separate namespace. They intentionally retain a use of the final induction local after the loop. The negative files cover wrong helper masks, direct and nested helper/loop memory effects, imported/quoted helper names, source-linked module, quoted locals, source-local alias, nonzero initialization, different stride/index, invalid-initial-range destination (valid module, observed partial writes before trap), numeric callee reference and multiple memories. The deliberately invalid same-name parameter and local is a compiler rejection control. These are conservative false negatives, not invalid source. The current matcher produced no hints and no diagnostic for `positive.wat`. The compiled shared guest candidate gives exactly one suggestion for each of the four positive files, none for all 16 valid negatives and the invalid duplicate binding control. UTF-8/CRLF span line 10:13 bytes 528–776, text/JSON parity, byte-identical ordinary strict default reports, opt-in JSON differences limited to hints, and existing three lane hints were exercised directly. A batched native CLI integration regression is prepared but not built or run; WATTLE/Studio and suppression parity remain separate QA gates. No full-suite retries for each edit.

If accepted, separately measure a standalone exact scalar and guarded comparison with source/dest offsets, unaligned addresses, overlapping ranges both directions, near-boundary and partial OOB cases that compare resulting memory *after traps*, wraparound source arithmetic, and actual final `$i`. Use independent byte-order oracle and actual digest known answers; ensure complete resulting Wasm memory matches. Use one same fixed payload WATT benchmark warmed in both orders with ranges fixed explicitly and enough bounded samples, then compare actual WATT-built source and compiler digest workloads with identical input/result/checksums. Compare unchanged production/report SHA-256 hashes against independent SHA-256. Measure source tool execution separately from cold native JIT. Report no optimization if there is no materially measured real gain. A source rewrite is a distinct ticket after detector and suppression QA, never part of this proposal.

## Other throughput instructions already present

A read-only inventory of textual folded instruction forms (not dynamic invocation counts) found memory.copy in all seven bootstrap components (compiler 22, editor 9, library 1, measure 3, shell 6, source 16, tools 4 as of `6739029`) and memory.fill in compiler 6, editor 7, measure 3, shell 1, source 16. These are already used for exact contiguous copies and checked output reservations and SHA padding. Do not replace read/write streaming or guarded control with bulk operations merely because they are available. Rotate instructions already appear in both SHA implementations; the endian helper itself uses rotl/rotr with masks. No direct self-recursive `(return (call $same-function ...))` occurrence was found in the seven bootstrap tools. Tail-call support has separate WATT-058 acceptance requirements around stack/fuel/effects and no proven hot recursive target here; multi-memory, memory64, threads, typed refs and relaxed SIMD have unresolved profile constraints and no measured bootstrap speedup. The proposed endian conversion uses only standard fixed-width SIMD operations already in the language profile. Do not add a new Wasm feature or introduce host-specific APIs.

## Candidate implementation and integration notes

Shared detector only (`bootstrap/source.watt`); production SHA loops and other existing tool code remain unchanged. Exact tree record tables at 52520..52695 and 52940..53091, literal strings from 56430 and message at 56600; these ranges are unoccupied in `d05e788`, byte-equality candidate `d879752` and suppression candidate `80aa`. Avoid scratch 53200..53219. Kind 4 is reserved for endian; byte equality reserves kind 3. Both are full-loop ranges, so the common renderer uses the site itself for kinds >=3, not the fourth adjacent assignment. Keep the existing kind 0/1/2 renderers, and retain the kind 3 conditional selector when integrating its independent change. Suppression must map the actual loop span and allowlist this code only after detector QA/integration. Do not copy one branch's detector loop over the other; compose the new optional matcher after existing candidates have failed, under the same known unshared-memory guard.

Local evidence: candidate compiled by original WATT C0 CLI `3ea12c62…` to guest SHA256 `fabe1cebc6a78cd22f1baedf1086bc43158d79cc8ba68af8bfcd990c697a8f91`; WATT formatter and strict lint passed, formatted build byte-identical. Direct WATT `run --wasi … -- simd-hints positive.wat` returned precisely the requested code and loop span, 510–755 bytes line 10:5. A single local Node WASI process reused that same guest module for all fixtures and the original source/compile files (no replacement analyzer): original source loop line 2363:5 bytes 128691–128936, compiler line 5698:5 bytes 333984–334229. All original i32 add/load/store advisory controls still emitted their exact respective code. The CRLF/Unicode test observed line 10:13 and byte range 528–776 in JSON and exactly matching text via direct WATT `run --wasi`. Three ordinary strict reports were byte-identical with the baseline source guest; optional JSON added only expected hints. Native C0 classified all 20 valid fixtures as diagnostic-free and rejected the one duplicate-local fixture. `tests/simd_endian_hints.rs` adds a single batch for native plain/opt-in parity plus one text check, without 20 WATTLE environment startups. This Rust integration has not been built or executed on the constrained host. `watt build negative-partial-write-trap.wat -o fixture.wasm` and `node check-partial-trap.mjs fixture.wasm` independently demonstrated the first eight scalar word stores committed and the ninth trapped, with all 32 destination bytes matching the independent byte-order oracle. No performance measurements or production-source optimization in this candidate.

Independent static QA follow-up: reject any `import-source` module rather than infer identity across source linking. New `negative-import-source.wat` plus its local dependency passes existing C0 strict lint, and the rebuilt guest returns no hint. Guest SHA256 `384ad0b1970fcceef521c7d0fa48d0d1360c6e3267f084af467ba08f106646f9`. The exact original candidate and its prior evidence are retained in history.
