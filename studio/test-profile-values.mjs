import assert from "node:assert/strict";
import { collectCounters } from "./site/worker/pprof.mjs";
import { dispatch, encode } from "./site/worker/toolset.mjs";
import { compile } from "./site/worker/wasm.mjs";

const wat = bytes => Array.from(bytes, b => "\\" + b.toString(16).padStart(2, "0")).join("");

// A private shell can request a launch but never execute it. Give the
// candidate interpreter an exact argv table with one altered operand.
function pinnedShell(build, words) {
  const table = Buffer.alloc(4 * words.length);
  const fields = words.map(word => Buffer.from(word + "\0"));
  let next = table.length;
  for (const [i, field] of fields.entries()) {
    table.writeUInt32LE(next, 4 * i);
    next += field.length;
  }
  return encode(build(`(module
    (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
    (memory (export "memory") 1)
    (data (i32.const 0) "${wat(Buffer.concat([table, ...fields]))}")
    (func (export "_start") i32.const 3 i32.const ${words.length} i32.const 0 call $launch drop))`));
}

// Produce controlled runtime replies. Select a different reply in either
// the counter pass or the trace pass without altering the input program.
function runtime(build, first, changed = first, trace = false) {
  const before = Buffer.from(JSON.stringify(first));
  const after = Buffer.from(JSON.stringify(changed));
  return new WebAssembly.Module(build(`(module
    (memory (export "memory") 1)
    (data (i32.const 0) "${wat(before)}")
    (data (i32.const 1024) "${wat(after)}")
    (global $changed (mut i32) (i32.const 0))
    (func (export "prepare") (param i32) (result i32) i32.const 4096)
    (func (export "profile2") (param i32 i32 i32 i32) (result i32)
      local.get 2 ${trace ? "i32.const 2 i32.eq" : "i32.const 6 i32.ge_u"}
      global.set $changed i32.const 0)
    (func (export "profile_run") (result i32) i32.const 0)
    (func (export "profile_finish") (result i32)
      i32.const ${after.length} i32.const ${before.length} global.get $changed select)
    (func (export "output") (result i32)
      i32.const 1024 i32.const 0 global.get $changed select))`));
}

export function checkProfileValues(modules) {
  const build = source => compile(modules.compiler, { "test.wat": source }, "test.wat");
  const code = build(`(module
    (func (export "pair") (result i32 i64) i32.const -1 i64.const 0x8000000000000001)
    (func (export "empty"))
    (func (export "sum") (param i32 i32) (result i64)
      local.get 0 i64.extend_i32_s local.get 1 i64.extend_i32_s i64.add))`);
  const pair = collectCounters(modules, code, "pair", 1);
  assert.equal(pair.format, "watt.profile.v2");
  assert.deepEqual(pair.signature, { params: [], results: ["i32", "i64"] });
  assert.deepEqual(pair.args, []);
  assert.deepEqual(pair.results, [["0xffffffff", "0x8000000000000001"]]);
  assert.deepEqual(collectCounters(modules, code, "empty", 2).results, [[], []]);

  const vector = "(v128.const i32x4 1 2 -1 0x03020100)";
  const raw = `profile x.wat --arg 42 --invoke echo --arg -1 --arg '${vector}' --json\n`;
  const plan = (snapshot, line = raw) => dispatch(modules, snapshot, ["watt.wasm"], line).calls;
  const fields = ["profile2", "", "x.wat", "echo", "1", "json", "", "", "", "", "42", "-1", vector];
  assert.deepEqual(plan(null), [[3, fields]]);
  const altered = fields.with(10, "\ufeff42");
  const pin = { sampling: true, shell: pinnedShell(build, altered) };
  assert.deepEqual(plan(pin), [[3, fields]]);
  pin.profile2 = true;
  assert.throws(() => plan(pin), /Shell requests differ/);
  assert.deepEqual(plan(pin, raw.replace("42", "\ufeff42")), [[3, altered]]);

  const run = (runtime, sample = false) =>
    collectCounters({ ...modules, runtime }, code, "sum", 1, sample, ["42", "-1"]);
  assert.throws(() => run(new WebAssembly.Module(code)), /does not support --arg/);
  // An older runtime still enforces the same byte boundary before the
  // capability check. Neither failure may reach its input buffer.
  const legacy = { ...modules, runtime: new WebAssembly.Module(code) };
  const literals = ["42", "-1"];
  const remaining = 1048576 - Buffer.byteLength("Δ sum" + JSON.stringify(literals));
  const attempt = size => collectCounters(legacy, new Uint8Array(size), "Δ sum", 1, false, literals);
  assert.throws(() => attempt(remaining), /does not support --arg/);
  assert.throws(() => attempt(remaining + 1), /1 MiB/);
  // The binary and export alone fit exactly. The typed operands do not.
  assert.throws(() => collectCounters(modules, new Uint8Array(1048573), "sum", 1, false, ["42", "-1"]), /1 MiB/);
  assert.throws(() => run(runtime(build, { results: [] })), /Invalid profile result count/);
  assert.throws(() => run(runtime(build, { results: [41] })), /Invalid scalar profile results/);
  const value = {
    format: "watt.profile.v2", signature: { params: ["i32", "i32"], results: ["i64"] },
    args: ["0x0000002a", "0xffffffff"], results: [["0x0000000000000029"]], counters: {},
  };
  const actual = run(modules.runtime, true);
  for (const key of ["format", "signature", "args", "results"]) assert.deepEqual(actual[key], value[key]);
  assert.equal(actual.cpu.enabled, true);
  // Bad arguments must take precedence over the start restriction and any
  // trap in the selected export.
  const init = build('(module (func $init unreachable) (start $init) (func (export "Δ") (param i64) unreachable))');
  const invoke = (...args) => collectCounters(modules, init, "Δ", 1, false, args);
  assert.throws(() => invoke("1", "2"), /expected 1 --arg values, got 2/);
  assert.throws(() => invoke("18446744073709551616"), /invalid --arg 1/);
  assert.throws(() => invoke("1"), /start/i);
  const trap = build('(module (func (export "v") (param v128) unreachable))');
  const call = literal => collectCounters(modules, trap, "v", 1, false, [literal]);
  for (const bad of ["i32x4 1 2 3 4", "(v128.const i32x4 1 2 3)", vector + " (drop)",
    "(v128.const i64x2 1 (@custom) 2)", "(v128.const i8x16 256 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)"])
    assert.throws(() => call(bad), /invalid --arg 1/);
  assert.throws(() => call(vector), /unreachable/);
  assert.throws(() => run(runtime(build, { ...value, results: [["0x29"]] })), /Invalid numeric profile results/);
  const changed = { ...value, signature: { ...value.signature, results: ["f64"] } };
  assert.throws(() => run(runtime(build, value, changed)), /Instrumented results differ/);
  assert.throws(() => run(runtime(build, value, { ...value, args: value.args.toReversed() }, true), true),
    /Sampled results differ/);
}
