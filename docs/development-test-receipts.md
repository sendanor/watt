# Development test result reuse

WATT's existing `src/test_cache.rs` is a deterministic guest-suite result
cache; `scripts/dev-watt.sh` already opts routine commands into that cache.
It does not mean Rust integration tests, compatibility tests or WATTLE
virtual-environment tests have automatically reusable results. Cargo caches
build artifacts but normally still invokes its test executables.

## Stage 1: exact, closed-input receipts

`scripts/dev-test-receipt.py` is an opt-in experimental wrapper, distinct from
acceptance or coverage. It can reuse a previous successful result only for an
audited deterministic test group with an explicit closed-input contract.
There is intentionally **no default allowlist or production test skip** yet.
A contract is local, reviewed JSON containing:

- `closed_inputs`: `true` only after review of the entire command, including
  subprocesses and dependencies. `false` always runs the command.
- `command`: an array beginning with the absolute executable path, then exact
  arguments. A command must actually execute the expected assertions and
  return nonzero on any failure, including missing tests.
- `inputs`: explicit regular input files, including all additional executables,
  interpreter/runtime/loader libraries, config, fixtures, imported modules,
  dependency and grant snapshots. No directory glob or wildcard is expanded.

Run `python3 scripts/dev-test-receipt.py --reuse --cache PRIVATE_DIR CONTRACT`.
Without `--reuse` it runs fresh; `--fresh` forces a real run and discards any
matching old receipt. The cache's parent must already exist and be owned by
this user with mode 0700; the receipt directory must also be mode 0700.
Do not share receipt directories among users or hosts. Cache files are private,
atomically installed, content-addressed PASS markers; no test output or raw
environment values are saved. A malformed receipt or unreadable input causes
fresh execution. A successful command is saved only if the fingerprints before
and after agree. Cache output explicitly identifies a **cached** PASS separately
from a fresh invocation. Remove the private receipt directory to discard all
receipts; coordinate cleanup with active users of that directory.

The key covers wrapper and manifest bytes, all listed input files including
resolved paths, permissions and timestamps, executable bytes, working
directory, argv, environment, Python identity, kernel/host, and boot identity
where available. A changed common Rust test binary or CLI binary invalidates
all groups depending upon it. The wrapper is not a sandbox and **does not**
discover or police arbitrary runtime inputs. File writes required for evidence,
network, time, randomness, process state, mutable directory listings and
unknown dependencies prevent a closed-input declaration. Use immutable
inputs throughout each run; pre/post identities cannot detect transient changes
restored during execution. Tests with expected guest traps or errors may be
eligible only if the audited host assertions really passed; unexpected traps,
interrupts and nonzero exits never write PASS receipts.

This wrapper is for trusted local development only. A receipt is not a signed
QA certificate or fresh coverage evidence. Cold, full acceptance, regression
proof, coverage (100% Rust and WATT), benchmark measurements, and release
commands continue unchanged with caches bypassed as required by `AGENTS.md`.
No cached receipt can substitute for fresh required evidence or alter any
assertion, fixture, negative case, isolation, or coverage denominator.

## Proposed PLAN / definition of done

- [x] Prototype exact group receipts with explicit opt-in, private storage,
  fail-open handling and light isolated protocol tests.
- [ ] Audit an actual deterministic Rust test group for all inputs, subprocesses
  and expected test count. Obtain exact executable paths from Cargo build
  messages; never guess the latest binary by timestamp. Generate and review
  manifests automatically from a trusted runner, including dynamic libraries
  and tool identity; leave groups with incomplete closure uncached.
- [ ] Audit WATTLE and compatibility subgroups independently. Preserve new
  isolated temporary environments for cold checks; never reuse mutable guest
  disks or omit environment setup assertions merely because bootstrap binaries
  are cached. Record observed file/directory reads and changes or retain a
  conservative declared closure that is independently proven complete.
- [ ] Integrate only reviewed groups into an opt-in normal development entry
  point. Distinguish affected reruns, fresh passes and cached passes by group;
  report the reason for misses without logging secrets. Bound receipt storage.
- [ ] Verify on the same binaries: cold run, unchanged warm hit, each important
  input invalidated independently, no false reuse after failure/interrupt or
  missing assertions, full independent cold QA and unchanged exact coverage.
  Record actual wall time and cache lookup overhead; aim for routine feedback
  within a minute without reducing tested behavior.
- [ ] Only after exact group reuse is proven, investigate finer dependency
  granularity. A common binary change is a miss unless a sound dependency
  graph proves the test and every relevant transitive dependency unchanged.

## First live recipe: reference assertions

