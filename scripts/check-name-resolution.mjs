// Run with Node.js 24 and a matching host from cargo build --locked.
// Keep the default compiler fuel budget on both paths.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"
import { copyBootstrap } from "./compat-bootstrap.mjs"

const root = resolve(import.meta.dirname, "..")
const watt = resolve(process.env.WATT || join(root, "target/debug/watt"))
const work = mkdtempSync(join(tmpdir(), "watt-resolution-"))
const failures = []
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(work, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}

function invoke(args, settings = {}, status = 0) {
  const result = spawnSync(watt, args, {
    cwd: work, env: { ...defaultHostEnv, ...settings }, timeout: 60000,
  })
  if (result.error) throw result.error
  assert.equal(result.status, status, args.join(" ") + "\n" + result.stderr)
  return status ? result.stderr.toString() : result.stdout
}

function run(...args) {
  return invoke(args)
}

function prepare() {
  if (!copyBootstrap(root, watt, work)) {
    for (const [name, output] of [["compiler", "seed"], ["shell", "watt"]]) {
      const file = name + ".watt"
      copyFileSync(join(root, "bootstrap", file), join(work, file))
      run("build", file, "-o", output + ".wasm")
    }
    for (const [seed, output] of [["seed", "c2"], ["c2", "compiler"]]) {
      run("run", "--wasi", "--root", ".", seed + ".wasm", "--",
          "build", "compiler.watt", "-o", output + ".wasm")
    }
    assert.deepEqual(readFileSync(join(work, "c2.wasm")), readFileSync(join(work, "compiler.wasm")))
  }
  run("disk", "create", "qa.disk", "compiler.wasm", "watt.wasm")
}

function source(kind, count, uses, target) {
  // Keep the CLI on the typed guest path and all four inputs the same size.
  const names = ["$old0", ...Array.from({ length: count - 2 }, (_, i) => "$f" + (100 + i)), "$new0"]
  const declarations = names.map(name => kind === "func"
    ? `(func ${name})\n` : `(global ${name} i32 (i32.const 5))\n`)
  const operand = String(target).padStart(5)
  const use = kind === "func" ? `call ${operand}\n` : `global.get ${operand} drop\n`
  return ";; Name resolution\n;; @copyright 2026 Sendanor <info@sendanor.fi>\n;; @license MIT\n" +
    "(module (distinct $T i32)\n" + declarations.join("") +
    '(func (export "probe") (result i32)\n' + use.repeat(uses) + "i32.const 7))\n"
}

function compile(label, guest, output, reference, expected = 7) {
  try {
    let bytes
    if (guest) {
      run("run", "--shell", "--disk", "qa.disk", "watt.wasm", "--",
          "--compiler", "compiler.wasm", "build", "case.watt", output)
      bytes = run("disk", "cat", "qa.disk", output)
    } else {
      run("build", "case.watt", "-o", output)
      bytes = readFileSync(join(work, output))
    }
    const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes))
    assert.equal(instance.exports.probe(), expected)
    if (reference) assert(bytes.equals(reference), "different Wasm for the same target")
    console.log("PASS", label, bytes.length, "bytes, probe() =", expected)
    return bytes
  } catch (error) {
    // An early-name failure must not hide the late-name and index controls.
    failures.push(label)
    console.error("FAIL", label, error.message)
  }
}

function exercise(kind, count, uses) {
  const size = source(kind, count, uses, 0).length
  console.log(kind, count, "declarations,", uses, "references,", size, "source bytes")
  for (const [index, name] of [[0, "$old0"], [count - 1, "$new0"]]) {
    let reference
    for (const target of [index, name]) {
      const text = source(kind, count, uses, target)
      assert.equal(Buffer.byteLength(text), size)
      writeFileSync(join(work, "case.watt"), text)
      run("disk", "put", "qa.disk", "case.watt", "case.watt")
      for (const guest of [false, true]) {
        const label = [kind, count, target, guest ? "WATTLE" : "CLI"].join("/")
        const bytes = compile(label, guest, kind + "-" + count + "-" + target + ".wasm", reference)
        reference ??= bytes
      }
    }
  }
}

