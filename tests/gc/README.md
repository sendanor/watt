# GC compilation and host checks

## WATT-161 source compilation

C0, C1 and C3 compile standalone GC modules. Keep the recursive group
when emitting an import for a suite or benchmark. Instantiate the generated
pair on a capable reference host to check the import identity. Validating
the two modules separately cannot detect an incompatible import.

Use [Core struct.wast](https://github.com/WebAssembly/spec/blob/7296ef2a49f97948933a429d754ef3beb4a132ac/test/core/gc/struct.wast#L25-L34)
as raw WAT with the ordinary build target and no execution flags. Validate
the mutually recursive fields and forward type reference with Node.js
24.24.0 V8. Lines 59–63 must fail type validation because the selected
field yields i64 where i32 is required. Preserve the previous output.
Use the spec and V8 for this check because WABT 1.0.41 lacks these GC
instructions. Typed WATT source linking and host denial are separate checks.

## WATT-067 external GC reference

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

## Guest type-section layout prerequisite

The private test compiler keeps emitted type member indices separate from the
section's recursion-group count, including singleton function types, test
suites, reset and type-only rollback. `guest-type-layout-probe.watt.txt`
contains private test exports to append to an isolated compiler source copy.
The probe emits a valid raw module with three group entries and four members,
including a mutually recursive struct/array group and a following function.
The private aggregate emitter validates complete member and field records
before publication, including kind, count, internal relative references,
mutability, storage tags, memory ranges and non-aliasing with output. It
emits nullable/non-null references using the reserved raw member base.
Invalid group sizes, arena-exceeding reservations or implicit multi-member groups trap. This historical probe predates shipping GC source support. Its private exports remain confined to the experiment.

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

The private multi-function probe validates all signatures and bodies before
emission. It supports named direct calls, forward references, group-local
nullable/non-null aggregate arguments and single results, i32/i64 values,
defaultable numeric-index locals, and one main export. Imports and the
public GC route remain denied.

## Private guest command dispatch

This historical comparison uses the compiler blob from `80870414` in a
Git checkout containing that object. The harness reads it with
`git cat-file` and disables lazy fetching. The ordinary denials in this
experiment describe that revision. Current source compilation has its
own acceptance and rejection tests.

The ordinary [compiler](../../bootstrap/compiler.watt) contains no part
of the private trial. The [test harness](guest-source.mjs) applies 13
[WATT substitutions](guest-compiler.watt.txt) in memory. Each anchor must
occur exactly once in the original input, in order and without overlap.
The harness checks SHA-256 for the ordinary compiler, substitutions and
probe, then for all three derived sources. The historical source pins include
the Threads encoder and reference checks. The original `443923d` binary
identities remain specific to that earlier comparison. A change to any input requires a new review. The harness never switches revisions or rewrites source files.

Verify source reconstruction and rejection of changed inputs with Node.js 24.
Run the [dispatch check](guest-dispatch.mjs) separately with a reviewed
native seed CLI. The latter builds the shipped and private compilers only
after all source identities have passed.

```sh
node tests/gc/guest-source.mjs
WATT="$PWD/target/debug/watt" node tests/gc/guest-dispatch.mjs
```

The private build sets its immutable GC constant to one. Both copies
must self-host with identical C2 and C3 bytes within each profile. The
test executes each C1 and C3 through WASI, checks matching ordinary scalar
and typed function outputs and runs the aggregate result independently in V8.

Only the private copy accepts an import-free entry starting with a single
`rec` group under `build`. The usual workspace, scanner, full-input,
assembly and publication checks apply. The private dispatcher owns two
additional pages until assembly. One holds aggregate descriptors, names
and fields. The other holds up to 431 function records of 152 bytes each.
Canonical aggregate identity uses independent storage. The functions may
only use the operations and signatures of the multi-function probe above.

The guest refuses dependencies containing the group, external imports,
annotations, coverage policy, effect contracts, test extraction and other
command modes for this entry. No GC metadata or effect promise is synthesized.
Failures must leave the previous output intact. This check grants no
runtime access in WATTLE, Studio or the ordinary native runner.

The private path binds one immutable aggregate group before resolving
signatures. Reference equality uses the interned member identity and a
nullability tag. A local ordinal is recovered only for the active group.
The separate probe checks two groups with the same local member numbering
and a single changed field permission, then restores the original group.
The instruction checker handles prefix `0xfb` and its subcode separately
from ordinary numeric and bulk instructions. The guest still refuses
`mapped`, `bound` and `cover` for aggregate entries. Profiling and replay
require independent recursion-group support in the measurement reader.

## Compare source execution with the native GC operator

The historical binary guard still rejects a newly derived private pair.
Review and pin that pair independently before repeating this comparison.
A passing source reconstruction grants no operator access.

Use a reviewed seed CLI, a separately authorized operator executable and
an unused absolute directory in private scratch. The comparison mode skips
the unrelated ordinary compiler and layout probe checks.

```sh
WATT="$PWD/target/debug/watt" node tests/gc/guest-dispatch.mjs \
  --compare-operator "$PWD/target/debug/watt-native-profile" \
  --keep-guest-pair "$PRIVATE_SCRATCH/guest-pair"
```

The optional last argument pair retains the private C1 and C3 modules.
The driver checks the private compiler digests from `443923d` and verifies
C2 and C3 byte equality. It passes identical [fixture](shared/) bytes to
the isolated guests and to `watt-native-profile run FILE.watt --wasm-profile gc`.
Each valid guest output must validate independently in V8.

| Fixture | Native GC operator | Private C1 and C3 |
| --- | --- | --- |
| `cells`, `packed`, `mutable` | 42 | 42 |
| `immutable`, `nullable` | Validation error | Rejected before replacing output |
| `null-trap` | Execution fails on null | Valid module traps on null |
| `i31-cast` | 42 | Unsupported instruction, prior output preserved |

The first two successes and both static rejections preserve the exact
source bytes of the earlier private trial. A null element cannot satisfy
a non-nullable array element type. A nullable struct local may hold null,
and its field access then traps at runtime. The private guest supports
neither `ref.i31`, `i31.get_s` nor `ref.cast`. The operator comparison
does not extend the ordinary source profile or grant guest execution.
