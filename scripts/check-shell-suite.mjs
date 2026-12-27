// Run with the matching shell, source tool and compiler, in that order.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const work = mkdtempSync(join(tmpdir(), "watt-check-suite-"))
const read = name => readFileSync(join(work, name))
const write = (name, data) => writeFileSync(join(work, name), data)
const shell = ["run", "--shell", "--disk", "qa.disk", "watt.wasm"]
const env = { ...defaultHostEnv }
delete env.WATT_BUILD_CACHE_DIR
delete env.WATT_TEST_CACHE_DIR

function invoke(args, status, input) {
  const r = spawnSync(cli, args, { cwd: work, env, input, timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, status, `${args.join(" ")}\n${r.stderr}`)
  if (status === 0) assert.equal(r.stderr.length, 0, r.stderr.toString())
  return r
}

function run(args, status = 0, input) {
  const r = invoke(args, status, input)
  assert.equal(r.stdout.length, 0)
  return r.stderr.toString()
}

try {
  const tools = ["watt.wasm", "source.wasm", "compiler.wasm"]
  tools.forEach((name, i) => write(name, readFileSync(process.argv[i + 2])))
  const suite = `(interface $Gauge (func $read (param i32) (result i32)))
(test-suite $Readings (target $Gauge)
  (test $read $sample (args 7) (expect 7)))
`
  write("case.watt", suite)
  write("bad.watt", suite.replace("expect 7", "expect 7.5"))
  write("entry.watt", '(module (func (export "read") (param i32) (result i32) local.get 0)' +
    ' (func (export "read 7") (result i32) i32.const 42)' +
    ' (func (export "fail") (result i32) unreachable))')
  run(["build", "entry.watt", "-o", "out.wasm"])
  write("wide.watt", '(module (func (export "main") (result i64) i64.const 4294967297))')
  run(["build", "wide.watt", "-o", "wide.wasm"])
  write("bound.wat", '(module (import "target" "read" (func $read (param i32) (result i32)))' +
    ' (func (export "test_read") (result i32) i32.const 1 call $read))')
  write("mismatch.wat", '(module (import "target" "read" (global i32))' +
    ' (func (export "test_read") (result i32) global.get 0))')
  write("parameter.wat", '(module (func (export "test_param") (param i32) (result i32) local.get 0))')
  write("global.wat", '(module (global (export "test_number") i32 (i32.const 1)))')
  const prebuilt = ["bound", "mismatch", "parameter", "global"]
  for (const name of prebuilt) run(["build", name + ".wat", "-o", name + ".wasm"])
  write("decl.watt", suite.replace("interface $Gauge", 'interface $"G\\61uge"'))
  write("use.watt", suite.replace("target $Gauge", 'target $"Gauge"'))
  write("wrong.watt", suite.replace("target $Gauge", 'target $"gauge"'))
  write("nul.watt", suite.replaceAll("$Gauge", '$"\\00"').replace("$Readings", '$"Jäät"'))
  const invalidNames = [
    ["bare.watt", suite.replaceAll("$Gauge", "$")],
    ["empty-name.watt", suite.replace("$Readings", '$""')],
    ["utf8.watt", suite.replace("$Readings", '$"\\ff"').replace("test-suite", "benchmark-suite")
      .replace('(test $read $sample', '(benchmark $read "sample"')],
  ]
  for (const [file, text] of invalidNames) write(file, text)
  run(["disk", "create", "qa.disk", ...tools, "out.wasm", "wide.watt", "wide.wasm", "decl.watt", "use.watt", "wrong.watt",
    "nul.watt", ...invalidNames.map(([file]) => file)])
  mkdirSync(join(work, "src"))
  for (const file of prebuilt.map(name => name + ".wasm")) run(["disk", "put", "qa.disk", file, file])
  for (const file of ["case.watt", "bad.watt", "entry.watt"]) {
    write("src/" + file, read(file))
    run(["disk", "put", "qa.disk", "src/" + file, file])
  }
  run(["disk", "put", "qa.disk", "src-other/case.watt", "case.watt"])
  // Coverage is a comment in the original UTF-8 input. Keep the two
  // diagnostic renderings, but anchor both at its first semicolon.
  const policyCases = [
    ["good.watt", "  ;; @coverage lines >= 100%", suite],
    ["percent near byte 999.watt", "  ;; @coverage lines >= 101%", "(module)", "invalid @coverage lines >= N%"],
    ["repeat at byte 0.watt", ";; @coverage lines >= 2%\r\n  ;; @coverage lines >= 5%", suite, "duplicate coverage minimum"],
    ["mid.watt", "(; 🧭 ;) ;; @coverage lines >= 50%", "(module)", "coverage requires a standalone comment"],
  ]
  for (const [file, policy, body] of policyCases) {
    write(file, ";; π 🥝\r\n" + policy + "\r\n" + body)
    run(["disk", "put", "qa.disk", file, file])
  }
  // The compiler sees an expanded call, but the diagnostic belongs to the
  // raw comment. Its byte offset would fall inside the generated call.
  const macro = "(module\r\n  (macro $k (result i32) (i32.const 5))\r\n  (func (result i32) ($k))\r\n"
  const policy = macro + "  ;; @coverage lines >= 101%\r\n)\r\n"
  const macroStart = Buffer.byteLength(macro) + 2
  write("macro.watt", policy)
  run(["disk", "put", "qa.disk", "macro.watt", "macro.watt"])
  // An external suite can require bindings while the entry supplies every case.
  const declarations = "(interface $Gauge (func $read (param i32) (result i32)))\r\n" +
    "(test-suite $Readings (target $Gauge))\r\n"
  const declarationCases = [
    ["bindings.watt", declarations, true],
    ["empty.watt", declarations.replace(" (func $read (param i32) (result i32))", ""), true],
    ["bad-member.watt", declarations.replace("param i32", "param invalid"), false],
    ["empty-bench.watt", declarations.replace("test-suite", "benchmark-suite"), false],
  ]
  for (const [file, text, valid] of declarationCases) {
    write(file, text)
    run(["disk", "put", "qa.disk", file, file])
    run(["check", file], valid ? 0 : 2)
  }
  // The compiler prints both byte offsets. Highlight the repeated case,
  // even when a multibyte comment precedes it on the same line.
  const repeated = [
    ";; Ω 🌖",
    "(module (distinct $T i32)",
    '  (func $read (export "read") (param i32) (result i32)',
    "    (test (args 7) (expect 7))",
    "    (; α 🧭 ;) (test (args 7) (expect 7))",
    "    local.get 0))",
    "",
  ].join("\r\n")
  const repeatedSuite = [
    ";; Ω 🌖",
    "(interface $Meter (func $read (param i32) (result i32)))",
    "(test-suite $Read (target $Meter)",
    "    (test $read (args 7) (expect 7))",
    "    (; α 🧭 ;) (test $read (args 7) (expect 7)))",
    "",
  ].join("\r\n")
  const duplicateCases = [
    ["typed.watt", repeated],
    ["plain.watt", repeated.replace(" (distinct $T i32)", "")],
    ["suite.watt", repeatedSuite],
  ]
  for (const [file, text] of duplicateCases) {
    write(file, text)
    run(["disk", "put", "qa.disk", file, file])
  }
  const before = read("qa.disk")
  const replay = "test bound.wasm --target out.wasm\n"
  assert.match(invoke(shell, 0, replay).stdout.toString(), /^PASS test_read\b/)
  for (const [command, reason] of [
    ["test bound.wasm --target wide.wasm", /missing binding target\.read/],
    ["test --disk /home mismatch.wasm --target out.wasm", /incompatible binding target\.read/],
    ["test global.wasm --target out.wasm", /failed to find function export `test_number`/],
    ["test parameter.wasm --target out.wasm", /failed to convert function `test_param` to given type/],
  ]) {
    const error = run([...shell, "--", ...command.split(" ")], 2)
    assert.match(error, reason)
    assert.doesNotMatch(error, /command trapped|wasm backtrace/i)
    assert.deepEqual(read("qa.disk"), before)
  }
  const wide = ["wide.watt", "wide.wasm", "--disk /home wide.wasm"]
    .map(file => "run " + file + "\nrun " + file + " --invoke main\n").join("")
  assert.equal(invoke(shell, 0, wide).stdout.toString(), "4294967297\n".repeat(6))
  assert.deepEqual(read("qa.disk"), before)
  // The trusted shell keeps one quoted export distinct from a name and
  // a number. Only the body of fail should produce a Wasm trap here.
  const calls = 'run --invoke "read 7" out.wasm\nrun --disk /home out.wasm read 7\n'
  assert.equal(invoke(shell, 0, calls).stdout.toString(), "42\n7\n")
  for (const [args, reason] of [
    [["src/entry.watt", "--invoke", "read 9"], /function not exported/],
    [["out.wasm"], /function not exported/],
    [["--disk", "/home", "out.wasm"], /function not exported/],
    [["out.wasm", "read"], /wrong argument count/],
    [["--disk", "/home", "out.wasm", "read", "7 8"], /invalid digit/],
  ]) {
    const error = run([...shell, "--", "run", ...args], 2)
    assert.match(error, reason)
    assert.doesNotMatch(error, /command trapped|wasm backtrace/i)
    assert.deepEqual(read("qa.disk"), before)
  }
  const trap = run([...shell, "--", "run", "out.wasm", "fail"], 2)
  assert.match(trap, /command trapped/)
  assert.match(trap, /unreachable/)
  assert.deepEqual(read("qa.disk"), before)

  const checks = declarationCases.map(([file]) => "query " + file + "\n").join("")
  const responses = invoke(shell, 0, "check bindings.watt\ncheck empty.watt\n" + checks)
    .stdout.toString().trim().split("\n").map(line => JSON.parse(line))
  assert.equal(responses.length, declarationCases.length)
  for (const [i, [file, , valid]] of declarationCases.entries()) {
    assert.equal(responses[i].file, file)
    assert.equal(responses[i].diagnostics.some(d => d.code === "INVALID_SOURCE"), !valid, file)
  }
  // Accepting a declaration for checking must not publish a zero-case suite.
  run([...shell, "--", "test", "bindings.watt", "--emit-wasm", "-o", "out.wasm"], 2)
  assert.ok(read("qa.disk").equals(before), "declaration checks or failed emission changed the disk")
  // Compare each spelling to its own native digest. The identifier binding
  // is the same, but the implementation digest preserves the source tokens.
  const names = ["decl.watt", "use.watt", "nul.watt"]
  const reports = names.map(name => JSON.parse(invoke(["review", name], 0).stdout))
  const commands = names.map(name => "review " + name + "\n").join("")
  const output = invoke(shell, 0, commands).stdout.toString().trim().split("\n")
  assert.deepEqual(output.map(line => JSON.parse(line)), reports)
  assert.ok(read("qa.disk").equals(before), "review changed the saved disk")
  assert.match(run(["review", "wrong.watt"], 2), /interface/)
  for (const [file] of invalidNames) {
    assert.match(run(["review", file], 2), /identifier/)
    assert.match(run([...shell, "--", "review", file], 2), /named suite/)
    assert.deepEqual(read("qa.disk"), before)
  }
  // The scratch output is also named out.wasm. A check must never publish it.
  run(shell, 0, "check src/entry.watt\ncheck src/case.watt\ncheck --root src src/case.watt\n")
  assert.ok(read("qa.disk").equals(before), "check changed the saved disk")
  for (const [command, diagnostic] of [
    ["review wrong.watt", /interface/],
    ["check src/bad.watt --root src", /bad\.watt/],
    ["check --root src src-other/case.watt", /outside.*root/],
    ["build src/case.watt -o out.wasm", /case\.watt/],
  ]) {
    const err = run([...shell, "--", ...command.split(" ")], 2)
    assert.match(err, diagnostic)
    assert.doesNotMatch(err, /wasm backtrace|command trapped/i)
    assert.ok(read("qa.disk").equals(before), command)
  }
  const queries = policyCases.map(([file]) => "query " + JSON.stringify(file) + "\n").join("")
  const duplicateQueries = duplicateCases.map(([file]) => "query " + file + "\n").join("")
  const snapshots = invoke(shell, 0, queries + duplicateQueries + "query macro.watt\n").stdout
    .toString().trim().split("\n").map(line => JSON.parse(line))
  assert.equal(snapshots.length, policyCases.length + duplicateCases.length + 1)
  for (const [i, [file, text]] of duplicateCases.entries()) {
    const bytes = Buffer.from(text)
    const start = bytes.lastIndexOf("(test ")
    const previous = bytes.indexOf("(test ")
    const guest = snapshots[policyCases.length + i]
    const native = JSON.parse(invoke(["query", file], 0).stdout)
    for (const report of [guest, native]) {
      const issue = report.diagnostics.find(d => d.code === "INVALID_SOURCE")
      assert.equal(issue?.file, file)
      assert.deepEqual(issue.span, { line: 5, column: 15, start, end: start + 1 }, file)
      if (report === guest || file === "typed.watt") {
        assert.ok(issue.message.includes("duplicate case at byte " + start), issue.message)
        assert.ok(issue.message.includes("previous case at byte " + previous), issue.message)
      }
    }
  }
  for (const [i, [file, , , reason]] of policyCases.entries()) {
    const guest = snapshots[i].diagnostics
    const native = JSON.parse(invoke(["query", file], 0).stdout).diagnostics
    run(["check", file], reason ? 2 : 0)
    if (!reason) {
      assert.deepEqual(native, [])
      assert.deepEqual(guest, [])
      continue
    }
    const source = read(file).toString()
    const prefix = source.slice(0, source.lastIndexOf(";; @coverage"))
    const lines = prefix.split("\r\n")
    const start = Buffer.byteLength(prefix)
    const span = { line: lines.length, column: [...lines.at(-1)].length + 1, start, end: start + 1 }
    for (const report of [native, guest]) {
      const error = report.find(d => d.code === "INVALID_SOURCE")
      assert.deepEqual(error?.span, span, file)
    }
    assert.equal(guest.find(d => d.code === "INVALID_SOURCE").message, `${file}: ${reason} at byte ${start}`)
  }
  for (const snapshot of [
    JSON.parse(invoke(["query", "macro.watt"], 0).stdout),
    JSON.parse(invoke(["query", "draft.watt", "--stdin"], 0, policy).stdout),
    snapshots.at(-1),
  ]) {
    const error = snapshot.diagnostics.find(d => d.code === "INVALID_SOURCE")
    assert.deepEqual(error?.span, { line: 4, column: 3, start: macroStart, end: macroStart + 1 })
    assert.ok(!error.related)
  }
  assert.ok(read("qa.disk").equals(before), "query changed the saved disk")

  // Reports check declarations without asking for a production module.
  const reportsForSuite = ["doc", "lint"].map(verb => [verb, "src/case.watt", "--root", "src", "--json"])
  const checked = invoke(shell, 0, reportsForSuite.map(args => args.join(" ") + "\n").join(""))
    .stdout.toString().trim().split("\n").map(line => JSON.parse(line))
  assert.equal(checked.length, reportsForSuite.length)
  for (const [i, args] of reportsForSuite.entries()) {
    const native = JSON.parse(invoke(args, 0).stdout)
    assert.deepEqual(native.diagnostics, [])
    assert.deepEqual(checked[i].diagnostics, [])
    assert.deepEqual(checked[i].symbols, native.symbols)
    const invalid = [args[0], "src/bad.watt", "--json"]
    for (const prefix of [[], [...shell, "--"]]) {
      const report = JSON.parse(invoke([...prefix, ...invalid], 1).stdout)
      const issue = report.diagnostics.find(d => d.code === "INVALID_SOURCE")
      assert.equal(issue.file, "src/bad.watt")
      assert.equal(issue.span.line, 3)
    }
  }
  assert.deepEqual(read("qa.disk"), before)

  // Standalone suites are checkable without being production build inputs.
  // The doc edit alone must not make an invalid test acceptable.
  const formatted = suite.replace(" (func $read", "\n  ;; @returns {i32} Reading.\n  (func $read")
  const original = formatted.replace("\n", "   \n")
  const invalid = original.replace("expect 7", "expect 7.5")
  const duplicate = "(module\n  (macro $k (result i32) (i32.const 5))\n  (macro $k (result i32) (i32.const 6))\n" +
    "  ;; @returns {i32} Reading.\n  (func $read (result i32) ($k)))\n"
  for (const [file, text, base] of [
    ["edit", original, formatted], ["invalid", invalid, invalid], ["duplicate", duplicate, duplicate],
  ]) {
    write(file + ".watt", text)
    write(file + ".json", JSON.stringify({
      revision: createHash("sha256").update(base).digest("hex"),
      edits: [{ id: "read/doc/returns", old: "Reading.", value: "Sample." }],
    }))
    run(["disk", "put", "qa.disk", "src/" + file + ".watt", file + ".watt"])
    run(["disk", "put", "qa.disk", file + ".json", file + ".json"])
  }
  const saved = file => invoke(["disk", "cat", "qa.disk", file], 0).stdout
  run([...shell, "--", "fmt", "--root", "src", "src/edit.watt", "--write"])
  assert.deepEqual(saved("src/edit.watt"), Buffer.from(formatted))
  invoke([...shell, "--", "patch", "src/edit.watt", "edit.json", "--write"], 0)
  assert.deepEqual(saved("src/edit.watt"), Buffer.from(formatted.replace("Reading.", "Sample.")))
  assert.deepEqual(saved("out.wasm"), read("out.wasm"))
  const after = read("qa.disk")
  for (const command of [
    ["fmt", "--root", "src", "src/invalid.watt", "--write"],
    ["patch", "src/invalid.watt", "invalid.json", "--write"],
  ]) {
    const error = run([...shell, "--", ...command], 2)
    assert.match(error, /src\/invalid\.watt: compiler: .* near byte \d+/)
    assert.doesNotMatch(error, /command trapped|wasm backtrace/i)
    assert.deepEqual(read("qa.disk"), after)
  }
  const error = run([...shell, "--", "patch", "src/duplicate.watt", "duplicate.json", "--write"], 2)
  const second = Buffer.byteLength(duplicate.slice(0, duplicate.lastIndexOf("$k (result")))
  assert.ok(error.includes(`invalid patch: src/duplicate.watt: duplicate macro near byte ${second}`), error)
  assert.doesNotMatch(error, /command trapped|wasm backtrace/i)
  assert.deepEqual(read("qa.disk"), after)
  // Keep the positional build form, but never treat a missing value or
  // the next option as a destination. Seed both names on the real disk.
  for (const path of ["-o", "--json"]) run(["disk", "put", "qa.disk", path, "case.watt"])
  const protectedDisk = read("qa.disk")
  for (const args of [
    ["build", "wide.watt", "-o"],
    ["build", "wide.watt", "-o", "--json"],
    ["profile", "wide.wasm", "--report", "--typo.json"],
    ["profile", "wide.wasm", "--pprof", "--typo.pb"],
  ]) {
    assert.match(run([...shell, "--", ...args], 2), /usage/i)
    assert.deepEqual(read("qa.disk"), protectedDisk)
  }
  run(shell, 0, "build wide.watt reference.wasm\nbuild wide.watt ./-o\nbuild wide.watt -o ./--json\n")
  const reference = saved("reference.wasm")
  assert.ok(WebAssembly.validate(reference))
  for (const path of ["-o", "--json"]) {
    assert.deepEqual(saved(path), reference)
  }
  console.log("WATTLE checks suites without publishing them or accepting them as builds.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