`scripts/dev-reference-receipt.py` wraps the existing
`scripts/check-references.mjs` unchanged, with fixed reference-only or native
C0 mode. For example (substitute actual approved local tool locations):

```sh
python3 scripts/dev-reference-receipt.py --reuse \
  --node /absolute/node --wabt-dir /absolute/wabt/bin \
  --watt /absolute/verified/watt --state "$HOME/.cache/watt-reference-receipts"
```

Omit `--watt` for WABT-only. Omit `--reuse` for a normal fresh invocation;
`--fresh` discards a matching receipt. The state directory and scratch area
are owner-private; each actual invocation still creates and removes its own
scratch project. No guests, external network inputs, cache grants, or saved
mutable disks are used by these modes. The recipe pins reviewed source and
executable byte hashes, explicitly lists six positive fixture files (five
reference modules and the scalar control) plus the negative fixture, locates
both WABT executables through the sole fixed PATH, and discovers their actual
ELF loader dependencies. Runtime environment is limited to fixed C locale,
UTC, scratch, PATH and optional exact C0. Browser V8 is not implied: this is
Node/V8 on Linux. New or unaudited tool or script versions bypass reuse and
execute the original group; the audited hash list must not be updated without
repeating closure review. The file-access audit found only these fixtures,
local temporary generated outputs, executable/loader files and process/system
resource metadata. Configured CPU and cgroup limits are fingerprinted;
instantaneous free memory, process mappings and other changing resources are
not test inputs to the logical assertions and no runtime reliability, latency,
resource-limit or timeout verdict is cached. Such checks must execute fresh.

Measured on a short isolated Linux run (Node 24.24.0, WABT 1.0.41, verified
native binary with SHA-256 `f987e0a75403f4db1014141ea6f7ce5e087b05c6084b8ff77d90848d832b92c6`):

| Native reference group | Wall time | Outcome |
| --- | ---: | --- |
| Direct, cache disabled (two repeats) | 1.139 / 1.250 s | Fresh PASS |
| First opt-in run | 2.968 s | Fresh PASS and receipt |
| Identical opt-in repeat | 1.248 s | Explicit CACHED PASS; no assertions executed |
| Forced fresh | 2.101 s | Fresh PASS, old receipt removed |
| Separate copied fixture, cold/warm | 2.474 / 1.286 s | Fresh / cached PASS |
| Comment-only change in copied fixture | 2.589 s | Fresh PASS, different receipt |
| Failing assertion after changing fixture result | 1.651 / 1.566 s | Two real failures, no cached PASS |

This small group is a **functional proof, not a speedup over direct execution**:
lookup includes reading the large tool binaries and libraries, so it is about
as expensive as the original test. Do not add it to ordinary test commands
as a default optimization. All original 25 rejection cases and positive
assertions execute on a fresh run. The next highest-leverage target is the
long-running Cargo `environment` test executable: its shared bootstrap
fixture embeds five source modules (`include_str!`) and calls an exact C0
executable. Use Cargo's exact executable artifact and audited selected test
identities, not a guessed binary. The pure formatter, guest lint and library
assertions have plausible closed closures; explicitly exclude tests of timing,
resource budgets, raw external state, network, grants or process cleanup until
independently proven deterministic. Group misses in one process where safe so
shared immutable bootstrap data is not recompiled per selected test. The
program corpus runner also has significant potential once its input inventory,
imports/dependencies, subprocesses and fixtures can be derived reliably; do not
cache its timing/cancellation regression tests. No long group was executed
for this prototype.

## Receipt v2 hardening and next adoption

The second protocol now checks optional `expected_sha256` values in the same
streaming SHA-256 pass used for the actual key, rather than re-reading large
reviewed executables separately. `absent_inputs` declares relevant files whose
appearance forces fresh execution. An audited recipe can provide the expected
manifest hash via `--manifest-sha256`, preventing accidental substitution of its
command/contract. Loaded Python module files and available bytecode are also
fingerprinted. The reference recipe runs the generic wrapper with Python
`-I -S` and discovers its interpreter's loader dependencies. Foreign platform
or unknown ELF interpreter/configuration bypasses reuse. This does not claim a
universal Python runtime dependency inventory or an execution sandbox.