// Model a coverage build with a large data section, per-site counters,
// repeated calls to different targets and an inline test in the entry.
// Only the spelling of references varies between the five test builds.
const mixedSum = 2_027_006

function mixedProgram(namedCalls, namedGlobals, options = {}) {
  const { withTest = true, before, after, segments = 960 } = options
  const test = `(test (args) (expect ${mixedSum}))`
  const functions = Array.from({ length: 1200 }, (_, i) => "$step" + String(i).padStart(4, "0"))
  const fields = Array.from({ length: 344 }, (_, i) => "$field" + i)
  const lines = [
    ";; @copyright 2026 Sendanor <info@sendanor.fi>",
    ";; @license MIT",
    "(module (distinct $T i32) (memory 4)",
    ...fields.map((name, i) => `(global ${name} (mut i32) (i32.const ${i}))`),
    ...functions.map((name, i) =>
      `(func ${name} (param i32) (result i32) local.get 0 i32.const ${i} i32.add)`),
    ...(before ? [before] : []),
    '(func $probe (export "probe") (result i32)',
    withTest ? test : " ".repeat(test.length),
    "i32.const 0",
  ]
  // Each helper adds its own index. Globals start with their index and
  // the first 161 writes restore that value, so the sum is deterministic.
  for (let i = 0; i < 2231; i++) {
    const f = 640 + i % 432
    const g = i % 186
    const field = namedGlobals ? fields[g] : g
    lines.push(`call ${namedCalls ? functions[f] : f}`)
    if (i < 161) lines.push(`i32.const ${g} global.set ${field}`)
    else if (i < 1602) lines.push(`global.get ${field} i32.add`)
    // Separate byte ranges hold counters, visited flags and read-only data.
    lines.push(`i32.const ${i} i32.const ${i} i32.const ${i} i32.load8_u`)
    lines.push("i32.add i32.const 255 i32.and i32.store8")
    lines.push(`i32.const ${i} i32.const 1 i32.store8 offset=4096`)
  }
  lines.push(")")
  for (let i = 0; i < segments; i++) {
    lines.push(`(data (i32.const ${8192 + i * 64}) "${"a".repeat(64)}")`)
  }
  if (after) lines.push(after)
  return lines.join("\n") + "\n)\n"
}

function exerciseMixed() {
  const indices = mixedProgram(false, false)
  const named = mixedProgram(true, true)
  let reference
  for (const [variant, text] of [
    ["indices", indices],
    ["padded", indices.padEnd(named.length)],
    ["globals", mixedProgram(false, true)],
    ["calls", mixedProgram(true, false)],
    ["named", named],
    ["no-test", mixedProgram(true, true, { withTest: false })],
  ]) {
    writeFileSync(join(work, "case.watt"), text)
    run("disk", "put", "qa.disk", "case.watt", "case.watt")
    for (const guest of [false, true]) {
      const label = `mixed/${variant}/${guest ? "WATTLE" : "CLI"}`
      const bytes = compile(label, guest, `mixed-${variant}.wasm`, reference, mixedSum)
      reference ??= bytes
    }
  }
}

