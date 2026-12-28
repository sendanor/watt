// WABT 1.0.41, Node 24. Run from the repository root with legacy EH disabled.
// node --no-experimental-wasm-legacy-eh scripts/check-exceptions.mjs
// With WATT set, append --disabled c1.wasm c3.wasm runtime.wasm for the pinned baseline.
// Use --native-compile instead to exercise a compile-only C0 candidate.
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
// A runtime check based only on the tag section would miss these modules.
const isolated = '(module (func (export "caught") (result i32) (block $out (try_table (catch_all $out) nop)) i32.const 42))'
const nullable = '(module (func (export "caught") (result i32) (throw_ref (ref.null exn))))'
const valid = { local, imported, isolated, nullable }
const scalar = `(module
  (func (export "caught") (result i32) i32.const 42)
  (func (export "trap") (result i32) unreachable))`

// Each case assembles. Validate the very same bad binary in two engines
// so a disabled feature or an assembler syntax error cannot pass the test.
const invalid = [
  // The second tag owns the invalid result even with an earlier valid tag.
  ["(tag) (tag (result i32))", /Tag signature must have 0 results/, "(tag (result", /non-empty tag result/],
  ["(tag (param i32)) (func (throw 0 (i64.const 3)))", /type mismatch in throw,/, "throw", /type mismatch/],
  ["(func (throw 0))", /tag variable out of range/, "throw", /unknown tag/],
  ["(tag) (func (try_table (catch 0 2)))", /invalid depth/, "try_table", /unknown label/],
  ["(tag (param i32)) (func (block (try_table (catch 0 0))))", /catch signature/, "try_table", /type mismatch/],
  ["(func (throw_ref (i32.const 4)))", /type mismatch in throw_ref/, "throw_ref", /type mismatch/],
  ["(func (block (result i32) (try_table (catch_all_ref 0)) unreachable) drop)",
    /catch signature/, "try_table", /type mismatch/],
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

function checkResults({ local, imported, isolated, nullable }) {
  const source = new WebAssembly.Instance(local).exports
  assert.equal(source.caught(), 42)
  assert.equal(source.forward(), 44)
  for (const [call, payload] of [[source.uncaught, 43], [source.forward_all, 45]]) {
    assert.throws(call, error => error instanceof WebAssembly.Exception &&
      error.is(source.value) && !error.is(source.other) && error.getArg(source.value, 0) === payload)
  }
  assert.throws(source.trap, { name: "RuntimeError", message: /unreachable/, stack: /wasm-function/ })
  assert.throws(source.null, { name: "RuntimeError", message: /null/ })
  assert.equal(new WebAssembly.Instance(imported, { source }).exports.caught(), 42)
  const value = new WebAssembly.Tag({ parameters: ["i64"] })
  assert.throws(() => new WebAssembly.Instance(imported, { source: { value } }), WebAssembly.LinkError)
  assert.equal(new WebAssembly.Instance(isolated).exports.caught(), 42)
  assert.throws(new WebAssembly.Instance(nullable).exports.caught, { name: "RuntimeError", message: /null/ })
}

function checkReferences() {
  const modules = {}
  for (const [name, text] of Object.entries(valid)) modules[name] = reference(name, text)
  checkResults(modules)
  assert.equal(new WebAssembly.Instance(reference("scalar", scalar)).exports.caught(), 42)
  invalid.forEach(([body, error], i) => reference("invalid" + i, "(module ;; λ🌊\r\n  " + body + ")", error))
  console.log("PASS WABT and V8: caught, uncaught, forwarded, imported, two traps, scalar and " +
    invalid.length + " invalid modules")
}

// Confirm both the original byte offset and the editor's one-based Unicode column.
function checkLocation(cli, name, token, reason, error) {
  const file = name + ".wat"
  const text = readFileSync(join(dir, file), "utf8")
  const at = text.indexOf(token)
  assert.notEqual(at, -1, token)
  const before = text.slice(0, at)
  const start = Buffer.byteLength(before)
  const lines = before.split("\n")
  assert.match(error, reason)
  assert.match(error, new RegExp("near byte " + start + "\\b"))
  const { diagnostics } = JSON.parse(run(cli, ["query", file]).stdout)
  assert.equal(diagnostics.length, 1)
  assert.equal(diagnostics[0].code, "INVALID_SOURCE")
  assert.match(diagnostics[0].message, reason)
  assert.deepEqual(diagnostics[0].span, {
    start, end: start + 1, line: lines.length, column: [...lines.at(-1)].length + 1,
  })
}

// Target contract for C0 after reference types. Build and validate standard
// binaries independently of execution. A rejected launch must name the missing
// runtime capability before resolving imports, running start or invoking code.
function checkNativeCompile(cli) {
  const modules = {}
  const output = join(dir, "saved.wasm")
  for (const name of Object.keys(valid)) {
    const source = name + ".wat"
    run(cli, ["build", source, "-o", "saved.wasm"])
    run("wasm-validate", ["--enable-exceptions", "saved.wasm"])
    modules[name] = new WebAssembly.Module(readFileSync(output))
    for (const file of [source, name + ".wasm", "saved.wasm"]) {
      run(cli, ["check", file])
      const { stdout, stderr } = run(cli, ["run", file, "--invoke", "caught"], 2)
      assert.equal(stdout, "")
      assert.match(stderr, /^error: (?=.*exception)(?=.*(?:runtime|wasmtime))(?=.*(?:unsupported|not supported))/i)
      assert.doesNotMatch(stderr, /trap|backtrace|invalid WebAssembly|not enabled/i)
    }
  }
  checkResults(modules)
  const previous = readFileSync(output)
  invalid.forEach(([, , token, reason], i) => {
    const name = "invalid" + i
    const { stderr } = run(cli, ["build", name + ".wat", "-o", "saved.wasm"], 2)
    checkLocation(cli, name, token, reason, stderr)
    assert.deepEqual(readFileSync(output), previous)
    for (const verb of ["check", "run"]) {
      assert.match(run(cli, [verb, name + ".wasm"], 2).stderr, reason)
    }
  })
  console.log("PASS C0 compile-only: four standard modules, seven validation errors and unsupported launches")
}

// These are negative capability checks. A successful reference is required
// above before testing how unsupported modules fail on the pinned WATT hosts.
async function checkDisabled(cli, c1, c3, runtime) {
  const { WASI } = await import("node:wasi")
  const { invoke } = await import("../studio/site/worker/wasm.mjs")
  const vm = new WebAssembly.Module(readFileSync(runtime))
  const execute = (name, entry) => invoke(vm, readFileSync(join(dir, name + ".wasm")), undefined, entry)
  assert.equal(execute("scalar", "caught"), "42")
  assert.match(execute("scalar", "trap"), /Error: .*unreachable/)

  const positives = [
    // name, native token, guest token, native reason
    ["imported", "(tag", "(tag", /exceptions proposal not enabled/],
    ["local", "exnref", "(tag", /reference types support is not enabled/],
    ["isolated", "try_table", "try_table", /exceptions support is not enabled/],
    ["nullable", "ref.null", "throw_ref", /reference types support is not enabled/],
  ]
  for (const [name, , , reason] of positives) {
    assert.match(run(cli, ["run", name + ".wasm", "--invoke", "caught"], 2).stderr, reason)
    const fault = execute(name, "caught")
    assert.match(fault, /^Error: (exceptions proposal not enabled|exception refs not supported|exceptions support is not enabled)/)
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
    for (const [name, token, first, reason] of positives) {
      const error = build(name, 2)
      if (compiler) {
        const offset = Buffer.byteLength(valid[name].slice(0, valid[name].indexOf(first)))
        assert.match(error, new RegExp("invalid or unsupported source near byte " + offset + "\\b"))
      } else {
        checkLocation(cli, name, token, reason, error)
      }
      assert.deepEqual(readFileSync(output), previous)
    }
    for (let i = 0; i < invalid.length; ++i) {
      assert.ok(build("invalid" + i, 2).trim())
      assert.deepEqual(readFileSync(output), previous)
    }
  }
  console.log("PASS disabled profiles: C0, C1, C3 and local Studio interpreter reject four valid EH modules")
}

try {
  const args = process.argv.slice(2)
  const baseline = args.length === 4 && args[0] === "--disabled"
  const candidate = args.length === 1 && args[0] === "--native-compile"
  assert.ok(!args.length || ((baseline || candidate) && process.env.WATT),
    "expected no arguments, or WATT and either --native-compile or --disabled c1.wasm c3.wasm runtime.wasm")
  checkReferences()
  if (baseline || candidate) {
    const cli = resolve(process.env.WATT)
    assert.equal(run(cli, ["run", "scalar.wasm", "--invoke", "caught"]).stdout.trim(), "42")
    assert.match(run(cli, ["run", "scalar.wasm", "--invoke", "trap"], 2).stderr, /wasm backtrace:[\s\S]+unreachable/)
    if (baseline) await checkDisabled(cli, ...args.slice(1))
    else checkNativeCompile(cli)
  }
} finally {
  rmSync(dir, { recursive: true, force: true })
}
