// WABT 1.0.41, Node 24. Run from the repository root with legacy EH disabled.
// node --no-experimental-wasm-legacy-eh scripts/check-exceptions.mjs
// With WATT set, append --disabled c1.wasm c3.wasm runtime.wasm for the pinned baseline.
// Use --native-compile for C0 or --guest-compile c1.wasm c3.wasm for the guest compilers.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"
import { inspectHints, sections } from "../tests/branch-hint-offsets.mjs"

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
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(dir, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}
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

function checkUnsupported(cli, file) {
  run(cli, ["check", file])
  const { stdout, stderr } = run(cli, ["run", file, "--invoke", "caught"], 2)
  assert.equal(stdout, "")
  assert.match(stderr, /^error: (?=.*exception)(?=.*(?:runtime|wasmtime))(?=.*(?:unsupported|not supported))/i)
  assert.doesNotMatch(stderr, /trap|backtrace|invalid WebAssembly|not enabled/i)
}

// A raw hint uses the unlinked body's own offset. The guests reserve five
// bytes for the handler count, while C0 writes the shortest encoding.
function checkMetadata(build, offset) {
  const text = readFileSync(new URL("../tests/exceptions-metadata.wat.txt", import.meta.url), "utf8")
  const hint = "metadata.code.branch_hint"
  const args = ["build", "metadata.wat", "-o", "metadata.wasm"]
  const output = join(dir, "metadata.wasm")
  function compile(source) {
    writeFileSync(join(dir, "metadata.wat"), source)
    build(args, 0)
    run("wasm-validate", ["--enable-exceptions", "metadata.wasm"])
    const bytes = readFileSync(output)
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.caught(), 42)
    return bytes
  }
  const annotated = compile(text)
  const { rows, stripped } = inspectHints(annotated, dir)
  assert.deepEqual(rows, [[0, offset, "if", 1]])
  const describe = ({ id, name, payload }) => id || [name, payload.toString("hex")]
  const layout = [1, 3, 5, ["m", "4d"], ["t", "41"], ["t", "42"], 13, ["t", "ff"], ["g", "47"], 6, 7, 10]
  assert.deepEqual([...sections(stripped)].map(describe), layout)
  const payload = Buffer.from([1, 0, 1, offset, 1, 1]).toString("hex")
  const raw = payload.replace(/../g, "\\$&")
  const explicit = compile(text.replace(/\(@metadata\.code\.branch_hint .*?\)/, "")
    .replace("(memory 1)", `(@custom "${hint}" (after tag) "${raw}") (memory 1)`))
  const expected = layout.toSpliced(8, 0, [hint, payload])
  assert.deepEqual([...sections(explicit)].map(describe), expected)
  assert.deepEqual(inspectHints(explicit, dir), { rows, stripped })

  writeFileSync(join(dir, "metadata.wat"), '(module (import "x" "e" (tag)) (@custom "x" (before tag)))')
  assert.match(build(args, 2), /missing (?:tag section for custom section|custom section anchor)/)
  assert.deepEqual(readFileSync(output), explicit)
}

