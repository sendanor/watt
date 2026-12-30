// The historical C1 (c4243f45) rejected these three sources before emitting bytes.
// Current C1 must build them, retain its output on a nearby type error
// and receive no implicit grant to run that output on the ordinary host.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { readFileSync } from "node:fs"
import { defaultHostEnv } from "./default-host-env.mjs"

export function checkLayoutTargets({ cli, work, invoke, read, put, old, ordinary, output }) {
  const sources = readFileSync(new URL("../tests/references/disabled.txt", import.meta.url), "utf8").trim().split("\n")
  const controls = [
    ["ref.i31", 56, "GC", 216],
    ["struct.new", 8, "GC", 216],
    ["i8x16.relaxed_swizzle", 103, "relaxed SIMD", 210],
  ]
  assert.equal(sources.length, controls.length)
  const previous = read(output)
  // Shared-Everything remains outside the profile for either nullability.
  const shared = "(module (func (param (ref null (shared any)))))"
  const denial = invoke(ordinary, shared, 2, output)
  assert.match(denial, /near byte [0-9]+/)
  assert.deepEqual(read(output), previous)
  if (old) {
    assert.equal(invoke(old, shared, 2, "old-output.wasm"), denial)
    assert.deepEqual(read("old-output.wasm"), previous)
  }
  for (const [i, source] of sources.entries()) {
    const [op, offset, feature, pages] = controls[i]
    assert.ok(source.includes(op))
    if (old) {
      const error = invoke(old, source, 2, "old-output.wasm")
      assert.ok(error.trimEnd().endsWith("near byte " + offset), error)
      assert.deepEqual(read("old-output.wasm"), previous)
    }

    // Only the two GC inputs need the six additional pages for GC types.
    put(output, "must be replaced")
    invoke(ordinary, source, 0, output, pages)
    const bytes = read(output)
    assert.ok(WebAssembly.validate(bytes), op)
    assert.match(invoke(ordinary, "(module (func (param (ref (shared any)))))", 2, output), /near byte [0-9]+/)
    assert.deepEqual(read(output), bytes)
    const invalid = source.replace("(result i32)", "(result i64)")
    assert.match(invoke(ordinary, invalid, 2, output, pages), /TYPE_MISMATCH:.*near byte [0-9]+/)
    assert.deepEqual(read(output), bytes)

    const result = spawnSync(cli, ["run", output], {
      cwd: work, env: defaultHostEnv, timeout: 15000, encoding: "utf8",
    })
    if (result.error) throw result.error
    assert.equal(result.status, 2, result.stderr)
    assert.equal(result.stdout, "")
    assert.ok(result.stderr.includes("WebAssembly " + feature + " is not supported by the Wasmtime runtime"), result.stderr)
    assert.deepEqual(read(output), bytes)
  }
}
