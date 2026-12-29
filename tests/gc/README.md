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

## Guest type-section layout prerequisite

The guest compiler keeps emitted type member indices separate from the
section's recursion-group count, including singleton function types, test
suites, reset and type-only rollback. `guest-type-layout-probe.watt.txt`
contains private test exports to append to an isolated compiler source copy.
The probe emits a valid raw module with three group entries and four members,
including a mutually recursive struct/array group and a following function.
The private aggregate emitter validates complete member and field records
before publication, including kind, count, internal relative references,
mutability, storage tags, memory ranges and non-aliasing with output. It
emits nullable/non-null references using the reserved raw member base.
Invalid group sizes, arena-exceeding reservations or implicit multi-member groups trap. No probe export or
GC source syntax is enabled in the shipping compiler; canonical recursive
identity, source binding and instruction validation remain separate gates.

The private parser probe recognizes a restricted explicit source recursion
group of named struct/array members, one unnamed storage type per field,
packed/scalar fields and nullable/non-null references to named members of
the same group. It first reserves the complete source namespace, rejects
duplicates/unknown names and invalid shapes, and normalizes into the
validated emitter records in a caller-owned arena. External/numeric
references, named fields, subtypes and function members are deliberately
not accepted by this private slice. The ordinary compiler still rejects
GC source.

The private canonical aggregate interner owns immutable ordered records
separately from existing canonical function IDs and each output's raw
member indices. It compares all normalized kinds, field counts, storage
tags, internal relative references and mutability, not source names or
a digest alone. Its records survive compiler output reset and type-only
member-index rollback. External canonical references, subtypes and
function members remain outside this private aggregate slice.

The private aggregate instruction fixture accepts a single recursion group
and a single exported `main` with i32 result. It checks folded standard
struct construction/access/mutation, array fixed construction/access/
mutation/length, scalar constants, same-group refs and one nullable local;
packed reads require the signed/unsigned opcode. It validates arity, kind,
field bounds, mutability, exact group-member operand types and result before
emitting a complete import-free module. Dynamic null/bounds traps are
retained for the engine. No public source command calls this restricted
fixture, and general expression/typed-reference integration is still open.

The private multi-function probe validates all signatures and bodies before emission. It supports named direct calls, forward references, group-local nullable/non-null aggregate arguments and single results, i32/i64 values, defaultable numeric-index locals, and one main export. Imports and the public GC route remain denied.
