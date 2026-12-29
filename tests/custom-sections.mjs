// Called from branch-hints.mjs. The expected bytes and placement order
// come from the fixture and the core appendix on custom annotations.
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { test } from "node:test"
import { sections } from "./branch-hint-offsets.mjs"

const custom = readFileSync(new URL("./custom-sections.wat.txt", import.meta.url), "utf8")
const plain = custom.replaceAll(/^  \(@custom .*$/gm, "")
const fields = [
  ["edge", "7374617274"], ["type-note", "54"], 1, 3, 7,
  ["item", "41"], ["item", "ff0080"], ["item", ""], 10,
  ["metadata.code.vendor", "80"], ["edge", "00fe"], ["mλ", "656e64"], ["name", "0002014e"],
]
const describe = section => section.id || [section.name, section.payload.toString("hex")]

function check(bytes, control) {
  const all = [...sections(bytes)]
  assert.deepEqual(all.map(describe), fields, "custom placement and payloads")
  const core = all.filter(s => s.id).map(s => s.raw)
  assert.deepEqual(Buffer.concat([bytes.subarray(0, 8), ...core]), control)
  const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes))
  assert.deepEqual(Object.keys(exports), ["main"])
  assert.equal(exports.main(), 42)
}

export function customReference(assemble) {
  const control = assemble(plain)
  // WABT 1.0.41 rejects first/last and appends all custom sections.
  // Read only its name and payload bytes. Its code metadata option can
  // consume unknown metadata.code.* sections, so leave that option off.
  const portable = custom.replace(" (before first)", "").replace(" (after last)", "")
  const all = [...sections(assemble(portable))]
  // WABT reports the nine sections in source order. The independent
  // layout below orders those rows by their placement directives.
  const opaque = all.filter(s => !s.id)
  assert.deepEqual(opaque.map(describe).sort(), fields.filter(Array.isArray).sort())
  const rows = opaque.map(s => s.raw)
  const [type, func, exp, code] = all.filter(s => s.id).map(s => s.raw)
  const arrange = parts => Buffer.concat([control.subarray(0, 8), ...parts])
  // "after export" precedes "before code" even with no core section in
  // between. The two "before code" annotations stay in declaration order.
  const layout = [rows[3], rows[2], type, func, exp, rows[4], rows[1], rows[5],
    code, rows[6], rows[0], rows[7], rows[8]]
  const reference = arrange(layout)
  check(reference, control)
  const swapped = layout.with(5, layout[6]).with(6, layout[5])
  for (const bad of [swapped, layout.slice(1), [...layout, rows[8]]]) {
    assert.throws(() => check(arrange(bad), control), /custom placement and payloads/)
  }
  return reference
}

export function customCases(stage, build, reject) {
  test(stage + " custom sections preserve placement and opaque bytes", () => {
    check(build("custom.wat", custom), build("plain.wat", plain))
  })

  test(stage + " custom names are UTF-8 byte ranges and payloads are opaque", () => {
    const bytes = build("names.wat", String.raw`(module
      (@custom "💰\00λ" "\ff" "\00\fe")
      (@custom "" (before first))
      (@custom "\f0\9f\92\b0\00\ce\bb" (after last) "")
      (@custom "watt.tests.v1" "\ff")
      (@custom "watt.tests.v1" "{}")
      (@custom "metadata.code.branch_hint\00" "\80"))`)
    assert.deepEqual([...sections(bytes)].map(describe), [
      ["", ""], ["💰\0λ", "ff00fe"], ["💰\0λ", ""], ["watt.tests.v1", "ff"],
      ["watt.tests.v1", "7b7d"], ["metadata.code.branch_hint\0", "80"],
    ])
  })

  test(stage + " custom sections follow binary order around the data count", () => {
    const bytes = build("count.wat", `(module (memory 1) (data "x") (func data.drop 0)
      (@custom "a" (before code)) (@custom "b" (after datacount))
      (@custom "c" (before datacount)) (@custom "d" (after code))
      (@custom "e" (before data)) (@custom "f" (after data)))`)
    assert.deepEqual([...sections(bytes)].map(s => s.id || s.name),
      [1, 3, 5, "c", 12, "b", "a", 10, "d", "e", 11, "f"])
  })

  test(stage + " custom sections from a source library survive exactly once", () => {
    const library = plain
      .replace("(func $private_function", '(@custom "lib" (before code) "\\fe")\n  (func $private_function')
    const entry = `(module
      (import-source "lib.wat" "main" (func $a (result i32)))
      (import-source "lib.wat" "main" (func $b (result i32)))
      (@custom "app" (after code) "X")
      (func (export "main") (result i32) (i32.add (call $a) (call $b))))`
    build("lib.wat", library)
    const bytes = build("app.watt", entry)
    const ordered = [...sections(bytes)].map(describe)
    assert.deepEqual(ordered.slice(-3), [["lib", "fe"], 10, ["app", "58"]])
    assert.equal(ordered.filter(Array.isArray).length, 2)
    const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes))
    assert.deepEqual(Object.keys(exports), ["main"])
    assert.equal(exports.main(), 84)
  })

  test(stage + " malformed custom section declarations preserve output", () => {
    for (const declaration of [
      '(@custom)', '(@custom "\\ff" "bad name")', '(@custom "x" (before last))',
      '(@custom "x" (after first))', '(@custom "x" (before code) 42)',
      '(@custom "x" (before unknown))', '(@custom "x" (after memory))',
      '(@custom "x" (before "code"))', '(@custom "x" (after code extra))',
      '(@custom "\\ed\\a0\\80")', '(@custom "x" (after datacount))',
      '(@custom "x" (before code) (after code))', '(@custom "x" (else code))',
    ]) reject("(module " + declaration + " (func))")
    reject('(module (func (@custom "x" "nested")))')
  })
}