// Target contract for C0 after reference types. Build and validate standard
// binaries independently of execution. A rejected launch must name the missing
// runtime capability before resolving imports, running start or invoking code.
function checkNativeCompile(cli) {
  checkMetadata((args, status) => run(cli, args, status).stderr, 11)
  const modules = {}
  const output = join(dir, "saved.wasm")
  for (const name of Object.keys(valid)) {
    const source = name + ".wat"
    run(cli, ["build", source, "-o", "saved.wasm"])
    run("wasm-validate", ["--enable-exceptions", "saved.wasm"])
    modules[name] = new WebAssembly.Module(readFileSync(output))
    for (const file of [source, name + ".wasm", "saved.wasm"]) {
      checkUnsupported(cli, file)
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

function guest(WASI, compiler, args, expected) {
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

// Validate the encodings without asking WATT to execute an EH module.
// Both generations use the same fixtures, including numeric and named labels.
async function checkGuests(cli, files) {
  const { WASI } = await import("node:wasi")
  const indices = readFileSync(new URL("../tests/exceptions-indices.wat.txt", import.meta.url), "utf8")
  writeFileSync(join(dir, "indices.wat"), indices)
  const output = join(dir, "saved.wasm")
  const expected = new Map()
  const sites = ["(tag (result", "throw", "0", "2", "(catch ", "throw_ref", "(catch_all_ref "]
  assert.equal(sites.length, invalid.length)
  for (const file of files) {
    const bytes = readFileSync(file)
    const compiler = new WebAssembly.Module(bytes)
    checkMetadata((args, status) => guest(WASI, compiler, args, status), 15)
    const build = name => ["build", name + ".wat", "-o", "saved.wasm"]
    const modules = {}
    for (const name of [...Object.keys(valid), "indices", "scalar"]) {
      rmSync(output, { force: true })
      assert.equal(guest(WASI, compiler, build(name), 0), "")
      run("wasm-validate", [...(name === "scalar" ? [] : ["--enable-exceptions"]), "saved.wasm"])
      if (name !== "scalar") checkUnsupported(cli, "saved.wasm")
      const encoded = readFileSync(output)
      modules[name] = new WebAssembly.Module(encoded)
      if (expected.has(name)) assert.deepEqual(encoded, expected.get(name), name)
      else expected.set(name, encoded)
    }
    checkResults(modules)
    const source = new WebAssembly.Instance(modules.local).exports
    const api = new WebAssembly.Instance(modules.indices, { source }).exports
    assert.equal(api.value, source.value)
    assert.equal(api.caught(), 44)
    assert.equal(api.imported(), 46)
    assert.equal(api.empty(), 47)
    assert.equal(api.absent(), 1)
    assert.equal(new WebAssembly.Instance(modules.scalar).exports.caught(), 42)

    // Through the CLI, execute only the compiler. One good artifact must
    // survive the following failed builds under both independent hosts.
    writeFileSync(join(dir, "compiler.wasm"), bytes)
    const direct = ["run", "--wasi", "--root", ".", "compiler.wasm", "--"]
    run(cli, [...direct, ...build("local")])
    const previous = expected.get("local")
    assert.deepEqual(readFileSync(output), previous)
    assert.match(run(cli, [...direct, ...build("invalid1")], 2).stderr, /TYPE_MISMATCH/)
    assert.deepEqual(readFileSync(output), previous)

    function reject(name, token, reason = /invalid or unsupported source/) {
      const text = readFileSync(join(dir, name + ".wat"), "utf8")
      const at = text.indexOf(token)
      assert.notEqual(at, -1, token)
      const error = guest(WASI, compiler, build(name), 2)
      assert.match(error, reason)
      assert.match(error, new RegExp("near byte " + Buffer.byteLength(text.slice(0, at)) + "\\b"))
      assert.deepEqual(readFileSync(output), previous)
    }
    sites.forEach((token, i) => reject("invalid" + i, token))
    for (const [body, token, reason] of [
      ["(func try nop end)", "try", /unknown operator/],
      ["(func catch 0)", "catch", /unknown operator/],
      ["(func catch_all)", "catch_all", /unknown operator/],
      ["(func rethrow 0)", "rethrow", /unknown operator/],
      ["(func delegate 0)", "delegate", /unknown operator/],
      ["(tag $e) (func (throw $e nop))", "nop"],
      ["(func (try_table $self (catch_all $self)))", "$self)))"],
      ["(tag) (func (try_table (catch_ref 0 0)))", "(catch_ref", /TYPE_MISMATCH/],
      ["(tag (param i64)) (func (result i32) (try_table (catch 0 0)) unreachable)", "(catch ", /TYPE_MISMATCH/],
      ["(tag) (func (try_table (catch_all 0 1)))", "1"],
      ["(tag $t) (func (type 0))", "0"],
      ["(func $f) (func (throw $f))", "$f))"],
      ["(tag) (import \"x\" \"y\" (tag))", "(import"],
      ["(tag $e) (tag $e (param i64))", "$e (param"],
    ]) {
      writeFileSync(join(dir, "bad.wat"), "(module ;; λ🌊\r\n  " + body + ")")
      reject("bad", token, reason)
    }

    // Only the entry owns the native tag. A linked library cannot address
    // it by index, even though its import has already been encoded.
    const leaf = '(module (func (export "f") throw 0))'
    writeFileSync(join(dir, "leaf.watt"), leaf)
    writeFileSync(join(dir, "entry.wat"), '(module (import "x" "e" (tag)) (import-source "leaf.watt" "f" (func)))')
    const error = guest(WASI, compiler, build("entry"), 2)
    assert.ok(error.includes("leaf.watt: compiler: invalid or unsupported source near byte " + leaf.indexOf("0")), error)
    assert.deepEqual(readFileSync(output), previous)
  }
  console.log("PASS C1/C3 compile-only: matching bytes, WABT validation, V8 behavior, rejections and preserved output")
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

  for (const file of [null, c1, c3]) {
    const compiler = file && new WebAssembly.Module(readFileSync(file))
    function build(name, status) {
      const args = ["build", name + ".wat", "-o", "saved.wasm"]
      if (compiler) return guest(WASI, compiler, args, status)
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
  const guests = args.length === 3 && args[0] === "--guest-compile"
  assert.ok(!args.length || ((baseline || candidate || guests) && process.env.WATT),
    "expected no arguments, or WATT and --native-compile, --guest-compile C1 C3 or --disabled C1 C3 runtime")
  checkReferences()
  if (baseline || candidate || guests) {
    const cli = resolve(process.env.WATT)
    assert.equal(run(cli, ["run", "scalar.wasm", "--invoke", "caught"]).stdout.trim(), "42")
    assert.match(run(cli, ["run", "scalar.wasm", "--invoke", "trap"], 2).stderr, /wasm backtrace:[\s\S]+unreachable/)
    if (baseline) await checkDisabled(cli, ...args.slice(1))
    else if (guests) await checkGuests(cli, args.slice(1))
    else checkNativeCompile(cli)
  }
} finally {
  rmSync(dir, { recursive: true, force: true })
}
