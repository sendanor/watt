// Node 24, WABT 1.0.41. Run --reference to check the oracle independently.
// WATT=... node tests/branch-hints.mjs c1.wasm c3.wasm
import assert from "node:assert/strict"
import { execFileSync, spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { after, test } from "node:test"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "../scripts/default-host-env.mjs"
import { inspectHints } from "./branch-hint-offsets.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const env = { ...defaultHostEnv, WATT_BUILD_CACHE_DIR: "", WATT_TEST_CACHE_DIR: "" }
const args = process.argv.slice(2)
const referenceOnly = args.length === 1 && args[0] === "--reference"
assert.ok(referenceOnly || args.length === 2, "Supply --reference or the C1 and C3 compiler paths")
const work = mkdtempSync(join(tmpdir(), "watt-branch-hints-"))
const cleanup = () => rmSync(work, { recursive: true, force: true })
after(cleanup)
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    cleanup()
    process.kill(process.pid, signal)
  })
}
const read = file => readFileSync(join(work, file))
const put = (file, text) => writeFileSync(join(work, file), text)
const inspect = bytes => inspectHints(bytes, work)
const instance = (bytes, imports) => new WebAssembly.Instance(new WebAssembly.Module(bytes), imports).exports
const host = { identity: n => n }

// Widen the call operand by exactly one byte at link time. The ordinary
// import occupies index 0. The source library defines functions 1..128.
const fixture = readFileSync(new URL("./branch-hints.wat.txt", import.meta.url), "utf8")
const padded = fixture.replace("(module", "(module\n" + "  (func)\n".repeat(127))
const provider = '(import "classify.wat" "classify" (func $classify (param i32) (result i32)))'
const entry = String.raw`(module
  (import "host" "identity" (func $identity (param i32) (result i32)))
  ${provider}
  (func (export "route") (param $input i32) (result i32)
    local.get $input
    call $identity
    call $classify
    i32.const 42
    i32.eq
    (@metadata.code.branch_hint "\00")
    if (result i32)
      i32.const 17
    else
      i32.const 23
    end))`
const linked = entry.replace(provider, provider.replace("(import ", "(import-source "))
const plain = text => text.replaceAll(/\(@metadata\.code\.branch_hint "\\0[01]"\)/g, "")
const classify = index => [[index, 11, "br_if", 0], [index, 20, "if", 1]]
const expected = [classify(127), [[2, 10, "if", 0]], [...classify(128), [129, 11, "if", 0]]]

function checkGraph(bytes, hinted) {
  const [lib, consumer, app] = bytes
  const exports = instance(lib)
  const imported = instance(consumer, { host, "classify.wat": exports })
  const merged = instance(app, { host })
  assert.deepEqual(Object.keys(merged), ["route"])
  assert.deepEqual(WebAssembly.Module.imports(new WebAssembly.Module(app)),
    [{ module: "host", name: "identity", kind: "function" }])
  for (const [input, result, route] of [[0, 42, 17], [1, 4, 23], [-1, 4, 23]]) {
    assert.equal(exports.classify(input), result)
    assert.equal(imported.route(input), route)
    assert.equal(merged.route(input), route)
  }
  return bytes.map((module, i) => {
    const { rows, stripped } = inspect(module)
    assert.deepEqual(rows, hinted ? expected[i] : [])
    if (!hinted) assert.strictEqual(stripped, module)
    return stripped
  })
}

function assemble(source) {
  put("reference.wat", source)
  execFileSync("wat2wasm", ["--enable-annotations", "--enable-code-metadata",
    "reference.wat", "-o", "reference.wasm"], { cwd: work, timeout: 10000 })
  return read("reference.wasm")
}

function mainModule(source) {
  return source.slice(0, source.lastIndexOf(")")) + `
  (func (export "main") (result i32) (call $classify (i32.const 0)))
  (func (export "nonzero") (result i32) (call $classify (i32.const 1))))`
}

test("WABT control across a one-byte to two-byte function index", () => {
  // WABT has no source linker. Assemble the same definitions in link order.
  const definitions = padded.slice(padded.indexOf("(module") + "(module".length, padded.lastIndexOf(")"))
  const combined = entry.replace(provider, definitions.replace('(export "classify")', ""))
  const graph = [padded, entry, combined]
  const control = checkGraph(graph.map(text => assemble(plain(text))), false)
  assert.deepEqual(checkGraph(graph.map(assemble), true), control)
})

