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

function run(args, status = 0, input = "") {
  const result = spawnSync(cli, args, { cwd: work, env: defaultHostEnv, timeout: 60000, input })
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

// Two legal disk paths can exhaust the editor's message space without
// any long identifier. Use short host paths even on platforms with a
// smaller path limit. Query every case in a single shell session.
function checkLongLocations() {
  const dir = "a".repeat(240) + "/" + "b".repeat(247) + "/"
  const broken = entry.replace("lib/middle.watt", "leaf.watt")
  const leaf = '(module (func (export "value") (result i32) call $missing))'
  const duplicate = '(module (func (export "value") (result i32)\r\n' +
    '  (test $x (args) (expect 7))\r\n  (test $x (args) (expect 7)) i32.const 7))'
  const actual = "$" + "a".repeat(1100)
  const typed = `(module (distinct $Other i32) (distinct ${actual} i32) (func $take (param $Other))\r\n` +
    `  (func (param ${actual}) (call $take (local.get 0))))`
  const files = {
    "leaf.watt": leaf, "entry.watt": broken, "tests.watt": duplicate, "types.watt": typed,
    "valid.watt": leaf.replace("call $missing", "i32.const 7"),
  }
  for (const [file, text] of Object.entries(files)) {
    writeFileSync(join(work, "input.watt"), text)
    run(["disk", "put", "qa.disk", dir + file, "input.watt"])
  }
  const disk = readFileSync(join(work, "qa.disk"))
  const names = ["entry.watt", "tests.watt", "types.watt", "valid.watt"]
  const commands = names.map(name => "query " + dir + name + "\n").join("")
  const snapshots = run(guest.slice(0, -1), 0, commands).toString().trim().split("\n").map(line => JSON.parse(line))
  assert.equal(snapshots.length, names.length)
  for (const [i, token, reason] of [
    [0, "(import-source", ".../leaf.watt: compiler: unknown function $missing near byte " + leaf.indexOf("$missing")],
    [1, "(test ", "previous case at byte " + duplicate.indexOf("(test ")],
    [2, "local.get", "argument 1 expected $Other, got ..."],
  ]) {
    assert.equal(snapshots[i].diagnostics.length, 1)
    const [diagnostic] = snapshots[i].diagnostics
    assert.equal(diagnostic.code, "INVALID_SOURCE")
    const start = files[names[i]].lastIndexOf(token)
    assert.equal(diagnostic.span.start, start, diagnostic.message)
    assert.equal(diagnostic.span.end, start + 1)
    assert.ok(diagnostic.message.includes(reason), diagnostic.message)
    assert.ok(diagnostic.message.includes(dir + names[i]), diagnostic.message)
    assert.ok(Buffer.byteLength(diagnostic.message) <= 1024)
  }
  assert.deepEqual(snapshots.at(-1).diagnostics, [])
  assert.deepEqual(readFileSync(join(work, "qa.disk")), disk)
}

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

  // An invalid library directive has its own byte location. An editor
  // showing the entry must point to the import that reached this library.
  const library = '(module (func (export "value") (result i32) i32.const 5))'
  const leaf = "lib/absent.watt"
  const saveLibrary = text => {
    writeFileSync(join(work, leaf), text)
    run(["disk", "put", "qa.disk", leaf, leaf])
  }
  // Keep the entire name up to the shared editor argument limit. One more
  // byte must not discard the library offset or the importing document's span.
  const start = '(module\r\n  (; 🌙 ;) (func (export "value") (result i32) call '
  const prefix = leaf + ": compiler: unknown function "
  const suffix = " near byte " + Buffer.byteLength(start) +
    "\nentry.watt: compiler: invalid or unsupported source near byte " + entryByte
  const limit = 1024 - Buffer.byteLength(prefix + suffix)
  for (const extra of [0, 1]) {
    const name = "$" + "x".repeat(limit - 1 + extra)
    saveLibrary(start + name + "))")
    const disk = readFileSync(join(work, "qa.disk"))
    const expected = prefix + (extra ? "..." : name) + suffix
    const directLog = run([...direct, "build", "entry.watt", "-o", "out.wasm"], 2)
    assert.ok(directLog.includes(expected), directLog)
    assert.equal(readFileSync(join(work, "out.wasm"), "utf8"), "prior output")
    for (const route of [[], guest]) {
      const { diagnostics } = JSON.parse(run([...route, "query", "entry.watt"]))
      assert.equal(diagnostics.length, 1)
      assert.equal(diagnostics[0].code, "INVALID_SOURCE")
      assert.deepEqual(diagnostics[0].span, issue.span)
      if (route === guest) assert.equal(diagnostics[0].message, expected)
    }
    assert.deepEqual(readFileSync(join(work, "qa.disk")), disk)
  }

  for (const [prefix, directive, reason] of [
    [";; π 🧭\r\n  ", ";; @coverage lines >= 101%", "invalid @coverage lines >= N%"],
    [";; @coverage lines >= 0%\r", ";; @coverage lines >= 5%", "duplicate coverage minimum"],
    ["(; note ;) ", ";; @coverage lines >= 0%", "coverage requires a standalone comment"],
  ]) {
    saveLibrary(prefix + directive + "\n" + library)
    const disk = readFileSync(join(work, "qa.disk"))
    const location = leaf + ": " + reason + " at byte " + Buffer.byteLength(prefix)
    const message = run([...direct, "build", "entry.watt", "-o", "out.wasm"], 2)
    assert.ok(message.includes(location), message)
    assert.ok(message.includes("entry.watt: compiler: invalid or unsupported source near byte " + entryByte + "\n"), message)
    assert.equal(readFileSync(join(work, "out.wasm"), "utf8"), "prior output")
    for (const route of [[], guest]) {
      const { diagnostics } = JSON.parse(run([...route, "query", "entry.watt"]))
      assert.equal(diagnostics.length, 1)
      assert.equal(diagnostics[0].code, "INVALID_SOURCE")
      assert.deepEqual(diagnostics[0].span, issue.span)
      if (route === guest) assert.ok(diagnostics[0].message.includes(location))
    }
    assert.deepEqual(readFileSync(join(work, "qa.disk")), disk)
  }

  saveLibrary(";; @coverage lines >= 100%\n" + library)
  assert.deepEqual(JSON.parse(run([...guest, "query", "entry.watt", "--format", "json"])).diagnostics, [])
  for (const prefix of [direct, guest]) run([...prefix, "build", "entry.watt", "-o", "out.wasm"])
  const binary = readFileSync(join(work, "out.wasm"))
  assert.deepEqual(run(["disk", "cat", "qa.disk", "out.wasm"]), binary)
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(binary)).exports.main(), 5)
  checkLongLocations()
  console.log("Missing imports, long names and invalid library directives preserve the entry location.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
