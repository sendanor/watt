// WATT=... node scripts/check-cr-comments.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5, "Supply the shell, source and compiler modules")
const dir = mkdtempSync(join(tmpdir(), "watt-cr-comments-"))
const endings = { lf: "\n", crlf: "\r\n", cr: "\r" }
const names = Object.keys(endings)

function run(args, input, expected = 0) {
  const result = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, input, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, expected, args.join(" ") + "\n" + result.stderr)
  if (expected !== 0) {
    assert.equal(result.stdout.length, 0)
    return result.stderr.toString()
  }
  return result.stdout
}

// C0 reports lexer failures directly. A parsed but invalid instruction
// also has a query snapshot whose text and byte range must agree.
function checkNativeDiagnostics(first, second) {
  const prefix = "(module ;; ää 🌍" + first + "  (func" + second + "    "
  const file = "broken.wat"
  const start = Buffer.byteLength(prefix)
  for (const [body, column] of [["i32.unknown 7", 5], ['(export "\\q")', 15]]) {
    const line = body + "))"
    writeFileSync(join(dir, file), prefix + line)
    function checkText(text) {
      assert.ok(text.includes(`:3:${column}\n`), text)
      assert.ok(text.includes("3 |     " + line + "\n"), text)
      assert.ok(!text.includes("\r"), text)
    }
    checkText(run(["check", file], undefined, 2))
    if (body.startsWith("i32.")) {
      const { diagnostics } = JSON.parse(run(["query", file]))
      assert.equal(diagnostics.length, 1)
      assert.equal(diagnostics[0].code, "INVALID_SOURCE")
      assert.deepEqual(diagnostics[0].span, { line: 3, column, start, end: start + 1 })
      checkText(diagnostics[0].message)
    } else {
      checkText(run(["query", file], undefined, 2))
    }
  }
}

// The same declaration has different byte ranges but identical line numbers.
function duplicateInputs() {
  const occurrences = Object.entries(endings).map(([name, newline]) => {
    const path = name + "-copy.watt"
    const prefix = "(module" + newline + "  ;; Scale 🌍" + newline + "  "
    const body = [
      "(func $scale (param $x i32) (result i32)",
      "    (local.set $x (i32.add (local.get $x) (i32.const 5)))",
      "    (local.set $x (i32.mul (local.get $x) (i32.const 7)))",
      "    (local.get $x))",
    ].join(newline)
    writeFileSync(join(dir, path), prefix + body + ")" + newline)
    return {
      path, symbol: "$scale", startLine: 3, endLine: 6,
      start: Buffer.byteLength(prefix), end: Buffer.byteLength(prefix + body),
    }
  })
  const files = occurrences.map(o => o.path)
  const args = ["lint", "--duplicates", ...files, "--json"]
  function verify(report, route) {
    const exact = JSON.parse(report).groups.filter(g => g.kind === "exact" && g.unit === "function")
    assert.equal(exact.length, 1, route)
    assert.equal(exact[0].occurrences.length, files.length, route)
    for (const expected of occurrences) {
      assert.deepEqual(exact[0].occurrences.find(o => o.path === expected.path), expected, route)
    }
  }
  return { files, args, verify }
}

// A nested example must not create tasks, and a blank line ends the
// documentation of a declaration even when the file uses only CR.
function checkDocs() {
  const files = names.map(name => name + "-docs.wat")
  const commands = []
  const expected = []
  for (const [i, file] of files.entries()) {
    const text = [
      "(module", "  (; Count 🌍", "     TODO: first", "     (; TODO: hidden ;)",
      // The ')' is content. The semicolon in '(;' cannot also open a closer.
      "     (;)", "     TODO: nested", "     @param wrong Hidden", "     ;)",
      "     @fixme second", "  ;)",
      '  (func $counter (result i32) i32.const 7)', "  ;; Detached text.", "",
      '  (func $other (result i32) i32.const 8)',
      // The directive is on its own line after code, even with bare CR.
      "  ;; @coverage lines >= 100%", ")", "",
    ].join(endings[names[i]])
    writeFileSync(join(dir, file), text)
    const span = (token, line) => {
      const start = Buffer.from(text).indexOf(token)
      return { line, column: 6, start, end: start + token.length }
    }
    const tasks = [
      ["TODO", "first", span("TODO", 3), file],
      ["FIXME", "second", span("@fixme", 9), file],
    ]
    function verify(snapshot) {
      assert.deepEqual(snapshot.tasks, tasks, file)
      assert.deepEqual(snapshot.diagnostics, [], file)
      const docs = snapshot.symbols.map(s => s.fields.filter(f => f.kind === "doc").map(f => f.value))
      assert.deepEqual(docs, [["Count 🌍", "TODO: first", "second"], []], file)
    }
    const report = `${file}:3:6 TODO first\n${file}:9:6 FIXME second\n`
    verify(JSON.parse(run(["query", file])))
    assert.equal(run(["doc", file, "--format", "tasks"]).toString(), report)
    const review = JSON.parse(run(["review", file]))
    assert.equal(review.coverage, 100, file)
    commands.push("query " + file, "doc " + file + " --format tasks", "review " + file)
    expected.push({ verify, report, review })
  }
  const copies = duplicateInputs()
  commands.push(copies.args.join(" "))
  run(["disk", "create", "docs.disk", ...modules, ...files, ...copies.files])
  const disk = join(dir, "docs.disk")
  const before = readFileSync(disk)
  const lines = run(["run", "--shell", "--disk", "docs.disk", "watt.wasm"],
    [...commands, "exit", ""].join("\n")).toString().split("\n")
  for (const { verify, report, review } of expected) {
    verify(JSON.parse(lines.shift()))
    assert.equal(lines.splice(0, 2).join("\n") + "\n", report)
    assert.deepEqual(JSON.parse(lines.shift()), review)
  }
  copies.verify(lines.shift(), "WATTLE")
  copies.verify(run(copies.args), "native")
  assert.deepEqual(lines, [""])
  assert.deepEqual(readFileSync(disk), before)
}