The cache's explicitly selected parent is its trust anchor and must be mode
0700 and owned by the current user. The cache is opened relative to that
verified parent descriptor, then all lock/receipt/atomic replacement operations
use the opened cache descriptor. Initial symlink components are rejected; an
outer ancestor cannot redirect the opened cache. Per-key persistent lock files
serialize matching cache lookup, fresh invalidation, test execution and store.
Both pre/post content fingerprints and descriptor/stat comparisons detect
ordinary replacement or mutation; waiting callers recheck snapshots under
lock. Never unlink individual lock files during use. Any reset/cleanup must be
coordinated when no process is using the cache. Root, the user account and
its reviewed immutable input snapshot are trusted; this is not protection
against an adversary with those privileges, or unobserved/transient runtime
input access. In particular, do not modify executable paths or fixtures while
a group is running. Mutable unknown host state, outputs required by later
checks, and evidence that must be fresh remain ineligible.

Additional protocol regressions verify one execution for simultaneous reuse,
forced fresh blocking competing lookup until the old receipt is invalidated,
reviewed digest and absent-file misses, untrusted anchors and symlink locks.
Eight isolated tests pass. On the same short audited native reference group,
receipt v2 measured 2.471 s initial, 0.860 s unchanged hit and 1.836 s forced
fresh. Previous v1 warm hit was 1.248 s; this is a measured ~31% lower lookup
wall time across runs, not a controlled benchmark. The existing direct fresh
measurements were 1.139–1.250 s. The benefit is modest for this small group;
keep opt-in. The long groups are the optimization target.

### Concrete next target: Cargo `environment` (98 tests, source inventory)

The 98 `#[test]` functions are all in `tests/environment.rs`; their common
`Project` helper creates a reserved per-test directory and drops it on finish.
`workspace()` constructs new disks and installs five embedded bootstrap
modules: `bootstrap/compiler.watt`, `shell.watt`, `tools.watt`, `source.watt`,
`library.watt`. `bootstrap_modules()` compiles those five only once **per test
process** (`OnceLock`), with `--no-cache`; the product caches are not used in
that fixture. Thus grouping selected misses within one process avoids an
avoidable extra five builds for each test executable invocation. The C0 path
is embedded by `env!("CARGO_BIN_EXE_watt")`; `Project` has an explicit isolated
`WATT_TEST_SCRATCH` override. Most additional data is embedded with
`include_str!`, which affects the compiled test binary.

Start with these candidate batches, not yet approved cached groups:

| Batch | Exact candidate test names | Extra fixture inputs (in addition to common bootstrap) |
| --- | --- | --- |
| Formatter/lint/library | `shared_formatter_and_style_checks_keep_edits_transactional`, `guest_lint_matches_native_local_indices_columns_and_block_order`, `guest_library_matches_reference_and_rolls_back_a_late_conflict` | Embedded bootstrap source/library; inline generated WAT/WATT |
| Docs/source/review | `guest_docs_check_signatures_and_match_native_output_without_edits`, `shared_source_snapshots_match_native_fields_revisions_and_diagnostics`, `shared_review_matches_native_without_opening_imports_or_running_code` | `tests/doc-comments.txt`, `examples/source/docs.watt`, `examples/contracts/percentage-tests.watt`, `examples/measure/square-bench.watt` |
| Expansion/query/duplicates | `shared_expand_preserves_macro_maps_and_private_helpers`, `shared_expand_pipeline_matches_native_order_results_and_traps`, `shared_query_expands_without_replacing_editor_coordinates`, `shared_query_prepares_reachable_source_imports_only`, `shared_duplicate_report_matches_native`, `shared_duplicates_link_only_selected_dependencies` | `tests/expand-macro.wat.txt`, `tests/pipeline-order.wat.txt`, `tests/query-imports.json`, `examples/source/macro.watt`, `examples/source/pipeline.watt` |

Before enabling a batch: obtain exact `environment` and native `watt`
executables from structured Cargo compiler-artifact messages (never select by
mtime), confirm test binary's embedded C0 path equals the identified artifact,
verify Cargo tracked source/build inputs are current, include exact binary and
loader dependencies, toolchain/build flags, grant and host config, embedded
fixture identities, explicit input/output workspace and all transitive fixtures.
Review each test and helper for externally observed state and capture file and
subprocess accesses in an isolated cold run of **one** targeted batch; exclude
anything not closed. Validate exact selected names and count using libtest's
`--list` and exact filters, then assert reported success count, zero omitted or
ignored expected tests and status zero. Never accept a zero-test successful
exit. Use a single private scratch root and isolated per-test directories as
now; never cache disk contents or reuse mutable guest state. If any candidate
has unknown closure it runs fresh, without blocking reviewed groups. A changed
common environment or CLI binary invalidates every dependent receipt.

