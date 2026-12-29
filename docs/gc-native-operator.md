# Run WebAssembly GC programs with the local operator

The [private companion](relaxed-simd-profile.md#separate-local-operator-entrypoint)
can compile a local source graph in memory for one run or execute a saved
WebAssembly module. Anyone who can launch the companion can request this
profile. Build it in a private checkout and restrict access to the authorized
operator's OS account.

Use `watt-native-profile run FILE --wasm-profile gc [--invoke NAME]`.
Choose a `.wat` or `.watt` source file on Linux with procfs, or supply
a trusted `.wasm` binary.

## Try a source program on Linux

Run these commands from the checkout root on Linux with procfs mounted.
The [cells example](../tests/gc/shared/cells.wat.txt) defines a struct and
an array in one recursive type group. Its `main` reads a cell through the
array. The operator prints the result.

```sh
(
  set -eu
  cargo build --locked --features native-operator-profiles --bin watt-native-profile
  operator="$PWD/target/debug/watt-native-profile"
  workspace=$(mktemp -d "$PWD/gc-example.XXXXXXXX")
  cp tests/gc/shared/cells.wat.txt "$workspace/cells.watt"
  cp tests/gc/tree.wat.txt "$workspace/tree.wat"
  cd "$workspace"
  "$operator" run cells.watt --wasm-profile gc
  "$operator" run tree.wat --wasm-profile gc --invoke nullable
  rm cells.watt tree.wat
  cd /
  rmdir "$workspace"
)
```

Expect `42` and then `1`. The [tree example](../tests/gc/tree.wat.txt)
checks that a nullable cast accepts null. Omit `--invoke` to select `main`.
The selected export must take no arguments and return one `i32`. The
host checks its signature before instantiation, so a missing or unsuitable
entry cannot run the module's start function. References stay inside Wasm.

For a saved, import-free binary, use the same operation.

```sh
target/debug/watt-native-profile run FILE.wasm --wasm-profile gc --invoke main
```

The operator reads the named binary directly. The workspace rules below
apply to source files.

## Source and authorization

The [dispatcher](../src/native_operator.rs) checks the entire request
before reading input. It binds a single-use grant to the selected profile,
export and exact module bytes. The [GC host](../src/host/gc_profile.rs)
validates those bytes again before creating a fresh Wasmtime engine and
store. The program receives no host imports, WASI, filesystem, WATTLE disk,
Git, AI or shell access.

- The current directory is the workspace. Select a `.wat` or `.watt`
  entry inside it. C0 resolves explicit `import-source` paths relative
  to the importing file. All dependencies, including signature-only
  imports, must stay inside the workspace. There is no `--root` override.
- Use regular, single-link files and visible path components. The
  [snapshot reader](../src/build_jobs/snapshot.rs) pins files through
  `/proc/self/fd`, rejects symlinks and rechecks the graph. Keep the
  workspace stable during capture. The recheck can detect changes but
  cannot guarantee an atomic snapshot with concurrent writers. The
  [linker](../src/compiler.rs) uses only the
  captured buffers and requires a closed result.
- Use C0 text syntax. The operator rejects contracts, effect declarations
  and assertions throughout the graph. It never invokes a guest compiler
  as a fallback. The Linux reader recognizes file flags for x86, x86-64,
  AArch64 and RV64. It refuses to open sources on other architectures.
- This grant permits only `run`. It cannot publish a build with `-o`, run
  tests, replay a suite, produce a profile, prove a claim or run a benchmark.
  The operator bypasses ordinary build and execution caches.

Ordinary `watt` rejects `--wasm-profile gc` before reading the file, even
when built with the companion feature. Ordinary builds, the shipping guest
compiler, WATTLE, WATT Studio, MCP and build workers have no GC grant.
The [isolated guest comparison](../tests/gc/README.md#compare-source-execution-with-the-native-gc-operator)
uses a separate experimental compiler with a smaller instruction set.

## Types and errors

The selected profile adds GC to deterministic typed function references.
It supports recursive type groups, structs, arrays, `ref.i31`, signed and
unsigned i31 extraction, and reference casts. An imported function's
canonical type includes its enclosing recursive group. Changing another
member can invalidate the import even when the argument and result types
look identical. The profile excludes memory64, threads, standard exceptions
and relaxed SIMD.

A successful call prints its signed decimal result and exits with status 0.
Both validation failures and execution traps exit with status 2. Use the
diagnostic to distinguish them.

| Input | Result |
| --- | --- |
| [Write to an immutable array](../tests/gc/shared/immutable.wat.txt) | Validation fails before execution. |
| [Nullable value in a non-nullable array](../tests/gc/shared/nullable.wat.txt) | Validation reports a type mismatch. |
| [Field write through null](../tests/gc/shared/null-trap.wat.txt) | Validation succeeds. Execution traps and reports `execution failed`. |
| [Cast an i31 value](../tests/gc/shared/i31-cast.wat.txt) | The call returns `42`. |

To see a failing cast, replace `nullable` with `wrong_type` in the example. An out-of-bounds
array access also traps. A later invocation starts with a fresh store.

## Resources and lifecycle

`WATT_RUN_FUEL` sets the execution budget, which defaults to 1,000,000
units. `WATT_MEMORY_BYTES` sets one aggregate byte allowance across linear
memory and GC heap capacity. Wasmtime 48 charges both through the same
growth callbacks. Leaving the variable unset adds no aggregate cap.
Module, engine and host limits still apply. Keep external limits on time,
memory and processes. Fuel does not measure all native GC work or source
compilation.

Deferred reference counting cannot reclaim cycles within a store.
Collection does not replenish the aggregate capacity allowance. Dropping
the store at the end of each run releases its roots and heap.

## Acceptance boundaries

Retain the C0 recursive type and source-location checks, ordinary scalar
controls, invalid inputs, unsupported-host refusals, grant isolation and
fresh-store resource checks. Include the GC host in both unit and operator
coverage inventories for [joint acceptance](native-profile-coverage.md).
A local operator result does not authorize another host.

## Reproduce the private checks

On Linux, expect four [host checks](../src/host/gc_profile.rs), two
[compiler checks](../tests/unit/compiler.rs), five
[internal grant checks](../src/native_operator.rs) and four
[operator CLI checks](../tests/native_operator_profile.rs). Check every
listed name against the test output. The CLI group covers two saved-module
cases and two source cases.

```sh
cargo test --locked --bin watt -- --exact \
  host::gc_profile::tests::gc_operator_raw_scalar_boundary_and_proposal_gates \
  host::gc_profile::tests::gc_operator_actual_aggregate_accounts_both_heaps_and_unset_grant \
  host::gc_profile::tests::gc_operator_cycles_stay_bounded_and_store_drop_resets_capacity \
  host::gc_profile::tests::gc_operator_allocation_loop_uses_existing_fuel \
  compiler::tests::gc_source_operator_compiles_only_confined_valid_graphs \
  compiler::tests::gc_source_operator_rejects_contracts_and_unsupported_combinations

cargo test --locked --features native-operator-profiles --bin watt -- --exact \
  native_operator::tests::gc_grant_runs_only_checked_local_source_graphs \
  native_operator::tests::gc_grant_uses_fresh_raw_instances_and_preserves_cast_traps \
  native_operator::tests::gc_grant_checks_the_scalar_boundary_before_start \
  native_operator::tests::gc_grant_checks_typed_alias_writes_and_store_bounds \
  native_operator::tests::gc_grant_and_memory64_cannot_be_combined

cargo test --locked --features native-operator-profiles --test native-operator-profile -- --exact \
  gc_requires_the_dedicated_pure_grant_and_is_never_inherited \
  gc_operator_enforces_combined_heap_capacity_fuel_and_fresh_stores \
  gc_operator_compiles_explicit_local_sources_with_checked_recursive_types \
  gc_operator_rejects_bad_sources_before_execution_and_keeps_authority_local
```

The [independent reference](../tests/gc/README.md) has two raw Wasmtime
tests and a separate V8 comparison. Keep these controls separate from the
operator results.