function check(read, route) {
  const control = read("lf.wasm")
  for (const name of names) {
    assert.ok(read(name + ".wat").includes(";; ää 🌍"), route + " lost the comment")
    for (const suffix of [".wasm", "-formatted.wasm"]) {
      const file = name + suffix
      const bytes = read(file)
      const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes))
      assert.equal(instance.exports.probe(), 7, route + " " + file)
      assert.deepEqual(bytes, control, route + " " + file)
    }
    assert.ok(read(name + ".wat").includes("( ;; note ;)"), route + " joined a comment to '('")
  }
}

// A space separates two physical line endings here. Dropping it would
// attach a detached comment and turn a strict lint failure into a pass.
const blank = "blank.watt"
const original = "(module\n  ;; Detached 🌍\r \t \n  (func $missing (result i32) i32.const 5)\n" +
  "  ;; Attached.\r\n  (func $present (result i32) i32.const 6)\n)\n"
const formatted = original.replace("\r \t \n", "\r \n")

function checkBlank(snapshot) {
  const { symbols } = JSON.parse(snapshot)
  assert.deepEqual(symbols.map(symbol => symbol.span.line), [4, 6])
  assert.deepEqual(symbols.map(symbol => symbol.fields.filter(f => f.kind === "doc").map(f => f.value)),
    [[], ["Attached."]])
}

try {
  writeFileSync(join(dir, blank), original)
  checkBlank(run(["query", blank]))
  run(["fmt", blank, "--write"])
  checkBlank(run(["query", blank]))
  assert.equal(readFileSync(join(dir, blank), "utf8"), formatted)
  run(["fmt", blank, "--check"])
  for (const ending of Object.values(endings)) checkNativeDiagnostics(ending, ending)
  checkNativeDiagnostics("\r\n", "\r")
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  checkDocs()
  for (const [name, ending] of Object.entries(endings)) {
    // Joining '(' and ';;' starts a block comment. The closing delimiter
    // inside the line would expose a return of 9, still in valid WAT.
    // If the second line comment swallows the add, the result is 5.
    writeFileSync(join(dir, name + ".wat"),
      '(module (func $probe (export "probe") (result i32)\n' +
      '  ( ;; note ;) (return (i32.const 9)) (' + ending + '    nop)\n' +
      '  i32.const 5 ;; ää 🌍' + ending + '  i32.const 2 i32.add\n))\n')
  }
  writeFileSync(join(dir, blank), original)
  run(["disk", "create", "qa.disk", ...modules, blank, ...names.map(n => n + ".wat")])
  const commands = ["fmt " + blank + " --write", "fmt " + blank + " --check", "query " + blank]
  for (const name of names) {
    const file = name + ".wat"
    run(["build", file, "-o", name + ".wasm"])
    run(["fmt", file, "--write"])
    run(["fmt", file, "--check"])
    run(["build", file, "-o", name + "-formatted.wasm"])
    commands.push("build " + file + " " + name + ".wasm", "fmt " + file + " --write",
      "fmt " + file + " --check", "build " + file + " " + name + "-formatted.wasm")
  }
  check(file => readFileSync(join(dir, file)), "native")
  const output = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], [...commands, "exit", ""].join("\n"))
  checkBlank(output.toString().split("\n")[0])
  assert.equal(run(["disk", "cat", "qa.disk", blank]).toString(), formatted)
  check(file => run(["disk", "cat", "qa.disk", file]), "WATTLE")
  console.log("CR, CRLF and LF end line comments before and after formatting on both routes.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