Do **not** put the cold fixture/isolation audit, timing/benchmark/profile,
resource-budget or fuel-limit tests, process cancellation, external AI/Git,
LSP frame budgets, grant or security-boundary checks in this initial allowlist.
Those require fresh evidence or separate full closure review. The first 12
candidate cases are only a source-based inventory; remaining 86 tests stay
fresh/unclassified. Keep existing full 98-test Cargo suite, coverage, release
and compatibility gates exactly as-is. On a safe host, benchmark first cold
and warm batch, plus one changed embedded fixture, one changed C0 binary,
forced fresh and failure; report wall time and exact assertions before expanding.
No long environment tests were run for this plan.

### First WATTLE recipe: exact guest lint parity (prepared, not enabled)

`dev-environment-receipt.py` is a concrete opt-in recipe for **one** existing
`tests/environment.rs` case:
`guest_lint_matches_native_local_indices_columns_and_block_order`. The assertion
checks seven inline source variants against native lint (including exact
Unicode/CRLF positions, generic/distinct local semantics and collisions), then
checks default entry selection, style and formatter results and negative
argument cases. It uses `workspace("guest-lint", true)`, hence all five common
bootstrap modules and the exact native C0. There are no extra external fixture
files specific to this case, no external Git/MCP/AI or network grants, no
resource or timing policy assertion, and no output that a later test consumes.
This is source evidence only: actual transitive runtime reads must still be
observed and independently reviewed before reuse.

The `run-environment-exact.py` adapter first checks precise libtest `--list`
selection, then runs the selected names in a single process with exact filters
and a bounded timeout. It requires each expected named test to report `ok`,
the correct nonzero running/passed count, zero failed/ignored/measured and a
successful process exit. Missing/extra/duplicate names and successful
zero-test/partial runs cannot produce PASS receipts. The adapter can support
multiple exact test names in future reviewed batches without starting multiple
processes; the first recipe deliberately allows only the reviewed lint test.
Timeout/interruption kills the test process group and never writes a receipt.

Collect the Cargo compiler-artifact JSON messages during the **next already
planned uninstrumented build**; do not start a build solely for caching. For
example, an existing approved `cargo test --locked --no-run --test environment`
workflow can preserve `--message-format=json` output alongside its command,
source checkout pin, exact toolchain/build flags and build outcome. Do not copy
instrumented coverage artifacts into this workflow. The recipe rejects LLVM
coverage sections explicitly and checks the exact `environment` test artifact
and `watt` binary records. It reads both dep-info (`.d`) files and requires the
embedded `CARGO_BIN_EXE_watt` line and actual path bytes in the selected test
executable to match the reviewed C0. It verifies all paths and input SHA-256
values, source checkout pin, `.cargo/config*` when present, `Cargo.toml`,
`Cargo.lock`, build/toolchain files, common bootstrap, all environment and C0
Rust dep-info inputs (including embedded fixtures), and build provenance. New
source or binary bytes require current artifacts and independent review, not a
fresh run of a stale binary. No existing artifact is selected by timestamp.

Prepare a local reviewed JSON file with the following fields (these are
placeholders; no build or runtime audit approval is implied):

```json
{
  "schema": 1,
  "build_kind": "uninstrumented",
  "names": ["guest_lint_matches_native_local_indices_columns_and_block_order"],
  "source_commit": "REVIEWED_FULL_GIT_COMMIT",
  "source_root": "/absolute/build/source/checkout",
  "test_binary": "/absolute/cargo/artifact/environment-IDENTITY",
  "watt_binary": "/absolute/cargo/artifact/watt",
  "environment_dep_info": "/absolute/cargo/artifact/environment-IDENTITY.d",
  "watt_dep_info": "/absolute/cargo/artifact/watt.d",
  "cargo_artifacts": "/absolute/qa/cargo-compiler-artifacts.jsonl",
  "build_evidence": "/absolute/qa/reviewed-build-command-and-result.json",
  "expected_sha256": {"/absolute/pinned/input": "REVIEWED_SHA256"},
  "runtime_inputs": [],
  "absent_inputs": [],
  "runtime_reviewed": false
}
```

The digest map must include **every** required file above and every source
path in the two dep-info records, not just the example input. All paths are
absolute and exact. Evidence is trusted only after independent review; this
recipe checks its integrity and structured artifact consistency, but cannot
prove that an arbitrary supplied review is honest. Use an owner-private mode
0700 parent for `--state`. For a static review (no execution):

```sh
python3 -IBS scripts/dev-environment-receipt.py --plan \
  --review /absolute/local/review.json --review-sha256 "$APPROVED_REVIEW_SHA256" \
  --state /absolute/private/state
```

Only after the exact uninstrumented artifact is independently established and
host resources permit, perform one bounded, traced fresh invocation (requires
separate scheduling permission when other heavy work is active):

