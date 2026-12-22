// Run with Node.js 24 and a matching host from cargo build --locked.
// Keep the default compiler fuel budget on both paths.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"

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

function run(...args) {
  const result = spawnSync(watt, args, { cwd: work, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, 0, args.join(" ") + "\n" + result.stderr)
  return result.stdout
}

function prepare() {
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

function mixedProgram(namedCalls, namedGlobals, withTest = true) {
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
  for (let i = 0; i < 960; i++) {
    lines.push(`(data (i32.const ${8192 + i * 64}) "${"a".repeat(64)}")`)
  }
  return lines.join("\n") + "\n)\n"
}

function exerciseMixed() {
  // TODO: Keep typed CLI builds within the same fuel budget as WATTLE.
  // Requesting a test report for a production build exhausts fuel in $digest.
  const indices = mixedProgram(false, false)
  const named = mixedProgram(true, true)
  let reference
  for (const [variant, text] of [
    ["indices", indices],
    ["padded", indices.padEnd(named.length)],
    ["globals", mixedProgram(false, true)],
    ["calls", mixedProgram(true, false)],
    ["named", named],
    ["no-test", mixedProgram(true, true, false)],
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

try {
  prepare()
  for (const kind of ["func", "global"]) {
    exercise(kind, 512, 10000)
    exercise(kind, 1024, 24000)
  }
  exerciseMixed()
  if (failures.length) {
    console.error("Failed cases:", failures.join(", "))
    process.exitCode = 1
  }
} finally {
  rmSync(work, { recursive: true, force: true })
}
