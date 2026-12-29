# WATT-068 reference checks

Run from the repository root with Node.js 24 and WABT 1.0.41
(`wat2wasm` and `wasm-validate`) on `PATH`.

```sh
node tests/relaxed-simd/reference.mjs
```

This standalone [check](reference.mjs) uses standard WAT and V8. It leaves
WATT's default profile unchanged. It does not test a WATT opt-in, host
support or cache policy. The `.wat.txt` suffix keeps the fixtures out of
default program checks. The runner passes source and binaries through pipes.

Each module owns one page. The host writes 16 input bytes at offset 0.
The exported `probe` reads those bytes and writes 16 result bytes at offset
16. The check compares all lanes and verifies that the input stayed intact.

- [Swizzle](swizzle.wat.txt) selects from the bytes 1 through 16. Lane zero
  visits every unsigned byte index. Indices below 16 select the indexed byte.
  Indices 16 through 127 may produce zero or select by the low four bits.
  Higher indices always produce zero. See the [core swizzle rules](https://webassembly.github.io/spec/core/exec/numerics.html#op-ivrelaxed-swizzle).
- [Signed Q15 multiplication](q15.wat.txt) uses little-endian lanes. The first
  pair multiplies −32768 by itself. After rounding, 32768 can saturate to
  32767 or wrap to −32768. The other seven products have a single required
  result. See the [core Q15 rules](https://webassembly.github.io/spec/core/exec/numerics.html#op-irelaxed-q15mulr-s).

The runner checks both legal outcomes and a third, forbidden result against
each comparison, regardless of which outcome V8 produces. Replacing just
the opcode with its stable counterpart must give exact results under
WABT's default settings.

For each relaxed instruction, default WABT must reject both the source
and the encoded module. With `--enable-relaxed-simd`, both must pass.
Changing the second operand to an i32 load must fail even with that flag.
The runner uses `--no-check` only to encode this type error so WABT and
V8 can independently reject the same binary.
