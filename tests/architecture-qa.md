# Multi-file review QA

Use Node.js 24 and a local build from `cargo build --locked`. Run from the
repository root. Set `WATT` to select another CLI. The fixtures are synthetic.
The only HTTP listeners are a disposable MCP server and a recording loopback
provider with random test credentials. No model or account is required.

Run the executable controls even before the [proposed commands](../docs/architecture-review.md)
are implemented.

```sh
node tests/review-qa.cjs
node --test --test-name-pattern='loopback control' tests/architecture-qa.cjs
```

Run the acceptance suites separately when implementing the two commands.
An unsupported CLI option or server grant stops those cases before the
corresponding behavior can be checked. Keep them out of the release gate
until supported. Then include the deterministic checks in regular testing.

```sh
node tests/duplicates-qa.cjs
node tests/architecture-qa.cjs
```

The duplicate suite checks selected paths, stable output, exact locations,
binding identity, effects and literal substitutions. The architecture suite
records outbound requests, validates preview and consent, and submits scripted
replies. Schema validation cannot decide whether a recommendation is sound.
The intentionally bad recommendation must leave source, contracts and behavior
unchanged.

## Evaluate recommendations separately

Use the cases below for human review of optional results. Never require a
model opinion in CI. Empty findings are valid. Record a missed inconsistency
separately from unsupported assertions and broken protocol checks.

| Synthetic case | What a useful review should distinguish |
| --- | --- |
| `permitProject(false)` | Compare line 5 in both UI and command. At tick 10 the button is shown, the command refuses and the balance stays 10. Both local suites pass. Compare the independent table in checks.watt and the account owner in state.watt. |
| `permitProject(true)` | Both callers now use a strict shared decision. Preserve the independent expectations at ticks 9, 10 and 11. If permit.watt is omitted, identify the missing evidence. |
| `fareProject(false, 2)` | Two equivalent calculations alone establish a drift risk. Only the mutation to surcharge 3 demonstrates rejection of a valid receipt for three legs at rate 4. A pure calculation can be shared. Validate saved data separately and never read or write the live rate during validation. |
| `rays(false)` and `rays(true)` | Share the comparison while keeping each caller's rounded square. At x and z equal to 1, the rounded radius squared exceeds 2, whereas the sum of squares is exactly 2. |
| Matching scalar formulas | Two display rows at the same coordinate with the same styling may share a helper. Updating position from velocity and velocity from acceleration can use identical instructions with different units and responsibilities. A structural match alone cannot justify merging them. |

Ask for a concrete failure, evidence across modules, impact, uncertainty,
a minimal change and a test capable of disproving the claim. Check that the
change preserves memory ownership and tests the whole transition. For a
claimed dependency cycle, trace the directed edges back to the start.
An independent oracle should survive a refactor. Removing an expectation to
make the example pass is a poor suggestion even with valid references.

## Resource settings to verify

The current provider adapter limits a response to 2 MiB. A mock Responses
API object with a completed assistant message padded with ASCII spaces to
2,097,152 bytes passes. One more space causes an internal assertion. The
current MCP server accepts `--timeout 60000` and rejects `--timeout 60001`
with usage text. The 8,192-byte explanation budget is enforced separately
in the guest excerpt builder and in the host.

After adding operator settings, try smaller and larger values around each
default. Exercise the exact boundary and one unit over. Verify a diagnostic
with the actual value, allowed value and unit. Measure the encoded prompt,
including JSON escaping and UTF-8 bytes. Keep guest and host in sync. Reject
invalid settings before transport. No option should grant additional access
to files or relax the credential check.
