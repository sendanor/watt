# Ephemeral native JIT cache experiment

This is an isolated development experiment, not the default or an
acceptance change. Release profiles without debug assertions cannot activate it. No persistent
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
checking and module version. When the cache crate's build script can
resolve a Git revision it also uses the executable modification time.
Otherwise it uses its package version. The cache implementation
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

Pin the current revision, its Wasmtime 48.0.12 lockfile, toolchain,
ordinary debug executable and build receipt. Use a separate target for
the feature executable. Keep those inputs private and verify the
ordinary and feature binary hashes before the run. Rebuild the five
current guest tools from the same sources. Earlier engine versions
have different compilation and cache identities.

    cargo build --locked --offline --bin watt
    export CARGO_TARGET_DIR="$PWD/target/jit-experiment"
    cargo build --locked --offline --features test-jit-cache --bin watt

Pass both executable paths to the launcher from a clean checkout.

    scripts/test-jit-cache-experiment.sh "$PWD/target/debug/watt" "$CARGO_TARGET_DIR/debug/watt"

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

The integration gate requires two independently compiled scopes for one
clean revision. Run the synthetic admission tests with
`python3 -IB scripts/test-coverage-jit.py` before allocating a worker.
Run `python3 -IB scripts/test-coverage-jit-lifecycle.py` on Linux to check
that an interrupted launcher reaps its child and releases the scratch lock
both during startup and while a job is active.
Run `scripts/coverage.sh` without feature or test filters, with a new
absolute `WATT_COVERAGE_EVIDENCE_DIR`. Set `CARGO_NET_OFFLINE=true` for a
fully provisioned offline worker. The launcher requires both coverage
scopes when this feature source is present. It runs the preflight before
the ordinary suite and again before building the feature in a new target
under the private run directory. The joint receipt records both statuses
and authenticates the separately retained feature manifest. An ordinary
pass alone is not a joint pass.

1. Run the full ordinary suite with the feature disabled. Require every
   executable WATT line and every Rust line and function in its 69
   production files. Keep the compatibility and independent WASI checks.
2. Build the instrumented Linux debug CLI, unit tests and environment
   harness with `test-jit-cache`. Check the embedded CLI path and the
   actual Cargo artifacts before execution. Require full line and
   function coverage of the private guard and the shared engine file.
   Check the specific cache configuration and engine calls in the
   instrumented CLI. Keep the two original grant-free environment cases
   in one libtest process, on a fresh disk with a separate empty cache.
   Their profiles must account for the runner and all 107 CLI children.
3. Require the exact 70-file inventory. Only the guard can extend the
   ordinary inventory. Keep each object's raw counters and exports
   separate and retain their identities. Missing evidence fails the
   gate. Instrumented timings are unsuitable for speed comparisons.

The worker needs a private evidence directory outside scratch, Linux
`flock`, `strace`, matching LLVM tools and a real single-user mapping
with a distinct kernel overflow UID. On a regular host the guard tests
use `unshare --user --map-current-user` for two short processes. On an
already mapped host, scratch must be below the verified private home.
The preflight verifies this environment before the long run. It also
checks the existing experiment's memory, pressure and disk requirements.
It changes no host policy. Cache contents stay in disposable private
scratch. The retained trace omits data buffers.

Ordinary builds, releases and benchmarks keep the cache disabled.
Persistent use would require a separate design, approval and review.