```sh
strace -f -e trace=%file,process,network -o /absolute/private/trace.txt \
  python3 -IBS scripts/dev-environment-receipt.py --audit-run --timeout-seconds 90 \
  --review /absolute/local/review.json --review-sha256 "$APPROVED_REVIEW_SHA256" \
  --state /absolute/private/state
```

The audit run always executes and writes no receipt. Inspect subprocess paths,
file/directory reads and writes, absence probes, network calls and scratch
ownership; confirm only reviewed native C0 and isolated guest data are involved.
Review actual process/system resource reads as in the reference recipe; do not
claim timeout, resource availability or timing evidence reusable. Pin all
regular runtime files, including actual ELF loader dependencies of the test,
C0 and Python, in `runtime_inputs`/`expected_sha256` and relevant absence
probes in `absent_inputs`. Add `runtime_audit_evidence` pointing to the reviewed
trace/result and its digest, then set `runtime_reviewed` true only on independent
approval. Runtime closure changes refuse reuse until a new review. Execution
uses an explicit environment (fixed locale/UTC, exact private scratch HOME,
`WATT_TEST_SCRATCH`, disabled native build/test cache, no PATH tools), no grants,
and the original fixture's newly reserved directories. No persistent guest disk
is reused. A later safe `--reuse` run can create the first PASS receipt; a repeat
must explicitly report cached PASS without executing the test. `--fresh` discards
a matching receipt and executes the original exact test; coverage and full QA
commands never call this development recipe.

## Verified WATTLE result (29 December 2026)

Independent native QA verified the actual uninstrumented `d06b1a8` build using
receipt recipe `5479887` (protocol `92f3c29`). The exact `environment` test
binary SHA-256 was
`65a4b3c5f3965f1a6752fd3f44108aeb46979689fa384d1d9db0fe27a2079ada`,
and C0 was `d54a518f16a449a3d81b0d6049e209b83dfd21f467a8446ed5007e1d92d344b7`.
The original Cargo JSON build record, test and CLI dep-info, five embedded
bootstrap source modules and two generated guest modules were independently
matched. The approved manifest SHA-256 was
`4f26e67c814a3bb22a89988fb722c4450d65d064bf7321f51d1a0fce1e961459`.
There were 356 pinned inputs and 107 explicit absences. The runtime audit
recorded 6,169 calls and 45 process executions, including 42 C0 subprocesses;
no network operation was observed. The logical assertions used isolated guest
data and the selected test had no timing or reliability claim.

| Exact development group | Wall time | Outcome |
| --- | ---: | --- |
| Cold reuse mode | 60.221 s | One test passed, 100 filtered; PASS receipt created |
| Identical warm attempt | 0.698 s | Explicit CACHED PASS; no test ran |
| Forced fresh | 58.887 s | One test passed, 100 filtered; matching receipt removed |

The warm attempt saved 59.523 s against the cold attempt (about 86× faster).
This proves one exact WATTLE lint group only, not the whole suite, and the
cached pass is not fresh coverage. No result from this historical revision is
eligible for an artifact with changed source, executable, dependency, runtime
or environment inputs; the later `0ad2139` already changes guest source and
native CLI inputs. Keep the review and audit outside the repository. Never
copy those machine paths or hashes into a current manifest to enable a hit.

The versioned recipe adds a mandatory independently approved review digest
and strict contract handling: missing or changed pinned files, relevant
absence changes or an untrusted cache refuse execution through this recipe
rather than silently invoking a stale artifact. For ordinary fresh testing,
use the standard Cargo test command with current artifacts. New or changed
inputs require a new explicit review before reuse. These extra protocol
controls have synthetic regression tests; the historical timing and audit
above used the original pinned recipe, not the revised wrapper. The normal
acceptance, coverage, benchmark and release commands are unchanged.

Once an independently reviewed current manifest exists, use the same private
state and fixed setup for repeated development commands:

```sh
python3 -IBS scripts/dev-environment-receipt.py --reuse \
  --review /absolute/local/review.json --review-sha256 "$APPROVED_REVIEW_SHA256" \
  --state /absolute/private/state --timeout-seconds 90
```

Use `--fresh` instead of `--reuse` to discard the matching receipt and execute
the test. If the manifest no longer matches, the recipe refuses; run the
ordinary current test instead. For the next natural build, capture its exact
Cargo JSON streams and source/tool identities rather than rebuilding solely to
populate a cache. Independently validate the new artifact's runtime closure
before opting in. Continue finer group-level affected-test work only when the
full relevant dependency closure is proven; changed common Rust executables
cannot be presumed equivalent.
