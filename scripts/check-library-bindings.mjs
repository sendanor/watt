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

function invoke(name, args, status) {
  const log = join(root, "errors")
  const stderr = openSync(log, "w")
  let actual
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", ...args],
      preopens: { "/home": root }, returnOnExit: true, stderr,
    })
    actual = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
  } finally {
    closeSync(stderr)
  }
  assert.equal(actual, status, name + ": " + readFileSync(log, "utf8"))
}

function compile(name, source, entry, status, command = "bound") {
  put("lib.watt", source)
  put("probe.watt", entry)
  const output = name + ".wasm"
  invoke(name, [command, "probe.watt", "-o", output], status)
  assert.equal(existsSync(join(root, output)), status === 0, name)
}

function mergedSuite(binary) {
  const read = name => readFileSync(join(root, name))
  const files = ["suite.wasm", "module.wasm", "cases.json"]
  const args = ["test", "--emit-wasm", "probe.watt", "-o", files[0],
    "--module", files[1], "--report", files[2], "--suite", "extra.watt"]
  // Both names refer to the same linked function. Only the alias has a
  // test, but every declared member must still bind to a matching export.
  const extra = `(interface $Api
    (func $first (result i32))
    (func $second (result i32)))
  (test-suite $Checks (target $Api)
    (test $second $price (args) (expect 5)))`
  put("extra.watt", extra)
  invoke("merged aliases", args, 0)
  assert.deepEqual(read(files[1]), binary)
  const target = new WebAssembly.Instance(new WebAssembly.Module(binary)).exports
  const suite = new WebAssembly.Instance(new WebAssembly.Module(read(files[0])), { target })
  assert.equal(suite.exports["test_second@price"](), 1)
  const { tests } = JSON.parse(read(files[2]))
  assert.deepEqual(tests.map(t => [t.id, t.file]), [["test_second@price", "extra.watt"]])

  for (const [label, invalid] of [
    ["missing member", extra.replace("$first", "$absent")],
    ["unused result", extra.replace("$first (result i32)", "$first (result i64)")],
    ["unused parameter", extra.replace("$first", "$first (param i32)")],
    ["tested result", extra.replace("$second (result i32)", "$second (result i64)")],
  ]) {
    put("extra.watt", invalid)
    // A rewritten target could otherwise be byte-identical to the control.
    for (const file of files) put(file, "previous " + file)
    invoke(label, args, 2)
    for (const file of files) assert.equal(read(file).toString(), "previous " + file, label)
  }
}

// The recursive call names the specialized function. The three field
// operands have their own namespace even when they spell the same ID.
function specializedFields() {
  let reference
  for (const [name, id, field, type = "$T"] of [
    ["control", "$visit", "$x"],
    ["same", "$x", "$x"],
    ["escaped", "$x", '$"\\78"'],
    ["parameter", "$visit", '$"\\78"', "$x"],
  ]) {
    put("fields.watt", `(module
      (memory (export "memory") 1 1)
      (interface $Point (field $x i32))
      (record $Pair (field $x i32) (field $y i32))
      (generic ${id} (param ${type} $Point)
        (func ${id} (param $again i32) (result i32) (local $old i32)
          (if (local.get $again)
            (then (return (i32.add (i32.const 100) (call ${id} (i32.const 0))))))
          (with-object $p ${type} 0 8 (result i32)
            (local.set $old (record.get ${type} ${field} (object.at $p 0)))
            (record.set ${type} ${field} (object.at $p 0) (i32.const 77))
            (i32.add (local.get $old) (offsetof ${type} ${field})))))
      (specialize $y ${id} $Pair)
      (export "visit" (func $y)))`)
    invoke(name, ["build", "fields.watt", "-o", name + ".wasm"], 0)
    const bytes = readFileSync(join(root, name + ".wasm"))
    const { memory, visit } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
    const pair = new DataView(memory.buffer)
    pair.setInt32(0, 17, true)
    pair.setInt32(4, 31, true)
    assert.equal(visit(1), 117, name)
    assert.deepEqual([pair.getInt32(0, true), pair.getInt32(4, true)], [77, 31], name)
    reference ??= bytes
    assert.deepEqual(bytes, reference, name)
  }
}

