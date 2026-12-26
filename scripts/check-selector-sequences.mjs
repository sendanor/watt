// An arithmetic operand must point to the same field in a full snapshot,
// even when the evaluation order differs from the original field numbering.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, modules.length + 2)
const body = "i32.const 5 (i32.const 9) i32.const 7 i32.sub i32.mul"
const cases = [
  ["blockCase", "(block (result i32) " + body + ")", 0],
  ["loopCase", "(loop (result i32) " + body + ")", 0],
  ["thenCase", "(if (result i32) (i32.const 1) (then " + body + ") (else (i32.const 0)))", 1],
  ["elseCase", "(if (result i32) (i32.const 0) (then (i32.const 0)) (else " + body + "))", 2],
]
const lines = cases.map(([name, expression]) =>
  '  (func $' + name + ' (export "' + name + '") (result i32) ' + expression + ')')
// Historical snapshots counted the instruction after a .const name as
// a field. Keep the two real IDs stable for edits against the same revision.
const suffixes = [
  ["fromLocal", "(param $n.const i32)", "local.get $n.const", 1],
  ["fromCall", "", "call $value.const", 1],
  ["fromGet", "", "call $value.get", 0],
]
const names = suffixes.map(([name, param, op]) =>
  '  (func $' + name + ' (export "' + name + '") ' + param + ' (result i32) ' +
  op + ' i32.const 7 i32.add i32.const 7 i32.sub)')
const src = ["(module", "  ;; Amount in €.", ...lines,
  "  (func $value.const (result i32) i32.const 3)",
  "  (func $value.get (result i32) i32.const 3)",
  ...names, ")", ""].join("\r\n")
const file = "amount.wat"
const shell = ["run", "--shell", "--disk", "qa.disk", "watt.wasm"]
const cwd = mkdtempSync(join(tmpdir(), "watt-selector-order-"))
const read = name => readFileSync(join(cwd, name))

