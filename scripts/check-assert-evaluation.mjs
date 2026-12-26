// WATT=... node scripts/check-assert-evaluation.mjs shell.wasm source.wasm compiler.wasm editor.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm", "editor.wasm"]
assert.equal(process.argv.length, modules.length + 2, "Supply the shell, source, compiler and editor modules")

// Select the shared compiler for both sources so the whole binary is comparable.
// The stack value below the condition must survive a successful check.
const condition = "(call $observe (local.get $v))"
const source = `(module
  (distinct $Count i32)
  (global $calls (mut i32) (i32.const 0))
  (global $passed (mut i32) (i32.const 0))
  (func (export "calls") (result i32) (global.get $calls))
  (func (export "passed") (result i32) (global.get $passed))
  ;; Retain each evaluation even if the caller traps.
  (func $observe (param $v i32) (result i32)
    (global.set $calls (i32.add (global.get $calls) (i32.const 1)))
    (local.get $v))
  (func (export "probe") (param $v i32) (result i32)
    i32.const 41
    (; 🌊 60° 🧭 ;) (assert ${condition})
    (global.set $passed (i32.add (global.get $passed) (i32.const 1)))
    i32.const 1
    i32.add))
`.replaceAll("\n", "\r\n")
const control = source.replace(`(assert ${condition})`, `(if (i32.eqz ${condition}) (then unreachable))`)
const invalid = source.replace(condition, "(i32.eq (i32.const 3) (i32.const 4))")

function exercise(bytes) {
  const wasm = new WebAssembly.Module(bytes)
  assert.deepEqual(WebAssembly.Module.imports(wasm), [])
  const { calls, passed, probe } = new WebAssembly.Instance(wasm).exports
  let attempts = 0
  let successes = 0
  for (const input of [1, 0, -1, 2, -2147483648, 0, 0, 7]) {
    if (input === 0) {
      assert.throws(() => probe(input), { name: "RuntimeError", message: /unreachable/ })
    } else {
      assert.equal(probe(input), 42)
      successes++
    }
    assert.equal(calls(), ++attempts)
    assert.equal(passed(), successes)
  }
}

function frame(method, params, id) {
  const body = JSON.stringify({ jsonrpc: "2.0", method, params, id })
  return `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`
}

function checkEditor(run) {
  const uri = "untitled:decision.watt"
  const drafts = [source, invalid, source]
  let input = frame("initialize", {}, 0) + frame("initialized", {})
  for (const [i, text] of drafts.entries()) {
    const textDocument = { uri, version: i + 1 }
    input += i === 0
      ? frame("textDocument/didOpen", { textDocument: { ...textDocument, text } })
      : frame("textDocument/didChange", { textDocument, contentChanges: [{ text }] })
    input += frame("watt/query", { textDocument: { uri } }, i + 1)
  }
  input += frame("shutdown", {}, 4) + frame("exit")
  let wire = run(["lsp"], input)
  const replies = []
  while (wire.length) {
    const split = wire.indexOf("\r\n\r\n")
    assert.ok(split > 0)
    const length = Number(/^Content-Length: (\d+)$/im.exec(wire.subarray(0, split).toString())?.[1])
    assert.ok(length > 0 && split + 4 + length <= wire.length)
    replies.push(JSON.parse(wire.subarray(split + 4, split + 4 + length)))
    wire = wire.subarray(split + 4 + length)
  }
  const updates = replies.filter(m => m.method === "textDocument/publishDiagnostics")
  assert.equal(updates.length, drafts.length)
  for (const [i, text] of drafts.entries()) {
    const report = replies.find(m => m.id === i + 1).result
    const { diagnostics } = updates[i].params
    assert.equal(report.file, uri)
    assert.equal(report.revision, createHash("sha256").update(text).digest("hex"))
    if (text === source) {
      assert.deepEqual(report.diagnostics, [])
      assert.deepEqual(diagnostics, [])
      continue
    }
    const prefix = text.slice(0, text.indexOf("(assert "))
    const lines = prefix.split("\n")
    const start = Buffer.byteLength(prefix)
    assert.deepEqual(report.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    assert.match(report.diagnostics[0].message, /ASSERT_FALSE/)
    assert.deepEqual(report.diagnostics[0].span, {
      start, end: start + 1, line: lines.length, column: [...lines.at(-1)].length + 1,
    })
    assert.deepEqual(diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    assert.deepEqual(diagnostics[0].range.start, { line: lines.length - 1, character: lines.at(-1).length })
  }
}

const cwd = mkdtempSync(join(tmpdir(), "watt-assert-evaluation-"))
try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  const exec = (args, input = "") => {
    const r = spawnSync(cli, args, { cwd, env: defaultHostEnv, input, timeout: 120000 })
    if (r.error) throw r.error
    assert.equal(r.status, 0, r.stderr.toString())
    return r.stdout
  }
  writeFileSync(join(cwd, "decision.watt"), source)
  writeFileSync(join(cwd, "control.watt"), control)
  exec(["disk", "create", "--dir", "work", ...modules, "decision.watt", "control.watt"])
  for (const guest of [false, true]) {
    const root = guest ? join(cwd, "work", "files") : cwd
    const prefix = guest ? ["run", "--shell", "--disk", "work", "watt.wasm", "--"] : []
    const run = (args, input) => exec([...prefix, ...args], input)
    const build = name => {
      run(["build", name + ".watt", "-o", name + ".wasm"])
      return readFileSync(join(root, name + ".wasm"))
    }
    const actual = build("decision")
    assert.deepEqual(actual, build("control"))
    exercise(actual)
    checkEditor(run)
    assert.equal(readFileSync(join(root, "decision.watt"), "utf8"), source)
  }
  console.log("Assertions evaluated once, matched handwritten WAT and recovered in both editors.")
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
