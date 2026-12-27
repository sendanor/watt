// WATT=... node scripts/check-cr-macro.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5)
const dir = mkdtempSync(join(tmpdir(), "watt-cr-macro-"))

function run(args, input, status = 0) {
  const r = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, input, encoding: "utf8", timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, status, args.join(" ") + "\n" + r.stderr)
  if (status && args.includes("--json")) assert.equal(r.stdout, "", args.join(" "))
  return status ? r.stderr : r.stdout
}

function source(ending, call) {
  return [
    "(module ;; λ 🌍",
    "  (macro $seven (result i32)",
    "    (i32.const 7))",
    "  (func (result i32) (" + call + ")))",
    "",
  ].join(ending)
}

try {
  // The byte span and the human-readable diagnostic refer to the same source.
  const broken = source("\r", "call $gone")
  const file = "broken.watt"
  writeFileSync(join(dir, file), broken)
  const start = Buffer.from(broken).indexOf("$gone")
  const { diagnostics: [problem] } = JSON.parse(run(["query", file]))
  assert.equal(problem.code, "INVALID_SOURCE")
  assert.deepEqual(problem.span, { line: 4, column: 28, start, end: start + 1 })
  for (const message of [problem.message, run(["check", file], undefined, 2)]) {
    assert.match(message, /unknown func/)
    assert.match(message, /:4:28\b/)
    assert.match(message, /4 \| .*call \$gone/)
  }

  // Blanking a multiline definition must not move any following declaration.
  const files = []
  const commands = []
  const native = []
  for (const [name, ending] of Object.entries({ lf: "\n", crlf: "\r\n", cr: "\r" })) {
    const path = name + ".watt"
    files.push(path)
    writeFileSync(join(dir, path), source(ending, "$seven"))
    const args = ["expand", path, "--json"]
    commands.push(args.join(" "))
    const report = JSON.parse(run(args))
    assert.match(report.text.split(/\r\n|[\r\n]/)[3], /^  \(func .*call /, path)
    assert.equal(report.origins[1].site.line, 4)
    assert.equal(report.origins[1].definition.line, 2)
    native.push(report)
  }

  // Quoting or escaping an existing name must not let a helper capture it.
  for (const [label, id] of Object.entries({
    bare: "$__watt_0", quoted: '$"__watt_0"', escaped: '$"__watt_\\30"',
  })) {
    const path = label + ".watt"
    const source = [
      "(module",
      "  (macro $two (result i32) (i32.const 2))",
      "  (func " + id + " (result i32) (i32.const 10))",
      '  (func (export "probe") (result i32) (i32.add (call ' + id + ") ($two))))",
    ].join("\r\n")
    writeFileSync(join(dir, path), source)
    files.push(path)
    commands.push("expand " + path + " --json")
    native.push(JSON.parse(run(["expand", path, "--json"])))
    run(["build", path, "-o", "probe.wasm"])
    const module = new WebAssembly.Module(readFileSync(join(dir, "probe.wasm")))
    assert.equal(new WebAssembly.Instance(module).exports.probe(), 12, path)
  }

  // A reference alone also reserves its name. Otherwise a missing export
  // silently binds to the macro implementation and becomes callable.
  const missing = "missing.watt"
  writeFileSync(join(dir, missing), [
    "(module",
    "  (macro $two (result i32) (i32.const 2))",
    '  (func (export "probe") (result i32) ($two))',
    '  (export "other" (func $"__watt_\\30")))',
  ].join("\r\n"))
  files.push(missing)
  assert.match(run(["expand", missing, "--json"], undefined, 2), /unknown func/)
  const prior = readFileSync(join(dir, "probe.wasm"))
  run(["build", missing, "-o", "probe.wasm"], undefined, 2)
  assert.deepEqual(readFileSync(join(dir, "probe.wasm")), prior)

  // Stage references use the same WAT names as ordinary calls. Exercise
  // both directions of the binding in the public example.
  const stages = readFileSync(join(import.meta.dirname, "../examples/source/pipeline.watt"), "utf8")
    .replace("(filter $positive)", '(filter $"positive")')
    .replace("(map $square)", '(map $"squa\\72e")')
    .replace("(func $add ", '(func $"add" ')
  writeFileSync(join(dir, "stages.watt"), stages)
  writeFileSync(join(dir, "wrong.watt"), stages.replace('$"positive"', '$"Positive"'))
  // The compiler checks semantic declarations before accepting a local
  // name. A plain function type and noncanonical slot names stay free.
  const types = [
    '(alias $"a\\63c" i32)', "(alias $index i32)", "(distinct $x i32)",
    "(distinct $k0 i32)", "(alias $v1 i32)", '(alias $"_ac\\63" i32)',
    "(distinct $__x i32)", "(alias $__k1 i32)",
    "(record $___acc (field $first i32))", "(interface $____acc (func $read (result i32)))",
    "(generic $_____acc (param $T scalar) (record $_____acc (field $f $T)))",
    "(specialize $______acc $_____acc i32)", "(type $_______acc (func))",
    "(alias $_______k01 i32)", "(alias $_______v3 i32)", "(alias $_______accidental i32)",
  ]
  const typed = stages.replaceAll("$positive", "$positive$acc")
    .replace('$"positive"', '$"positive$acc"')
    .replace("(module", "(module\n  " + types.join("\n  "))
  writeFileSync(join(dir, "types.watt"), typed)
  // The x in a previously decoded name is outside the one-digit index.
  const adjacent = '(alias $"box" i32) (distinct $"k0" i32)'
  writeFileSync(join(dir, "adjacent.watt"), stages.replace("(module", "(module " + adjacent))
  files.push("stages.watt", "wrong.watt", "types.watt", "adjacent.watt")
  function checkPipeline(file, flags) {
    const args = ["expand", file, "--json", ...flags]
    commands.push(args.join(" "))
    const report = JSON.parse(run(args))
    native.push(report)
    writeFileSync(join(dir, "expanded.watt"), report.text)
    run(["build", "expanded.watt", "-o", "stages.wasm"])
    const module = new WebAssembly.Module(readFileSync(join(dir, "stages.wasm")))
    assert.equal(new WebAssembly.Instance(module).exports.main(), 10)
    return report.text
  }
  for (const flags of [[], ["--unfused"]]) {
    const plain = checkPipeline("stages.watt", flags)
    const names = flags.length ? ["acc", "k0", "v0", "k1", "v1", "k2", "v2"] : ["acc", "index", "x"]
    assert.ok(plain.includes(names.map(name => "(local $" + name + " i32)").join(" ")))
    // Keep both builds on the typed compiler. The native WAT assembler
    // uses a different, equally valid encoding of the type section.
    writeFileSync(join(dir, "control.watt"), plain.replace("(module", "(module (alias $Other i32)"))
    run(["build", "control.watt", "-o", "control.wasm"])
    const expected = readFileSync(join(dir, "control.wasm"))
    const renamed = checkPipeline("types.watt", flags)
    assert.ok(renamed.includes(names.map(name => "(local $_______" + name + " i32)").join(" ")))
    assert.ok(renamed.includes('(call $"positive$acc" '))
    assert.deepEqual(readFileSync(join(dir, "stages.wasm")), expected)
    assert.match(run(["expand", "wrong.watt", "--json", ...flags], undefined, 2), /unknown pipeline stage/)
  }

  const adjacentReport = checkPipeline("adjacent.watt", ["--unfused"])
  assert.ok(adjacentReport.includes("(local $_k0 i32)"))

  // A block result belongs to the stage body. Its signature is valid but
  // this control flow still falls outside the fusion whitelist.
  const square = "local.get 0 local.get 0 i32.mul"
  const block = "block (result i32) " + square
  for (const [file, body] of [["flat.watt", block + " end"], ["folded.watt", "(" + block + ")"]]) {
    files.push(file)
    writeFileSync(join(dir, file), stages.replace(square, body))
    assert.match(run(["expand", file], undefined, 2), /UNSAFE_FUSION/)
    checkPipeline(file, ["--unfused"])
  }

  // Resolve the entry call and both forward calls after decoding the IDs.
  // The earlier case-sensitive decoy would yield 42 instead of 16.
  writeFileSync(join(dir, "forward.watt"), [
    "(module ;; λ",
    '  (macro $"n\\65t" (result i32) (i32.sub ($price) ($"f\\65e")))',
    "  (macro $Price (result i32) (i32.const 45))",
    '  (macro $"price" (result i32) (i32.const 19))',
    "  (macro $fee (result i32) (i32.const 3))",
    '  (func (export "probe") (result i32) ($"net")))',
  ].join("\r\n"))
  files.push("forward.watt", "duplicate.watt")
  commands.push("expand forward.watt --json")
  native.push(JSON.parse(run(["expand", "forward.watt", "--json"])))
  run(["build", "forward.watt", "-o", "forward.wasm"])
  const forward = new WebAssembly.Module(readFileSync(join(dir, "forward.wasm")))
  assert.equal(new WebAssembly.Instance(forward).exports.probe(), 16)

  writeFileSync(join(dir, "duplicate.watt"), [
    "(module",
    "  (macro $net (result i32) (i32.const 1))",
    '  (macro $"n\\65t" (result i32) (i32.const 2))',
    '  (func (export "probe") (result i32) ($net)))',
  ].join("\r\n"))
  assert.match(run(["expand", "duplicate.watt", "--json"], undefined, 2), /duplicate macro/)

  // Both names contain a NUL. Keep the suffix significant, and resolve
  // repeated calls through the decoded Unicode spelling.
  writeFileSync(join(dir, "names.watt"), [
    "(module",
    '  (macro $"λ\\00a" (result i32) (i32.const 5))',
    '  (macro $"λ\\00b" (result i32) (i32.const 8))',
    '  (func (export "probe") (result i32)',
    '    (i32.add ($"λ\\00a") (i32.add ($"λ\\00b") ($"\\ce\\bb\\00a")))))',
  ].join("\r\n"))
  files.push("names.watt")
  commands.push("expand names.watt --json")
  native.push(JSON.parse(run(["expand", "names.watt", "--json"])))
  run(["build", "names.watt", "--no-cache", "-o", "names.wasm"])
  const saved = readFileSync(join(dir, "names.wasm"))
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(saved)).exports.probe(), 18)

  // A bad definition must fail before lowering erases the original name,
  // even when an equally malformed call would match its exact bytes.
  const rejected = []
  const beforeName = "(module\r\n  (; 🌊 ;) (macro "
  function rejectName(id, body = "(" + id + ")") {
    const file = "bad-id-" + rejected.length + ".watt"
    writeFileSync(join(dir, file), beforeName + id + " (result i32) (i32.const 42))\n" +
      '  (func (export "probe") (result i32) ' + body + "))")
    files.push(file)
    const args = ["expand", file, "--json"]
    assert.ok(run(args, undefined, 2).trim())
    run(["build", file, "--no-cache", "-o", "names.wasm"], undefined, 2)
    assert.deepEqual(readFileSync(join(dir, "names.wasm")), saved)
    rejected.push(args)
  }
  for (const id of ["$", '$""', '$"\\ff"', '$"\\c2"', '$"p\\q"']) rejectName(id)
  rejectName('$"\\ff"', "(i32.const 42)") // Unused definition.

  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  run(["disk", "create", "qa.disk", ...modules, ...files])
  const disk = join(dir, "qa.disk")
  const before = readFileSync(disk)
  // Query also checks that the original, unused name remains selectable
  // as a diagnostic after the failed expansion.
  const unused = rejected.at(-1)[1]
  const output = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"],
    [...commands, "query " + unused, "exit", ""].join("\n"))
  const replies = output.trimEnd().split("\n").map(line => JSON.parse(line))
  const nameAt = Buffer.byteLength(beforeName)
  for (const report of [JSON.parse(run(["query", unused])), replies.pop()]) {
    const invalid = report.diagnostics.find(d => d.code === "INVALID_SOURCE")
    assert.deepEqual(invalid?.span, {
      line: 2, column: [...beforeName.split("\n")[1]].length + 1, start: nameAt, end: nameAt + 1,
    })
  }
  assert.deepEqual(replies, native)
  const rejection = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--",
    "expand", missing, "--json"], undefined, 2)
  assert.match(rejection, /unknown function/)
  assert.doesNotMatch(rejection, /command trapped|wasm backtrace/i)
  assert.match(run(["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--",
    "expand", "wrong.watt", "--json"], undefined, 2), /Invalid i32 pipeline/)
  assert.match(run(["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--",
    "expand", "flat.watt"], undefined, 2), /UNSAFE_FUSION/)
  assert.match(run(["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--",
    "expand", "duplicate.watt", "--json"], undefined, 2), /duplicate macro/)
  for (const args of rejected) {
    const error = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", ...args], undefined, 2)
    assert.ok(error.trim())
    assert.doesNotMatch(error, /command trapped|wasm backtrace/i)
  }
  assert.deepEqual(readFileSync(disk), before)
  console.log("Macro locations, private helpers and pipeline stage bindings verified.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
