// WATT=... node scripts/check-missing-import.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const tools = process.argv.slice(2).map(path => resolve(path))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(tools.length, modules.length, "Supply the shell, source tool and compiler modules")
const work = mkdtempSync(join(tmpdir(), "watt-missing-import-"))
const direct = ["run", "--wasi", "--root", ".", "compiler.wasm", "--"]
const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--"]

function run(args, status = 0) {
  const result = spawnSync(cli, args, { cwd: work, env: defaultHostEnv, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, status, `${args.join(" ")}\n${result.stderr}`)
  return status === 0 ? result.stdout : result.stderr.toString()
}

const entry = '(module\r\n  (import-source "lib/middle.watt" "value" (func $read (result i32)))\r\n' +
  '  (func (export "main") (result i32) (call $read)))\r\n'
const middle = '(module\r\n  (; Café 🌙 ;) (import-source "./absent.watt" "value" (func $read (result i32)))\r\n' +
  '  (func (export "value") (result i32) (call $read)))\r\n'
const entryByte = Buffer.from(entry).indexOf("(import-source")
const importByte = Buffer.from(middle).indexOf("(import-source")
const missing = `lib/middle.watt: compiler: source unavailable: ./absent.watt near byte ${importByte}`

try {
  modules.forEach((name, i) => writeFileSync(join(work, name), readFileSync(tools[i])))
  mkdirSync(join(work, "lib"))
  writeFileSync(join(work, "entry.watt"), entry)
  writeFileSync(join(work, "lib/middle.watt"), middle)
  writeFileSync(join(work, "out.wasm"), "prior output")
  run(["disk", "create", "qa.disk", ...modules, "entry.watt", "out.wasm"])
  run(["disk", "put", "qa.disk", "lib/middle.watt", "lib/middle.watt"])
  const before = readFileSync(join(work, "qa.disk"))

  assert.match(run([...direct, "build", "no-entry.watt", "-o", "out.wasm"], 2), /compiler: WASI I\/O error/)
  for (const prefix of [direct, guest]) {
    const message = run([...prefix, "build", "entry.watt", "-o", "out.wasm"], 2)
    assert.ok(message.includes(missing), message)
    assert.ok(message.split("\n").some(line => line.includes("entry.watt:") &&
      line.endsWith(`near byte ${entryByte}`)), message)
  }
  const query = JSON.parse(run([...guest, "query", "entry.watt", "--format", "json"]))
  assert.equal(query.diagnostics.length, 1)
  const [issue] = query.diagnostics
  assert.equal(issue.code, "INVALID_SOURCE")
  assert.ok(issue.message.includes(missing), issue.message)
  assert.deepEqual(issue.span, { line: 2, column: 3, start: entryByte, end: entryByte + 1 })
  assert.deepEqual(readFileSync(join(work, "qa.disk")), before)
  assert.equal(readFileSync(join(work, "out.wasm"), "utf8"), "prior output")

  const long = middle.replace("./absent.watt", "./".repeat(600) + "absent.watt")
  writeFileSync(join(work, "lib/middle.watt"), long)
  run(["disk", "put", "qa.disk", "lib/middle.watt", "lib/middle.watt"])
  const bounded = JSON.parse(run([...guest, "query", "entry.watt", "--format", "json"])).diagnostics
  assert.equal(bounded.length, 1)
  assert.ok(bounded[0].message.includes(`lib/middle.watt: compiler: invalid or unsupported source near byte ${importByte}`))
  assert.deepEqual(bounded[0].span, issue.span)

  writeFileSync(join(work, "lib/middle.watt"), middle)
  run(["disk", "put", "qa.disk", "lib/middle.watt", "lib/middle.watt"])
  writeFileSync(join(work, "lib/absent.watt"), '(module (func (export "value") (result i32) i32.const 5))')
  run(["disk", "put", "qa.disk", "lib/absent.watt", "lib/absent.watt"])
  assert.deepEqual(JSON.parse(run([...guest, "query", "entry.watt", "--format", "json"])).diagnostics, [])
  for (const prefix of [direct, guest]) run([...prefix, "build", "entry.watt", "-o", "out.wasm"])
  const binary = readFileSync(join(work, "out.wasm"))
  assert.deepEqual(run(["disk", "cat", "qa.disk", "out.wasm"]), binary)
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(binary)).exports.main(), 5)
  console.log("Missing imports name the dependency and preserve the entry location.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