// Late case location costs remain unmeasured. See BACKLOG.md WATT-013.
function exerciseLocations() {
  const tests = Array.from({ length: 47 }, (_, i) => `(test (args ${i}) (expect ${i}))`)
  const block = tests.join("\n")
  const blank = block.replace(/[^\n]/g, " ")
  let reference
  let size
  for (const target of ["early", "later"]) {
    // Swap tests with equal-sized whitespace. Keep instructions, data,
    // declared functions and the line count identical in both modules.
    const identity = name =>
      `(func $${name} (export "${name}") (param i32) (result i32)\n` +
      (target === name ? block : blank) + "\nlocal.get 0)"
    const text = mixedProgram(true, true, {
      withTest: false, before: identity("early"), after: identity("later"), segments: 1280,
    })
    size ??= Buffer.byteLength(text)
    assert.equal(Buffer.byteLength(text), size)
    writeFileSync(join(work, "case.watt"), text)
    run("disk", "put", "qa.disk", "case.watt", "case.watt")
    for (const guest of [false, true]) {
      const label = `locations/${target}/${guest ? "WATTLE" : "CLI"}`
      const bytes = compile(label, guest, `locations-${target}.wasm`, reference, mixedSum)
      reference ??= bytes
    }
    // A previous layout has the same result bytes. Replace it with a
    // sentinel so a skipped write cannot look like a second good build.
    // Wasmtime 48 exposed the extra per-slot call on the late layout.
    const sentinel = Buffer.from("keep the last good output")
    writeFileSync(join(work, "bounded.wasm"), sentinel)
    const reason = invoke(["build", "case.watt", "-o", "bounded.wasm"],
                          { WATT_COMPILER_FUEL: "1" }, 2)
    assert.match(reason, /all fuel consumed/)
    assert.deepEqual(readFileSync(join(work, "bounded.wasm")), sentinel)
    // Keep both layouts and the original allowance on every engine.
    const bounded = spawnSync(watt, ["build", "case.watt", "-o", "bounded.wasm"], {
      cwd: work, timeout: 60000, env: { ...defaultHostEnv, WATT_COMPILER_FUEL: "480000000" },
    })
    if (bounded.error) throw bounded.error
    assert.equal(bounded.status, 0, bounded.stderr.toString())
    assert.deepEqual(readFileSync(join(work, "bounded.wasm")), reference)
    // A build that skips test metadata must not mask a broken --cases path.
    const label = `locations/${target}/cases`
    try {
      run("run", "--wasi", "--root", ".", "compiler.wasm", "--", "test", "--emit-wasm",
          "case.watt", "-o", "suite.wasm", "--module", "module.wasm", "--cases", "cases.json")
      assert(readFileSync(join(work, "module.wasm")).equals(reference))
      const cases = JSON.parse(readFileSync(join(work, "cases.json"), "utf8"))
      assert.equal(cases.length, tests.length)
      // The generated text is ASCII, so string indices are byte offsets.
      let start = text.indexOf(block)
      const firstLine = text.slice(0, start).split("\n").length
      for (const [i, test] of tests.entries()) {
        assert.equal(cases[i].target, target)
        assert.deepEqual(cases[i].span, { line: firstLine + i, column: 1, start, end: start + test.length })
        start += test.length + 1
      }
      console.log("PASS", label, cases.length, "source spans")
    } catch (error) {
      failures.push(label)
      console.error("FAIL", label, error.message)
    }
  }
}

