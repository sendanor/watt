// Offline optional program grant regression against an exact staged runtime.
// No network, server, workspace, or public deployment changes.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { hostPolicy, runtimeExports } from "../../studio/site/worker/policy.mjs";
import { candidate, compile, invoke } from "../../studio/site/worker/wasm.mjs";

const site = process.argv[2] ?? "target/sites/watt-studio";
const PAGE = 65536;
const key = "WATT_STUDIO_PROGRAM_MEMORY_BYTES";
const modules = {};
for (const name of ["compiler", "runtime"]) {
  const bytes = readFileSync(join(site, "worker", name + ".wasm"));
  console.log(name, createHash("sha256").update(bytes).digest("hex"));
  modules[name] = new WebAssembly.Module(bytes);
}
const policy = value => hostPolicy(modules, value === undefined ? {} : { [key]: value });
const runtime = value => policy(value === undefined ? undefined : String(value)).runtime;
const assemble = source => compile(policy().compiler, { "memory.wat": source }, "memory.wat");
const initial = pages => assemble(`(module (memory ${pages})
  (func (export "main") (result i32) memory.size))`);
const denied = text => assert.match(text, /^Error: .*memor/i);

for (const value of ["0", "-1", "1.5", "not-a-number", "4294967296", null, 2]) {
  assert.throws(() => policy(value), new RegExp(key));
}
const absentSetter = new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0));
assert.throws(() => runtimeExports({ module: absentSetter, programMemoryBytes: PAGE }),
  /Runtime does not support WATT_STUDIO_PROGRAM_MEMORY_BYTES/);
assert.throws(() => runtimeExports(runtime()).set_program_memory_bytes(0), WebAssembly.RuntimeError);
for (const pages of [127, 128, 129, 160]) {
  const bytes = initial(pages);
  const actual = invoke(runtime(), bytes);
  if (pages <= 128) assert.equal(actual, String(pages));
  else denied(actual);
  for (const delta of [-1, 0, 1]) {
    const result = invoke(runtime(pages * PAGE + delta), bytes);
    if (delta < 0) denied(result);
    else assert.equal(result, String(pages));
  }
  assert.equal(invoke(runtime(pages * PAGE), bytes), String(pages));
}
assert.equal(invoke(runtime(0xffffffff), initial(1)), "1");

// Small growth and submitted memory share the same exact byte cap.
const grow = assemble('(module (memory 1) (func (export "main") (result i32) i32.const 1 memory.grow))');
const target = assemble('(module (memory 1) (func (export "read") (result i32) memory.size))');
const suite = assemble(`(module
  (import "target" "read" (func $read (result i32)))
  (memory 1)
  (func (export "test_read") (result i32) call $read i32.const 1 i32.eq))`);
for (const delta of [-1, 0, 1]) {
  const cap = 2 * PAGE + delta;
  assert.equal(invoke(runtime(cap), grow), delta < 0 ? "-1" : "1");
  const result = invoke(runtime(cap), target, suite);
  if (delta < 0) denied(result);
  else assert.equal(result, "PASS test_read");
}
assert.equal(invoke(runtime(2 * PAGE), target, suite), "PASS test_read");

const enc = new TextEncoder();
const dec = new TextDecoder();
function fill(vm, first, second = new Uint8Array()) {
  const ptr = vm.prepare(first.length + second.length);
  const input = new Uint8Array(vm.memory.buffer, ptr, first.length + second.length);
  input.set(first);
  input.set(second, first.length);
}
const message = (vm, n) => dec.decode(new Uint8Array(vm.memory.buffer, vm.output(), n));
const expression = initial(2);
const name = enc.encode("main");
const benchTarget = assemble('(module (memory 1) (func (export "probe") (param i32) (result i32) local.get 0))');
const benchBody = assemble('(module (import "target" "probe" (func $probe (param i32) (result i32))) (memory 1) (func (export "bench_probe") (param i32) (result i32) local.get 0 call $probe))');
const sectionName = enc.encode("watt.bench.v1");
const metadata = enc.encode('[{"name":"probe"}]');
const payload = 1 + sectionName.length + metadata.length;
assert(payload < 128);
const harness = Uint8Array.from([...benchBody, 0, payload, sectionName.length, ...sectionName, ...metadata]);

for (const delta of [-1, 0, 1]) {
  const cap = 2 * PAGE + delta;
  let vm = runtimeExports(runtime(cap));
  fill(vm, expression);
  const evaluation = JSON.parse(message(vm, vm.evaluate(false)));
  if (delta < 0) {
    assert.equal(evaluation.kind, "diagnostic");
    assert.match(evaluation.message, /memor/i);
  } else assert.equal(evaluation.value, 2);

  vm = runtimeExports(runtime(cap));
  fill(vm, expression, name);
  const opened = vm.profile(expression.length, 1, 0);
  if (delta < 0) assert.match(JSON.parse(message(vm, opened)).error, /memor/i);
  else {
    assert.equal(opened, 0);
    assert.equal(vm.profile_run(), 0);
    assert.deepEqual(JSON.parse(message(vm, vm.profile_finish())).results, [2]);
  }

  vm = runtimeExports(runtime(cap));
  fill(vm, benchTarget, harness);
  const report = message(vm, vm.bench_open(benchTarget.length));
  if (delta < 0) denied(report);
  else {
    assert.deepEqual(JSON.parse(report), [{ name: "probe" }]);
    assert(vm.bench_select(0));
    assert.equal(vm.bench_call(42), 42);
    assert.equal(vm.bench_error(), 0);
  }
}
// Updating the outer host setting does not enlarge an already opened store.
const vm = runtimeExports(runtime(2 * PAGE - 1));
fill(vm, grow, name);
assert.equal(vm.profile(grow.length, 1, 0), 0);
vm.set_program_memory_bytes(2 * PAGE);
assert.equal(vm.profile_run(), 0);
assert.deepEqual(JSON.parse(message(vm, vm.profile_finish())).results, [-1]);
fill(vm, grow, name);
assert.equal(vm.profile(grow.length, 1, 0), 0);
assert.equal(vm.profile_run(), 0);
assert.deepEqual(JSON.parse(message(vm, vm.profile_finish())).results, [1]);

// The trusted private tool has a separate, unchanged 16 MiB ceiling.
const tool = pages => assemble(`(module (memory (export "memory") ${pages}) (func (export "_start")))`);
const privateRun = pages => candidate(runtime(1), tool(pages), ["tool.wasm"], {}, [], 5);
assert.deepEqual(privateRun(256), { stdout: "", stderr: "", status: 0, writes: new Map() });
assert.throws(() => privateRun(257), /memor/i);
assert.deepEqual(privateRun(256), { stdout: "", stderr: "", status: 0, writes: new Map() });
const forged = assemble('(module (import "host" "set_program_memory_bytes" (func $set (param i32))) (func (export "main") (result i32) i32.const -1 call $set i32.const 42))');
assert.match(invoke(runtime(1), forged), /^Error:/);
console.log("Program host grant, run/suite/evaluate/profile/bench, separate tools, denial and recovery verified.");
