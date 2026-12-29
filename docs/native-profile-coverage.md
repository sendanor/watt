# Optional native profile coverage evidence

This verifier is an independent supplement for a future joint gate. It does not
replace the ordinary exact 100% line/function gate, the JIT experiment's own
test and evidence gate, or the feature-specific semantic tests. Until the
combined gate calls it and validates all four scope receipts, a successful
invocation is not a full coverage result.

The reviewed current tree at a9ca74e has 94 tracked Rust source files,
89 ordinary mapped files (including the test-only GC module), one JIT-only
source, one operator-only source, two native-thread-only sources, and one
include-only entrypoint. A future source change is classified and checked
against the exact tracked inventory rather than an obsolete fixed count. The latter is exactly the current four-line
`src/native_profile_main.rs` with SHA-256
`68e99b666f8e7c6fdcf1c29d90e2c41a480c3efdac88c56b729028a023fc51f0`.
Its include expands the existing main source, not a separately executable
source body. Changing that file requires a new review. A new mapped test-only
file belongs to the ordinary unit inventory; this is not a generic exclusion.

Build and run each mode independently on the same clean, exact source,
toolchain, lockfile and target ABI:

- ordinary: feature-off CLI and unit objects, complete original suite.
- JIT: separate target, exact `test-jit-cache` only; existing JIT receipt with
  unit and CLI controls, private cache, mapped-UID checks and real profiles.
- operator: separate target, exact `native-operator-profiles` only; Cargo JSON
  resolves the feature-on ordinary CLI, companion and unit objects plus the
  actual integration-test binary. Compare both embedded CLI paths in the
  integration test depfile and binary. Every original selected feature test
  must pass, including denial, resource, cache and exact-input controls.
  Assign a fresh raw-profile directory per native executable (including
  child calls in the integration test), not just per test harness. A
  nonzero child exit is expected only if its assertion explicitly requires
  that status. Retain all expected raw profiles, reject missing/extra records,
  and record invocation, object/profile hashes, status and process lifetime.
  Build-script and test-harness-only profiles stay separate.
- threads: separate target with exactly `native-threads`, feature-on normal
  CLI and unit objects plus the real `watt-thread-pair` executable. The
  integration test uses both actual CLI paths, and its three Linux cases
  exercise real parent/child behavior, failure, cancellation and reaping.
  The parent and hidden worker are the same instrumented executable.
  Current production `env_clear()` intentionally drops arbitrary environment
  entries, including `LLVM_PROFILE_FILE`. The integration test also clears
  this variable before launching the pair and ordinary CLI. A coverage-only
  instrumented build and test adapter must explicitly propagate a validated
  private profile destination and inherited run lease through both boundaries;
  production remains environment-clean. Verify all normally exiting parent
  and child profiles. A genuinely killed worker is not expected to produce
  a profile; preserve its process/exit proof and cover actual child code
  through separate normal-exit controls. Never manufacture a profile for
  a cancelled or killed process. A feature suite with zero tests is failure.

Use the matching LLVM 21 tools and `llvm-profdata merge -failure-mode=any
-sparse` with only the exact independently validated raw set for each object
(or the already reviewed ordinary multi-object scope). No raw profile copied
between feature modes or from an old result. Existing JIT and ordinary
receipt validation remains mandatory. The verifier below accepts their
retained object/indexed-profile pairs; their provenance and test inventory
must be established by the corresponding scope runner before invocation.

The verifier accepts a JSON spec with `commit`, `tree`, `sources` (every
tracked `src/*.rs` path to SHA-256), and `config` (exact Cargo.toml, Cargo.lock, rust-toolchain.toml SHA-256),
`scope_inventory` and `toolchain` (actual rustc, cargo, llvm-cov and
llvm-profdata version outputs); `modes` contains exactly
`ordinary`, `jit`, `operator`, `threads`. Each mode is a list of objects
with `role`, exact `features`, absolute `object`, `profdata` paths and exact
`object_sha256`, `profdata_sha256`.

Start with `python3 -IB scripts/coverage-profile-regions.py --inventory-only`
in the clean exact checkout. This read-only preflight emits commit/tree,
source/config hashes and the exact declared feature/object role/source
inventory without invoking Cargo or LLVM. The corresponding runner must
independently bind each role to the actual compiler-artifact JSON target and
profile and the exact test/process receipts; the classifier does not infer
artifact provenance from a filename or trust an arbitrary asserted role.
Use a fresh exact spec from the validated receipts, not an accepted stamp
or an unverified caller-provided digest. The verifier invokes llvm-cov
separately for every pair, verifies the source and artifact hashes before
and after export, validates exact file inventory, and computes executable
line, function mapping and code-region deltas against ordinary. Counts are
never added between modes. The full lexical source region shape identifies
a source function independent of Rust's crate-specific symbol hash; a
changed shape is treated as new evidence, not silently equated. Each
additional executable region must be covered even if the same physical
line is already covered by ordinary execution.

Run once to produce the exact machine-readable mapping inventory and
uncovered list (exit 2 pending review). Independently review and pin the
`delta_sha256` for the exact source/blob, Cargo/lock, toolchain and mapping inventory, then
reverify from the unchanged receipts with
`--reviewed-delta-sha256 <digest>`. This does not rebuild or rerun tests.
A missing mapping, unexpected source, source change, incomplete delta,
profile/object reuse across modes, malformed LLVM export or missing
reviewed digest fails closed. It does not infer a 100% global gate result.

## Impossible-state controls

In the initial operator tree, the operator transport cannot construct
relaxed-SIMD WASI, an isolated direct command cannot mount a disk, and the
feature-on production Host workspace exception branch is deliberately
inaccessible through the opaque token. The production-only branch must
either be eliminated by typed route separation or exercised by a test
hook that executes the exact production branch without making it publicly
reachable. The existing `cfg(test)` Host exception path has a different
source region. It is not evidence for the `cfg(not(test))` branch.
Likewise the companion identity condition cannot be failed by renaming
argv[0]; a feature-enabled ordinary unit test must separately verify its
denial if the branch is retained. The final gate must report real uncovered
mappings rather than exclude them or claim coverage from an adjacent line.

Run the standalone synthetic verifier fixtures with
`python3 -IB scripts/test-coverage-profile-regions.py`. They do not invoke
Cargo, run WATT, or claim a native coverage result.

## Current joint gate handoff

The original ordinary/JIT shell gate still pins the old 89/88 inventory
and has no mandatory operator or threads receipt. Do not start a full
ordinary run until the four-mode preflight, exact Linux integration
inventories, isolated profile-producer receipts and the joint success
condition are wired. Preserve the existing JIT guard and independent
negative checks. Add the GC test-only module to ordinary rather than
dropping it. The exact test inventories must come from the compiled
libtest executables and independently reviewed lists, not source regex
counts or a Cargo process's status alone.
