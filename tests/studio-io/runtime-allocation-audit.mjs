// Offline paired control for a separately built wasm32 allocation-audit runtime.
// The production Worker adapter and all host grants remain unchanged.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const [stage, pin, auditPath, workload, ...extra] = process.argv.slice(2);
assert(stage && /^[0-9a-f]{40,64}$/.test(pin ?? "") && auditPath &&
  ["stream", "append"].includes(workload) && !extra.length,
"usage: runtime-allocation-audit.mjs EXACT_STAGE EXACT_PIN AUDIT_RUNTIME.wasm stream|append");
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const emit = row => console.log(JSON.stringify(row));
const stageRoot = resolve(stage);
const worker = join(stageRoot, "worker");
const plainBytes = readFileSync(join(worker, "runtime.wasm"));
const auditBytes = readFileSync(auditPath);
const compilerBytes = readFileSync(join(worker, "compiler.wasm"));
const [plain, audit, compiler] = [plainBytes, auditBytes, compilerBytes].map(b => new WebAssembly.Module(b));
const auditName = "watt_allocation_audit_counter";
assert.deepEqual(WebAssembly.Module.imports(plain), []);
assert.deepEqual(WebAssembly.Module.imports(audit), []);
const exportsOf = m => WebAssembly.Module.exports(m).map(x => `${x.kind}:${x.name}`).sort();
const plainExports = exportsOf(plain), auditExports = exportsOf(audit);
assert(!plainExports.includes(`function:${auditName}`), "plain runtime must not carry observer");
assert.deepEqual(auditExports, [...plainExports, `function:${auditName}`].sort());
const adapter = await import(pathToFileURL(join(worker, "wasm.mjs")));
const { hostPolicy } = await import(pathToFileURL(join(worker, "policy.mjs")));
const { candidate, compile, invoke } = adapter;
const modules = { compiler, runtime: plain };
const encoder = new TextEncoder();
const bytes = x => typeof x === "string" ? encoder.encode(x).length : x.length;
const names = [
  "alloc_calls", "alloc_requested_bytes", "zeroed_calls", "zeroed_requested_bytes",
  "realloc_calls", "realloc_old_layout_bytes", "realloc_new_requested_bytes",
  "realloc_moved_calls", "realloc_moved_old_layout_bytes", "dealloc_calls",
  "dealloc_layout_bytes", "failed_calls", "failed_requested_bytes", "live_requested_bytes",
  "peak_live_requested_bytes", "frame_field_calls", "frame_field_bytes", "io_copy_calls",
  "io_copy_bytes", "result_frame_calls", "result_frame_bytes", "fuel_observations",
  "last_fuel_remaining", "fuel_unavailable",
];
const gauge = new Set(["live_requested_bytes", "peak_live_requested_bytes", "last_fuel_remaining"]);
function snapshot(vm, instrumented) {
  const counters = instrumented ? Object.fromEntries(names.map((name, i) => {
    const value = Number(vm[auditName](i));
    assert(Number.isSafeInteger(value) && value >= 0, `invalid observer value ${name}`);
    return [name, value];
  })) : null;
  if (counters) assert(counters.peak_live_requested_bytes >= counters.live_requested_bytes);
  return { outer_pages: vm.memory.buffer.byteLength / 65536, counters };
}
function changes(before, after) {
  if (!before?.counters || !after?.counters) return null;
  return Object.fromEntries(names.filter(name => !gauge.has(name)).map(name => {
    const diff = after.counters[name] - before.counters[name];
    assert(diff >= 0, `counter went backwards: ${name}`);
    return [name, diff];
  }));
}

// Only the selected trusted interpreter instance is wrapped in this local
// driver. Call the real functions, never replace outputs, never change the
// Wasm module or host policy. The wrapper only observes before/after the ABI.
function observe(module, instrumented, action) {
  const instanceDescriptor = Object.getOwnPropertyDescriptor(WebAssembly, "Instance");
  const OriginalInstance = instanceDescriptor.value;
  const phases = [], instances = [], counts = {};
  const restore = [];
  function wrap(proto, method, key, logicalBytes) {
    const original = proto[method], descriptor = Object.getOwnPropertyDescriptor(proto, method);
    counts[key] = { calls: 0, bytes: 0 };
    Object.defineProperty(proto, method, { configurable: true, writable: true,
      value: function (...args) {
        const result = Reflect.apply(original, this, args);
        counts[key].calls++;
        counts[key].bytes += logicalBytes(args, result);
        return result;
      } });
    restore.push(() => descriptor ? Object.defineProperty(proto, method, descriptor) : delete proto[method]);
  }
  let result;
  try {
    // Use a Proxy on the constructor (not on immutable Wasm export fields).
    // RuntimeExports only reads .exports; other instances stay native.
    Object.defineProperty(WebAssembly, "Instance", { ...instanceDescriptor, value: new Proxy(OriginalInstance, {
      construct(target, args) {
        const instance = Reflect.construct(target, args, target);
        if (args[0] !== module) return instance;
        const vm = instance.exports;
        instances.push(snapshot(vm, instrumented));
        const exposed = Object.create(null);
        for (const [name, value] of Object.entries(vm)) {
          exposed[name] = typeof value !== "function" || name === auditName ? value : (...words) => {
            const before = snapshot(vm, instrumented);
            try { return value(...words); }
            finally {
              const after = snapshot(vm, instrumented);
              phases.push({ name, before, after, counter_delta: changes(before, after) });
            }
          };
        }
        return { exports: exposed };
      },
    }) });
    wrap(Uint8Array.prototype, "set", "u8_set", args => args[0].length);
    wrap(Uint8Array.prototype, "slice", "u8_slice", (_, value) => value.byteLength);
    wrap(TextEncoder.prototype, "encode", "utf8_encode", (_, value) => value.byteLength);
    wrap(TextDecoder.prototype, "decode", "utf8_decode", args => args[0]?.byteLength ?? 0);
    result = action();
  } finally {
    for (const reset of restore.reverse()) reset();
    Object.defineProperty(WebAssembly, "Instance", instanceDescriptor);
  }
  assert.equal(instances.length, 1);
  return { result, instances, phases, visible_js_operations: counts };
}

