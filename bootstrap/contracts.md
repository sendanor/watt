# Contracts and generated tests

Use the native Rust CLI to compile [MVP 6](https://wattlang.site/docs/mvp) contracts, effect bounds and generated tests. The guest compiler accepts the [shared profile](compatibility.md), including ordinary tests, expected traps and line coverage.

Compilation and replay are separate. The native CLI and local WATTLE can run a saved percentage suite against a compatible Wasm target built by the guest compiler. Studio’s Wasmi runner rejects suites carrying generated sample metadata or effect bounds. A matching export signature alone does not guarantee that a host can run the pair.

## Check a second implementation

The [percentage suite](../examples/contracts/percentage-tests.watt) declares the signature of `inverse`, the allowed inputs and results, and how to calculate a reference answer. The implementation supplies only the function under test. Run these commands from the repository root after building the CLI.

```sh
watt=target/debug/watt
dir=examples/contracts
"$watt" test "$dir/percentage-tests.watt" --impl "$dir/percentage.watt"
"$watt" test "$dir/percentage-tests.watt" --emit-wasm -o target/percentage-tests.wasm
"$watt" test target/percentage-tests.wasm --target "$dir/faulty.watt" --report target/failure.json
```

The last command intentionally exits 1. Inspect `run.counterexamples` in the report. Seed 42 starts with input 0. The expected answer is 100. Repeat the command with the same suite to replay every input. Rebuild from the same source with the same generator to reproduce the suite.

A standalone file contains one named `interface` followed by one named `test-suite`. Its `target` must resolve to that interface. Every member must match a target export, including members without cases. Write `(test $inverse $middle (args 50) (expect 50))` in a suite or omit the target name inside the function. Use `--impl` to run a standalone suite alone. Use `--suite` on an implementation to combine it with inline cases. When emitting a combined suite, the CLI checks these bindings before writing either output. A standalone suite can be emitted before its implementation is available. For `test --root DIR`, the entry source and any source named by `--target` must resolve inside that directory. Identical cases run once. Conflicting declarations are errors.

An implementation contract applies through every export of the function, including re-exports through `import-source`. Inline cases, generated cases, and implementation proof claims use the lexicographically first export as their target.

## State the contract

See [signed division](../examples/contracts/divide.watt). Place annotations before the instructions of an exported function.

- `requires` checks inputs. The compiler rejects invalid test inputs and directly visible calls with consecutive literal arguments. A guard checks dynamic calls.
- `ensures` checks the result against the original inputs. Use `(local.get $result)` to read the result. A contradictory literal expectation is an error. Inline guards trap with `unreachable` on a false predicate, including after an early return. A standalone interface does not rewrite a supplied target.
- `(effects)` promises no tracked effects. List allowed effects to relax this bound. Omission leaves effects unchecked. The checker follows direct calls through linked source modules and conservatively treats indirect calls as reaching all functions. These rules also apply to `return_call` and `return_call_indirect`. In the [typed reference profile](compatibility.md#typed-function-references), `call_ref` and `return_call_ref` require `indirect` and include the effects of all possible callees, even host imports. Obtaining the reference with `table.get` adds `table.read`. Calling the reference itself reads no table. It tracks `global.read`, `global.write`, `memory.read`, `memory.write`, `table.read`, `table.write`, `indirect` and `host.MODULE.NAME`. Use both import names, for example `host.env.read` for `(import "env" "read" ...)`. Keep the separating dot even when a name is empty. Declarations grant no host capabilities.

C0 can emit WebAssembly GC artifacts. Any declared effects bound rejects GC instructions throughout the linked module, including initializers and functions outside the call graph. The checker reports `GC_EFFECTS_UNSUPPORTED` until the compilers share a definition of heap effects. Linear memory permissions do not authorize heap operations.

A direct tail call with literal arguments receives the same precondition check as `call`. A generated guard wrapper calls the protected body with an ordinary call so it can check the returned value. Recursion through such wrappers can still grow the stack.

Predicates and generators require explicit i32 parameters and one i32 result. Use folded i32 constants, local reads, arithmetic, bitwise and/or/xor, comparisons and eqz. Nonzero means true. Calls and memory access are forbidden. Evaluation uses Wasm arithmetic and traps.

Local reads use WAT parameter identifiers or unsigned indices. Quoted and escaped spellings resolve to the same parameter when their decoded names agree. The name `$result` is reserved for the result in postconditions, including equivalent quoted spellings.

## Generate independent expectations

```watt
(property $inverse_value
  (seed 42) (cases 12) (range 0 100)
  (oracle (i32.sub (i32.const 100) (local.get $x))))
```

Specify one inclusive signed range per parameter, an unsigned 64-bit seed and at least one case within the suite budget. Generator v1 tries the lower bounds, upper bounds and nearest values to zero, then draws from SplitMix64. Repeated inputs are possible. It filters by the precondition and stops with an error if the attempt budget runs out. The suite defaults to 1,024 tests. Set `WATT_TEST_CASES` on the host for both generation and execution (positive unsigned 32-bit count).

An oracle runs in isolation without access to the implementation. Without an oracle the suite checks the postcondition directly on the actual result. Without either, generation fails. Choose an independent formula or invariant that can expose an implementation error. A passing sample is evidence for those inputs only. For a guarantee across all allowed i32 inputs, see [offline proof checking](proof.md).

## Compare results and revisions

[Numeric examples](../examples/contracts/numbers.watt) cover signed division, floating-point values and traps. The virtual shell and Studio run the same example with `test numbers.watt` after import. Ordinary cases accept i32, i64, f32 and f64 parameters and one numeric result. Compare bits exactly, including the sign of zero. An expected NaN accepts any NaN sign or payload. Reports store float bits as integers, with signed storage for 64-bit patterns.

Use `(expect (trap integer-divide-by-zero))` for a specific Wasm trap. Other supported names are `integer-overflow`, `invalid-conversion`, `unreachable` and `out-of-bounds` (memory). A normal return fails that case. An unexpected trap or exhausted fuel is an execution error. Use the WATT runner so it can interpret the suite's `watt.tests.v1` custom section for traps, effects, generator samples and coverage policy.

Pass `--report before.json` when testing source and `--compare before.json` on the next run. The old report must have unique case identities and exports. Its cases do not count toward the current run's `WATT_TEST_CASES` limit.

When a standalone suite runs against a source implementation, only the suite's cases run. The report includes generator declarations from both sources. Identical settings appear once at the first declaration. A change to the seed, range, case count or oracle remains visible even if the sampled inputs happen to match.

Reports distinguish changes to implementation bodies, production bytes, expectations, signatures, contract expressions, generator settings and coverage minimum. A changed predicate may change production guards. The comparison does not infer logical implication. Changing only an expected value leaves production bytes identical. For a failed source case, `run.failures` includes the expected value, actual value and source location. The host replays the call in a fresh pure instance to capture the value without affecting coverage. Use suite source on both sides to compare case declarations. To compare contracts, use the same combination of source and Wasm inputs in both reports. Contract and property spans refer to their original declarations after macro expansion. Running an already emitted suite provides execution results without source declarations.

An explicit label gives a stable ID such as `test_inverse@middle`. Unnamed IDs use the target name and normalized input bits. Give distinct labels to cases sharing inputs. Adding an earlier case may change the positional Wasm export name but leaves existing IDs intact.

The human-readable test log prints one verdict or comparison change per line. It displays control characters and Unicode line separators as escapes. JSON reports and Wasm exports retain the original case IDs.

Cases in a compiled suite run in Wasm export order. An unexpected trap stops execution and reports the case that trapped first. In a standalone suite, explicit tests come first. Generated cases follow in interface declaration order, then property and sample order within each function.

## Enforce line coverage offline

```sh
watt=target/debug/watt
dir=examples/contracts
"$watt" test "$dir/clamp.watt"
"$watt" test "$dir/clamp.watt" --suite "$dir/clamp-tests.watt"
```

[Clamp](../examples/contracts/clamp.watt) requires 100%. The first command deliberately fails with two of three executable lines covered. The [external case](../examples/contracts/clamp-tests.watt) reaches the missing return on line 7. Together they pass. To try other thresholds, change the standalone comment to `;; @coverage lines >= 66%` and then 67%. Two lines pass 66% and fail 67% because the comparison uses exact counts.

Use `--coverage` for a measurement without a minimum. A single directive per file accepts integers from 0 to 100. The strictest requested minimum wins. The runner compares ordinary and instrumented results, unions line hits and lists missing lines in source order. Multiple instructions on one line count once. Uncalled functions count. Comments, tests, generated guards and bare block, loop, else and end markers do not count.

The native CLI counts each macro invocation on its own source line, including invocations inside another macro. Executing a shared helper through one call leaves any unexecuted calls on other lines uncovered.

Measurement covers the entry source. The native CLI delegates typed line probes to the [WATT compiler](compatibility.md#line-coverage). Test libraries as entries to check their own lines. Supply target source for an emitted suite with a minimum. Binary-only targets and typed sources requiring macro expansion cannot supply this line map. The WATT shell and Studio enforce the same minimum for [guest numeric suites](compatibility.md#line-coverage), including saved suites run against a new source target. Exit 0 means success, 1 means a failed test or missed minimum and 2 means invalid input, an execution error or unavailable required measurement.
