// Real offline Worker role-8 editor route: a nested compiler failure is
// recoverable within the same request stream and a fresh private instance.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
const [stage,pin,...extra]=process.argv.slice(2);
assert(stage && /^[0-9a-f]{40,64}$/.test(pin ?? "") && !extra.length,
  "usage: editor-query-recovery.mjs VERIFIED_STAGE FULL_PIN");
const sha=data=>createHash("sha256").update(data).digest("hex");
const emit=row=>console.log(JSON.stringify(row));
const base=resolve(stage), manifestBytes=readFileSync(join(base,"local-stage.json")), manifest=JSON.parse(manifestBytes);
assert.equal(manifest.revision,pin);
const pins={}, binaries={};
for(const name of ["compiler","runtime","source","editor","wasm.mjs","policy.mjs"]) {
  const path=`worker/${name.endsWith(".mjs")?name:name+".wasm"}`, data=readFileSync(join(base,path));
  pins[name]=sha(data);
  if(name.endsWith(".mjs")) { assert.equal(pins[name],manifest.inputs[path].sha256); assert.equal(data.length,manifest.inputs[path].size); }
  else { assert.equal(pins[name],manifest.files[path]); binaries[name]=data; }
}
const {candidate}=await import(pathToFileURL(join(base,"worker/wasm.mjs")));
const {hostPolicy}=await import(pathToFileURL(join(base,"worker/policy.mjs")));
const modules=Object.fromEntries(Object.entries(binaries).map(([name,data])=>[name,new WebAssembly.Module(data)]));
const runtime=hostPolicy(modules,{}).runtime;
const uri="file:///home/a.watt", opened="(module (record $Cell (field $value i32)))";
const saved=Object.freeze({"a.watt":"(module (record $Cell (field $other i64)))"});
const original=sha(JSON.stringify(saved));
const argsBytes=Buffer.byteLength("compiler.wasm\0record-layout\0input.watt\0\0");
const fits="x".repeat(3584-argsBytes), over=fits+"x";
function wire(request) {
  const body=JSON.stringify(request); return `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`;
}
const select=(id,name)=>({jsonrpc:"2.0",id,method:"watt/query",params:{textDocument:{uri},select:`(type "${name}")`}});
const init=[{jsonrpc:"2.0",id:0,method:"initialize",params:{}},
  {jsonrpc:"2.0",method:"initialized"},
  {jsonrpc:"2.0",method:"textDocument/didOpen",params:{textDocument:{uri,version:1,text:opened}}}];
const end=[{jsonrpc:"2.0",id:4,method:"shutdown"},{jsonrpc:"2.0",method:"exit"}];
function parse(text) {
  const all=Buffer.from(text); let p=0; const result=[];
  while(p<all.length) {
    const at=all.indexOf("\r\n\r\n",p); assert(at>=0);
    const head=all.subarray(p,at).toString("ascii"), match=/^Content-Length: ([0-9]+)$/.exec(head); assert(match,head);
    const length=Number(match[1]); p=at+4; assert(p+length<=all.length); result.push(JSON.parse(all.subarray(p,p+length))); p+=length;
  }
  return result;
}
function run(label,requests) {
  const wireText=[...init,...requests,...end].map(wire).join("");
  const start=performance.now();
  const raw=candidate(runtime,binaries.editor,[binaries.compiler,wireText],saved,[],8,binaries.source);
  assert.equal(raw.calls.length,0); assert.equal(raw.writes.size,0);
  assert.equal(sha(JSON.stringify(saved)),original);
  const replies=parse(raw.output); assert.equal(new Set(replies.map(r=>r.id)).size,replies.length);
  const results=Object.fromEntries(replies.map(r=>[r.id,r]));
  emit({kind:"case",label,transcript_bytes:Buffer.byteLength(wireText),transcript_sha256:sha(wireText),response_sha256:sha(raw.output),
    responses:replies.map(r=>({id:r.id,error:r.error??null,result_sha256:r.result===undefined?null:sha(JSON.stringify(r.result))})),
    snapshot_sha256:original,proposed_writes:0,launches:0,wall_ms:performance.now()-start});
  assert.equal(results[0].error,undefined); assert.equal(results[4].error,undefined);
  return results;
}
emit({kind:"header",pin,stage_manifest_sha256:sha(manifestBytes),pins,node:process.version,
  scope:"real staged Worker role 8, no publication or provider calls",saved_sha256:original});
const reference=run("fresh-valid",[select(3,"Cell")]);
const recovered=run("nested-denials-then-valid",[select(1,fits),select(2,over),select(3,"Cell")]);
assert.equal(Object.keys(recovered).length,Object.keys(reference).length+2);
assert(recovered[1].error && recovered[2].error);
assert.match(JSON.stringify(recovered[1].error),/unknown record/i);
assert.match(JSON.stringify(recovered[2].error),/record layout failed/i);
assert.deepEqual(recovered[3],reference[3]); assert.equal(recovered[3].error,undefined);
assert.match(JSON.stringify(recovered[3].result),/"offset":0/);
assert.match(JSON.stringify(recovered[3].result),/value/);
assert(!JSON.stringify(recovered[3].result).includes("other"));
const fresh=run("fresh-after-denials",[select(3,"Cell")]);
assert.deepEqual(fresh,reference);
emit({kind:"end",pass:true,compiler_argv_fit_bytes:argsBytes+fits.length,compiler_argv_rejected_bytes:argsBytes+over.length,
  valid_result_sha256:sha(JSON.stringify(reference[3])),snapshot_preserved:true});
