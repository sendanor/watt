# Ephemeral native JIT cache experiment

This is an isolated development experiment, not the default or an
acceptance change. A release build cannot activate it. No persistent
compiled-code cache, guest verdict cache, user-selected Wasmtime
configuration, or unsafe Wasm deserialization interface is provided.

## Trust boundary

The optional `test-jit-cache` feature enables the pinned Wasmtime
48.0.12 cache API only in a Linux debug-assertion build. Its explicit
configuration is limited to WATTLE image/scoped commands without a
host Git or AI grant. With explicit opt-in an image command with either
host grant is rejected before any nested child can use a cache.
Host-root and isolated commands, other native engines, and all ordinary builds retain the original path. With no
opt-in environment the feature also retains the original path.
Partial/invalid opt-in in the eligible image route is rejected.

Wasmtime's built-in cache hashes the exact Wasm bytes and debug data,
compiler target and flags, ISA flags, engine features/tunables, memory
checking and module version. In debug builds its namespace additionally
includes the executable's modification time. The cache implementation
uses a SHA-256 filename key and creates a file exclusively before
renaming it into place. A hit decompresses previously generated native
code and loads it through Wasmtime's supported compilation API.
That is **not** an authentication check on cache contents; the
directory must remain trusted. WATT still validates the original
module bytes before a cold process loads the compiled module, and
creates fresh stores, mounts, capabilities, budgets and instances on
every invocation. No validation setting or guest grant is changed.

The experiment launcher creates a new 0700 owned run directory using
the existing scratch ownership lock. Its cache is an empty new
directory outside every mounted test image. It uses a fresh random
run token, which is not printed, and a private exact configuration
pointing only to that directory. The binary requires canonical paths,
private ownership and permissions, trusted ancestor owners (a
world-writable parent needs sticky protection), a regular nonlinked
control file and exact expected contents. The open control descriptor
is verified and passed to Wasmtime, avoiding a second unchecked
configuration lookup. The private root is not shared with a guest.
A Linux user namespace mapping exactly one inner UID (the process UID)
to outer UID 0 or the same outer UID may display otherwise unmapped
outer-host ancestors as the kernel overflow UID. This is recognized only for ancestor owners
after reading that process's exact UID map and kernel overflow setting,
never merely because a path has owner 65534. The cache must also be
strictly below the host process's verified canonical, actual-UID 0700
HOME anchor. Only ancestors strictly above that anchor may use the
overflow owner; HOME and all descendants keep the normal owner checks.
No other mapped UID exists inside this namespace. All path permission,
canonicalization, private cache/root/marker ownership and nonlink checks remain unchanged. On a
normal multi-UID host the original owner checks remain strict; an
unmapped outside host is part of the trusted host boundary. Wasmtime
canonicalizes the cache directory, so an FD-only directory path cannot
replace these ancestry checks. The checked directory device and inode
are revalidated before and after the cache configuration is loaded;
this detects an observed replacement but is not a defense against a
hostile outer host or same-UID process.
A hostile process with the same host UID or a compromised host is
outside this experiment's trust boundary; do not use a cache on an
untrusted host or accept existing cache directories from other runs.
All CLI children inherit the ownership lock until exit. The ordinary
scratch trap cleans on success/failure/signals; after a hard stop, the
next ownership-checked scratch invocation may collect the abandoned
directory, never reuse it.

## Measure one original fixture

This diagnostic branch ports the previously reviewed experiment to
develop b779b4306f1e7fac77ecb574b6fa3f24dbe8112f36d322dffe75ac12f5dc5527.
The prior 11476b2 diagnostic port applies without a conflict. The five
bootstrap source files, host cache/engine, fixture, validator and lock
are identical between those two bases. Preserve the newer editor
single-compile and compatibility fixture reuse changes, and current
MULTI_MEMORY engine and validator settings. The
current compiler, shell and source modules changed since the old
compile-only proof; regenerate their bytes, never reuse those older
hashes as current.

