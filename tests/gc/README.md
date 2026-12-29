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