// A dependency's cases are checked in that file's own namespace. A type
// import can load it again before the same file supplies executable code.
function libraryCases() {
  const component = tests => `(module (func (export "f") (param i32) (result i32)
    ${tests}
    local.get 0))`
  const entry = `(module
    (import-source "leaf.watt" "f" (type $F (func (param i32) (result i32))))
    (import-source "leaf.watt" "f" (func $a (type $F)))
    (import-source "other.watt" "f" (func $b (type $F)))
    (global i32 (i32.const 5))
    (func (export "f") (param i32) (result i32)
      (test $zero (args 5) (expect 10))
      (i32.add (call $a (local.get 0)) (call $b (global.get 0)))))`
  const valid = component("(test $zero (args 0) (expect 0)) (test $Zero (args 0) (expect 0))")
  put("app.watt", entry)
  put("leaf.watt", valid)
  put("other.watt", valid)
  const args = ["test", "--emit-wasm", "app.watt", "-o", "checks.wasm", "--module", "app.wasm"]
  invoke("library scopes", args, 0)
  const read = name => readFileSync(join(root, name))
  const load = (name, imports = {}) => new WebAssembly.Instance(new WebAssembly.Module(read(name)), imports).exports
  const target = load("app.wasm")
  const tests = load("checks.wasm", { target })
  assert.deepEqual(Object.keys(tests), ["test_f@zero"])
  assert.equal(tests["test_f@zero"](), 1)
  invoke("clean probe table", ["cover", "app.watt", "-o", "covered.wasm"], 0)
  assert.equal(load("covered.wasm").f(5), 10)
  const original = read("app.wasm")
  put("leaf.watt", component(""))
  put("other.watt", component(""))
  invoke("no library tests", ["build", "app.watt", "-o", "plain.wasm"], 0)
  assert.deepEqual(original, read("plain.wasm"))
  for (const [file, declarations] of [
    ["leaf.watt", String.raw`(test $zero (args 0) (expect 0)) (test $"z\65ro" (args 1) (expect 1))`],
    ["other.watt", "(test (args -1) (expect -1)) (test (args 0xffff_ffff) (expect -1))"],
  ]) {
    put("leaf.watt", valid)
    put("other.watt", valid)
    const text = component(declarations)
    put(file, text)
    const suite = read("checks.wasm")
    invoke(file, args, 2)
    const log = read("errors").toString()
    assert.ok(log.includes(file + ": duplicate case at byte " + text.lastIndexOf("(test ")), log)
    assert.ok(log.includes(file + ": previous case at byte " + text.indexOf("(test ")), log)
    assert.ok(log.includes("near byte " + entry.indexOf('(import-source "' + file + '"')), log)
    assert.deepEqual(original, read("app.wasm"))
    assert.deepEqual(suite, read("checks.wasm"))
  }
}

// A library test never becomes an entry export. Its encoded name must
// still fit the same limit as when the library is checked directly.
function libraryNameLimits() {
  for (const [kind, target, label, prefix] of [
    ["plain", "echo", "x".repeat(502), ""],
    ["escaped", "echo", "%".repeat(167) + "x", ""],
    ["ordinal", "#".repeat(168) + "z", "", "(test (args 1) (expect 1))"],
  ]) {
    for (const extra of ["", "x"]) {
      const name = label ? target : target + extra
      const id = label ? "$" + label + extra : ""
      put("leaf.watt", `(module (func (export "${name}") (param i32) (result i32)
        ${prefix} (test ${id} (args 2) (expect 2)) local.get 0))`)
      put("app.watt", `(module
        (import-source "leaf.watt" "${name}" (func $echo (param i32) (result i32)))
        (func (export "main") (result i32) (test (args) (expect 3)) (call $echo (i32.const 3))))`)
      for (const file of ["app.watt", "leaf.watt"]) {
        const out = "size.wasm"
        put(out, "previous")
        invoke(kind + " " + file, ["test", "--emit-wasm", file, "-o", out], extra ? 2 : 0)
        const bytes = readFileSync(join(root, out))
        if (extra) {
          assert.equal(bytes.toString(), "previous")
          const error = readFileSync(join(root, "errors"), "utf8")
          const leaf = readFileSync(join(root, "leaf.watt"))
          assert.ok(error.includes("leaf.watt: compiler: test name exceeds 512 bytes near byte " + leaf.lastIndexOf("(test ")), error)
          if (file === "app.watt") {
            const at = readFileSync(join(root, file)).indexOf("(import-source ")
            assert.ok(error.endsWith("app.watt: compiler: invalid or unsupported source near byte " + at + "\n"), error)
          }
        } else {
          const names = WebAssembly.Module.exports(new WebAssembly.Module(bytes)).map(e => e.name)
          if (file === "leaf.watt") assert.equal(Buffer.byteLength(names.at(-1)), 512)
          else assert.deepEqual(names, ["test_main"])
        }
      }
    }
  }
}