At the next naturally required native build, first identify the exact
ordinary baseline (the clean base revision, toolchain, locked
dependencies, successful build receipt and binary SHA-256). Reuse it
rather than redundantly compiling another baseline. Build this isolated
candidate feature with the existing verified dependency target only
when it is exclusively owned by this build and prior linked evidence
is preserved. Cargo must rebuild any mismatched input normally.
Coordinate the resource window and run the external build watchdog.
No new public software release is implied:

    cargo build --locked --offline --features test-jit-cache --bin watt

Use a separately verified normal baseline executable from the same
source revision before the cache experiment and the new feature
executable. Run:

    scripts/test-jit-cache-experiment.sh /absolute/baseline/watt /absolute/candidate/watt

The launcher builds the five current bootstrap tools through both
executables and compares their exact bytes and current source hashes.
It installs the first original external-doc merge fixture from
`shared_external_reports_match_native_merges` on a fresh image. It
runs the original direct native JSON check and then starts fresh CLI
processes: ordinary baseline OFF, ordinary baseline with experimental
opt-in (must remain OFF), candidate OFF, candidate with empty cache,
and candidate with the same run's populated cache. Every invocation
uses the same original strict report (expected status 1), compares
native JSON, exact stdout/stderr and unchanged complete disk hash.
The cache-off candidate and cache-on candidate are the same binary.
This isolates the effect of caching; dependency optimization is a
separate experiment. The launcher checks actual code cache filenames
and content identities from the cold and warm runs and fails if a
cache-enabled build produced no entries. A separate untimed strace
control with buffer contents suppressed verifies positive reads of
every existing native key and no native-code cache miss/write attempt
(the trace is saved in the isolated target). Appending a harmless Wasm
custom section to a fresh copy of the shell must produce a distinct
compiled-code key while retaining the original entries and report.
Separate malformed/stale marker, nonprivate directory and hardlinked
control cases must fail without publishing a disk or cache change.
Explicit Git/AI grants must be rejected before guest execution. Record one-time build
cost, cold/warm wall and CPU time, exact artifact identity, cache
entry count and output equivalence, not a whole-suite timing claim.
The launcher is bounded to 60 seconds, runs on one low-priority CPU,
and monitors each child every 0.25 seconds for shared-host RAM
(2300 MiB minimum), memory pressure (PSI <=5%) and disk (12 GiB minimum).
It never runs the full 36-launch original integration test.

## Coverage and adoption boundary

Do not merge this diagnostic branch or turn it on for an ordinary
coverage gate. The production coverage script inventories every
source file under src. The new feature-only helper in src would
be missing from default lcov if the feature were absent. This is
a real coverage-inventory blocker, not a reason to relocate or
hide the module, lower coverage or skip any previous assertion.

Before any permanent adoption, require two explicitly recorded coverage
scopes at the integration boundary:

- Production: the unchanged ordinary full test and compatibility gates,
  cache feature disabled, all prior production source files, exact
  100% Rust lines/functions and WATT executable lines; include every
  new production-executable line. The production binary remains
  feature-off. A planned inventory change must identify only
  independently proven feature-gated code unavailable in this scope,
  not exclude potentially executable production code.
- Feature-only: a separate exact instrumented build with
  `--features test-jit-cache`, run the existing reviewed ownership
  guard unit tests plus the actual CLI negative and strict report
  controls using fresh private directories. Add any missing guard
  branches as focused tests; verify all optional guard/engine lines
  and functions, report file inventory and exact hit/total counts.
  Keep these numbers separate, require 100%, and preserve instrumented
  objects, raw/merged coverage and source/compiler/artifact hashes.
  The timing launcher strips LLVM_PROFILE_FILE, so use a separately
  reviewed coverage-only invocation to retain that variable, never
  mix instrumented timing with performance results.

The production and optional gates must explicitly account for all
compiled source files together and report separately. Neither may
claim missing scope was accepted, and no existing coverage threshold
or original test may change. The normal coverage/release build
must remain cache-off; require a distinct production artifact.
Independent security and QA review, owner approval and exact
coverage receipts are required before default or persistent use.
Initial development timing is not a gate verdict.
