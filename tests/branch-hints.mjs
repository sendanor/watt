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
import { inspectHints, sections } from "./branch-hint-offsets.mjs"
import { customCases, customReference } from "./custom-sections.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const env = { ...defaultHostEnv, WATT_BUILD_CACHE_DIR: "", WATT_TEST_CACHE_DIR: "" }
const args = process.argv.slice(2)
const referenceOnly = args.length === 1 && args[0] === "--reference"
const customOnly = args[0] === "--custom"
const guestOnly = args[0] === "--guest"
const isolated = customOnly || guestOnly
assert.ok(referenceOnly || (isolated ? args.length === 2 || args.length === 3 : args.length === 2),
  "Supply --reference, --custom C1 [C3], --guest C1 [C3] or C1 C3")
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
// Raw records refer to positions in each unlinked source module.
function customHints(source) {
  const library = String.raw`\01\7f\02\0b\01\00\14\01\01`
  const route = String.raw`\01\02\01\0a\01\00`
  return plain(source).replace("(module",
    `(module (@custom "metadata.code.branch_hint" (before code) "${source === padded ? library : route}")`)
}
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

function assemble(source, flags = ["--enable-code-metadata"]) {
  put("reference.wat", source)
  execFileSync("wat2wasm", ["--enable-annotations", ...flags,
    "reference.wat", "-o", "reference.wasm"], { cwd: work, timeout: 10000 })
  return read("reference.wasm")
}

if (!isolated) test("custom section payloads and ordering controls", () => {
  const bytes = customReference(text => assemble(text, []))
  const vendor = [...sections(bytes)].find(s => s.name === "metadata.code.vendor")
  const withVendor = source => {
    const body = assemble(source)
    return Buffer.concat([body.subarray(0, 8), vendor.raw, body.subarray(8)])
  }
  assert.deepEqual(inspect(withVendor(fixture)), { rows: classify(0), stripped: withVendor(plain(fixture)) })
  if (!referenceOnly) {
    put("opaque.wasm", bytes)
    const result = execFileSync(cli, ["run", "opaque.wasm"], { cwd: work, env, timeout: 30000 })
    assert.equal(result.toString().trim(), "42")
    assert.deepEqual(read("opaque.wasm"), bytes)
  }
})

if (!isolated) test("custom hint payloads match unlinked instruction annotations", () => {
  const records = bytes => WebAssembly.Module.customSections(new WebAssembly.Module(bytes), "metadata.code.branch_hint")
  for (const source of [padded, entry]) {
    const expected = records(assemble(source))
    assert.equal(expected.length, 1)
    assert.deepEqual(records(assemble(customHints(source), [])), expected)
  }
})

function mainModule(source) {
  return source.slice(0, source.lastIndexOf(")")) + `
  (func (export "main") (result i32) (call $classify (i32.const 0)))
  (func (export "nonzero") (result i32) (call $classify (i32.const 1))))`
}

if (!isolated) test("WABT control across a one-byte to two-byte function index", () => {
  // WABT has no source linker. Assemble the same definitions in link order.
  const definitions = padded.slice(padded.indexOf("(module") + "(module".length, padded.lastIndexOf(")"))
  const combined = entry.replace(provider, definitions.replace('(export "classify")', ""))
  const graph = [padded, entry, combined]
  const control = checkGraph(graph.map(text => assemble(plain(text))), false)
  assert.deepEqual(checkGraph(graph.map(text => assemble(text)), true), control)
})

if (!isolated) test("the metadata reader rejects invalid records even when the code is valid", () => {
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
  const args = command === "test"
    ? [command, "--emit-wasm", file, "-o", "out.wasm", "--module", "production.wasm"]
    : [command, file, "-o", "out.wasm"]
  if (command === "test") put("production.wasm", "previous")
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
    if (command === "test") assert.equal(read("production.wasm").toString(), "previous")
    return error
  }
  return result
}

