// WABT 1.0.41, Node 24. Run from the repository root with legacy EH disabled.
// node --no-experimental-wasm-legacy-eh scripts/check-exceptions.mjs
// Set WATT and append --disabled c1.wasm c3.wasm runtime.wasm to check the pinned hosts.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const local = readFileSync(new URL("../tests/exceptions.wat.txt", import.meta.url), "utf8")
const imported = `(module ;; λ🌊
  (import "source" "value" (tag $signal (param i32)))
  (func (export "caught") (result i32)
    block $receive (result i32)
      try_table (catch $signal $receive)
        i32.const 42
        throw $signal
      end
      unreachable
    end))`.replaceAll("\n", "\r\n")
const scalar = `(module
  (func (export "caught") (result i32) i32.const 42)
  (func (export "trap") (result i32) unreachable))`

// Each case assembles. Validate the very same bad binary in two engines
// so a disabled feature or an assembler syntax error cannot pass the test.
const invalid = [
  ["(tag (result i32))", /Tag signature must have 0 results/],
  ["(tag (param i32)) (func (throw 0 (i64.const 3)))", /type mismatch in throw,/],
  ["(func (throw 0))", /tag variable out of range/],
  ["(tag) (func (try_table (catch 0 2)))", /invalid depth/],
  ["(tag (param i32)) (func (block (try_table (catch 0 0))))", /catch signature/],
  ["(func (throw_ref (i32.const 4)))", /type mismatch in throw_ref/],
  ["(func (block (result i32) (try_table (catch_all_ref 0)) unreachable) drop)", /catch signature/],
]

const dir = mkdtempSync(join(tmpdir(), "watt-exceptions-"))
const env = { ...defaultHostEnv }
delete env.WATT_BUILD_CACHE_DIR
delete env.WATT_TEST_CACHE_DIR
function run(tool, args, expected = 0) {
  const result = spawnSync(tool, args, { cwd: dir, env, encoding: "utf8", timeout: 30000 })
  if (result.error) throw result.error
  assert.equal(result.status, expected, args.join(" ") + "\n" + result.stderr)
  return result
}

function reference(name, text, failure) {
  writeFileSync(join(dir, name + ".wat"), text)
  const binary = name + ".wasm"
  const flags = name === "scalar" ? [] : ["--enable-exceptions"]
  run("wat2wasm", [...flags, ...(failure ? ["--no-check"] : []), name + ".wat", "-o", binary])
  const report = run("wasm-validate", [...flags, binary], failure ? 1 : 0)
  const bytes = readFileSync(join(dir, binary))
  if (failure) {
    assert.match(report.stderr, failure)
    assert.throws(() => new WebAssembly.Module(bytes), WebAssembly.CompileError)
  } else {
    return new WebAssembly.Module(bytes)
  }
}

function checkResults() {
  const source = new WebAssembly.Instance(reference("local", local)).exports
  assert.equal(source.caught(), 42)
  assert.equal(source.forward(), 44)
  for (const [call, payload] of [[source.uncaught, 43], [source.forward_all, 45]]) {
    assert.throws(call, error => error instanceof WebAssembly.Exception &&
      error.is(source.value) && !error.is(source.other) && error.getArg(source.value, 0) === payload)
  }
  assert.throws(source.trap, { name: "RuntimeError", message: /unreachable/, stack: /wasm-function/ })
  assert.throws(source.null, { name: "RuntimeError", message: /null/ })
  const consumer = reference("imported", imported)
  assert.equal(new WebAssembly.Instance(consumer, { source }).exports.caught(), 42)
  const value = new WebAssembly.Tag({ parameters: ["i64"] })
  assert.throws(() => new WebAssembly.Instance(consumer, { source: { value } }), WebAssembly.LinkError)
  assert.equal(new WebAssembly.Instance(reference("scalar", scalar)).exports.caught(), 42)
  invalid.forEach(([body, error], i) => reference("invalid" + i, "(module " + body + ")", error))
  console.log("PASS WABT and V8: caught, uncaught, forwarded, imported, two traps, scalar and " +
    invalid.length + " invalid modules")
}

