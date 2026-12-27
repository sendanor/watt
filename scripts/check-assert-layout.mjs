// WATT=... node scripts/check-assert-layout.mjs shell.wasm source.wasm compiler.wasm editor.wasm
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
const entry = `(module
  (import-source "leaf.watt" "position" (func $position (result i32)))
  (func (export "probe") (result i32) (call $position)))
`
// TODO WATT-046 Check whether current layout assertions cover field widths and expected versus actual diagnostics.
const guard = "(assert (i32.eq (offsetof $Coast $bores) (i32.const 472)))"
const valid = `(module
  (record $Coast (size 512) (field $bores i64 offset=472))
  (assert (i32.eq (sizeof $Coast) (i32.const 512)))
  (assert (i32.eq (alignof $Coast) (i32.const 8)))
  (; 🌊 60° 🧭 ;) ${guard}
  ;; Return the saved mask's byte offset.
  (func (export "position") (result i32) (offsetof $Coast $bores)))
`.replaceAll("\n", "\r\n")
// Both layouts are legal. Only the assertion rules out the shifted version.
const shifted = valid.replace("offset=472", "offset=480")
const prefix = shifted.slice(0, shifted.indexOf(guard))
const start = Buffer.byteLength(prefix)
const lines = prefix.split("\n")
const column = [...lines.at(-1)].length + 1
const character = lines.at(-1).length // LSP counts UTF-16 code units.
const uri = "untitled:leaf.watt"

function frame(method, params, id) {
  const body = JSON.stringify({ jsonrpc: "2.0", method, params, id })
  return `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`
}

function verifyDrafts(run) {
  const textDocument = { uri }
  const query = id => frame("watt/query", { textDocument, select: '(type "Coast")' }, id)
  const input = frame("initialize", {}, 0) +
    frame("textDocument/didOpen", { textDocument: { uri, version: 1, text: shifted } }) + query(1) +
    frame("textDocument/didChange", { textDocument: { uri, version: 2 }, contentChanges: [{ text: valid }] }) +
    query(2) + frame("shutdown", {}, 3) + frame("exit")
  let wire = run(["lsp"], 0, input).stdout
  const replies = []
  while (wire.length) {
    const split = wire.indexOf("\r\n\r\n")
    assert.ok(split > 0)
    const length = Number(/^Content-Length: (\d+)$/im.exec(wire.subarray(0, split).toString())?.[1])
    assert.ok(length > 0 && split + 4 + length <= wire.length)
    replies.push(JSON.parse(wire.subarray(split + 4, split + 4 + length)))
    wire = wire.subarray(split + 4 + length)
  }
  const view = id => replies.find(message => message.id === id).result
  const published = replies.filter(m => m.method === "textDocument/publishDiagnostics")
  const bad = view(1)
  assert.equal(bad.file, uri)
  assert.equal(bad.revision, createHash("sha256").update(shifted).digest("hex"))
  assert.equal(bad.type, null)
  assert.deepEqual(bad.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
  assert.match(bad.diagnostics[0].message, /ASSERT_FALSE/)
  assert.deepEqual(bad.diagnostics[0].span, { start, end: start + 1, line: lines.length, column })
  assert.equal(published.length, 2)
  assert.deepEqual(published[0].params.diagnostics[0].range, {
    start: { line: lines.length - 1, character },
    end: { line: lines.length - 1, character: character + 1 },
  })
  assert.deepEqual(published[1].params.diagnostics, [])
  assert.deepEqual(view(2).diagnostics, [])
  assert.equal(view(2).type.fields[0].offset, 472)
}

const cwd = mkdtempSync(join(tmpdir(), "watt-assert-layout-"))
try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  const exec = (args, status = 0, input = "") => {
    const r = spawnSync(cli, args, { cwd, env: defaultHostEnv, input, timeout: 120000 })
    if (r.error) throw r.error
    assert.equal(r.status, status, r.stderr.toString())
    return r
  }
  exec(["disk", "create", "--dir", "work", ...modules])
  for (const guest of [false, true]) {
    const root = guest ? join(cwd, "work", "files") : cwd
    const args = guest ? ["run", "--shell", "--disk", "work", "watt.wasm", "--"] : []
    const run = (command, ...rest) => exec([...args, ...command], ...rest)
    const output = join(root, "main.wasm")
    const leaf = join(root, "leaf.watt")
    const build = ["build", "main.watt", "-o", "main.wasm"]
    writeFileSync(join(root, "main.watt"), entry)
    writeFileSync(leaf, shifted.replace(guard, ""))
    run(build)
    const probe = async () => (await WebAssembly.instantiate(readFileSync(output))).instance.exports.probe()
    assert.equal(await probe(), 480)
    writeFileSync(leaf, valid)
    run(build)
    assert.equal(await probe(), 472)
    const before = readFileSync(output)
    verifyDrafts(run)
    assert.equal(readFileSync(leaf, "utf8"), valid)
    writeFileSync(leaf, shifted)
    const failure = run(build, 2)
    assert.equal(failure.stdout.length, 0)
    const issue = failure.stderr.toString().split("\n").find(line => line.includes("ASSERT_FALSE"))
    assert.ok(issue?.includes("leaf.watt") && issue.endsWith("near byte " + start), failure.stderr.toString())
    assert.deepEqual(readFileSync(output), before)
  }
  console.log("Imported assertions preserve the last build and typed editor drafts recover on both hosts.")
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