// Exercise the documented suite boundary with explicit labels. Unlike the
// 47 anonymous cases above, each label needs a distinct export and case ID.
function exerciseNamedCases() {
  const limit = 1024
  const label = i => "sample_" + String(i).padStart(4, "0")
  const test = i => `(test $${label(i)} (args ${i}) (expect ${i}))`
  const tests = Array.from({ length: limit }, (_, i) => test(i))
  const after = '(func $later (export "later") (param i32) (result i32)\n' +
    tests.join("\n") + "\nlocal.get 0)"
  const text = mixedProgram(true, true, { withTest: false, after, segments: 382 })
  const input = join(work, "case.watt")
  const load = source => {
    const padded = source.padEnd(593210)
    assert.equal(Buffer.byteLength(padded), 593210)
    writeFileSync(input, padded)
    run("disk", "put", "qa.disk", "case.watt", "case.watt")
  }
  const read = path => readFileSync(join(work, path))
  const disk = path => run("disk", "cat", "qa.disk", path)
  const cli = ["build", "case.watt", "-o", "named.wasm"]
  const shell = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", "--compiler", "compiler.wasm"]
  const guest = [...shell, "build", "case.watt", "named.wasm"]
  const emit = [...shell, "test", "--emit-wasm", "case.watt", "-o", "named-suite.wasm"]
  const extract = ["run", "--wasi", "--root", ".", "compiler.wasm", "--", "test", "--emit-wasm",
    "case.watt", "-o", "named-suite.wasm", "--module", "named-module.wasm", "--cases", "named.json"]

  load(text)
  run(...cli)
  const production = read("named.wasm")
  run(...guest)
  assert.deepEqual(disk("named.wasm"), production)
  invoke(cli, { WATT_COMPILER_FUEL: "500000000" })
  assert.deepEqual(read("named.wasm"), production)
  run(...extract)
  assert.deepEqual(read("named-module.wasm"), production)
  run(...emit)
  const suite = read("named-suite.wasm")
  assert.deepEqual(disk("named-suite.wasm"), suite)
  const target = new WebAssembly.Instance(new WebAssembly.Module(production)).exports
  assert.equal(target.probe(), mixedSum)
  const checks = new WebAssembly.Instance(new WebAssembly.Module(suite), { target }).exports
  const cases = JSON.parse(read("named.json"))
  assert.equal(cases.length, limit)
  assert.equal(Object.keys(checks).length, limit)
  let start = text.indexOf(tests[0])
  const firstLine = text.slice(0, start).split("\n").length
  for (const [i, entry] of cases.entries()) {
    const id = "test_later@" + label(i)
    assert.equal(entry.id, id)
    assert.equal(entry.export, id)
    assert.equal(entry.target, "later")
    assert.deepEqual(entry.args, [i])
    assert.equal(entry.expect, i)
    const end = start + tests[i].length
    assert.deepEqual(entry.span, { line: firstLine + i, column: 1, start, end })
    assert.equal(checks[id](), 1, id)
    start = end + 1
  }
  console.log("PASS named cases", limit, "spans and exports,", production.length, "production bytes")

  // Change a production instruction so an accidental replacement is observable.
  const changed = text.replace("local.get 0)\n)\n", "i32.const 0)\n)\n")
  assert.notEqual(changed, text)
  load(changed)
  for (const args of [cli, guest]) {
    assert.match(invoke(args, { WATT_COMPILER_FUEL: "1000" }, 2), /fuel/i)
  }
  assert.deepEqual(read("named.wasm"), production)
  assert.deepEqual(disk("named.wasm"), production)
  // The extra case must hit the suite limit, not the source or fuel budget.
  load(changed.replace(tests.at(-1), tests.at(-1) + "\n" + test(limit)))
  for (const args of [cli, guest, emit]) {
    const error = invoke(args, {}, 2)
    assert.match(error, /capacity|test limit|case limit/i)
    assert.doesNotMatch(error, /fuel|source bytes|tokens/i)
  }
  assert.deepEqual(read("named.wasm"), production)
  assert.deepEqual(disk("named.wasm"), production)
  assert.deepEqual(disk("named-suite.wasm"), suite)
  console.log("PASS named cases, exhausted fuel and first excess case preserve previous outputs")
}

