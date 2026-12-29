# Typed call reference checks

Run the [reference check](../../scripts/check-typed-references.mjs) from the
repository root with Node.js 24 and WABT 1.0.41 on the search path.

```sh
node scripts/check-typed-references.mjs
```

[The module](calls.wat.txt) exports direct, indirect, typed and tail calls.
Each must return 42. A null reference must trap with either typed call.
The validator must reject the module when typed calls are disabled.
[Four invalid modules](invalid.txt) must fail validation with the feature
enabled, both in WABT and in V8.

This is an external reference for WATT-061 and WATT-058. The text fixture
uses the same suffix as other inputs outside the current WATT execution
profile. The script always assembles and checks the original input. Running
it does not enable these instructions in WATT or WATT Studio.
