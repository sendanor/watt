// WATT=absolute-reviewed-cli node scripts/check-c1-typed-branches.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-branches-"))
const put = (name, data) => writeFileSync(join(work, name), data)
const read = name => readFileSync(join(work, name))
function invoke(compiler, input, output, status = 0) {
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", input, "-o", output],
      preopens: { "/home": work }, returnOnExit: true, stderr: fd,
    })
    const code = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("error.log").toString()
    assert.equal(code, status, input + ": " + error)
    if (status) assert.match(error, /near byte [0-9]+/)
  } finally { closeSync(fd) }
}
function compileBoth(compilers, source, status = 0) {
  put("entry.watt", source)
  const outputs = []
  for (const [i, compiler] of compilers.entries()) {
    const out = "out" + i + ".wasm"
    const sentinel = Buffer.from("keep last good output")
    put(out, sentinel); invoke(compiler, "entry.watt", out, status)
    const actual = read(out)
    if (status) assert.deepEqual(actual, sentinel)
    else outputs.push(actual)
  }
  if (!status) {
    for (const output of outputs) {
      assert.ok(WebAssembly.validate(output), "independent validation")
      assert.deepEqual(output, outputs[0])
    }
    return new WebAssembly.Instance(new WebAssembly.Module(outputs[0])).exports
  }
}
try {
  put("compiler.watt", compilerSource)
  const build = spawnSync(cli, ["build", "compiler.watt", "--no-cache", "-o", "c1.wasm"], {
    cwd: work, env: defaultHostEnv, timeout: 15000,
  })
  if (build.error) throw build.error
  assert.equal(build.status, 0, build.stderr.toString())
  const c1 = new WebAssembly.Module(read("c1.wasm"))
  invoke(c1, "compiler.watt", "c2.wasm")
  const c2 = new WebAssembly.Module(read("c2.wasm"))
  invoke(c2, "compiler.watt", "c3.wasm")
  assert.deepEqual(read("c2.wasm"), read("c3.wasm"))
  const compilers = [c1, new WebAssembly.Module(read("c3.wasm"))]
  const fixtures = new URL("../tests/typed-references/", import.meta.url)
  const source = readFileSync(new URL("branches.wat.txt", fixtures), "utf8")
  const e = compileBoth(compilers, source)
  for (const [name, expected] of Object.entries({
    null_taken: -1, null_fallthrough: 42, nonnull_taken: 42, nonnull_fallthrough: -1,
    prefix_null_taken: 9, prefix_null_fallthrough: 51,
    prefix_nonnull_taken: 47, prefix_nonnull_fallthrough: -1, nonnull_assert: 42,
  })) assert.equal(e[name](), expected, name)
  assert.throws(() => e.null_assert(), /null/i)
  assert.equal(e.abstract_assert(e.nonnull_assert), undefined)
  assert.throws(() => e.abstract_assert(null), /null/i)
  const denied = readFileSync(new URL("invalid-branches.txt", fixtures), "utf8").trimEnd().split("\n")
  assert.equal(denied.length, 6)
  for (const bad of denied) compileBoth(compilers, bad, 2)
  console.log("PASS C2=C3, concrete nullable refinements, both branch edges/prefix values, null trap and invalid label/operand rollback")
} finally {
  rmSync(work, { recursive: true, force: true })
}
