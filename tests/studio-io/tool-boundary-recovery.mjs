// Actual sealed guest tools under a synthetic, bounded WASI transport.
// This does not execute a child or publish disk writes. The shell's launch
// callback records only the vector; existing WATTLE rollback tests are distinct.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
const [stage, pin, scope, ...extra] = process.argv.slice(2);
assert(stage && /^[0-9a-f]{40,64}$/.test(pin ?? "") && ["library", "shell", "source"].includes(scope) && !extra.length,
  "usage: tool-boundary-recovery.mjs VERIFIED_STAGE FULL_PIN library|shell|source");
const sha = data => createHash("sha256").update(data).digest("hex");
const manifestRaw = readFileSync(join(stage, "local-stage.json"));
const manifest = JSON.parse(manifestRaw);
assert.equal(manifest.revision, pin);
const path = `worker/${scope === "shell" ? "watt" : scope}.wasm`;
const binary = readFileSync(join(stage, path));
assert.equal(sha(binary), manifest.files[path]);
const mod = new WebAssembly.Module(binary);
const emit = row => console.log(JSON.stringify(row));
const utf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const capacity = 4 << 20;
const invalidCatalog = "library: invalid or oversized catalog\n";
const start = performance.now();
emit({ kind: "header", pin, scope, module_sha256: sha(binary), manifest_sha256: sha(manifestRaw), node: process.version,
  transport: "bounded synthetic WASI, no filesystem writes or child execution" });

