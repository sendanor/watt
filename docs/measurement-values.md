# Numeric arguments and results in profiles

The native CLI, local WATTLE and Studio built from this checkout support numeric `profile` calls. The command reads the parameter and result types of the selected Wasm export. Use `--invoke NAME` to select an export other than `main`. Supply one `--arg VALUE` per parameter, in declaration order. The same arguments apply to each iteration and each measurement pass. The [profiling budgets](../bootstrap/measure.md#profiling-limits) still apply.

Try the [profile fixture](../tests/measurement-args.wat.txt) from a checkout with the native CLI built.

```sh
watt=target/debug/watt
src=tests/measurement-args.wat.txt
"$watt" profile "$src" --invoke sum --arg 42 --arg -1 --iterations 2 --json
"$watt" profile "$src" --invoke echo --no-sampling --json \
  --arg 0x2a --arg 18446744073709551615 --arg -0.0 --arg -nan:0x8000000000001 \
  --arg '(v128.const i32x4 1 2 -1 0x03020100)'
```

The first command adds two signed `i32` numbers as `i64` and returns 41 twice. The second returns its five arguments unchanged.

- For `i32`, `i64`, `f32` and `f64`, supply the immediate of a WAT numeric constant. Integer spellings include signed and unsigned values in the width of the parameter. Float spellings include hexadecimal numbers, signed zeros, infinities and NaN payloads.
- For `v128`, quote one complete `(v128.const ...)` expression as a single shell argument. The lane shape determines the number and width of its literals. Lane zero occupies the low bits.
- Wrong arity, invalid literals, out-of-range integers and reference parameters or results fail before invoking the target. An argument error leaves existing JSON and pprof files intact.

## Run the same workload in local WATTLE

Create a fresh [development disk](develop-toolchain.md#try-one-compiler) with the matching CLI and guest shell. The disk accepts the fixture under a `.wat` name.

```sh
scripts/workspace.sh profile-disk
"$watt" disk put profile-disk values.wat "$src"
"$watt" run --shell --disk profile-disk watt.wasm -- <<'COMMANDS'
build values.wat values.wasm
profile values.wat --invoke sum --arg 42 --arg -1 --iterations 2 --json
profile values.wasm --invoke echo --no-sampling --json --arg 0x2a --arg 18446744073709551615 --arg -0.0 --arg -nan:0x8000000000001 --arg '(v128.const i32x4 1 2 -1 0x03020100)'
COMMANDS
```

The first profile includes source positions. The second uses offsets in the saved module. The shell checks its [launch limits](../bootstrap/mvp2.md) before passing a list of arguments to the host. A shell or host that predates this request needs an upgrade to profile a function with parameters.

## Run the workload in WATT Studio

Save the [same source](../tests/measurement-args.wat.txt) as `values.wat` in Studio. Run the three lines between `COMMANDS` above individually in the terminal. The interpreter checks the export signature and parses the arguments before instantiation on every pass. An older runtime that lacks `profile2` rejects a request with arguments.

The Wasm module, UTF-8 export name and JSON array of argument strings share a 1 MiB input allowance on each pass. The plain, counted and optional sampled copies each have two million fuel units for all iterations together. See [Studio counter collection](../studio/PORTABILITY.md#studio-counter-collection) for the runtime interface.

### Studio package measurement

The local Wasmi 0.46.0 build at `76e6f57` uses `wast` 217.0.1 for numeric
argument literals. In a comparison with the same 61 staged files, only
`worker/runtime.wasm` changed. It grew from 1,746,414 to 1,808,489 bytes.
The 33 Worker files grew from 3,668,174 to 3,730,249 bytes in total.
Summing individual gzip level 9 sizes gave 892,767 and 914,932 bytes,
an increase of 22,165 bytes. These local measurements exclude deployment
settings. The running site may use an earlier runtime.

## Reading the report

A `() -> i32` export retains the existing numeric `results` array and text format. Other numeric signatures use `watt.profile.v2`. The timing, sample, counter, digest and source-location fields have the same meanings. These are the call-specific fields from the first command.

```json
{
  "format": "watt.profile.v2",
  "signature": { "params": ["i32", "i32"], "results": ["i64"] },
  "args": ["0x0000002a", "0xffffffff"],
  "results": [["0x0000000000000029"], ["0x0000000000000029"]]
}
```

Each argument and result is the exact bit pattern written as lowercase hexadecimal, most significant digit first. The `0x` prefix precedes 8 digits for 32-bit numbers, 16 for 64-bit numbers or 32 for vectors. For example, `f32` negative zero is `0x80000000`. This preserves large integers and NaN payloads when reading JSON in JavaScript. Each iteration contributes one result array in declaration order. An export without results contributes `[]` per call. The text summary includes the same signature, argument array and result arrays.

The host prepares arguments and output slots before each timed interval. The production, instrumented and optional sampled runs start on independent instances. A result difference, including a change to any float bit, fails the profile. The production binary stays untouched. The [pprof export](../bootstrap/measure.md#export-a-counter-profile) contains counters and stacks. Save the JSON report alongside it for the signature, arguments and results.

The [native benchmark driver](../bootstrap/measure.md#repeat-a-fixed-input-in-the-native-cli) applies the same bit-string rules to fixed inputs. The scalar v1 benchmark format and input generator are unchanged.