function conflictingExports() {
  const entry = '(module (import-source "names.watt" "hé" (func $read (result i32))))'
  put("app.watt", entry)
  // The separate export may precede the inline one, despite emission order.
  for (const forward of [false, true]) {
    const inline = '(func $f (export "hé") (result i32) i32.const 5)'
    const separate = '(export "h\\c3\\a9" (func 0))'
    const fields = forward ? [separate, inline] : [inline, separate]
    const source = "(module\r\n  ;; café 🍀\r\n  " + fields.join("\r\n  ") + ")"
    const offset = Buffer.from(source).lastIndexOf('(export "') + 9
    put("names.watt", source)
    for (const input of ["names.watt", "app.watt"]) {
      put("out.wasm", "prior")
      invoke(input, ["build", input, "-o", "out.wasm"], 2)
      const log = readFileSync(join(root, "errors"), "utf8")
      assert.ok(log.includes("names.watt: compiler: invalid or unsupported source near byte " + offset + "\n"), log)
      if (input === "app.watt") {
        assert.ok(log.endsWith("app.watt: compiler: invalid or unsupported source near byte " +
          entry.indexOf("(import-source") + "\n"), log)
      }
      assert.equal(readFileSync(join(root, "out.wasm"), "utf8"), "prior")
    }
    put("names.watt", source.replace("h\\c3\\a9", "h\\c3\\a8"))
    invoke("two distinct names", ["build", "names.watt", "-o", "out.wasm"], 0)
    const { exports } = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(join(root, "out.wasm"))))
    assert.equal(exports["hé"], exports["hè"])
    assert.equal(exports["hé"](), 5)
    invoke("distinct library exports", ["build", "app.watt", "-o", "out.wasm"], 0)
  }
}

try {
  conflictingExports()
  libraryCases()
  libraryNameLimits()
  specializedFields()
  put("leaf.watt", '(module (func (export "value") (result i32) i32.const 5))')
  compile("valid", library, probe, 0, "build")
  compile("analysis", library, probe, 0)
  const analysis = readFileSync(join(root, "analysis.wasm"))
  const binary = readFileSync(join(root, "valid.wasm"))
  assert.deepEqual(analysis.subarray(0, binary.length), binary)
  const sections = WebAssembly.Module.customSections(new WebAssembly.Module(analysis), "watt.bind.v1")
  assert.equal(sections.length, 1)
  const data = Buffer.from(sections[0])
  assert.equal(data.readUInt32LE(data.length - 4), data.length + 13)
  let pos = 0
  for (const [site, ordinal] of [...probe.matchAll(/\(import-source/g)].map((m, i) => [m.index, i === 2 ? 1 : 0])) {
    assert.equal(data.readUInt32LE(pos), site)
    assert.equal(data.readUInt32LE(pos + 4), ordinal)
    const size = data.readUInt32LE(pos + 8)
    pos += 12
    assert.equal(data.toString("utf8", pos, pos + size), "lib.watt")
    pos += size
  }
  assert.equal(pos, data.length - 4)
  const result = new WebAssembly.Module(readFileSync(join(root, "valid.wasm")))
  assert.deepEqual(WebAssembly.Module.imports(result), [])
  const { first, second, third } = new WebAssembly.Instance(result).exports
  // Equal bodies and equal results cannot establish binding identity.
  assert.deepEqual([first(), second(), third()], [5, 5, 5])
  assert.equal(first, second)
  assert.notEqual(first, third)
  mergedSuite(binary)
  compile("reexport", library.replace('(export "alias" (func $a))', '(export "alias" (func $get))'), probe, 0)
  const indirect = new WebAssembly.Module(readFileSync(join(root, "reexport.wasm")))
  const records = Buffer.from(WebAssembly.Module.customSections(indirect, "watt.bind.v1")[0])
  assert.deepEqual(records, Buffer.concat([data.subarray(0, 20), data.subarray(40, 60), Buffer.from([57, 0, 0, 0])]))
  compile("signature", library, probe.replace("i32", "i64"), 2)
  compile("state", library.replace("(module", "(module (memory 1)"), probe, 2)
  compile("cycle", library.replace("leaf.watt", "lib.watt"), probe, 2)
  unlinkSync(join(root, "leaf.watt"))
  compile("missing", library, probe, 2)
  console.log("PASS guest library binding identity and rejection controls")
} finally {
  rmSync(root, { recursive: true, force: true })
}