// Isolate the explicit-section guest checkpoint without dropping any of
// the successful hint and rewrite requirements in the full matrix below.
function guestCustomCases(stage, guest, build, reject) {
  const opaque = bytes => [...sections(bytes)].filter(s => !s.id)
    .map(s => [s.name, s.payload.toString("hex")])
  const run = (command, source, status = 0) => compile(guest, "custom.watt", source, status, command)
  const source = String.raw`(module
    (@custom "watt.map.v1" (before code) "\ff") (@custom "watt.bind.v1" "\fe")
    (@custom "watt.tests.v1" "{}")
    (func (export "main") (result i32) (test (args) (expect 42)) i32.const 42))`
  const user = [["watt.map.v1", "ff"], ["watt.bind.v1", "fe"], ["watt.tests.v1", "7b7d"]]

  test(stage + " user sections stay on the production side of test extraction", () => {
    const binary = run("build", source)
    assert.equal(instance(binary).main(), 42)
    assert.deepEqual(opaque(binary), user)
    assert.deepEqual(opaque(run("check", source)), user)
    assert.deepEqual(opaque(run("cover", source)), user)
    const suite = run("test", source)
    assert.deepEqual(read("production.wasm"), binary)
    assert.deepEqual(opaque(suite), [])
    const tests = instance(suite, { target: instance(binary) })
    assert.deepEqual(Object.keys(tests), ["test_main"])
    assert.equal(tests.test_main(), 1)
    const policy = run("test", ";; @coverage lines >= 90%\n" + source)
    assert.deepEqual(read("production.wasm"), binary)
    const generated = [...sections(policy)].filter(s => !s.id)
    assert.deepEqual(generated.map(s => s.name), ["watt.tests.v1"])
    assert.deepEqual(JSON.parse(generated[0].payload.toString()), { effects: {}, traps: {}, samples: {}, minimum: 90 })
    assert.match(run("target", source, 2), /ambiguous watt\.tests\.v1/)
    const ordinary = source.replace("watt.tests.v1", "watt.tests.v1\\00")
    assert.equal(instance(run("target", ordinary)).main(), 42)
    const invalid = source.replace("(module", '(module (@custom "λ" (after memory))')
    const offset = Buffer.from(invalid).indexOf("memory")
    assert.ok(run("test", invalid, 2).endsWith("missing custom section anchor near byte " + offset + "\n"))
  })

  test(stage + " generated trailers follow opaque sections with identical names", () => {
    const binary = run("build", source)
    for (const [command, name] of [["mapped", "watt.map.v1"], ["bound", "watt.bind.v1"]]) {
      const wrapped = run(command, source)
      const records = opaque(wrapped)
      assert.deepEqual(records.slice(0, -1), user)
      assert.equal(records.at(-1)[0], name)
      assert.deepEqual(wrapped.subarray(0, binary.length), binary)
      const trailer = wrapped.readUInt32LE(wrapped.length - 4)
      const { payload } = [...sections(wrapped)].at(-1)
      if (command === "mapped") {
        assert.equal(trailer, binary.length)
        const code = payload.readUInt32LE(0)
        assert.equal(payload.readUInt32LE(4), 1)
        const site = 12 + payload.readUInt32LE(8)
        assert.equal(payload.length, site + 16 + 4)
        const opcode = code + payload.readUInt32LE(site)
        assert.deepEqual([...binary.subarray(opcode, opcode + 2)], [0x41, 42])
      } else {
        // The size covers the encoded name and its own four bytes.
        assert.equal(payload.length, 4)
        assert.equal(trailer, 17)
      }
    }
  })

  test(stage + " runtime boundaries survive linking without importing type-only payloads", () => {
    build("lib.wat", '(module (@custom "library" (after export)) (@custom "tail" "L") (func (export "main") (result i32) i32.const 42))')
    const entry = `(module (import-source "lib.wat" "main" (func $a (result i32)))
      (@custom "caller" (after import)) (func (result i32) call $a) (@custom "tail" "A"))`
    const binary = build("linked.watt", entry)
    assert.deepEqual([...sections(binary)].map(s => s.id || s.name),
      [1, "caller", 3, "library", 10, "tail", "tail"])
    assert.deepEqual(opaque(binary).slice(-2), [["tail", "4c"], ["tail", "41"]])
    assert.deepEqual(opaque(build("types.watt", `(module
      (import-source "lib.wat" "main" (type $T (func (result i32))))
      (func (type $T) i32.const 42))`)), [])
    reject(entry.replace("(after import)", "(after export)"))
    reject('(module ( @custom "x"))')
  })

  test(stage + " opaque sections use the module output budget", () => {
    const name = "λ".repeat(513)
    const payload = "x".repeat(262145)
    const binary = build("large.wat", `(module (@custom "${name}" "${payload}"))`)
    const [item] = [...sections(binary)]
    assert.equal(item.name, name)
    assert.deepEqual(item.payload, Buffer.from(payload))
  })

  test(stage + " raw chunks and padded lengths produce the same hint payload as instructions", () => {
    const raw = String.raw`(@custom "metadata.code.branch_hint" (before code)
      "\01\00" "" "\02\0b\81" "\00\00\14\01\01" "")`
    const binary = build("direct.wat", fixture)
    assert.deepEqual(opaque(binary), [["metadata.code.branch_hint", "0100020b0100140101"]])
    assert.deepEqual(build("raw.wat", plain(fixture).replace("(module", "(module " + raw)), binary)
    const mixed = '(module (@custom "edge" (before first) "a") ' +
      raw.replace("before code", "before first") + ' (@custom "edge" (before first) "b")'
    const head = build("edges.wat", plain(fixture).replace("(module", mixed))
    assert.deepEqual(opaque(head), [["edge", "61"], ...opaque(binary), ["edge", "62"]])
    assert.deepEqual([...sections(head)].slice(0, 4).map(s => s.id), [0, 0, 0, 1])
  })

  test(stage + " invalid sequences fail before either output changes", () => {
    const raw = data => '(@custom "metadata.code.branch_hint" (before code) "' + data + '")'
    for (const data of [
      "\\01\\00\\01\\02\\01\\00", "\\01\\00\\01\\01\\01\\00",
      "\\01\\00\\01\\03\\02\\01", "\\01\\00\\02\\03\\01\\01\\03\\01\\00",
      "\\02\\00\\00\\00\\00", "\\01\\01\\00", "\\00\\00", "\\80\\80\\80\\80\\10",
      "\\80\\80\\80\\80\\80\\00",
    ]) assert.match(reject("(module " + raw(data) + " (func i32.const 4 if end))"), /invalid branch hint/)
    const empty = raw("\\00")
    const simple = "(module " + empty + " (func))"
    assert.deepEqual(opaque(build("empty-row.wat", simple)), [["metadata.code.branch_hint", "00"]])
    const rows = raw("\\02\\00\\00\\01\\01\\03\\01\\01")
    assert.deepEqual(opaque(build("rows.wat", "(module " + rows + " (func) (func i32.const 1 if end))")),
      [["metadata.code.branch_hint", "0200000101030101"]])
    for (const text of [
      "(module " + empty + ")", simple.replace("before code", "after code"),
      simple.replace(empty, empty + " " + empty), fixture.replace("(module", "(module " + empty),
      '(module ' + raw("\\01\\00\\00") + ' (import "h" "f" (func)) (func))',
    ]) assert.match(reject(text), /invalid branch hint/)
    assert.match(run("test", source.replace("(module", "(module " + raw("\\01\\00\\01\\03\\01\\00")), 2),
      /invalid branch hint/)
  })
}