let input, source;
if (workload === "stream") {
  source = readFileSync(new URL("transfer.wat.txt", import.meta.url), "utf8");
} else {
  // Retain every original append instruction, call it in one public request
  // and verify each intermediate value (or return -1 on denied growth).
  const original = readFileSync(new URL("../multi-memory/accounting/append.wat.txt", import.meta.url), "utf8").trimEnd();
  assert(original.endsWith(")") && original.includes('(func (export "main")'));
  source = original.slice(0, -1).replace('(func (export "main")', '(func $append') + `
    (func (export "main") (result i32) (local $i i32)
      loop $again
        local.get $i i32.const 1 i32.add local.tee $i call $append i32.ne
        if i32.const -1 return end
        local.get $i i32.const 100 i32.lt_u br_if $again
      end local.get $i))`;
}
input = compile(hostPolicy(modules, {}).compiler, { "probe.wat": source }, "probe.wat");
assert(WebAssembly.validate(input));
const scenarios = workload === "stream" ? [1, 16] : [null, 6684671, 6684672];
emit({ kind: "header", pin, node: process.version, v8: process.versions.v8, workload,
  hashes: { plain_runtime: sha(plainBytes), audit_runtime: sha(auditBytes), compiler: sha(compilerBytes),
    source: sha(source), program: sha(input), worker_adapter: sha(readFileSync(join(worker, "wasm.mjs"))),
    worker_policy: sha(readFileSync(join(worker, "policy.mjs"))) }, timing_valid: false,
  physical_host_copied_bytes: null, physical_host_allocations: null, pairs: 4 });

function run(module, instrumented, scenario) {
  const env = workload === "append" && scenario !== null
    ? { WATT_STUDIO_PROGRAM_MEMORY_BYTES: String(scenario) } : {};
  const runtime = hostPolicy({ compiler, runtime: module }, env).runtime;
  const stdin = Buffer.alloc(1024), args = ["probe.wasm", "μ"];
  if (workload === "stream") {
    stdin.writeUInt32LE(0, 0);
    stdin.writeUInt32LE(16384 / scenario, 4);
    stdin.writeUInt32LE(scenario, 8);
  }
  const result = observe(module, instrumented, () => workload === "stream"
    ? candidate(runtime, input, args, {}, [], 5, stdin, [])
    : invoke(runtime, input, new Uint8Array(), "main"));
  if (workload === "stream") {
    assert.deepEqual(result.result, { stdout: "x".repeat(16384), stderr: "", status: 0, writes: new Map() });
  } else {
    assert.equal(result.result, scenario === 6684671 ? "-1" : "100");
  }
  if (instrumented) {
    const operation = result.phases.find(row => row.name === (workload === "stream" ? "candidate" : "execute"));
    assert(operation?.counter_delta);
    const d = operation.counter_delta, a = operation.after.counters;
    assert.equal(d.fuel_observations, 1);
    assert.equal(d.fuel_unavailable, 0);
    assert(a.last_fuel_remaining > 0 && a.last_fuel_remaining < (workload === "stream" ? 10_000_000 : 2_000_000));
    if (workload === "stream") {
      assert.equal(d.frame_field_calls, 4);
      assert.equal(d.frame_field_bytes, input.length + stdin.length + args.reduce((n, a) => n + bytes(a), 0));
      assert.equal(d.io_copy_calls, 1 + scenario);
      assert.equal(d.io_copy_bytes, 1024 + 16384);
      assert.equal(d.result_frame_calls, 1);
      assert.equal(d.result_frame_bytes, 16393);
    }
  }
  return { result_sha256: sha(workload === "stream" ? result.result.stdout : result.result),
    ...result, result: workload === "stream" ? { stdout_bytes: 16384, stderr: "", status: 0, writes: [] } : result.result };
}
for (const scenario of scenarios) {
  let previousFuel;
  for (let pair = 0; pair < 4; pair++) {
    const order = pair % 2 ? ["audit", "plain"] : ["plain", "audit"], rows = {};
    for (const mode of order) {
      const row = run(mode === "audit" ? audit : plain, mode === "audit", scenario);
      rows[mode] = row;
      emit({ kind: "trial", scenario, pair, mode, ...row });
    }
    assert.equal(rows.plain.result_sha256, rows.audit.result_sha256);
    assert.deepEqual(rows.plain.result, rows.audit.result);
    assert.deepEqual(rows.plain.visible_js_operations, rows.audit.visible_js_operations);
    const fuel = rows.audit.phases.find(row => row.name === (workload === "stream" ? "candidate" : "execute")).after.counters.last_fuel_remaining;
    if (previousFuel !== undefined) assert.equal(fuel, previousFuel, "instrumented fuel changed across fresh instances");
    previousFuel = fuel;
    emit({ kind: "pair", scenario, pair, order, equivalent_outputs_and_js_operations: true,
      observed_audit_fuel_remaining: fuel, plain_fuel_remaining: null });
  }
}
assert.equal(sha(readFileSync(join(worker, "runtime.wasm"))), sha(plainBytes));
assert.equal(sha(readFileSync(auditPath)), sha(auditBytes));
emit({ kind: "end", pass: true });
