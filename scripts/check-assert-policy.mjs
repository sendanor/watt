// WATT=... node scripts/check-assert-policy.mjs shell.wasm source.wasm compiler.wasm editor.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm", "editor.wasm"]
assert.equal(process.argv.length, modules.length + 2, "Supply the shell, source, compiler and editor modules")
const cwd = mkdtempSync(join(tmpdir(), "watt-assert-policy-"))
const condition = "(i32.eq (local.get $n) (i32.const 5))"
function program(policy, expression = condition) {
  return `(module
    (distinct $Count i32)
    ${policy}
    (func $observe (result i32) (i32.const 1))
    (func (export "probe") (param $n i32) (result i32)
      ${expression ? `(assert ${expression})` : ""}
      (local.get $n)))`
}

function frame(method, params, id) {
  const body = JSON.stringify({ jsonrpc: "2.0", method, params, id })
  return `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`
}

function checkEditor(run, off) {
  const uri = "untitled:assert-policy.watt"
  const drafts = [program(off), program(off, "(i32.const 0)"), program(off, "(call $observe)"), program(off)]
  let input = frame("initialize", {}, 0) + frame("initialized", {})
  for (const [i, text] of drafts.entries()) {
    const textDocument = { uri, version: i + 1 }
    input += i === 0
      ? frame("textDocument/didOpen", { textDocument: { ...textDocument, text } })
      : frame("textDocument/didChange", { textDocument, contentChanges: [{ text }] })
  }
  input += frame("shutdown", {}, 1) + frame("exit")
  let wire = run(["lsp"], 0, undefined, input)
  const diagnostics = []
  while (wire.length) {
    const split = wire.indexOf("\r\n\r\n")
    assert.ok(split > 0)
    const length = Number(/^Content-Length: (\d+)$/im.exec(wire.subarray(0, split).toString())?.[1])
    assert.ok(length > 0 && split + 4 + length <= wire.length)
    const message = JSON.parse(wire.subarray(split + 4, split + 4 + length))
    if (message.method === "textDocument/publishDiagnostics") diagnostics.push(message.params.diagnostics)
    wire = wire.subarray(split + 4 + length)
  }
  assert.equal(diagnostics.length, drafts.length)
  assert.deepEqual(diagnostics[0], [])
  assert.equal(diagnostics[1].length, 1)
  assert.match(diagnostics[1][0].message, /ASSERT_FALSE/)
  assert.equal(diagnostics[2].length, 1)
  assert.match(diagnostics[2][0].message, /ASSERT_EFFECT/)
  assert.deepEqual(diagnostics[3], [])
}

try {
  function run(args, status = 0, message, input = "") {
    const result = spawnSync(cli, args, { cwd, env: defaultHostEnv, input, timeout: 120000 })
    if (result.error) throw result.error
    const stderr = result.stderr.toString()
    assert.equal(result.status, status, `${args.join(" ")}: ${stderr}`)
    if (message) assert.match(stderr, message)
    return result.stdout
  }
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  run(["disk", "create", "--dir", "work", ...modules])
  for (const guest of [false, true]) {
    const root = guest ? join(cwd, "work", "files") : cwd
    const prefix = guest ? ["run", "--shell", "--disk", "work", "watt.wasm", "--"] : []
    const call = (args, ...expected) => run([...prefix, ...args], ...expected)
    const source = text => writeFileSync(join(root, "probe.watt"), text)
    const output = () => readFileSync(join(root, "probe.wasm"))
    const build = text => {
      source(text)
      call(["build", "probe.watt", "-o", "probe.wasm"])
      return output()
    }
    const defaultBytes = build(program(""))
    assert.deepEqual(defaultBytes, build(program("(runtime-assertions on)")))
    const off = "(runtime-assertions off)"
    const noAssert = build(program("", ""))
    assert.deepEqual(noAssert, build(program(off)))
    assert.deepEqual(noAssert, build(program(off, "(i32.const 1)")))
    const exports = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
    assert.throws(() => exports(defaultBytes).probe(0), /unreachable/)
    assert.equal(exports(defaultBytes).probe(5), 5)
    assert.equal(exports(noAssert).probe(0), 0)

    for (const [programText, expected] of [
      [program(off, "(i32.const 0)"), /ASSERT_FALSE/],
      [program(off, "(i32.div_s (i32.const 1) (i32.const 0))"), /ASSERT_TRAP/],
      [program(off, "(call $observe)"), /ASSERT_EFFECT/],
      [program(off, "(i32.div_s (i32.const 1) (local.get $n))"), /ASSERT_EFFECT/],
      [program(off, "(i64.extend_i32_s (local.get $n))"), /TYPE_MISMATCH/],
      [program("(runtime-assertions off) (runtime-assertions on)"), /ASSERT_MODE/],
      [program("(runtime-assertions auto)"), /ASSERT_MODE/],
    ]) {
      source(programText)
      call(["build", "probe.watt", "-o", "probe.wasm"], 2, expected)
      call(["check", "probe.watt"], 2, expected)
      assert.deepEqual(output(), noAssert)
    }
    const imported = `(module (func (export "observe") (param $v i32) (result i32)
      (assert (local.get $v))
      (local.get $v)))`
    const entry = policy => `(module ${policy}
      (import-source "leaf.watt" "observe" (func $observe (param i32) (result i32)))
      (func (export "probe") (param $n i32) (result i32) (call $observe (local.get $n))))`
    const library = text => writeFileSync(join(root, "leaf.watt"), text)
    library(imported)
    assert.throws(() => exports(build(entry("(runtime-assertions on)"))).probe(0), /unreachable/)
    const linked = build(entry(off))
    assert.equal(exports(linked).probe(0), 0)
    library(imported.replace("(assert (local.get $v))", ""))
    assert.deepEqual(linked, build(entry(off)))
    library(imported.replace("(module", "(module (runtime-assertions on)"))
    call(["build", "probe.watt", "-o", "probe.wasm"], 2, /leaf\.watt:.*ASSERT_MODE/)
    assert.deepEqual(output(), linked)

    checkEditor(call, off)
  }
  console.log("Assertion policy preserved validation and omitted dynamic checks in both environments.")
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
