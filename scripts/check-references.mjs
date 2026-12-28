// WATT=... node scripts/check-references.mjs c1.wasm c3.wasm
// Use --reference-only for WABT and V8, or --native to add just C0.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const files = resolve(import.meta.dirname, "../tests/references")
const invalid = readFileSync(join(files, "invalid.txt"), "utf8").trimEnd().split("\n")
const args = process.argv.slice(2)
const native = args[0] !== "--reference-only"
const guests = new Map()
if (args.length === 2) {
  for (const [i, name] of ["C1", "C3"].entries()) {
    guests.set(name, new WebAssembly.Module(readFileSync(args[i])))
  }
} else {
  assert.ok(args.length === 1 && ["--reference-only", "--native"].includes(args[0]),
    "Supply C1 and C3 or one explicit check mode")
}
const stages = ["WABT", ...(native ? ["C0"] : []), ...guests.keys()]
const features = ["--enable-tail-call", "--enable-extended-const"]
const env = { ...defaultHostEnv }
delete env.WATT_BUILD_CACHE_DIR
delete env.WATT_TEST_CACHE_DIR
const dir = mkdtempSync(join(tmpdir(), "watt-references-"))
const read = file => readFileSync(join(dir, file))
const write = (file, data) => writeFileSync(join(dir, file), data)
const remove = () => rmSync(dir, { recursive: true, force: true })
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    remove()
    process.kill(process.pid, signal)
  })
}

function run(cmd, args, expected) {
  const result = spawnSync(cmd, args, { cwd: dir, env, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, expected, [cmd, ...args].join(" ") + "\n" + result.stderr)
  if (expected) assert.ok(result.stderr.length)
  return result.stdout
}

function build(stage, file, rejected = false) {
  const args = [file, "-o", "result.wasm"]
  // Each successful compiler must create its own result. Leave the last
  // good output in place when checking failed builds for accidental writes.
  if (!rejected) rmSync(join(dir, "result.wasm"), { force: true })
  if (stage === "WABT") {
    run("wat2wasm", [...features, ...args], rejected ? 1 : 0)
  } else if (stage === "C0") {
    run(cli, ["build", ...args], rejected ? 2 : 0)
  } else {
    const stderr = openSync(join(dir, "error.log"), "w")
    try {
      const wasi = new WASI({
        version: "preview1", args: ["compiler", "build", ...args],
        preopens: { "/home": dir }, returnOnExit: true, stderr,
      })
      const status = wasi.start(new WebAssembly.Instance(guests.get(stage), wasi.getImportObject()))
      assert.equal(status, rejected ? 2 : 0, stage + " " + file + "\n" + read("error.log"))
      if (rejected) assert.ok(read("error.log").length)
    } finally {
      closeSync(stderr)
    }
  }
  return read("result.wasm")
}

// The reference object and two tables exist only inside this independent
// embedding. The pure CLI has no authority to supply any of these imports.
function exercise(name, module) {
  const state = {
    object: { label: "opaque identity" },
    values: new WebAssembly.Table({ element: "externref", initial: 1, maximum: 2 }),
    dispatch: new WebAssembly.Table({ element: "anyfunc", initial: 1, maximum: 1 }),
  }
  const api = new WebAssembly.Instance(module, { state }).exports
  assert.equal(api.main(), 42)
  if (name === "dispatch") {
    assert.equal(api.first.get(0)(), 40)
    assert.equal(api.next.get(2)(), 2)
    assert.throws(api.main, WebAssembly.RuntimeError) // The passive segment was dropped.
    for (const trap of [api.null_call, api.wrong_type, api.outside, () => api.empty(-1)]) {
      assert.throws(trap, WebAssembly.RuntimeError)
    }
    assert.equal(api.empty(1), 1)
    assert.equal(api.choose(0), 2)
    assert.equal(api.choose(1), 42)
    assert.equal(api.empty(2), 0)
    assert.throws(() => api.fill(3), WebAssembly.RuntimeError)
    assert.equal(api.next.get(1)(), 42) // Failed fill made no partial writes.
    api.fill(2)
    assert.equal(api.next.get(2)(), 40)
    assert.equal(api.first.get(2)(), 42)
    assert.equal(api.grow(), 3)
    assert.equal(api.next.get(3)(), 2)
    assert.equal(api.grow(), -1)
    assert.equal(api.size(), 4)
    assert.equal(api.first.length, 3)
  } else if (name === "extern") {
    assert.equal(api.pick(state.object, 0), null)
    assert.equal(api.pick(state.object, 1), state.object)
    assert.equal(api.grow(), 2)
    assert.equal(api.values.get(2), state.object)
    assert.equal(api.grow(), -1)
  } else if (name === "imports") {
    assert.equal(state.values.get(0), state.object)
    assert.equal(state.dispatch.get(0)(null), 1)
    assert.equal(state.dispatch.get(0)(state.object), 0)
  } else if (name === "transfer") {
    assert.throws(api.empty, WebAssembly.RuntimeError)
  } else if (name === "segments") {
    assert.equal(api.dispatch.get(2)(), 42)
    assert.throws(api.main, WebAssembly.RuntimeError)
  }
}

try {
  for (const name of ["dispatch", "extern", "imports", "inline", "transfer", "segments"]) {
    const file = name + ".wat"
    const base = name === "segments" ? resolve(files, "../../examples/compat") : files
    write(file, readFileSync(join(base, file)))
    let expected
    for (const stage of stages) {
      const bytes = build(stage, file)
      const module = new WebAssembly.Module(bytes)
      const signature = {
        imports: WebAssembly.Module.imports(module),
        exports: WebAssembly.Module.exports(module).sort((a, b) => a.name.localeCompare(b.name)),
      }
      if (stage === "WABT") expected = signature
      assert.deepEqual(signature, expected, stage + " " + file)
      run("wasm-validate", [...features, "result.wasm"], 0)
      run("wasm-validate", [...features, "--disable-reference-types", "result.wasm"], name === "segments" ? 0 : 1)
      exercise(name, module)
      if (native) {
        const out = run(cli, ["run", "result.wasm"], name === "imports" ? 2 : 0)
        assert.equal(out.toString(), name === "imports" ? "" : "42\n")
      }
    }
  }
  const saved = read("result.wasm")
  for (const source of invalid) {
    write("invalid.wat", source)
    for (const stage of stages) {
      assert.deepEqual(build(stage, "invalid.wat", true), saved, stage + " " + source)
    }
  }
  console.log("PASS", stages.join("/"), "references, five modules, scalar control and", invalid.length, "rejections")
} finally {
  remove()
}
