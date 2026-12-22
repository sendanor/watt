// Run with Node.js 24 after cargo build --locked. The host and the guest
// compiler sources must come from the same revision.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"

const root = resolve(import.meta.dirname, "..")
const watt = resolve(process.env.WATT || join(root, "target/debug/watt"))
const work = mkdtempSync(join(tmpdir(), "watt-capacity-"))
const byteLimit = 983039
// Three slots at the end of the 2 MiB token arena are reserved. Each
// parenthesis (including a closing sentinel) and each atom takes one slot.
const tokenLimit = (2 << 20) / 16 - 3
const fixedTokens = 12

function run(code, ...args) {
  const result = spawnSync(watt, args, { cwd: work, timeout: 60000, maxBuffer: 8 << 20 })
  if (result.error) throw result.error
  assert.equal(result.status, code, args.join(" ") + "\n" + result.stderr)
  return code ? result.stderr.toString() : result.stdout
}

// Keep distinct even for the byte-only cases to exercise the typed CLI.
function source(n) {
  return "(module (distinct $T i32) (func $fill " + "nop ".repeat(n) + "))\n"
}

// TODO: Report the source path, resource, demand and limit from the guest
// compiler. Both arenas currently return the same "capacity exceeded".
// TODO: Forward ordinary compiler rejections without a WATTLE trap backtrace.
function checkDiagnostic(label, message, unit, required, limit) {
  const count = n => new RegExp("\\b" + n + "\\b").test(message)
  const kind = unit === "tokens" ? /\btokens\b/i : /\bsource\b/i
  if (!kind.test(message) || !message.toLowerCase().includes(unit) || !message.includes("case.watt")
      || !count(required) || !count(limit) || /command trapped|wasm backtrace/i.test(message)) {
    console.error(label, "expected case.watt,", required, unit, "with limit", limit, "\n" + message)
    process.exitCode = 1
  }
}

function exercise(unit, limit, sizes) {
  let previous
  for (const size of sizes) {
    const text = unit === "bytes" ? source(0).padEnd(size) : source(size - fixedTokens)
    const code = size > limit ? 2 : 0
    writeFileSync(join(work, "case.watt"), text)
    run(0, "disk", "put", "qa.disk", "case.watt", "case.watt")
    const cli = run(code, "build", "case.watt", "-o", "case.wasm")
    const guest = run(code, "run", "--shell", "--disk", "qa.disk", "watt.wasm", "--",
      "--compiler", "compiler.wasm", "build", "case.watt", "case.wasm")
    const output = readFileSync(join(work, "case.wasm"))
    const disk = run(0, "disk", "cat", "qa.disk", "case.wasm")
    assert.deepEqual(disk, output)
    if (code) {
      assert.deepEqual(output, previous)
      checkDiagnostic("CLI", cli, unit, size, limit)
      checkDiagnostic("WATTLE", guest, unit, size, limit)
    } else {
      assert(WebAssembly.validate(output))
      previous = output
    }
    console.log(size, unit, code ? "rejected, output preserved" : "accepted, identical valid Wasm")
  }
}

try {
  for (const name of ["compiler", "shell"]) {
    copyFileSync(join(root, "bootstrap", name + ".watt"), join(work, name + ".watt"))
    run(0, "build", name + ".watt", "-o", name === "compiler" ? "seed.wasm" : "watt.wasm")
  }
  for (const [seed, output] of [["seed.wasm", "c2.wasm"], ["c2.wasm", "compiler.wasm"]]) {
    run(0, "run", "--wasi", "--root", ".", seed, "--", "build", "compiler.watt", "-o", output)
  }
  assert.deepEqual(readFileSync(join(work, "c2.wasm")), readFileSync(join(work, "compiler.wasm")))
  run(0, "disk", "create", "qa.disk", "compiler.wasm", "watt.wasm")
  exercise("bytes", byteLimit, [byteLimit - 1, byteLimit, byteLimit + 1, 1_000_000])
  exercise("tokens", tokenLimit, [tokenLimit - 1, tokenLimit, tokenLimit + 1, 150_000 + fixedTokens])
} finally {
  rmSync(work, { recursive: true, force: true })
}