// These are negative capability checks. A successful reference is required
// above before testing how unsupported modules fail on the pinned WATT hosts.
async function checkDisabled(c1, c3, runtime) {
  const { WASI } = await import("node:wasi")
  const { invoke } = await import("../studio/site/worker/wasm.mjs")
  const cli = resolve(process.env.WATT)
  const vm = new WebAssembly.Module(readFileSync(runtime))
  const execute = (name, entry) => invoke(vm, readFileSync(join(dir, name + ".wasm")), undefined, entry)
  assert.equal(execute("scalar", "caught"), "42")
  assert.equal(run(cli, ["run", "scalar.wasm", "--invoke", "caught"]).stdout.trim(), "42")
  assert.match(execute("scalar", "trap"), /Error: .*unreachable/)
  assert.match(run(cli, ["run", "scalar.wasm", "--invoke", "trap"], 2).stderr, /wasm backtrace:[\s\S]+unreachable/)

  const positives = [
    ["imported", imported, /exceptions proposal not enabled/],
    ["local", local, /reference types support is not enabled/],
  ]
  for (const [name, , reason] of positives) {
    assert.match(run(cli, ["run", name + ".wasm", "--invoke", "caught"], 2).stderr, reason)
    assert.match(execute(name, "caught"), /^Error: (exceptions proposal not enabled|exception refs not supported)/)
  }

  function guest(compiler, args, expected) {
    const log = join(dir, "stderr")
    const stderr = openSync(log, "w")
    try {
      const wasi = new WASI({
        version: "preview1", args: ["compiler", ...args], preopens: { "/home": dir },
        returnOnExit: true, stderr,
      })
      const status = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
      const diagnostic = readFileSync(log, "utf8")
      assert.equal(status, expected, diagnostic)
      return diagnostic
    } finally {
      closeSync(stderr)
    }
  }

  for (const file of [null, c1, c3]) {
    const compiler = file && new WebAssembly.Module(readFileSync(file))
    function build(name, status) {
      const args = ["build", name + ".wat", "-o", "saved.wasm"]
      if (compiler) return guest(compiler, args, status)
      const result = run(cli, args, status)
      assert.equal(result.stdout, "")
      return result.stderr
    }
    // Encoders may choose different type indices or section lengths.
    // Preserve each compiler's own last successful output byte for byte.
    const output = join(dir, "saved.wasm")
    writeFileSync(output, "")
    build("scalar", 0)
    const previous = readFileSync(output)
    const baseline = new WebAssembly.Instance(new WebAssembly.Module(previous)).exports
    assert.equal(baseline.caught(), 42)
    assert.throws(baseline.trap, WebAssembly.RuntimeError)
    for (const [name, text, reason] of positives) {
      const error = build(name, 2)
      const target = text.indexOf(!compiler && name === "local" ? "exnref" : "(tag")
      const offset = Buffer.byteLength(text.slice(0, target))
      assert.match(error, compiler ? /invalid or unsupported source/ : reason)
      assert.match(error, new RegExp("near byte " + offset + "\\b"))
      assert.deepEqual(readFileSync(output), previous)
    }
    for (let i = 0; i < invalid.length; ++i) {
      assert.ok(build("invalid" + i, 2).trim())
      assert.deepEqual(readFileSync(output), previous)
    }
  }
  console.log("PASS disabled profiles: C0, C1, C3 and local Studio interpreter reject both valid EH modules")
}

try {
  const args = process.argv.slice(2)
  assert.ok(!args.length || (args.length === 4 && args[0] === "--disabled" && process.env.WATT),
    "expected WATT and --disabled c1.wasm c3.wasm runtime.wasm, or no arguments")
  checkResults()
  if (args.length) await checkDisabled(...args.slice(1))
} finally {
  rmSync(dir, { recursive: true, force: true })
}