// Keep the source small enough to isolate the export table from fuel limits.
function exerciseCaseGrant(limit) {
  const settings = { WATT_TEST_CASES: String(limit) }
  const test = i => `(test $t${i} (args ${i}) (expect ${i}))`
  const header = ";; @copyright 2026 Sendanor <info@sendanor.fi>\n;; @license MIT\n" +
    '(module (distinct $T i32) (func $id (export "id") (param i32) (result i32)\n'
  const prefix = header + Array.from({ length: limit }, (_, i) => test(i)).join("\n") + "\n"
  const load = body => {
    writeFileSync(join(work, "grant.watt"), prefix + body + "))\n")
    run("disk", "put", "qa.disk", "grant.watt", "grant.watt")
  }
  const cli = ["build", "grant.watt", "-o", "grant.wasm"]
  const emit = ["test", "--emit-wasm", "grant.watt", "-o", "checks.wasm"]
  const direct = ["run", "--wasi", "--root", ".", "compiler.wasm", "--", ...emit,
    "--module", "target.wasm", "--cases", "checks.json"]
  const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", ...emit]
  const read = path => readFileSync(join(work, path))
  const diskSuite = () => run("disk", "cat", "qa.disk", "checks.wasm")
  load("local.get 0")
  for (const args of [cli, direct, guest]) invoke(args, settings)
  const production = read("grant.wasm")
  const suite = read("checks.wasm")
  const metadata = read("checks.json")
  assert.deepEqual(read("target.wasm"), production)
  assert.deepEqual(diskSuite(), suite)
  const target = new WebAssembly.Instance(new WebAssembly.Module(production)).exports
  const checks = new WebAssembly.Instance(new WebAssembly.Module(suite), { target }).exports
  const cases = JSON.parse(metadata)
  assert.equal(cases.length, limit)
  assert.equal(Object.keys(checks).length, limit)
  for (const [i, entry] of cases.entries()) {
    const id = "test_id@t" + i
    assert.equal(entry.id, id)
    assert.equal(entry.export, id)
    assert.equal(checks[id](), 1, id)
  }

  // The merged-suite patch list must also grow past 4096 entries.
  writeFileSync(join(work, "more.watt"),
    "(interface $I (func $id (param i32) (result i32))) " +
    "(test-suite $T (target $I) (test $id (args -1) (expect -1)))")
  const merge = [...direct.slice(0, -4), "--module", "merged.wasm", "--suite", "more.watt"]
  merge[merge.indexOf("checks.wasm")] = "merged-tests.wasm"
  const overflow = invoke(merge, settings, 2)
  assert.match(overflow, /more.watt: WATT_TEST_CASES/)
  invoke(merge, { WATT_TEST_CASES: String(limit + 1) })
  assert.deepEqual(read("merged.wasm"), production)
  const merged = new WebAssembly.Instance(new WebAssembly.Module(read("merged-tests.wasm")), { target }).exports
  assert.equal(Object.keys(merged).length, limit + 1)
  for (const check of Object.values(merged)) assert.equal(check(), 1)

  // A changed result makes any accidental replacement observable.
  load(test(limit) + "\ni32.const 0")
  for (const args of [cli, direct, guest]) {
    const error = invoke(args, settings, 2)
    assert.ok(error.includes("grant.watt"), error)
    assert.ok(error.includes("WATT_TEST_CASES"), error)
    assert.ok(error.includes(`${limit + 1} cases (limit ${limit}) near byte ${Buffer.byteLength(prefix)}`), error)
  }
  assert.deepEqual(read("grant.wasm"), production)
  assert.deepEqual(read("target.wasm"), production)
  assert.deepEqual(read("checks.wasm"), suite)
  assert.deepEqual(read("checks.json"), metadata)
  assert.deepEqual(diskSuite(), suite)
  console.log("PASS configured case limit,", limit, "named tests and first excess case on all three paths")
}

