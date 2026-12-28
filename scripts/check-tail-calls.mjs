// WATT=... node scripts/check-tail-calls.mjs c1.wasm c3.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const source = readFileSync(new URL("../tests/tail-calls.watt.txt", import.meta.url), "utf8")
const names = ["test_direct@deep", "test_indirect@deep", "test_main@ordinary"]
const plain = source.replace(/^ +\(test .*\n/gm, "")
const pairs = `(module
  (table 1 funcref) (elem (i32.const 0) func $pair)
  (func $pair (result i32 i64) i32.const 7 i64.const 42)
  (func (export "direct") (result i32 i64) i32.const 9 return_call 0)
  (func (export "indirect") (result i32 i64)
    (return_call_indirect (result i32 i64) (i32.const 0))))`
const invalid = [
  "(func $none) (func (result i32) i32.const 9 return_call $none)",
  "(func $pair (result i32 i64) unreachable) (func (result i64 i32) return_call $pair)",
  "(func $wide (result i64) unreachable) (func unreachable return_call $wide)",
  "(func $unary (param i32)) (func (return_call $unary (f32.const 0)))",
  "(func i32.const 0 return_call_indirect)",
  "(table 1 funcref) (func i64.const 0 return_call_indirect)",
  "(table 1 funcref) (func (result i32) i32.const 0 return_call_indirect (result i64))",
  "(table 1 funcref) (func (return_call_indirect 1 (i32.const 0)))",
].map(body => "(module " + body + ")")
const typed = `(module
  (distinct $Id i32)
  (generic $walk (param $T scalar)
    (func $walk (param $n i32) (param $value $T) (result $T)
      (test $walk (args 3 42) (expect 42))
      (if (local.get $n)
        (then (return_call $walk (i32.sub (local.get $n) (i32.const 1)) (local.get $value))))
      local.get $value))
  (specialize $forward $walk $Id)
  (export "forward" (func $forward)))`
const linked = `(module
  (import-source "leaf.watt" "answer" (func $via (result i32)))
  (func (export "main") (result i32) return_call $via))`
const leaf = `(module
  (func $value (result i32) i32.const 42)
  (func (export "answer") (result i32) return_call $value))`

assert.equal(process.argv.length, 4, "Supply the C1 and C3 compilers")
const compilers = [null, ...process.argv.slice(2).map(path => new WebAssembly.Module(readFileSync(path)))]
const dir = mkdtempSync(join(tmpdir(), "watt-tail-"))
const read = file => readFileSync(join(dir, file))
const put = (file, text) => writeFileSync(join(dir, file), text)
const load = (file, imports) => new WebAssembly.Instance(new WebAssembly.Module(read(file)), imports).exports
const build = ["build", "entry.watt", "-o", "out.wasm"]
const emit = ["test", "--emit-wasm", "entry.watt", "-o", "suite.wasm"]

function run(tool, args, expected) {
  const result = spawnSync(tool, args, { cwd: dir, env: defaultHostEnv, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, expected, args.join(" ") + "\n" + result.stderr)
  if (expected) assert.ok(result.stderr.length)
}

function invoke(compiler, text, args = build, status = 0) {
  put("entry.watt", text)
  // Require a new artifact on success and preserve the sentinel on rejection.
  if (!status) rmSync(join(dir, args.at(-1)), { force: true })
  if (!compiler) return run(cli, args, status)
  const stderr = openSync(join(dir, "errors"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", ...args], preopens: { "/home": dir }, returnOnExit: true, stderr,
    })
    const actual = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("errors").toString()
    assert.equal(actual, status, text + "\n" + error)
    if (status) assert.match(error, /near byte [0-9]+/)
  } finally {
    closeSync(stderr)
  }
}

function exercise(target) {
  assert.equal(target.direct(20000), 21)
  assert.equal(target.indirect(20000), 21)
  assert.equal(target.main(), 42)
  assert.throws(target.bad, WebAssembly.RuntimeError)
}

function checkPairs(target) {
  assert.deepEqual(target.direct(), [7, 42n])
  assert.deepEqual(target.indirect(), [7, 42n])
}

try {
  const reference = ["--enable-tail-call", "--disable-reference-types", "case.wat", "-o", "ref.wasm"]
  for (const [text, check] of [[plain, exercise], [pairs, checkPairs]]) {
    put("case.wat", text)
    rmSync(join(dir, "ref.wasm"), { force: true })
    run("wat2wasm", reference, 0)
    check(load("ref.wasm"))
  }
  for (const text of invalid) {
    put("case.wat", text)
    run("wat2wasm", reference, 1)
  }

  put("leaf.watt", leaf)
  for (const compiler of compilers) {
    invoke(compiler, source)
    const good = read("out.wasm")
    const target = load("out.wasm")
    exercise(target)
    invoke(compiler, source, emit)
    const suite = load("suite.wasm", { target })
    assert.deepEqual(Object.keys(suite), names)
    for (const name of names) assert.equal(suite[name](), 1)
    invoke(compiler, plain)
    assert.deepEqual(read("out.wasm"), good)
    for (const text of invalid) {
      invoke(compiler, text, build, 2)
      assert.deepEqual(read("out.wasm"), good, text)
    }
    invoke(compiler, pairs)
    checkPairs(load("out.wasm"))
    invoke(compiler, linked)
    assert.equal(load("out.wasm").main(), 42)
    invoke(compiler, typed)
    invoke(compiler, typed, emit)
    const specialized = load("suite.wasm", { target: load("out.wasm") })
    assert.equal(specialized["test_forward@walk"](), 1)
  }
  console.log("PASS direct and indirect tail calls, linking, specialization, labels and " + invalid.length + " rejections")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
