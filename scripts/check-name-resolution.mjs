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

function compile(label, guest, output, reference) {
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
    assert.equal(instance.exports.probe(), 7)
    if (reference) assert(bytes.equals(reference), "different Wasm for the same target")
    console.log("PASS", label, bytes.length, "bytes, probe() = 7")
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
  // TODO: Avoid exhausting compiler fuel in $find when repeated references
  // resolve to the first declaration in a large function or global table.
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

try {
  prepare()
  for (const kind of ["func", "global"]) {
    exercise(kind, 512, 10000)
    exercise(kind, 1024, 24000)
  }
  if (failures.length) {
    console.error("Failed cases:", failures.join(", "))
    process.exitCode = 1
  }
} finally {
  rmSync(work, { recursive: true, force: true })
}