test("the metadata reader rejects invalid records even when the code is valid", () => {
  // Only test the reader here. Execution of prebuilt modules has a
  // separate policy for malformed or unknown custom sections.
  const binary = assemble(fixture)
  const { rows, stripped } = inspect(binary)
  assert.deepEqual(rows, classify(0))
  const name = Buffer.from("metadata.code.branch_hint")
  const at = binary.indexOf(name) - 3
  const section = binary.subarray(at, at + binary.length - stripped.length)
  assert.deepEqual(section.subarray(-9), Buffer.from([1, 0, 2, 11, 1, 0, 20, 1, 1]))
  const wide = Buffer.concat([binary.subarray(0, at + 1),
    Buffer.from([section[1] | 128, 128, 128, 128, 0]), binary.subarray(at + 2)])
  assert.deepEqual(inspect(wide), { rows, stripped })
  const overflow = Buffer.from(binary)
  overflow.fill(128, at + section.length - 9, at + section.length - 4)
  assert.throws(() => inspect(overflow), /u32 overflow/)
  for (const [byte, value, reason] of [
    [1, 1, /function/], [2, 3, /truncated/], [3, 4, /boundary/], [4, 2, /payload/],
    [5, 2, /value/], [6, 11, /unordered/], [6, 14, /boundary/], [2, 1, /trailing/],
  ]) {
    const bad = Buffer.from(binary)
    bad[at + section.length - 9 + byte] = value
    assert.throws(() => inspect(bad), reason)
  }
  for (const bad of [Buffer.concat([stripped, section]),
    Buffer.concat([binary.subarray(0, at), section, binary.subarray(at)])]) {
    assert.throws(() => inspect(bad), /one branch hint section before code/)
  }
})

function compile(guest, file, text, expect = 0, command = "build") {
  put(file, text)
  put("out.wasm", "previous")
  const args = [command, file, "-o", "out.wasm"]
  let status, error
  if (guest) {
    const stderr = openSync(join(work, "error"), "w")
    try {
      const wasi = new WASI({ version: "preview1", args: ["compiler", ...args],
        preopens: { "/home": work }, returnOnExit: true, stderr })
      status = wasi.start(new WebAssembly.Instance(guest, wasi.getImportObject()))
    } finally {
      closeSync(stderr)
    }
    error = read("error").toString()
  } else {
    const run = spawnSync(cli, args, { cwd: work, env, timeout: 30000 })
    if (run.error) throw run.error
    status = run.status
    error = run.stderr.toString()
  }
  assert.equal(status, expect, file + "\n" + error)
  const result = read("out.wasm")
  if (expect) {
    assert.ok(error.trim())
    assert.equal(result.toString(), "previous")
  }
  return result
}

if (!referenceOnly) {
  test("native CLI runs both branches of a prebuilt WABT module", () => {
    const binary = assemble(mainModule(fixture))
    const { rows, stripped } = inspect(binary)
    assert.deepEqual(rows, classify(0))
    assert.deepEqual(stripped, assemble(mainModule(plain(fixture))))
    for (const bytes of [binary, stripped]) {
      put("prebuilt.wasm", bytes)
      for (const [name, result] of [["main", "42"], ["nonzero", "4"]]) {
        const output = execFileSync(cli, ["run", "prebuilt.wasm", "--invoke", name],
          { cwd: work, env, timeout: 30000, encoding: "utf8" })
        assert.equal(output.trim(), result)
      }
    }
  })

  for (const [stage, guest] of [["C0", null], ["C1", new WebAssembly.Module(readFileSync(args[0]))],
    ["C3", new WebAssembly.Module(readFileSync(args[1]))]]) {
    const build = (file, text) => compile(guest, file, text)
    const graph = (transform = text => text) => [
      build("classify.wat", transform(padded)),
      build("entry.wat", transform(entry)),
      build("linked.watt", transform(linked)),
    ]
    let control
    const scalar = () => control ??= checkGraph(graph(plain), false)
    test(stage + " scalar import and source link", scalar)

    test(stage + " branch hints before and after linking", () => {
      const expected = scalar()
      assert.deepEqual(checkGraph(graph(), true), expected)
    })

    if (guest) test(stage + " coverage probes move both branch sites", () => {
      const covered = source => compile(guest, "lib.wat", source, 0, "cover")
      const bytes = covered(fixture)
      const { rows, stripped } = inspect(bytes)
      assert.deepEqual(stripped, covered(plain(fixture)))
      assert.equal(rows.length, 2)
      for (const [i, [index, offset, opcode, value]] of rows.entries()) {
        const original = classify(0)[i]
        assert.ok(offset > original[1])
        assert.deepEqual([index, opcode, value], [0, original[2], original[3]])
      }
      const api = instance(bytes)
      assert.deepEqual([api.classify(0), api.classify(1)], [42, 4])
    })

    test(stage + " balanced unknown annotations act as whitespace", () => {
      const control = plain(fixture)
      const unknown = String.raw`(@unknown (import-source "absent.watt") (@nested "x)") (; ) ;))`
      assert.deepEqual(build("notes.wat", control.replace("br_if $done", unknown + " br_if $done")),
        build("notes.wat", control))
    })

    test(stage + " malformed annotations preserve the previous output", () => {
      const hint = String.raw`(@metadata.code.branch_hint "\01")`
      for (const target of [
        hint.replace("01", "02") + " br_if 0", hint.replace("01", "0100") + " br_if 0",
        hint + " " + hint + " br_if 0", hint + " drop", "drop " + hint,
        "( @unknown) drop", "(@unknown (x) drop",
      ]) {
        compile(guest, "bad.wat", "(module (func i32.const 1 " + target + "))", 2)
      }
    })
  }
}
