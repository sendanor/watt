import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync as file, writeFileSync as put, mkdirSync, openSync, closeSync } from "node:fs";
import { resolve, join } from "node:path";
import { WASI } from "node:wasi";
const sha = data => createHash("sha256").update(data).digest("hex");
// Run under Node 24 with one process-local --wasm-max-mem-pages=N.
// Supply compiler paths and their independently reviewed lowercase hashes.
// Each invocation owns a separate subdirectory in the caller's private scratch.
const [out, c1, hash1, c3, hash3, ...rest] = process.argv.slice(2);
assert(c1 && c3 && [hash1, hash3].every(s => /^[a-f0-9]{64}$/.test(s)),
  "usage: typed-compiler-pages.mjs SCRATCH C1 SHA256_C1 C3 SHA256_C3");
const arg = process.execArgv.find(a => a.startsWith("--wasm-max-mem-pages="));
const cap = Number(arg?.split("=")[1]);
assert(out && !rest.length && [242,243,246,247,248,249].includes(cap));
const ordinary = '(module (func (export "main") (result i32) i32.const 41))';
const [direct,tail] = file(new URL("../typed-references/ordinary.txt", import.meta.url),"utf8").trim().split("\n");
const local = direct.replace('ref.func $f call_ref $t','(local $r (ref $t)) ref.func $f local.set $r local.get $r call_ref $t');
assert.notEqual(local,direct);
const fixtures = [["control",ordinary,210],["direct", direct,247],["tail",tail,247],["local",local,248]];
let sc=0;
const reference=[];
for (const [generation, path, digest] of [["c1",c1,hash1],["c3",c3,hash3]]) {
 const bytes = file(path);
 assert.equal(sha(bytes),digest);
 const module = new WebAssembly.Module(bytes);
 const work=resolve(out,generation+"-"+cap);
 mkdirSync(work,{mode:0o700});
 const input=join(work,"in.wat"), output=join(work,"out.wasm");
 const previous = Buffer.from("prior saved result\n");
 const run = ([id,source,need],label=id) => {
   sc++; put(input,source); put(output,previous);
   const err=join(work,label+".err"), stdout=join(work,label+".out");
   const e=openSync(err,"wx",0o600), o=openSync(stdout,"wx",0o600);
   const io = new WASI({version:"preview1", args:["compiler","build","in.wat","-o","out.wasm"], preopens:{"/home":work}, returnOnExit:true, stdout:o, stderr:e});
   const guest=new WebAssembly.Instance(module,io.getImportObject());
   const pages=()=>guest.exports.memory.buffer.byteLength/65536;
   const before=pages();
   const status=io.start(guest); closeSync(o); closeSync(e);
   const after=pages(), diagnostic=file(err,"utf8"), result=file(output), denied=cap<need;
   const row = {generation,compiler:digest,cap,label,need,before,after,status,source:sha(source),output:sha(result),diagnostic,stdout:file(stdout).length};
   console.log(JSON.stringify(row));
   assert.equal(file(input,"utf8"),source);assert.equal(before,210);assert.equal(row.stdout,0);
   assert.equal(status,denied ? 2 : 0);
   assert.equal(after,denied ? (cap<243 ? 210 : cap<247 ? 243 : 247) : need);
   if (denied) {
     assert.equal(diagnostic,"compiler: capacity exceeded\n");assert.deepEqual(result,previous);
   } else {
     assert.equal(diagnostic,"");assert(WebAssembly.validate(result));
     assert.equal(new WebAssembly.Instance(new WebAssembly.Module(result),{}).exports.main(),id==="control"?41:42);
   }
   const actual = [cap,label,before,after,status,row.source,row.output,diagnostic];
   if (generation === "c1") reference.push(actual);
   else assert.deepEqual(actual,reference.shift());
   return denied;
 };
 for(const pair of fixtures) if(run(pair))run(fixtures[0],pair[0]+"-recovery");
}
assert.equal(sc,cap<247 ? 14 : cap===247 ? 10 : 8);
assert.equal(reference.length,0);