function run(args, input, status = 0) {
  const r = spawnSync(cli, args, { input, cwd, env: defaultHostEnv, timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, status, args.join(" ") + "\n" + r.stderr)
  if (status) {
    assert.ok(r.stderr.length)
    assert.equal(r.stdout.length, 0)
  }
  return r.stdout
}

function select(name, value) {
  return '(select (export "' + name + '") (descendant (op i32.sub)) (operand 0) (where (op i32.const) (value ' + value + ')))'
}

function execute(output, expected, difference) {
  run(["build", file, "-o", output])
  const wasm = new WebAssembly.Instance(new WebAssembly.Module(read(output))).exports
  for (const [name] of cases) assert.equal(wasm[name](), expected, name)
  for (const [name] of suffixes) assert.equal(wasm[name](3), difference, name)
}

// Two specializations share the same Wasm function, but each has a logical
// function index. A record specialization contributes no function index.
function checkSpecializations() {
  const input = "slots.watt"
  const text = [
    "(module",
    "  ;; Quantity in €.",
    "  (generic $fn (param $T scalar)",
    "    (func $fn (result i32) i32.const 5 i32.const 1 i32.sub))",
    "  (specialize $first $fn i32)",
    "  (alias $Word i32)",
    "  (specialize $again $fn $Word)",
    "  (generic $box (param $T scalar) (record $box (field $value $T)))",
    "  (specialize $wide $box i64)",
    "  (func $second (result i32) i32.const 5 i32.const 2 i32.sub)",
    '  (export "slot0" (func 0))',
    '  (export "slot1" (func 1))',
    '  (export "slot2" (func 2))',
    '  (export "second" (func $second)))',
    "",
  ].join("\r\n")
  writeFileSync(join(cwd, input), text)
  const evaluate = expected => {
    run(["build", input, "-o", "slots.wasm"])
    const e = new WebAssembly.Instance(new WebAssembly.Module(read("slots.wasm"))).exports
    assert.equal(e.slot0, e.slot1)
    assert.equal(e.slot0(), 4)
    assert.equal(e.slot2, e.second)
    assert.equal(e.slot2(), expected)
  }
  evaluate(3)
  const patch = "slots.json"
  const disk = "slots.disk"
  const guest = ["run", "--shell", "--disk", disk, "watt.wasm", "--"]
  run(["disk", "create", disk, ...modules, input])
  const before = read(disk)
  const queries = [[], guest].map(prefix => {
    const query = slot => [...prefix, "query", input, "--select", select(slot, 5)]
    run(query("slot0"), undefined, 2)
    return JSON.parse(run(query("slot2")))
  })
  assert.deepEqual(read(disk), before)
  assert.deepEqual(queries[0], queries[1])
  const { node, revision, diagnostics } = queries[0]
  assert.deepEqual(diagnostics, [])
  assert.equal(node.id, "second/code/const/0")
  const offset = Buffer.from(text).indexOf("5 i32.const 2")
  assert.deepEqual([node.span.start, node.span.end], [offset, offset + 1])
  writeFileSync(join(cwd, patch), JSON.stringify({ revision, edits: [{ id: node.id, old: "5", value: "8" }] }))
  run(["disk", "put", disk, patch, patch])
  for (const prefix of [[], guest]) run([...prefix, "patch", input, patch, "--write"])
  const expected = Buffer.from(text.replace("5 i32.const 2", "8 i32.const 2"))
  assert.deepEqual(read(input), expected)
  assert.deepEqual(run(["disk", "cat", disk, input]), expected)
  evaluate(6)
}

// A numeric edit must never consume the comments inside a trap expectation.
// Malformed drafts must also keep the index of the next literal argument.
function checkTestLiterals() {
  const input = "ratio.watt", draft = "argument.watt", disk = "literal.disk"
  const guest = ["run", "--shell", "--disk", disk, "watt.wasm"]
  const trap = "(trap\r\n      ;; @coverage lines >= 100%\r\n      integer-divide-by-zero)"
  const text = [
    "(module",
    "  ;; Ratio in π.",
    '  (func $ratio (export "ratio") (param i32 i32) (result i32)',
    "    (test $zero (args 7 0) (expect " + trap + "))",
    "    (test $ok (args 7 1) (expect 7))",
    "    local.get 0 local.get 1 i32.div_s))",
    "",
  ].join("\r\n")
  writeFileSync(join(cwd, input), text)
  writeFileSync(join(cwd, draft), text.replace("args 7 0", "args (i32.const 7) 0"))
  run(["disk", "create", disk, ...modules, input, draft])
  const snapshots = [input, draft].map(name => JSON.parse(run(["query", name])))
  const queries = run(guest, "query " + input + "\nquery " + draft + "\n")
    .toString().trim().split("\n").map(line => JSON.parse(line))
  assert.equal(queries.length, 2)
  for (const [valid, invalid] of [snapshots, queries]) {
    assert.deepEqual(valid.diagnostics, [])
    assert.ok(invalid.diagnostics.some(d => d.code === "INVALID_SOURCE"))
    const ids = result => result.symbols[0].fields.filter(f => f.kind === "test").map(f => f.id)
    const expected = ["0/arg/0", "0/arg/1", "1/arg/0", "1/arg/1", "1/expect"].map(id => "ratio/test/" + id)
    assert.deepEqual(ids(valid), expected)
    assert.deepEqual(ids(invalid), expected.slice(1))
  }
  const revision = snapshots[0].revision
  assert.equal(queries[0].revision, revision)
  for (const [index, old, value, status] of [[0, trap, "0", 2], [1, "7", "0x7", 0]]) {
    const patch = "case-" + index + ".json"
    const edits = [{ id: "ratio/test/" + index + "/expect", old, value }]
    writeFileSync(join(cwd, patch), JSON.stringify({ revision, edits }))
    run(["disk", "put", disk, patch, patch])
    const before = read(disk)
    for (const prefix of [[], [...guest, "--"]]) {
      run([...prefix, "patch", input, patch, "--write", "--json"], undefined, status)
    }
    if (status) assert.deepEqual(read(disk), before)
    const expected = Buffer.from(status ? text : text.replace("expect 7", "expect 0x7"))
    assert.deepEqual(read(input), expected)
    assert.deepEqual(run(["disk", "cat", disk, input]), expected)
  }
}

// A policy consumes its historical description number. Saved edits to the
// surrounding prose must still address the exact same bytes.
function checkPolicyFields() {
  const file = "policy.watt", disk = "policy.disk"
  const guest = ["run", "--shell", "--disk", disk, "watt.wasm", "--"]
  const policy = "@coverage lines >= 100%"
  const text = [
    "(module",
    "  ;; " + policy,
    "  ;; Read the π score.",
    "  ;; @coverageX is prose.",
    "  (; @coverage in a block. ;)",
    "  ;; * @coverage after a star.",
    '  (func $score (export "score") (result i32) i32.const 5))',
    "",
  ].join("\r\n")
  writeFileSync(join(cwd, file), text)
  run(["disk", "create", disk, ...modules, file])
  const reports = [[], guest].map(prefix => JSON.parse(run([...prefix, "query", file])))
  const { revision } = reports[0]
  for (const report of reports) {
    assert.equal(report.revision, revision)
    assert.deepEqual(report.diagnostics, [])
    const docs = report.symbols[0].fields.filter(f => f.kind === "doc")
    assert.deepEqual(docs.map(f => f.id), [1, 2, 3, 4].map(n => "score/doc/description/" + n))
    assert.deepEqual(docs.map(f => f.value), [
      "Read the π score.", "@coverageX is prose.", "@coverage in a block.", "@coverage after a star.",
    ])
  }
  for (const [ordinal, old, status] of [[0, policy, 2], [1, "Read the π score.", 0]]) {
    const patch = "description.json"
    const edits = [{ id: "score/doc/description/" + ordinal, old, value: "Count points." }]
    writeFileSync(join(cwd, patch), JSON.stringify({ revision, edits }))
    run(["disk", "put", disk, patch, patch])
    const before = read(disk)
    for (const prefix of [[], guest]) run([...prefix, "patch", file, patch, "--write", "--json"], undefined, status)
    if (status) assert.deepEqual(read(disk), before)
    const expected = Buffer.from(status ? text : text.replace(old, edits[0].value))
    assert.deepEqual(read(file), expected)
    assert.deepEqual(run(["disk", "cat", disk, file]), expected)
  }
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  checkPolicyFields()
  checkTestLiterals()
  checkSpecializations()
  writeFileSync(join(cwd, file), src)
  // Both functions have a matching operand. Duplicate exports make the
  // draft invalid, but only "net" can select two different functions.
  const draft = "duplicate.wat"
  writeFileSync(join(cwd, draft), [
    "(module",
    '  (func $a (export "net") (export "fee") (result i32) i32.const 5 i32.const 1 i32.sub)',
    '  (func $b (export "n\\65t") (result i32) i32.const 5 i32.const 2 i32.sub)',
    '  (export "f\\65e" (func 0)))',
  ].join("\r\n"))
  run(["disk", "create", "qa.disk", ...modules, file, draft])
  const before = read("qa.disk")
  for (const prefix of [[], [...shell, "--"]]) {
    const report = JSON.parse(run([...prefix, "query", draft, "--select", select("fee", 5)]))
    assert.deepEqual(report.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    assert.equal(report.node.id, "a/code/const/0")
    run([...prefix, "query", draft, "--select", select("net", 5)], undefined, 2)
  }
  execute("before.wasm", 10, 3)
  // 5 is the multiplier. It cannot be the left operand of the subtraction.
  for (const prefix of [[], [...shell, "--"]]) {
    run([...prefix, "query", file, "--select", select("blockCase", 5)], undefined, 2)
  }
  const commands = [["query", file], ...cases.map(([name]) => ["query", file, "--select", select(name, 9)])]
  for (const [name] of suffixes) {
    const add = '(select (export "' + name + '") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 7)))'
    commands.push(["query", file, "--select", add])
  }
  const input = commands.map(args => args.map(a => a.startsWith("(") ? "'" + a + "'" : a).join(" ")).join("\n")
  const replies = run(shell, input + "\nexit\n").toString().trimEnd().split("\n").map(line => JSON.parse(line))
  const native = commands.map(args => JSON.parse(run(args)))
  assert.deepEqual(replies, native)
  assert.deepEqual(read("qa.disk"), before)
  const [snapshot, ...selections] = native
  const edits = cases.map(([name, , index], i) => {
    const { node, revision } = selections[i]
    assert.equal(revision, snapshot.revision)
    assert.equal(node.id, name + "/code/const/" + index)
    assert.deepEqual(node, snapshot.symbols[i].fields.find(field => field.id === node.id))
    const offset = Buffer.from(src).indexOf(lines[i]) + Buffer.byteLength(lines[i].split("9)")[0])
    assert.equal(node.span.start, offset)
    assert.equal(node.span.end, offset + 1)
    assert.equal(node.value, "9")
    return { id: node.id, old: node.value, value: "11" }
  })
  for (const [i, [name, , , start]] of suffixes.entries()) {
    const fields = snapshot.symbols.find(s => s.name === name).fields
    const id = name + "/code/const/"
    assert.deepEqual(fields.map(f => [f.id, f.ty, f.value]), [[id + start, "i32", "7"], [id + (start + 1), "i32", "7"]])
    assert.deepEqual(selections[cases.length + i].node, fields[0])
    // Both literals match the old value. Renumbering would change 3 to -1 instead of 7.
    edits.push({ id: id + start, old: "7", value: "11" })
  }
  const patch = "amount.patch.json"
  writeFileSync(join(cwd, patch), JSON.stringify({ revision: snapshot.revision, edits }))
  run(["disk", "create", "edit.disk", ...modules, file, patch])
  run(["run", "--shell", "--disk", "edit.disk", "watt.wasm", "--", "patch", file, patch, "--write"])
  run(["patch", file, patch, "--write"])
  const expected = Buffer.from(src.replaceAll("(i32.const 9)", "(i32.const 11)")
    .replaceAll("i32.const 7 i32.add", "i32.const 11 i32.add"))
  assert.deepEqual(read(file), expected)
  assert.deepEqual(run(["disk", "cat", "edit.disk", file]), expected)
  execute("after.wasm", 20, 7)
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
