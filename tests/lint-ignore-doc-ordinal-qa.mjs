// Run only the changed guest query/patch-plan behavior; no WATTLE rebuild.
import assert from "node:assert/strict"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { WASI } from "node:wasi"
const tool = new WebAssembly.Module(readFileSync(process.argv[2]))
const dir = mkdtempSync(join(tmpdir(), "watt-lint-doc-ordinal-"))
const name = "same.wat"
const source = "(module\r\n  ;; @lint-ignore SIMD_I64_PAIR: reason\r\n  ;; Same words.\r\n  ;; Same words.\r\n  (func $f))"
function run(args, expected = 0) {
  const out = openSync(join(dir, "out"), "w"), err = openSync(join(dir, "err"), "w")
  try {
    const wasi = new WASI({version: "preview1", args: ["source", ...args], preopens: {"/home": dir}, returnOnExit: true, stdout: out, stderr: err})
    const status = wasi.start(new WebAssembly.Instance(tool, wasi.getImportObject()))
    assert.equal(status, expected, String(readFileSync(join(dir, "err"))))
  } finally { closeSync(out); closeSync(err) }
  return String(readFileSync(join(dir, "out")))
}
try {
  writeFileSync(join(dir, name), source)
  const view = JSON.parse(run(["query", name]))
  const fields = view.symbols[0].fields
  const offsets = [...source.matchAll(/Same words\./g)].map(x => x.index)
  assert.deepEqual(fields.map(x=>[x.id,x.value,x.span.start]), offsets.map((x,i)=>[`f/doc/description/${i+1}`,"Same words.",x]))
  const patch = (id,old) => {writeFileSync(join(dir,"edit.json"),JSON.stringify({revision:view.revision,edits:[{id,old,value:"Edited."}]}))}
  patch("f/doc/description/0", "@lint-ignore SIMD_I64_PAIR: reason")
  run(["patch-plan",name,"edit.json","--json"],2)
  assert.equal(String(readFileSync(join(dir,name))),source)
  for(const [i,at] of offsets.entries()) {
    patch(`f/doc/description/${i+1}`,"Same words.")
    const result=run(["patch-plan",name,"edit.json","--json"])
    const candidate=JSON.parse(result.split("\n")[0]); assert.equal(candidate,source.slice(0,at)+"Edited."+source.slice(at+"Same words.".length))
    assert.equal(String(readFileSync(join(dir,name))),source)
    assert.equal(JSON.parse(run(["query",name])).revision,view.revision)
  }
  console.log("PASS lint directive reserves old description/0; unchanged-revision /1 and /2 edit original first and second identical comments")
} finally {rmSync(dir,{recursive:true,force:true})}
