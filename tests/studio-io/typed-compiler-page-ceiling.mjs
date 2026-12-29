// Actual uninstrumented typed C1/C3, bounded external V8 page ceiling.
// This diagnostic changes neither the compiler nor any public grant.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { WASI } from "node:wasi";
const [pin, c1, c3, scratch, ...extra] = process.argv.slice(2);
const ceilingArgument=process.execArgv.find(a=>a.startsWith("--wasm-max-mem-pages="));
const ceiling=Number(ceilingArgument?.split("=")[1]);
assert(/^[0-9a-f]{64}$/.test(pin ?? "") && c1 && c3 && scratch && !extra.length && [242,243,246,247,248].includes(ceiling),
  "usage: node --wasm-max-mem-pages=242|243|246|247|248 typed-compiler-page-ceiling.mjs PIN C1.wasm C3.wasm EMPTY_PRIVATE_DIR");
const root=resolve(scratch); assert.deepEqual(readdirSync(root),[]);
const sha=data=>createHash("sha256").update(data).digest("hex");
const emit=row=>console.log(JSON.stringify(row));
const scalar='(module (func (export "main") (result i32) i32.const 42))';
const basic=`(module (type $T (func (result i32)))
  (func $f (export "f") (type $T) i32.const 42)
  (func $apply (param $r (ref $T)) (result i32) local.get 0 call_ref $T)
  (func (export "main") (result i32) ref.func $f call $apply))`;
// Initial canonical record payload is 262144 - 212992 = 49152 bytes.
// T0 has 3 signature bytes => 14 record bytes. Every subsequent 126-param
// signature has 128 signature bytes => 264 record bytes. Referencing the
// last declaration ensures the full chain is canonicalized and emitted.
function chain(count) {
  const types=Array.from({length:count},(_,i)=>`(type $T${i+1} (func (param (ref null $T${i}) ${"i32 ".repeat(125)})))`).join("\n");
  return `(module (type $T0 (func (result i32))) ${types}
    (func (export "probe") (param (ref null $T${count})) (result i32) local.get 0 ref.is_null))`;
}
const start=performance.now(), outcomes=new Map();
emit({kind:"header",pin,ceiling,node:process.version,v8:process.versions.v8,c1_sha256:sha(readFileSync(c1)),c3_sha256:sha(readFileSync(c3)),
  sidecar_pages:33,canonical_initial_pages:4,canonical_initial_record_bytes:49152});
for(const [generation,path] of [["c1",c1],["c3",c3]]) {
  const compiler=new WebAssembly.Module(readFileSync(path)), work=join(root,generation); mkdirSync(work,{mode:0o700});
  assert(WebAssembly.Module.imports(compiler).every(i=>i.module==="wasi_snapshot_preview1"));
  const input=join(work,"in.watt"),output=join(work,"out.wasm"),cases=[];
  let serial=0;
  function compile(label,source,rejected,expectedPages,check) {
    const prior=existsSync(output)?readFileSync(output):null;
    writeFileSync(input,source);
    const stdoutPath=join(root,`${generation}-${++serial}.stdout`), stderrPath=join(root,`${generation}-${serial}.stderr`);
    const stdout=openSync(stdoutPath,"wx",0o600), stderr=openSync(stderrPath,"wx",0o600);
    let status,initial,final; const began=performance.now();
    try {
      const wasi=new WASI({version:"preview1",args:["compiler","build","in.watt","-o","out.wasm"],preopens:{"/home":work},returnOnExit:true,stdout,stderr});
      const instance=new WebAssembly.Instance(compiler,wasi.getImportObject());
      initial=instance.exports.memory.buffer.byteLength/65536;
      status=wasi.start(instance); final=instance.exports.memory.buffer.byteLength/65536;
    } finally { closeSync(stdout);closeSync(stderr); }
    const diagnostic=readFileSync(stderrPath,"utf8"),current=existsSync(output)?readFileSync(output):null;
    const row={kind:"case",generation,label,status,diagnostic,source_sha256:sha(source),source_bytes:Buffer.byteLength(source),
      initial_pages:initial,final_pages:final,output_sha256:current&&sha(current),previous_sha256:prior&&sha(prior),wall_ms:performance.now()-began};
    emit(row); assert.equal(readFileSync(stdoutPath).length,0); assert.equal(readFileSync(input,"utf8"),source);
    assert.equal(initial,210,label); assert.equal(final,expectedPages,label); assert.equal(status,rejected?2:0,label);
    if(rejected) { assert.equal(diagnostic,"compiler: capacity exceeded\n"); assert(prior); assert.deepEqual(current,prior); }
    else { assert.equal(diagnostic,""); assert(current&&WebAssembly.validate(current)); check(new WebAssembly.Instance(new WebAssembly.Module(current),{}).exports); }
    cases.push([label,status,diagnostic,row.output_sha256,row.previous_sha256,initial,final]);
    return current;
  }
  const original=compile("scalar-baseline",scalar,false,210,e=>assert.equal(e.main(),42));
  if(ceiling<247) {
    compile("typed-first-allocation",basic,true,ceiling<243?210:243);
    assert.deepEqual(compile("fresh-scalar-recovery",scalar,false,210,e=>assert.equal(e.main(),42)),original);
  } else {
    const minimal=compile("typed-first-allocation",basic,false,247,e=>assert.equal(e.main(),42));
    const before=compile("canonical-record-growth-before",chain(186),false,247,e=>assert.equal(e.probe(null),1));
    compile("canonical-record-growth-next",chain(187),ceiling===247,ceiling===247?247:248,e=>assert.equal(e.probe(null),1));
    assert.deepEqual(compile("fresh-typed-recovery",basic,false,247,e=>assert.equal(e.main(),42)),minimal);
    assert.deepEqual(compile("fresh-scalar-recovery",scalar,false,210,e=>assert.equal(e.main(),42)),original);
    assert(before.length>0);
  }
  if(generation==="c1") outcomes.set(ceiling,cases); else assert.deepEqual(cases,outcomes.get(ceiling));
}
emit({kind:"end",pin,ceiling,pass:true,wall_ms:performance.now()-start});
