// Compile only. In normal mode pass C1 and C3 from the same bootstrap run.
// --probe accepts one locally assembled guest for early diagnostics.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const files = process.argv.slice(2)
const probe = files[0] === "--probe"
if (probe) files.shift()
assert.equal(files.length, probe ? 1 : 2, "expected C1 C3 or --probe GUEST")
const hash = data => createHash("sha256").update(data).digest("hex")
const compilers = files.map(file => {
  const wasm = readFileSync(file)
  return { id: hash(wasm), guest: new WebAssembly.Module(wasm) }
})
const cli = resolve(process.env.WATT || "target/debug/watt")
if (!probe) {
  assert.notEqual(compilers[0].id, compilers[1].id)
  compilers.unshift({ id: hash(readFileSync(cli)) })
}
const work = mkdtempSync(join(tmpdir(), "watt-threads-"))
const out = join(work, "target.wasm")
const args = ["build", "source.wat", "-o", "target.wasm"]

// Natural alignment uses the bytes accessed, even for narrow RMW.
const ops = [
  ["memory.atomic.notify", 4, [32,32], 32],
  ["memory.atomic.wait32", 4, [32,32,64], 32],
  ["memory.atomic.wait64", 8, [32,64,64], 32],
  ["atomic.fence", 0, [], 0],
]
for (const kind of ["load","store","add","sub","and","or","xor","xchg","cmpxchg"]) {
  for (const [type,width] of [[32,32],[64,64],[32,8],[32,16],[64,8],[64,16],[64,32]]) {
    const narrow = width < type
    const size = narrow ? width : ""
    const unsigned = narrow ? "_u" : ""
    const name = kind === "load" ? "load" + size + unsigned
      : kind === "store" ? "store" + size : "rmw" + size + "." + kind + unsigned
    const operands = [32]
    if (kind !== "load") operands.push(type)
    if (kind === "cmpxchg") operands.push(type)
    ops.push(["i" + type + ".atomic." + name, width / 8, operands, kind === "store" ? 0 : type])
  }
}
assert.equal(new Set(ops.map(x => x[0])).size, 67)

function corpus(folded) {
  const fields = ops.map(([name,bytes,inputs,result]) => {
    const op = name + (bytes ? " align=" + bytes : "")
    const values = inputs.map((type,i) => "i" + type + ".const " + i)
    const expression = folded ? "(" + [op,...values.map(x => "(" + x + ")")].join(" ") + ")"
      : [...values,op].join(" ")
    return "(func " + (result ? "(result i" + result + ") " : "") + expression + ")"
  })
  return "(module (memory 1 2 shared)\n" + fields.join("\n") + ")\n"
}

// The compiler may pad lengths and intern signatures differently from WABT.
// Compare code bodies and the memory descriptor instead of section offsets.
function bodies(data) {
  assert(WebAssembly.validate(data))
  let p = 8
  function uint() {
    let n = 0
    for (let shift = 0; shift <= 28; shift += 7) {
      assert(p < data.length)
      const b = data[p++]
      n += (b & 127) * 2 ** shift
      if (b < 128) return n
    }
    assert.fail("overlong length")
  }
  const code = []
  let memory
  while (p < data.length) {
    const id = data[p++]
    const end = uint() + p
    assert(end <= data.length)
    if (id === 5) memory = data.subarray(p,end)
    if (id === 10) {
      const count = uint()
      for (let i = 0; i < count; ++i) {
        const stop = uint() + p
        assert(stop <= end)
        code.push(data.subarray(p,stop))
        p = stop
      }
      assert.equal(p,end)
    }
    p = end
  }
  assert.deepEqual(memory, Buffer.from([1,3,1,2]))
  assert.equal(code.length, 67)
  return code
}
function command(exe, argv, status = 0) {
  const r = spawnSync(exe,argv,{cwd:work,env:defaultHostEnv,timeout:15000})
  if (r.error) throw r.error
  assert.equal(r.status,status,exe + " " + r.stderr)
}
function build(guest, status) {
  if (!guest) return command(cli,[...args,"--no-cache"],status)
  const fd = openSync(join(work,"stderr"),"w")
  try {
    const wasi = new WASI({version:"preview1", args:["compiler",...args], stderr:fd,
      preopens:{"/home":work}, returnOnExit:true})
    const rc = wasi.start(new WebAssembly.Instance(guest,wasi.getImportObject()))
    assert.equal(rc,status,readFileSync(join(work,"stderr"),"utf8"))
  } finally { closeSync(fd) }
}

try {
  const inputs = new Map()
  for (const folded of [false,true]) {
    const text = corpus(folded)
    writeFileSync(join(work,"source.wat"),text)
    command("wat2wasm",["--enable-threads","source.wat","-o","reference.wasm"])
    const expected = bodies(readFileSync(join(work,"reference.wasm")))
    for (const {id,guest} of compilers) {
      writeFileSync(out,"prior")
      build(guest,0)
      const saved = readFileSync(out)
      assert.deepEqual(bodies(saved),expected)
      if (inputs.has(id)) assert.deepEqual(inputs.get(id),saved)
      inputs.set(id,saved)
      console.log(JSON.stringify({id,folded,input:hash(text),output:hash(saved),operations:67}))
    }
  }
  const rejected = [
    "(memory 1 shared)", "(memory 2 1 shared)", "(memory i64 1 shared)",
    "(memory 1) (func i32.const 0 i32.atomic.load align=2 drop)",
    "(memory 1) (func i32.const 0 i64.atomic.load8_u align=8 drop)",
    "(memory 1) (func i32.const 0 i32.const 1 i32.const 2 memory.atomic.wait32 drop)",
    "(memory 1) (func i32.const 0 i32.atomic.load 1 drop)",
    "(memory 1) (memory i64 1) (func i32.const 0 i32.atomic.load 0 offset=4294967296 drop)",
    "(memory i64 1) (func i32.const 0 i32.atomic.load drop)",
    "(func atomic.fence align=1)",
  ]
  for (const {id,guest} of compilers) {
    const saved = inputs.get(id)
    writeFileSync(out,saved)
    for (const field of rejected) {
      writeFileSync(join(work,"source.wat"),"(module " + field + ")")
      build(guest,2)
      assert.deepEqual(readFileSync(out),saved)
    }
    console.log(JSON.stringify({id, rejected:rejected.length, preserved:hash(saved)}))
  }
} finally {
  rmSync(work,{force:true,recursive:true})
}