function run(label, argv, input, expected, { shortRead = 257, shortWrite = 257, zeroWrite = false, childStatus = 0 } = {}) {
  const original = sha(input), args = argv.map(value => Buffer.from(value + "\0"));
  const argc = args.length, argBytes = args.reduce((n, arg) => n + arg.length, 0);
  let instance, cursor = 0, readCalls = 0, writeCalls = 0, sizesCalls = 0, getCalls = 0;
  let status = 0, launched = [], invalidFdCalls = 0, zeroed = false;
  const out = [null, { hash: createHash("sha256"), bytes: 0, text: [] }, { hash: createHash("sha256"), bytes: 0, text: [] }];
  const stop = {};
  const memory = () => Buffer.from(instance.exports.memory.buffer);
  const u32 = (p, value) => memory().writeUInt32LE(value >>> 0, p);
  const get = p => memory().readUInt32LE(p);
  function range(p, n) { const mem = memory(); assert(p >= 0 && n >= 0 && p + n <= mem.length); return mem.subarray(p,p+n); }
  function string(at) { const mem = memory(); assert(at < mem.length); const end = mem.indexOf(0,at); assert(end >= at); return utf8.decode(mem.subarray(at,end)); }
  const wasi = {
    args_sizes_get(c, b) { sizesCalls++; u32(c,argc); u32(b,argBytes); return 0; },
    args_get(p, at) { getCalls++; for (const arg of args) { u32(p,at); range(at,arg.length).set(arg); p+=4; at+=arg.length; } return 0; },
    fd_read(fd, vec, count, done) {
      assert.equal(fd,0); assert.equal(count,1); assert(++readCalls < 100000);
      const p=get(vec), length=get(vec+4), n=Math.min(length,shortRead,input.length-cursor);
      range(p,n).set(input.subarray(cursor,cursor+n)); cursor+=n; u32(done,n); return 0;
    },
    fd_write(fd, vec, count, done) {
      assert([1,2].includes(fd)); assert.equal(count,1); assert(++writeCalls < 100000);
      const p=get(vec), length=get(vec+4), n=zeroWrite && fd === 1 && !zeroed ? (zeroed=true,0) : Math.min(length,shortWrite);
      const data=range(p,n), dst=out[fd]; dst.hash.update(data); dst.bytes+=n;
      if (dst.bytes <= 4096) dst.text.push(Buffer.from(data));
      u32(done,n); return 0;
    },
    proc_exit(code) { status=code; throw stop; },
    path_open() { invalidFdCalls++; return 76; },
    fd_close() { invalidFdCalls++; return 8; },
  };
  const host = { launch(mode,count,p) { assert(count >= 1 && count <= 76); launched.push({mode,args:Array.from({length:count},(_,i)=>string(get(p+4*i)))}); return childStatus; } };
  const allowed = new Set(["args_sizes_get","args_get","fd_read","fd_write","proc_exit","path_open","fd_close"]);
  for (const entry of WebAssembly.Module.imports(mod)) assert(entry.kind === "function" &&
    (entry.module === "wasi_snapshot_preview1" && allowed.has(entry.name) || scope === "shell" && entry.module === "watt_host_v1" && entry.name === "launch"));
  const begin=performance.now();
  instance = new WebAssembly.Instance(mod,{wasi_snapshot_preview1:wasi,watt_host_v1:host});
  try { instance.exports._start(); } catch(error) { if(error !== stop) throw error; }
  const result = out.slice(1).map(dst=>({bytes:dst.bytes,sha256:dst.hash.digest("hex"),text:dst.bytes<=4096?utf8.decode(Buffer.concat(dst.text)):null}));
  emit({kind:"case",label,argc,argv_bytes:argBytes,stdin_bytes:input.length,stdin_sha256:original,status,read_calls:readCalls,
    read_bytes:cursor,write_calls:writeCalls,sizes_calls:sizesCalls,args_get_calls:getCalls,stdout:result[0],stderr:result[1],
    launch_count:launched.length,launch_sha256:sha(JSON.stringify(launched)),zero_write:zeroed,invalid_fd_calls:invalidFdCalls,wall_ms:performance.now()-begin});
  assert.equal(sha(input),original); assert.equal(invalidFdCalls,0); assert.equal(status,expected.status,label);
  if(expected.stderr !== undefined) assert.equal(result[1].text,expected.stderr,label);
  if(expected.stdout !== undefined) assert.equal(result[0].text,expected.stdout,label);
  if(expected.output !== undefined) { assert.equal(result[0].bytes,expected.output.length,label); assert.equal(result[0].sha256,sha(expected.output),label); }
  if(expected.launches !== undefined) assert.deepEqual(launched,expected.launches,label);
  if(expected.argsGets !== undefined) assert.equal(getCalls,expected.argsGets,label);
  return {status,readCalls,writeCalls,readBytes:cursor,launched};
}
const clean = {status:0,stderr:"",launches:[]};
const empty = Buffer.alloc(0);
function library() {
  const target="a/p/control.watt", contents="(module) ;; λ\n";
  const pack = padding => JSON.stringify([{id:"a",owner:"π",projects:[{id:"p",files:[["large.watt",padding],["control.watt",contents]]}]}]);
  function catalog(n, lf) { const suffix=lf?"\n":""; const value=Buffer.from(pack("x".repeat(n-Buffer.byteLength(pack(""))-suffix.length))+suffix); assert.equal(value.length,n); JSON.parse(utf8.decode(value)); return value; }
  // The host-level catalog guard was previously proven. Probe the actual
  // guest read lookahead, optional LF and bounded short writes directly.
  for(const [n,lf] of [[capacity-1,true],[capacity,true],[capacity,false],[capacity+1,true]]) {
    const input=catalog(n,lf), over=n>capacity;
    const expected=over?{status:2,stderr:invalidCatalog,stdout:"",launches:[]}:{...clean,output:lf?input:Buffer.concat([input,Buffer.from("\n")])};
    const r=run(`catalog-export/${n}/lf=${lf}`,["library.wasm","export"],input,expected);
    assert.equal(r.readBytes,n); assert(r.readCalls>1); if(!over) assert(r.writeCalls>1);
  }
  const exact=catalog(capacity,true);
  run("catalog-show/exact",["library.wasm","show",target],exact,{...clean,stdout:contents});
  run("catalog-show/truncated-before-target",["library.wasm","show",target],exact.subarray(0,exact.length>>1),{status:2,stderr:invalidCatalog,stdout:"",launches:[]});
  const small=Buffer.from(pack("abc"));
  const zero=run("catalog-export/zero-progress-write",["library.wasm","export"],small,{status:2,stderr:"",stdout:"",launches:[]},{zeroWrite:true});
  assert.equal(zero.writeCalls,1);
  run("catalog-show/fresh-recovery",["library.wasm","show",target],small,{...clean,stdout:contents});
  // Combined raw UTF-8 path length, independent of host filesystem limits.
  for(const n of [511,512,513]) {
    const leaf="λ"+"x".repeat(n-4-2), path="a/p/"+leaf;
    assert.equal(Buffer.byteLength(path),n);
    const input=Buffer.from(JSON.stringify([{id:"a",owner:"π",projects:[{id:"p",files:[[leaf,contents]]}]}]));
    run(`library-path/${n}`,["library.wasm","show",path],input,n>512?{status:2,stderr:invalidCatalog,stdout:"",launches:[]}:{...clean,stdout:contents});
  }
  for(const n of [3583,3584,3585]) {
    const prefix=["library.wasm","search"], used=prefix.reduce((k,arg)=>k+Buffer.byteLength(arg)+1,1);
    const argv=[...prefix,"x".repeat(n-used)];
    run(`library-argv/${n}`,argv,small,n>3584?{status:2,stdout:"",launches:[],argsGets:0}:{...clean,stdout:"",argsGets:1});
  }
  run("library/fresh-after-argv-denial",["library.wasm","show",target],small,{...clean,stdout:contents});
}
function shell() {
  const program="watt.wasm", prefix=[program,"exec","noop.wasm"], launch=args=>[{mode:0,args}];
  const denied={status:2,stdout:"",stderr:"disk command failed\n",launches:[]};
  for(const n of [75,76,77]) {
    const argv=[...prefix,...Array.from({length:n-3},(_,i)=>i===0?"λ":"x"+i)];
    run(`shell-argc/${n}`,argv,empty,n>76?{...denied,argsGets:0}:{...clean,stdout:"",launches:launch(argv.slice(2)),argsGets:1});
  }
  for(const n of [3583,3584,3585]) {
    const used=prefix.reduce((k,arg)=>k+Buffer.byteLength(arg)+1,1)+2;
    const argv=[...prefix,"λ"+"x".repeat(n-used)];
    run(`shell-argv/${n}`,argv,empty,n>3584?{...denied,argsGets:0}:{...clean,stdout:"",launches:launch(argv.slice(2)),argsGets:1});
  }
  // Interactive command accepts 75 words independent of direct argv; no
  // child executes in this transport. Include a multibyte and quoted word.
  for(const n of [74,75,76]) {
    const words=["exec","noop.wasm",...Array.from({length:n-2},(_,i)=>i===0?"λ word":"x"+i)];
    const input=Buffer.from(words.map(w=>w.includes(" ")?'"'+w+'"':w).join(" ")+"\n");
    run(`shell-line-words/${n}`,[program],input,n>75?denied:{...clean,stdout:"",launches:launch(words.slice(1))});
  }
  for(const n of [3582,3583,3584]) {
    const base="exec noop.wasm λ", word="λ"+"x".repeat(n-Buffer.byteLength(base));
    const line="exec noop.wasm "+word; assert.equal(Buffer.byteLength(line),n);
    run(`shell-line-bytes/${n}`,[program],Buffer.from(line+"\n"),n>3583?denied:{...clean,stdout:"",launches:launch(["noop.wasm",word])});
  }
  run("shell-unterminated-quote",[program],Buffer.from('exec noop.wasm "unfinished\n'),{status:2,stderr:"Close the quoted string.\n",stdout:"",launches:[]});
  run("shell-child-failure-stops-next",[program],Buffer.from("exec noop.wasm λ\nexec next.wasm\n"),{status:7,stderr:"",stdout:"",launches:launch(["noop.wasm","λ"])},{childStatus:7});
  run("shell-fresh-recovery",[program],Buffer.from('exec noop.wasm "λ word" ""\n'),{...clean,stdout:"",launches:launch(["noop.wasm","λ word",""])});
}
function source() {
  const args=["source.wasm","query","draft.watt","--stdin","--format","source"];
  const error={status:2,stderr:"Source tool capacity exceeded.\n",stdout:"",launches:[]};
  const draft=Buffer.from('(module (func (export "λ") (result i32) i32.const 42))\n');
  // Whitespace alone reaches the input read lookahead, without approaching
  // the scanner node or comment arenas. Raw source output is exact bytes.
  for(const n of [capacity-1,capacity,capacity+1]) {
    const input=Buffer.concat([draft,Buffer.alloc(n-draft.length,32)]);
    const r=run(`source-input/${n}`,args,input,n>capacity?error:{...clean,output:input});
    assert.equal(r.readBytes,n);
  }
  // Each opening list and atom consumes a 16-byte syntax node; closing
  // lists do not. (module (func ...)) consumes four fixed records.
  for(const n of [196607,196608,196609]) {
    const input=Buffer.from("(module (func "+"nop ".repeat(n-4)+"))");
    assert(input.length<capacity);
    run(`source-nodes/${n}`,args,input,n>196608?error:{...clean,output:input});
  }
  // Comment records are separate from syntax nodes. This fixture has two
  // syntax nodes and N individual line comments, no large string or name.
  for(const n of [65535,65536,65537]) {
    const input=Buffer.from("(module\n"+";;x\n".repeat(n)+")");
    assert(input.length<capacity);
    run(`source-comments/${n}`,args,input,n>65536?error:{...clean,output:input});
  }
  for(const depth of [255,256,257]) {
    const input=Buffer.from("(module (func "+"(block ".repeat(depth-2)+"nop"+")".repeat(depth)+"");
    run(`source-nesting/${depth}`,args,input,depth>256?error:{...clean,output:input});
  }
  const zero=run("source/zero-progress-write",args,draft,{status:2,stdout:"",launches:[]},{zeroWrite:true});
  assert(zero.writeCalls>=1);
  run("source/fresh-recovery",args,draft,{...clean,output:draft});
}
({ library,shell,source })[scope]();
emit({kind:"end",scope,pass:true,wall_ms:performance.now()-start});