if (!referenceOnly) {
  if (!isolated) test("native CLI runs both branches of a prebuilt WABT module", () => {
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

  const stages = (isolated ? args.slice(1) : args)
    .map((path, i) => [i ? "C3" : "C1", new WebAssembly.Module(readFileSync(path))])
  if (!isolated) stages.unshift(["C0", null])
  for (const [stage, guest] of stages) {
    const build = (file, text) => compile(guest, file, text)
    const reject = text => compile(guest, "bad.wat", text, 2)
    customCases(stage, build, reject)
    if (guest) guestCustomCases(stage, guest, build, reject)
    test(stage + " ignores balanced annotation tokens and keeps declared name bytes", () => {
      const base = String.raw`(module
        (@custom "name" "\00\02\01N")
        (func $private (export "main") (result i32)
          i32.const 1 (@metadata.code.branch_hint "\01")
          if (result i32) i32.const 42 else i32.const 7 end))`
      const note = String.raw`(@"λ\0a" (import-source "absent.watt") (@nested "x)" "\ff")
        (@custom "hidden") (@metadata.code.branch_hint "\02") (; (; ) ;) ;)
        ;; @coverage lines >= 999%
      )`.replaceAll("\n", "\r\n")
      const annotated = note + base
        .replace("(module", '((@"")module')
        .replace('@custom "name"', String.raw`@"cus\74om" (@name "secret") "name"`)
        .replace("func $private", "func (@label $shadow) $private")
        .replace("i32.const 1", "i32.const(@immediate)1")
        .replace("@metadata.code.branch_hint", String.raw`@"metadata.code.branch_\68int"`)
        .replace("if (result", note + "if (result") + "(@tail)"
      const bytes = build("notes.wat", annotated)
      assert.deepEqual(bytes, build("notes.wat", base))
      const exports = instance(bytes)
      assert.deepEqual(Object.keys(exports), ["main"])
      assert.equal(exports.main(), 42)
      const custom = [...sections(bytes)].filter(s => !s.id)
      assert.deepEqual(custom.map(s => s.name), ["metadata.code.branch_hint", "name"])
      assert.equal(custom[1].payload.toString("hex"), "0002014e")
      const bad = annotated.replace('"\\01"', '"\\02"')
      const diagnostic = reject(bad).replaceAll(work, "")
      const start = Buffer.byteLength(bad.slice(0, bad.indexOf('(@"metadata.code.')))
      assert.match(diagnostic, /branch[ _-]hint/i)
      const byte = Number(diagnostic.match(/byte(?: offset)? (\d+)/)?.[1])
      assert.equal(byte, start, diagnostic)
    })
    if (customOnly) continue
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

    test(stage + " custom branch hints follow linked function indices and widened calls", () => {
      const expected = scalar()
      assert.deepEqual(checkGraph(graph(customHints), true), expected)
    })

    test(stage + " rewriting known hints leaves opaque metadata intact", () => {
      const vendor = String.raw`(@custom "metadata.code.vendor" (before code) "\80")`
      const mixed = source => source === padded
        ? customHints(source).replace("(module", "(module " + vendor)
        : customHints(source)
      const control = scalar()
      const stripped = checkGraph(graph(mixed), true)
      for (const [i, bytes] of stripped.entries()) {
        const all = [...sections(bytes)]
        const opaque = all.filter(s => !s.id).map(s => [s.name, s.payload.toString("hex")])
        assert.deepEqual(opaque, i === 1 ? [] : [["metadata.code.vendor", "80"]])
        if (i !== 1) assert.deepEqual(all.slice(-2).map(s => s.id), [0, 10])
        assert.deepEqual(Buffer.concat([bytes.subarray(0, 8), ...all.filter(s => s.id).map(s => s.raw)]),
          control[i])
      }
    })

    test(stage + " invalid custom branch hints identify the declaration and preserve output", () => {
      for (const data of [
        String.raw`\01\00\01\04\01\00`, // immediate that looks like if
        String.raw`\01\00\01\0b\01\02`, // value outside {0, 1}
        String.raw`\01\00\01\0b\01`, // missing payload
      ]) {
        const declaration = `(@custom "metadata.code.branch_hint" (before code) "${data}")`
        const text = plain(fixture).replace("(module", "(module\n  " + declaration)
        // The temporary path itself contains "branch-hints".
        const diagnostic = reject(text).replaceAll(work, "")
        assert.match(diagnostic, /branch[ _-]hint/i)
        const byte = Number(diagnostic.match(/byte(?: offset)? (\d+)/)?.[1])
        const start = Buffer.byteLength(text.slice(0, text.indexOf(declaration)))
        assert.ok(byte >= start && byte < start + declaration.length, diagnostic)
      }
    })

    if (guest) test(stage + " coverage probes move both branch sites", () => {
      const covered = source => compile(guest, "lib.wat", source, 0, "cover")
      const bytes = covered(fixture)
      const { rows, stripped } = inspect(bytes)
      assert.deepEqual(stripped, covered(plain(fixture)))
      const raw = '(@custom "metadata.code.branch_hint" (before code) "\\01\\00\\02\\0b\\01\\00\\14\\01\\01")'
      assert.deepEqual(covered(plain(fixture).replace("(module", "(module " + raw)), bytes)
      assert.equal(rows.length, 2)
      for (const [i, [index, offset, opcode, value]] of rows.entries()) {
        const original = classify(0)[i]
        assert.ok(offset > original[1])
        assert.deepEqual([index, opcode, value], [0, original[2], original[3]])
      }
      const api = instance(bytes)
      assert.deepEqual([api.classify(0), api.classify(1)], [42, 4])
    })

    if (guest) test(stage + " folded prefixes belong to the operator after its nested condition", () => {
      const source = String.raw`(module
        (func (export "main") (result i32) (test (args) (expect 42))
          (@metadata.code.branch_hint "\01")
          (if (result i32)
            (@metadata.code.branch_hint "\00")
            (if (result i32) (i32.const 1) (then (i32.const 1)) (else (i32.const 0)))
            (then (i32.const 42)) (else (i32.const 13)))))`
      const suite = compile(guest, "nested.watt", source, 0, "test")
      const binary = read("production.wasm")
      assert.deepEqual(inspect(suite).rows, [])
      const { rows, stripped } = inspect(binary)
      assert.deepEqual(rows, [[0, 3, "if", 0], [0, 11, "if", 1]])
      assert.deepEqual(stripped, build("plain.watt", plain(source)))
      assert.equal(instance(binary).main(), 42)
      assert.equal(instance(suite, { target: instance(binary) }).test_main(), 1)
      const mapped = compile(guest, "nested.watt", source, 0, "mapped")
      assert.deepEqual(mapped.subarray(0, binary.length), binary)
      build("leaf.watt", source)
      const signature = '(module (import-source "leaf.watt" "main" (type $T (func (result i32)))) (func (type $T) i32.const 0))'
      const checked = build("type-only.watt", signature)
      assert.equal([...sections(checked)].some(s => s.name === "metadata.code.branch_hint"), false)
    })

    if (guest) test(stage + " raw hints follow widened type and reference indices", () => {
      build("leaf.wat", "(module " + "(func)".repeat(128) + ' (func (export "f")))')
      const raw = String.raw`(@custom "metadata.code.branch_hint" (before code) "\01\01\01\0b\01\01")`
      const text = `(module
        (import-source "leaf.wat" "f" (func $f))
        (export "f" (func $f))
        ${raw}
        (func (export "main")
          ref.func $f drop
          block (result i32 i32) i32.const 0 i32.const 1 end
          if end drop))`
      const binary = build("indices.watt", text)
      const { rows, stripped } = inspect(binary)
      // Local offset 11 = locals 1 + ref.func/drop 3 + block 2 + two
      // constants 4 + end 1. Both index encodings grow by one byte.
      assert.deepEqual(rows, [[129, 13, "if", 1]])
      assert.deepEqual(stripped, build("plain.watt", text.replace(raw, "")))
      instance(binary).main()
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
        "( @unknown) drop", "(@unknown (x) drop", "(@) drop", "(@x (@)) drop",
        String.raw`(@"\ff") drop`, String.raw`(@x "\q") drop`, "(@x λ) drop",
        "(@x (; unfinished) drop", '(@x "unterminated) drop',
      ]) {
        compile(guest, "bad.wat", "(module (func i32.const 1 " + target + "))", 2)
      }
    })
  }
}
