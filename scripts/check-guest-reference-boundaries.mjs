// WATT=/absolute/path/to/watt node --no-experimental-wasm-legacy-eh \
//   scripts/check-guest-reference-boundaries.mjs c1.wasm c3.wasm
// Use reviewed Node 24 WASI compiler modules. Never instantiate their output.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const files = process.argv.slice(2)
assert.equal(files.length, 2, "expected C1 and C3 compiler paths")
const [c1, c3] = files.map(file => readFileSync(file))
assert.ok(!c1.equals(c3), "expected distinct C1 and C3 compilers")
const compilers = [["C0", null], ["C1", new WebAssembly.Module(c1)], ["C3", new WebAssembly.Module(c3)]]

// TODO WATT-165: give block parameters their enclosing control token as producer.
// A dropped ref.func must never refine the declared type of a block input.
function block(body, type = "funcref", input = "local.get 0") {
  return `${input}
    block (param ${type})
      ${body}
    end`
}
const dropped = "ref.func $f drop\n      "
const cases = []
function reference(name, valid, body, param = "funcref", direct = false) {
  const take = direct ? "\n  (func $take (param (ref $T)))" : ""
  const params = param ? ` (param ${param})` : ""
  cases.push([name, valid, `;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (type $T (func))
  (func $f (export "f") (type $T))${take}
  (func${params}
    ${body}))
`])
}
reference("accept-declared", true, block(dropped + "call_ref $T", "(ref null $T)"), "(ref null $T)")
reference("accept-order", true, block("ref.func $f\n      call_ref $T\n      drop"))
reference("accept-fallback", true, block("ref.func $f\n      call $take\n      drop"), "funcref", true)
reference("reject-original", false, block(dropped + "call_ref $T"))
reference("reject-widened", false, block(dropped + "call_ref $T", "funcref", "ref.func $f"), "")
reference("reject-tail", false, block(dropped + "return_call_ref $T"))
reference("reject-refinement", false, block(dropped + "ref.as_non_null\n      call_ref $T"))
reference("reject-fallback", false, block(dropped + "call $take"), "funcref", true)
reference("reject-nop", false, block("nop\n      " + dropped + "call_ref $T"))
reference("reject-folded", false, block("(drop (ref.func $f))\n      call_ref $T"))
reference("reject-else", false, `local.get 0 local.get 1
    if (param funcref)
      drop
    else
      ref.func $f drop
      call_ref $T
    end`, "funcref i32")

// TODO WATT-166: check tag payloads against the label prefix with directional subtyping.
// Label zero is the enclosing function. catch_ref delivers an additional
// exception reference after the payload, outside the covariant prefix.
for (const clause of ["catch", "catch_ref"]) {
  const extra = clause === "catch_ref" ? " exnref" : ""
  for (const [kind, valid, payload, target] of [
    ["equal", true, "(ref func)", "(ref func)"],
    ["widen", true, "(ref func)", "funcref"],
    ["narrow", false, "funcref", "(ref func)"],
  ]) {
    cases.push([`${clause}-${kind}`, valid, `(module
  (tag (param ${payload}))
  (func (result ${target}${extra})
    (try_table (${clause} 0 0))
    unreachable))
`])
  }
}

const dir = mkdtempSync(join(tmpdir(), "watt-reference-boundaries-"))
const output = join(dir, "out.wasm")
const previous = Buffer.from("0061736d01000000", "hex")
const args = ["build", "input.wat", "-o", "out.wasm"]
function build(compiler) {
  if (!compiler) {
    const run = spawnSync(cli, [...args, "--no-cache"], {
      cwd: dir, env: defaultHostEnv, encoding: "utf8", timeout: 30000,
    })
    if (run.error) throw run.error
    return run
  }
  const log = join(dir, "stderr")
  const stderr = openSync(log, "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", ...args], stderr,
      preopens: { "/home": dir }, returnOnExit: true,
    })
    const status = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    return { status, stderr: readFileSync(log, "utf8") }
  } finally {
    closeSync(stderr)
  }
}

const failures = []
try {
  for (const [name, valid, source] of cases) {
    let guestBytes
    for (const [stage, compiler] of compilers) {
      writeFileSync(join(dir, "input.wat"), source)
      writeFileSync(output, previous)
      const { status, stderr } = build(compiler)
      const bytes = readFileSync(output)
      const kept = bytes.equals(previous)
      const validated = !kept && WebAssembly.validate(bytes)
      try {
        assert.equal(status, valid ? 0 : 2)
        assert.equal(kept, !valid)
        if (valid) {
          assert.ok(validated, "V8 rejected the output")
          if (compiler && guestBytes) assert.deepEqual(bytes, guestBytes)
          if (compiler) guestBytes = bytes
        } else {
          assert.match(stderr, compiler ? /TYPE_MISMATCH: .*near byte \d+/ : /type mismatch|expected .*found/i)
        }
      } catch (error) {
        failures.push(`${stage} ${name} status=${status} kept=${kept} valid=${validated} ${stderr.trim()}\n${error.message}`)
      }
    }
  }
  assert.equal(failures.length, 0, failures.join("\n"))
  console.log(`PASS ${cases.length} reference boundary cases each for C0, C1 and C3`)
} finally {
  rmSync(dir, { recursive: true, force: true })
}