// $consume pops the last argument first, but positions use source order.
function exerciseDistinctArguments() {
  const file = "axis.watt"
  const out = "axis.wasm"
  const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", "--compiler", "compiler.wasm"]
  const paths = [
    ["CLI", ["check", file], ["build", file, "-o", out], () => readFileSync(join(work, out))],
    ["WATTLE", [...guest, "check", file], [...guest, "build", file, out], () => run("disk", "cat", "qa.disk", out)],
  ]
  function save(first, second) {
    const text = [
      ";; @copyright 2026 Sendanor <info@sendanor.fi>",
      ";; @license MIT",
      "(module",
      "  (distinct $Vertical f64)",
      "  (distinct $Heading f64)",
      "  (func $axis (param $up $Vertical) (param $front $Heading) (result f64)",
      "    (f64.add (unwrap $Vertical (local.get $up)) (unwrap $Heading (local.get $front))))",
      '  (func (export "probe") (result f64)',
      "    ;; Both values have the same f64 representation. Check UTF-8 offsets after λ.",
      "    (call $axis (wrap " + first + " (f64.const 1)) (wrap " + second + " (f64.const 2)))))",
    ].join("\r\n")
    writeFileSync(join(work, file), text)
    run("disk", "put", "qa.disk", file, file)
    return text
  }

  // Use the same guest encoder for the plain WAT reference. The seed can
  // use a different section length encoding for the same instructions.
  const plain = '(module (func $axis (param f64 f64) (result f64) (f64.add (local.get 0) (local.get 1))) ' +
    '(func (export "probe") (result f64) (call $axis (f64.const 1) (f64.const 2))))'
  writeFileSync(join(work, "axis.wat"), plain)
  run("disk", "put", "qa.disk", "axis.wat", "axis.wat")
  run(...guest, "build", "axis.wat", "plain.wasm")
  const reference = run("disk", "cat", "qa.disk", "plain.wasm")
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(reference)).exports.probe(), 3)
  save("$Vertical", "$Heading")
  for (const [, check, build, read] of paths) {
    run(...check)
    run(...build)
    assert.deepEqual(read(), reference)
  }

  for (const [index, expected, actual] of [[1, "$Vertical", "$Heading"], [2, "$Heading", "$Vertical"]]) {
    const text = save(actual, actual)
    const start = index === 1 ? text.indexOf("(wrap ") : text.lastIndexOf("(wrap ")
    const offset = Buffer.byteLength(text.slice(0, start))
    const position = new RegExp("\\bbyte (?:" + offset + "|" + (offset + 1) + ")\\b")
    for (const [host, check, build, read] of paths) {
      for (const args of [check, build]) {
        const label = [host, args === check ? "check" : "build", "argument " + index].join("/")
        try {
          const message = invoke(args, {}, 2)
          assert.deepEqual(read(), reference)
          const line = message.split("\n").find(s => s.includes("TYPE_MISMATCH") && s.includes(file))
          assert.ok(line && line.includes("$axis"), message)
          assert.match(line, new RegExp("\\bargument #?" + index + "\\b", "i"))
          assert.ok(line.indexOf(expected) >= 0 && line.indexOf(actual) > line.indexOf(expected), message)
          assert.match(line, position)
          console.log("PASS", label)
        } catch (error) {
          failures.push(label)
          console.error("FAIL", label, error.message)
        }
      }
    }
  }
}

function exerciseUnknownNames() {
  const file = "missing.watt"
  const out = "last-good.wasm"
  const prefix = [
    ";; @copyright 2026 Sendanor <info@sendanor.fi>",
    ";; @license MIT",
    ";; UTF-8 byte positions after café and 🛰.",
    "(module (distinct $Tick i32)",
    "  (global $value (mut i32) (i32.const 5))",
    "  (func $five (result i32) (i32.const 5))",
    "  (func $id (param i32) (result i32) (local.get 0))",
    '  (func $probe (export "probe") (result i32)',
    "    (test $ok (args) (expect 5))",
    "    ",
  ].join("\r\n")
  function save(body) {
    const text = prefix + body + "))\r\n"
    writeFileSync(join(work, file), text)
    run("disk", "put", "qa.disk", file, file)
    return text
  }
  const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", "--compiler", "compiler.wasm"]
  const paths = [
    ["CLI", ["build", file, "-o", out], ["test", file], () => readFileSync(join(work, out))],
    ["WATTLE", [...guest, "build", file, out], [...guest, "test", file], () => run("disk", "cat", "qa.disk", out)],
  ]
  save("call $five global.set $value (call $id (global.get $value))")
  let reference
  for (const [, build, test, read] of paths) {
    run(...build)
    const bytes = read()
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.probe(), 5)
    reference ??= bytes
    assert.deepEqual(bytes, reference)
    run(...test)
  }

  // A symbol defined only in the other namespace is still missing.
  // The byte offset belongs to the use, not the earlier declaration.
  const func = /\bfunc(?:tion)?\b/i
  const global = /\bglobal\b/i
  for (const [body, operand, kind] of [
    ["call $absent call $id", "$absent", func],
    ["(call $id (call $value))", "$value", func],
    ["global.get $absent call $id", "$absent", global],
    ["(call $id (global.get $five))", "$five", global],
    ["i32.const 5 global.set $absent global.get $value", "$absent", global],
    ["call 99", "99", null],
  ]) {
    const text = save(body)
    const offset = Buffer.byteLength(text.slice(0, text.lastIndexOf(operand)))
    const position = new RegExp("\\bbyte (?:offset )?" + offset + "\\b")
    for (const [host, build, test, read] of paths) {
      for (const args of [build, test]) {
        const label = [host, args === build ? "build" : "test", body].join("/")
        try {
          const message = invoke(args, {}, 2)
          assert.deepEqual(read(), reference)
          assert.doesNotMatch(message, /command trapped|wasm backtrace/i)
          const line = message.split("\n").find(s => s.includes(file) && position.test(s))
          assert.ok(line, message)
          if (kind) {
            assert.ok(line.includes(operand), message)
            assert.match(line, kind)
          } else {
            assert.doesNotMatch(line, /\$(?:five|value|probe|id|absent)\b/)
          }
          console.log("PASS", label)
        } catch (error) {
          failures.push(label)
          console.error("FAIL", label, error.message)
        }
      }
    }
  }
}

