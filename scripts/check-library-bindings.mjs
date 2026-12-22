// Exercise the guest linker's identity guarantees independently of the
// duplicate scanner. Only this test instantiates the synthetic result.
import assert from "node:assert/strict"
import { closeSync, existsSync, mkdtempSync, openSync, readFileSync, rmSync, unlinkSync, writeFileSync } from "node:fs"
import { dirname, join } from "node:path"
import { WASI } from "node:wasi"

const compiler = new WebAssembly.Module(readFileSync(process.argv[2]))
const root = mkdtempSync(join(dirname(process.argv[2]), "bindings-"))
const put = (name, source) => writeFileSync(join(root, name), source)
const library = `(module
  (import-source "leaf.watt" "value" (func $get (result i32)))
  (func $a (export "price") (result i32) call $get)
  (export "alias" (func $a))
  (func $b (export "other") (result i32) call $get))`
const probe = `(module
  (import-source "lib.watt" "price" (func $first (result i32)))
  (import-source "lib.watt" "alias" (func $second (result i32)))
  (import-source "lib.watt" "other" (func $third (result i32)))
  (export "first" (func $first))
  (export "second" (func 1))
  (export "third" (func $third)))`

function compile(name, source, entry, status) {
  put("lib.watt", source)
  put("probe.watt", entry)
  const output = name + ".wasm"
  const log = join(root, "errors")
  const stderr = openSync(log, "w")
  let actual
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", "probe.watt", "-o", output],
      preopens: { "/home": root }, returnOnExit: true, stderr,
    })
    actual = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
  } finally {
    closeSync(stderr)
  }
  assert.equal(actual, status, name + ": " + readFileSync(log, "utf8"))
  assert.equal(existsSync(join(root, output)), status === 0, name)
}

try {
  put("leaf.watt", '(module (func (export "value") (result i32) i32.const 5))')
  compile("valid", library, probe, 0)
  const result = new WebAssembly.Module(readFileSync(join(root, "valid.wasm")))
  assert.deepEqual(WebAssembly.Module.imports(result), [])
  const { first, second, third } = new WebAssembly.Instance(result).exports
  // Equal bodies and equal results cannot establish binding identity.
  assert.deepEqual([first(), second(), third()], [5, 5, 5])
  assert.equal(first, second)
  assert.notEqual(first, third)
  compile("signature", library, probe.replace("i32", "i64"), 2)
  compile("state", library.replace("(module", "(module (memory 1)"), probe, 2)
  compile("cycle", library.replace("leaf.watt", "lib.watt"), probe, 2)
  unlinkSync(join(root, "leaf.watt"))
  compile("missing", library, probe, 2)
  console.log("PASS guest library binding identity and rejection controls")
} finally {
  rmSync(root, { recursive: true, force: true })
}
