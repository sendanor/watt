// Run only in an isolated checkout with an explicitly selected seed CLI.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { isAbsolute, join } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "../../scripts/default-host-env.mjs"

const cli = process.env.WATT
assert.ok(cli && isAbsolute(cli), "set WATT to the absolute path of the reviewed seed CLI")
const source = readFileSync(new URL("../../bootstrap/compiler.watt", import.meta.url), "utf8")
const closed = "(global $private-gc-build i32 (i32.const 0))"
assert.equal(source.split(closed).length, 2)
const privateSource = source.replace(closed, "(global $private-gc-build i32 (i32.const 1))")
const root = mkdtempSync(join(tmpdir(), "watt-gc-dispatch-"))
const read = name => readFileSync(join(root, name))
const write = (name, data) => writeFileSync(join(root, name), data)
const digest = data => createHash("sha256").update(data).digest("hex")
const prior = Buffer.from("keep the last good output")

function compile(compiler, input, status = 0, mode = "build") {
  write("entry.watt", input)
  write("out.wasm", prior)
  const fd = openSync(join(root, "stderr"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", mode, "entry.watt", "-o", "out.wasm"],
      preopens: { "/home": root }, returnOnExit: true, stderr: fd,
    })
    const code = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("stderr").toString()
    assert.equal(code, status, mode + " " + input.slice(0, 160) + " " + error)
    const bytes = read("out.wasm")
    if (status) {
      assert.deepEqual(bytes, prior)
      assert.match(error, /near byte [0-9]+|compiler: capacity exceeded/)
    } else {
      assert.equal(error, "")
      assert.ok(WebAssembly.validate(bytes))
    }
    return bytes
  } finally { closeSync(fd) }
}

function generations(label, program) {
  write("compiler.watt", program)
  const build = spawnSync(cli, ["build", "compiler.watt", "--no-cache", "-o", label + ".wasm"], {
    cwd: root, env: defaultHostEnv, timeout: 15000,
  })
  if (build.error) throw build.error
  assert.equal(build.status, 0, build.stderr.toString())
  const bytes = read(label + ".wasm")
  const c1 = new WebAssembly.Module(bytes)
  const c2 = compile(c1, program)
  const c3 = compile(new WebAssembly.Module(c2), program)
  assert.deepEqual(c2, c3)
  console.log(label, "C1", digest(bytes), "C2=C3", digest(c3))
  return [c1, new WebAssembly.Module(c3)]
}

// Compile the probe separately. Neither command compiler exposes these exports.
function checkIdentities(compilers) {
  const probes = readFileSync(new URL("guest-type-layout-probe.watt.txt", import.meta.url), "utf8")
  const end = privateSource.lastIndexOf("\n)")
  assert.ok(end > 0)
  const instrumented = privateSource.slice(0, end) + "\n" + probes + privateSource.slice(end)
  const copies = compilers.map(c => compile(c, instrumented))
  assert.deepEqual(copies[0], copies[1])
  const wasm = new WebAssembly.Module(copies[0])
  const wasi = new WASI({ version: "preview1", returnOnExit: true })
  const { exports } = new WebAssembly.Instance(wasm, wasi.getImportObject())
  assert.equal(exports.gc_canonical_reference_probe(), 2)
  console.log("PASS canonical A/B/A identities, nullability and raw remapping", digest(copies[0]))
}

const entry = `(module
  (rec (type $Cell (struct (field (mut i32))))
       (type $Cells (array (ref $Cell))))
  (func (export "main") (result i32)
    (call $read (array.new_fixed $Cells 1 (struct.new $Cell (i32.const 42)))))
  (func $read (param (ref $Cells)) (result i32)
    (struct.get $Cell 0 (array.get $Cells (local.get 0) (i32.const 0)))))`
const packed = `(module
  (rec (type $A (array (mut i8))))
  (func (export "main") (result i32) (local (ref null $A))
    (local.set 0 (array.new_fixed $A 1 (i32.const 0)))
    (call $put (local.get 0))
    (array.get_u $A (local.get 0) (i32.const 0)))
  (func $put (param (ref null $A))
    (array.set $A (local.get 0) (i32.const 0) (i32.const 298))))`
const scalar = '(module (func (export "main") (result i32) i32.const 42))'
const typed = `(module (type $F (func (result i32)))
  (func $answer (type $F) i32.const 42) (elem declare func $answer)
  (func (export "main") (result i32) ref.func $answer call_ref $F))`
const answer = bytes => assert.equal(new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.main(), 42)
const invalid = [
  packed.replace("array.get_u", "array.get"),
  packed.replace("(mut i8)", "(mut i32)"),
  entry.replace("struct.get $Cell 0", "struct.get $Cell 1"),
  entry.replace("struct.get $Cell 0", "struct.get $Cells 0"),
  entry.replace("struct.get $Cell 0", "array.len"),
  entry.replace("(i32.const 42)", "(i64.const 42)"),
  entry.replace("(ref $Cells)", "(ref $Cell)"),
  entry.replace("(struct.new $Cell (i32.const 42))", "(ref.null $Cell)"),
  entry.replace("call $read", "call $readMore"),
  entry.replace("(func $read", '(import "env" "in" (func)) (func $read'),
  entry.replace("(func $read", '(import-source "entry.watt" "main" (func $bad)) (func $read'),
  entry.replace("(call $read", "(effects) (call $read"),
  entry.replace("(call $read", "(test (expect 42)) (call $read"),
  entry + " (@unknown)",
  entry.replace("(rec", '(@custom "watt.tests.v1" "opaque") (rec'),
  ";; @coverage lines >= 50%\n" + entry,
  entry + " (module)",
  entry.replace("(func $read", Array.from({ length: 430 }, (_, i) => "(func $x" + i + ")").join(" ") + "(func $read"),
]
try {
  const ordinary = generations("ordinary", source)
  const authorized = generations("private", privateSource)
  checkIdentities(authorized)
  for (const program of [scalar, typed]) {
    const results = [...ordinary, ...authorized].map(c => compile(c, program))
    for (const bytes of results) assert.deepEqual(bytes, results[0])
    answer(results[0])
  }
  for (const c of ordinary) compile(c, entry, 2)
  write("aggregate.watt", entry)
  const dependent = '(module (import-source "aggregate.watt" "main" (func $read (result i32))))'
  const outputs = []
  const packedOutputs = []
  const length = packed.replace("(array.get_u $A (local.get 0) (i32.const 0))",
    "(i32.add (array.len (local.get 0)) (i32.const 41))")
  for (const c of authorized) {
    answer(compile(c, length))
    const bytes = compile(c, packed)
    answer(bytes)
    packedOutputs.push(bytes)
    compile(c, packed.replace("(mut i8)", "i8"), 2)
    outputs.push(compile(c, entry))
    for (const mode of ["check", "target", "cover", "mapped", "bound"]) compile(c, entry, 2, mode)
    for (const input of [...invalid, dependent]) compile(c, input, 2)
    outputs.push(compile(c, entry.replaceAll("$Cell", "$Renamed")))
  }
  for (const bytes of outputs) assert.deepEqual(bytes, outputs[0])
  assert.deepEqual(packedOutputs[0], packedOutputs[1])
  console.log("PASS C1/C3 packed mutation returns 42 and immutable rejection preserves output", digest(packedOutputs[0]))
  answer(outputs[0])
  console.log("PASS private GC dispatch, scalar and typed parity, ordinary and private denials", digest(outputs[0]))
} finally { rmSync(root, { recursive: true, force: true }) }
