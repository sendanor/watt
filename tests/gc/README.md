# WATT-067 external GC reference

Run the [reference test](../gc_reference.rs) from the repository root with Node.js 24.

```sh
cargo test --locked --test gc_reference
```

The test uses the repository's existing `wat` and `wasmparser` pins.
WABT 1.0.41 lacks the GC instructions used by [the module](tree.wat.txt).
A test-local validator enables GC on top of WebAssembly 2 and typed
function references. Removing GC must reject the recursive type group.
A separate scalar control must validate as WebAssembly 1.

[V8](reference.mjs) receives exactly the validated bytes. The two
recursive types share a mutable leaf through an immutable array.
Reading the updated leaf must return 42. A nullable cast accepts null.
A non-null cast rejects null and an i31 value. The first out-of-bounds
index and the largest unsigned index both trap. Signed and unsigned
i31 extraction check truncation and the sign bit.

Both validators must reject an incompatible field value, writes to an
immutable field or array, and a nullable element for a non-nullable array.
These checks run independently of WATT and Studio. The existing
[disabled cases](../references/disabled.txt) still test the host boundary.

## Independent native raw engine reference

The two additional Rust tests use the already pinned Wasmtime 48 engine and
its existing `gc-drc` crate feature. They construct separate test-local
engines: the exact stock native feature baseline on this source pin and that
baseline plus typed function references and GC. No WATT runtime profile,
compiler validator, command, grant, cache or Studio behavior is changed.
The ordinary scalar control must still run without allocating a GC heap;
the stock engine must reject the recursive GC module. The raw GC engine
checks the same tree and four invalid binaries as the external reference,
including exact Wasmtime cast and array-bounds traps, scalar i31 bit behavior
and independent fresh stores.

The raw resource test is intentionally a small bounded example. Wasmtime's
GC heap uses its memory allocation/growth limiter and 64KiB pages. The test
records the actual callbacks and checks one linear-memory page plus one GC
heap page consume one combined two-page allowance. Further growth of either
must be rejected by that allowance without adding committed capacity. A
small acyclic allocation can still succeed after a collection. This is a
reference for the production aggregate limiter, not proof production GC
execution/accounting has been enabled or accepted. The upstream deferred
reference-counting collector cannot reclaim cycles before the store is
dropped. Public activation must explicitly address bounded heap capacity,
failed growth rollback, cyclic allocation lifetime, fuel/interrupt behavior,
store isolation, exact engine identities and unsupported-host rejection. It
must not claim a tracing collector or unbounded cycle reclamation.

The raw native checks can be run independently of Node/V8:

```sh
cargo test --locked --test gc_reference -- native_raw_gc --test-threads=1
```

Both exact names must be present in the test inventory. The original V8
reference remains a separate required check when its input changes. Full GC
acceptance still depends on WATT-061 type mapping and the normal integrated
compiler/host/WATTLE/Studio and coverage gates.