// A larger allowance must not allocate a table for tests that do not exist.
// With 210 initial pages, a 16 MiB host has 46 spare pages. Reserving one
// page per 256 allowed cases would reject even two tests at 11777.
function exerciseSparseCases() {
  const license = ";; @copyright 2026 Sendanor <info@sendanor.fi>\n;; @license MIT\n"
  const input = license + '(module (distinct $T i32) (func $id (export "id") (param i32) (result i32)\n' +
    "(test $t0 (args 0) (expect 0))\nlocal.get 0))\n"
  const extra = license + "(interface $I (func $id (param i32) (result i32)))\n" +
    "(test-suite $T (target $I) (test $id (args -1) (expect -1)))\n"
  for (const [file, text] of [["one.watt", input], ["extra.watt", extra]]) {
    writeFileSync(join(work, file), text)
    run("disk", "put", "qa.disk", file, file)
  }
  writeFileSync(join(work, "sparse.watt"), input.replace("local.get", "nop ".repeat(96000) + "local.get"))
  const emit = ["test", "--emit-wasm", "one.watt", "-o", "pair.wasm", "--suite", "extra.watt"]
  const direct = ["run", "--wasi", "--root", ".", "compiler.wasm", "--", ...emit]
  const shell = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", ...emit]
  const read = () => readFileSync(join(work, "pair.wasm"))
  const disk = () => run("disk", "cat", "qa.disk", "pair.wasm")
  const build = ["build", "sparse.watt", "-o", "sparse.wasm"]
  const paths = [
    ["CLI", emit, read],
    ["WASI", direct, read],
    ["WATTLE", shell, disk],
    ["sparse CLI", build, () => readFileSync(join(work, "sparse.wasm"))],
  ]
  for (const [name, args, output] of paths) {
    // Keep the original constrained-memory regression independent of host defaults.
    const memory = { WATT_MEMORY_BYTES: "16777216" }
    invoke(args, memory)
    const expected = output()
    if (args !== build) {
      const imports = { target: { id: x => x } }
      const checks = new WebAssembly.Instance(new WebAssembly.Module(expected), imports).exports
      assert.equal(Object.keys(checks).length, 2)
      for (const check of Object.values(checks)) assert.equal(check(), 1)
    }
    for (const grant of [11776, 11777, 4294967295, 4294967296]) {
      const label = `case grant ${grant} / ${name}`
      try {
        const invalid = grant > 4294967295
        const result = invoke(args, { ...memory, WATT_TEST_CASES: String(grant) }, invalid ? 2 : 0)
        if (invalid) {
          assert.match(result, /WATT_TEST_CASES/)
          assert.doesNotMatch(result, /command trapped|wasm backtrace/i)
        }
        assert.deepEqual(output(), expected)
        console.log("PASS", label)
      } catch (error) {
        failures.push(label)
        console.error("FAIL", label, error.message)
      }
    }
  }
}

try {
  prepare()
  exerciseDistinctArguments()
  exerciseUnknownNames()
  for (const kind of ["func", "global"]) {
    exercise(kind, 512, 10000)
    exercise(kind, 1024, 24000)
  }
  exerciseMixed()
  exerciseLocations()
  exerciseNamedCases()
  exerciseCaseGrant(4096)
  exerciseCaseGrant(4608)
  exerciseSparseCases()
  if (failures.length) {
    console.error("Failed cases:", failures.join(", "))
    process.exitCode = 1
  }
} finally {
  rmSync(work, { recursive: true, force: true })
}
