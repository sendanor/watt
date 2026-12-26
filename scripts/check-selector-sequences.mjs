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

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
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
