# Check an i32 proof offline

Does adding zero return the original input for **every** i32 value? The [implementation](../examples/proof/identity.wat) uses Wasm addition. Its [independent specification](../examples/proof/identity-spec.watt) says the result must equal the input. The [MVP 7 checker](https://wattlang.site/docs/verification) can prove this small example without a solver or network access.

## Check the bytes you will use

Build the [Rust CLI](seed.md), then run these commands from the repository root.

```sh
watt=target/debug/watt
src=examples/proof/identity.wat
spec=examples/proof/identity-spec.watt
"$watt" prove "$src" --claims "$spec" -o target/identity.cert
"$watt" build "$src" --require-verified --claims "$spec" --certificate target/identity.cert -o target/identity.wasm
"$watt" verify target/identity.wasm --claims "$spec" --certificate target/identity.cert --report target/identity.json
```

Look for `wasm identity proved`. The checker reads the exported function and its signature from the module. It sees a read of parameter 0, the constant zero and i32 addition. At instruction 3 the certificate proposes `add-zero-right` with operand `arg0`. The kernel checks the operation and both operands. Adding zero preserves every bit of an i32, including at the signed limits. The function returns the input and cannot trap.

`prove` proposes evidence and checks it before reporting success. `verify` reconstructs the claim and checks the supplied evidence without searching for a proof. For source inputs, all three commands require the entry to resolve inside the workspace before reading it. Set `--root DIR` to select that workspace.

`build --require-verified` checks the exact candidate bytes before writing them. It requires a proof for every final Wasm claim and never runs the target. A counterexample anywhere in the certificate, even in an IR certificate or after valid proofs, invalidates the whole bundle. The build reports the claims as `unknown`. Use `verify` to replay the witness. Ordinary builds need no certificate. A successful verified build produces the same module as an ordinary build.

## Reproduce a failure

The [changed implementation](../examples/proof/increment.wat) adds one. Each command below intentionally exits 1.

```sh
watt=target/debug/watt
src=examples/proof/increment.wat
spec=examples/proof/identity-spec.watt
"$watt" verify "$src" --claims "$spec" --certificate target/identity.cert
"$watt" prove "$src" --claims "$spec" -o target/increment.cert
"$watt" verify "$src" --claims "$spec" --certificate target/increment.cert --json
```

The first check reports `unknown` because the certificate is stale. The second command finds a witness and saves its inputs. The last command independently checks the precondition, calls the selected module with 0 and observes 1. This yields `disproved`. A certificate cannot supply executable code or dictate the observed value. Out-of-fuel and stack-limit errors leave the claim open.

## Keep the scopes separate

The [inline example](../examples/proof/inline.watt) uses the same contract. The source front end inserts contract guards when emitting the final module.

```sh
watt=target/debug/watt
src=examples/proof/inline.watt
"$watt" prove "$src" --scope ir -o target/inline-ir.cert
"$watt" verify "$src" --scope ir --certificate target/inline-ir.cert
"$watt" build "$src" --require-verified --certificate target/inline-ir.cert -o target/inline.wasm
```

The first two commands succeed. The last command deliberately fails. It preserves any existing output. Omit `--scope ir` when generating a certificate to prove the final bytes instead.

| Scope | Meaning |
| --- | --- |
| `ir` | C0's validated, expanded entry representation before linking and guard insertion. Trusts the WATT front end. Requires source. |
| `wasm` | The decoded final module, including linked functions and guards. This is the default and the only scope accepted by a verified build. |

A report can show both scopes. A certificate covers one. No translation proof connects the two. The checker assumes Wasm integer semantics with abstract resources. It makes no claim about a particular runtime, host, timing, memory allocation or execution environment.

## Choose a contract

Use [MVP 6 contracts](contracts.md) on exported functions or supply an interface and test suite with `--claims FILE`. The suite may have no test cases. Each interface member needs a contract. Inline and external declarations for the same export must agree. Raw Wasm needs an external specification. Keep the intended specification under review alongside the module.

Each named claim requires total, trap-free return for inputs satisfying `requires`, the declared `ensures` predicate and any effect bound. An effect-only contract still requires total return. The checker verifies every declared claim. Exports without a contract are outside the guarantee. A passing test alone supplies no proof. A verified build fails if there are no claims or any required claim lacks a valid proof.

## Read the report

Add `--json` for JSON on stdout or `--report FILE` to save a report. Use `--compare OLD_REPORT` to review changes. Previous reports supply no proof authority.

- `accepted` requires all claims at `requested_scope` to be proved. Exit 0 means accepted. Exit 1 means missing, invalid or insufficient evidence, unsupported proof semantics or a checked counterexample. Exit 2 indicates a command, input or build error.
- Each claim records the export ID, scope, contract, location, arity, status, reason, assumptions and evidence. `dependencies` lists reachable callee indices in the decoded artifact. The complete module digest also covers linked bodies and custom sections.
- The claim digest binds the property, artifact, dependencies, scope, assumptions, target profile, semantics and checker version. A line-number change alone does not change the normalized contract. Keep the certificate with the exact artifact it covers.
- A comparison separates implementation and coverage-minimum changes from guarantees. It shows added or removed claims and the old and new contracts for changed claims. For unchanged predicates, a strict subset of the previous effects means a stronger guarantee. A strict superset means a weaker one. Two sets are incomparable if neither contains the other. Matching contracts are equivalent. Changed predicates or assumptions have unknown implication. Review these changes before replacing a specification.

## Limits of the initial profile

The host checker supports stateless modules with i32 parameters and one i32 result per function. It models constants, local reads and tees, wrapping add, subtract and multiply, bitwise and/or/xor, eqz, equality, signed and unsigned comparisons, bounded direct calls and the exact conditional trap guards emitted by C0. There are no host imports, implicit axioms or proof placeholders.

The proof search simplifies zero additions, subtraction of zero and multiplication by one. The kernel checks every proposed rewrite, recognizes equal terms and checks the resulting assertion under the precondition. A failed search also tries argument vectors filled with 0, 1, −1 and the signed i32 endpoints. These samples can disprove a claim. They cannot establish a universal result.

The decoder rejects unsupported sections or instructions anywhere in the module. General branches, loops, division, indirect calls, memory, globals, tables, imports and floating-point proofs remain open. There is no general solver for invariants, memory bounds or termination. Straight-line evaluation checks termination by reaching the return value within the work bound.

The verifier limits each explicit input to 1 MiB and each decoded module to 256 KiB. It accepts up to 32 contracts, nine i32 inputs per decoded function including any predicate result parameter, 16 extra locals and 512 operations per body. Each symbolic check allows 16 nested frames, 1024 operations and 1024 bytes per term. Concrete replay gets 100,000 fuel units per call. These are checker limits. Ordinary compilation and local dependency resolution still use the [C0 rules](seed.md#c0-profile).
