# Types and memory

Use the local CLI or the self-hosted compiler for the [MVP 4 features](https://wattlang.site/docs/mvp). Both run the same [checker](compiler.watt). The browser Playground uses a pinned compiler.

For direct calls, a type mismatch names the target and argument, starting at 1. The byte offset points to the instruction that produced the value. For example, `$axis argument 2 expected $Heading, got $Vertical` identifies the second argument even when both types use `f64`. A single instruction can produce several arguments, so they can share a byte offset.

From the repository root, build the CLI and run these examples.

```sh
cargo build --locked
watt=target/debug/watt
"$watt" test examples/types/identity.watt
"$watt" test examples/types/branches.watt
"$watt" test examples/types/generics.watt
"$watt" test examples/types/records.watt
"$watt" run examples/types/immutable.watt
```

The tests pass. The last command prints `42`.

## Keep IDs separate

```watt
(alias $Integer i32)
(distinct $UserId $Integer)
(distinct $FileId i32)
```

An alias names an existing type. Each `distinct` declaration creates a fresh identity in its own module. The checker tracks it across parameters, locals, globals, calls, returns, branches and stack operations. Passing a file ID to a function expecting a user ID fails with `TYPE_MISMATCH`.

Use `wrap $UserId` to construct a user ID from its machine representation. Use `unwrap $UserId` to recover the scalar. Neither instruction emits code. See [identity.watt](../examples/types/identity.watt) and [branches.watt](../examples/types/branches.watt).

Declare types before referring to them in another type declaration. A declared type at the start of a parameter or local group introduces unnamed slots. Give named parameters and locals identifiers distinct from type names.

Semantic identities disappear at the Wasm ABI. Integer tests and JSON reports use the machine representation. Native callers must honor the declared meaning. Source imports compare semantic signatures, so declaring the same distinct name twice cannot create a shared ID. Use a scalar adapter at that boundary. Tables and indirect calls require plain scalar signatures because Wasm cannot distinguish erased IDs.

## Check an interface

```watt
(interface $Reader (func $read (param i32 i32) (result i32)))
(implements $Reader)
```

This checks the module's `read` export, including separate exports and re-exports. The function can have any internal name. Missing exports and incompatible signatures fail with `INTERFACE_MISMATCH`. See [interfaces.watt](../examples/types/interfaces.watt) and its [caller](../examples/types/link.watt).

For records, use `(implements $Point $A)` to check a concrete layout. Fields match by name, type and write permission. Order and extra fields do not affect a match. A requirement such as `(field $x (readonly f64))` accepts writable or read-only storage. A writable requirement rejects read-only storage. An interface describes either fields or functions.

## Specialize a generic

```watt
(generic $Pair (param $A scalar) (param $B scalar)
  (record $Pair (field $first $A) (field $second $B)))
(specialize $Wide $Pair i32 i64)
```

Use one named record or function with the template's name. Reserve the parameter identifiers for type substitution. A `scalar` argument must be a numeric type, alias or distinct scalar. A field interface constrains a record argument. An invalid argument fails with `UNSATISFIED_CONSTRAINT`.

Specializing a function renames its declaration and direct recursive calls, including `return_call`. A tail call must preserve all semantic result types before erasure. Field names keep their own bindings. For example, when specializing `$x` as `$y`, a `call $x` becomes `call $y` and `offsetof $T $x` still selects field `$x`. Only the type operand is substituted in `offsetof $T $T`. The second `$T` names a field. Branch labels and test labels also keep their original names.

Each explicit request checks the concrete body. The compiler keys the result by template and canonical type arguments. Repeating a request through a scalar alias reuses the same layout or function. Distinct types have separate keys. Templates cannot generate further specialization requests.

[generics.watt](../examples/types/generics.watt) builds two pair layouts and shares an integer function between two exports. [points.watt](../examples/types/points.watt) specializes one field read for two records. The same `$x` field uses `f64.load` at offsets 0 and 8.

## Access a record

[records.watt](../examples/types/records.watt) stores two people in 32 bytes starting at address 64.

```watt
(record $Person (field $id i32) (field $age i32) (field $salary i64))
```

| Field | Offset | Bytes |
| --- | ---: | ---: |
| `$id` | 0 | 4 |
| `$age` | 4 | 4 |
| `$salary` | 8 | 8 |

Fields use natural alignment and little-endian storage. The largest field determines the record alignment. The compiler rounds the total size up to that alignment. `sizeof $Person`, `alignof $Person` and `offsetof $Person $salary` emit the constants 16, 8 and 8.

Use `offset=(offsetof $Person $salary)` in a full-width scalar memory instruction whose representation matches the field. For example, `i64.load offset=(offsetof $Person $salary) align=1` encodes the same instruction as `i64.load offset=8 align=1`. The named offset uses the instruction's memory immediate, so out-of-bounds and unaligned accesses keep their ordinary Wasm behavior. It works in flat and folded code. Named stores require a writable field. Narrow loads and stores still accept numeric offsets.

Only functions that use `object.addr` need a borrow scratch local. A record declaration and a named memory immediate leave function locals unchanged.

### Assertions

Write `(assert CONDITION)` with a folded expression yielding one plain
`i32`. A nonzero value passes. At module scope the condition must be
computable at compile time. Pure numeric expressions also run at compile
time inside functions. A passing constant assertion emits no instructions.
Inside a function, place it where a complete instruction can appear.
For example, `i32.const 17 (assert (i32.const 1))` leaves 17 on the stack.
The assertion cannot split `i32.const` from its immediate or appear inside
a parameter, result or local declaration.

```watt
(record $Coast (size 512) (field $bores i64 offset=472))
(assert (i32.eq (sizeof $Coast) (i32.const 512)))
(assert (i32.eq (alignof $Coast) (i32.const 8)))
(assert (i32.eq (offsetof $Coast $bores) (i32.const 472)))
```

A constant condition can combine scalar literals, numeric instructions,
`select`, `wrap`, `unwrap` and record layout queries. Operand types and
integer overflow follow ordinary Wasm rules. Float arithmetic uses a canonical
NaN for deterministic results. Float literals, reinterpretation and sign
operations preserve their bits.

Inside a function, a condition that depends on runtime state is evaluated
once. For example, `(assert (local.get $ready))` lowers to
`(if (i32.eqz (local.get $ready)) (then unreachable))`. The false condition
traps with ordinary Wasm `unreachable` behavior. The condition provides
its own value without consuming other operands on the surrounding stack.
The native CLI uses the self-hosted compiler for dynamic assertions. Plain
WAT with only constant assertions keeps the same native binary encoding.

A false constant produces `ASSERT_FALSE` at the declaration. Constant
operations that trap produce `ASSERT_TRAP` at the operation. A runtime
condition at module scope produces `ASSERT_NON_CONSTANT`.

Use `(runtime-assertions off)` at module scope to omit dynamic checks
from a production build. The default and `(runtime-assertions on)` both
keep the checks. The entry module may declare the setting once and it
applies to linked source modules. It works with build, check and editor
validation without a host-specific option. An explicit setting selects the
shared compiler on the native CLI. A plain WAT build with no explicit
setting can continue to use the native encoding.

With checks off, the compiler validates each dynamic condition and omits
both the condition and the guard. Use folded scalar expressions built from
local or global reads, constants, layout queries and operations that cannot
trap. Calls, writes, memory access, control flow and potentially trapping
arithmetic in dynamic conditions fail with `ASSERT_EFFECT`. Constant
conditions still follow the same compile-time rules in either mode.

### Fixed external records

Put a size before the fields and give each field an explicit byte offset when a file format or ABI defines their positions.

```watt
(record $Coast (size 512)
  (field $bores i64 offset=472))
```

Use unsigned 32-bit integers for the size and offsets. Declare fields in ascending offset order. Gaps and trailing padding are allowed. Each field must start at its natural alignment, stay within the record size and occupy bytes distinct from every other field. The declared size must be divisible by the largest field alignment. A read-only field uses `(field $bores (readonly i64) offset=472)`.

`sizeof $Coast`, `alignof $Coast` and `offsetof $Coast $bores` give 512, 8 and 472. A borrow uses the entire declared size for its bounds check. `i64.load offset=(offsetof $Coast $bores)` uses the ordinary Wasm memory immediate. The declaration reserves no memory and initializes no bytes.

```watt
(with-object $people $Person 64 32 (result i32)
  (record.get $Person $age (object.at $people 16)))
```

The two numbers after the type are the base address and length in bytes. This block borrows existing memory. It reads the second person's age at address 84. Use `record.set` with an address followed by the field value to write.

- The range must fit the initial memory. The compiler checks the exclusive end in 64 bits and rejects address wrap with `ADDRESS_OVERFLOW`.
- `object.at` takes a literal byte offset. `object.addr` takes an unsigned `i32` from the stack. The entire record must fit. A known invalid offset fails with `OBJECT_BOUNDS`. For a dynamic offset, Wasm checks the offset against the length minus the record size before adding the base. An invalid offset traps before access.
- A borrow lives inside its block. An address cannot escape through a local, function, result or branch. Using a name after the block fails with `INVALID_LIFETIME`. The backing pages stay live because memory32 cannot shrink in this profile.
- `readonly $Person` converts a writable view to a read-only view. Writing through it or to a read-only field fails with `READONLY_WRITE`. Other views, raw WAT stores and the host can still change the bytes. These checks cover typed operations. Ordinary memory instructions retain Wasm semantics.

## Keep the original value

[immutable.watt](../examples/types/immutable.watt) captures runtime scalars in immutable sequences.

```watt
(value $original i32 (i32.const 1) (i32.const 2))
(append $extended $original (i32.const 3))
```

Put bindings after function declarations and tests, before instructions. Each folded initializer runs once. `value.get $extended 2` returns 3 and `value.len $original` still returns 2. Indices start at zero and must be literals.

Each new element occupies a private local. Appending shares the original prefix. Neither source local indices nor memory aliases can mutate these slots. The independent check reads back both sequences after changing the input parameter.

## Limits

The [guest limits](README.md#limits-and-host-boundary) also apply to [typed CLI projects](seed.md#typed-projects). Up to 122 semantic declarations share a build. A template accepts up to 16 parameters. Copies use the token arena and generated code shares the ordinary section limits. A function can declare 512 sequence bindings. The compiler limits the combined local count, including private slots, to 8,192 when adding sequences.

Run `cargo test --locked` and `scripts/compat.sh` after building the CLI. They check the [negative cases](../tests/types-invalid.txt), compare compiler outputs and verify results in Wasmtime and Node. See the [reproduction guide](compatibility.md#reproduce-the-comparison) for prerequisites.
