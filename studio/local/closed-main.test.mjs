import assert from "node:assert/strict";
import { test } from "node:test";
import { closedMain } from "./closed-main.mjs";

const i32 = 0x7f;
const i64 = 0x7e;
const header = [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
const unsigned = value => value < 128 ? [value] : [(value & 127) | 128, ...unsigned(value >>> 7)];
const vector = values => [...unsigned(values.length), ...values.flat()];
const ascii = value => vector([...value].map(char => char.charCodeAt(0)));
const section = (id, payload) => [id, ...vector(payload)];
const type = (params = [], results = [i32]) => [0x60, ...vector(params), ...vector(results)];
const body = (instructions, locals = []) => vector([...vector(locals), ...instructions, 0x0b]);
const fnExport = (name, index) => [...ascii(name), 0, ...unsigned(index)];
const constant = body([0x41, 42]);

function wasm({ types = [type()], functions = [0], exports = [fnExport("main", 0)],
  bodies = [constant], imports, resources = [], start, custom = [] } = {}) {
  return Uint8Array.from([
    ...header, ...custom.flat(), ...section(1, vector(types)),
    ...(imports ? section(2, vector(imports)) : []),
    ...section(3, vector(functions.map(unsigned))), ...resources.flat(),
    ...section(7, vector(exports)), ...(start === undefined ? [] : section(8, unsigned(start))),
    ...section(10, vector(bodies)),
  ]);
}

test("closed main admits only validated i32 scalar modules in the common profile", () => {
  const decrementLoop = body([
    0x41, 3, 0x21, 0, // i32.const 3; local.set 0
    0x03, 0x40, // loop with no result
    0x20, 0, 0x41, 1, 0x6b, 0x22, 0, 0x0d, 0, // decrement, branch if nonzero
    0x0b, 0x20, 0, // end; local.get 0
  ], [[1, i32]]);
  const signedMinimum = body([0x41, 0x80, 0x80, 0x80, 0x80, 0x78]);
  const signedMaximum = body([0x41, 0xff, 0xff, 0xff, 0xff, 0x07]);
  const directCall = wasm({
    types: [type([i32]), type()], functions: [0, 1], exports: [fnExport("main", 1)],
    bodies: [body([0x20, 0, 0x41, 1, 0x6a]), body([0x41, 41, 0x10, 0])],
  });
  const largerIndexes = wasm({
    types: [...Array.from({ length: 128 }, () => type([], [])), type()],
    functions: [...Array(128).fill(0), 128], exports: [fnExport("main", 128)],
    bodies: [...Array.from({ length: 128 }, () => body([])), constant],
  });
  const fixtures = new Map([
    ["constant", wasm()],
    ["multibyte section sizes and type/function indices", largerIndexes],
    ["nonzero buffer offset", Uint8Array.from([99, ...wasm(), 99]).subarray(1, -1)],
    ["decrement loop", wasm({ bodies: [decrementLoop] })],
    ["trap", wasm({ bodies: [body([0x00])] })],
    ["i32 min", wasm({ bodies: [signedMinimum] })],
    ["i32 max", wasm({ bodies: [signedMaximum] })],
    ["private scalar helper and main export at index one", directCall],
    ["standard debug names", wasm({ custom: [section(0, ascii("name"))] })],
  ]);
  for (const [label, bytes] of fixtures) {
    assert.equal(WebAssembly.validate(bytes), true, label);
    assert.equal(closedMain(bytes), true, label);
  }
});

test("valid Wasm outside the closed main profile stays on the default route", () => {
  const memory = section(5, [1, 0, 1]);
  const total = wasm({ types: [type([i32])], bodies: [body([0x20, 0])] });
  const fixtures = new Map([
    ["head only", Uint8Array.from(header)],
    ["parameters", total],
    ["result width", wasm({ types: [type([], [i64])], bodies: [body([0x42, 42])] })],
    ["no result", wasm({ types: [type([], [])], bodies: [body([])] })],
    ["multiple results", wasm({ types: [type([], [i32, i32])], bodies: [body([0x41, 0, 0x41, 0])] })],
    ["unused reference type", wasm({ types: [type(), type([0x6f])] })],
    ["wrong name", wasm({ exports: [fnExport("other", 0)] })],
    ["no export", wasm({ exports: [] })],
    ["second export", wasm({ exports: [fnExport("main", 0), fnExport("alias", 0)] })],
    ["main must refer to a type with no arguments", wasm({
      types: [type(), type([i32])], functions: [0, 1], exports: [fnExport("main", 1)],
      bodies: [constant, body([0x20, 0])],
    })],
    ["function import", wasm({ imports: [[...ascii("env"), ...ascii("dep"), 0, 0]],
      exports: [fnExport("main", 1)] })],
    ["exported memory named main", wasm({ resources: [memory], exports: [[...ascii("main"), 2, 0]] })],
    ["unexported memory", wasm({ resources: [memory] })],
    ["shared memory", wasm({ resources: [section(5, [1, 3, 1, 1])] })],
    ["table", wasm({ resources: [section(4, [1, 0x70, 0, 1])] })],
    ["global", wasm({ resources: [section(6, [1, i32, 0, 0x41, 0, 0x0b])] })],
    ["start", wasm({ types: [type(), type([], [])], functions: [0, 1], bodies: [constant, body([])], start: 1 })],
    ["non-i32 local", wasm({ bodies: [body([0x41, 0], [[1, i64]])] })],
    ["i64 instructions hidden behind i32 result", wasm({ bodies: [body([0x42, 42, 0xa7])] })],
    ["type-index block", wasm({ bodies: [body([0x02, 0, 0x41, 42, 0x0b])] })],
    ["reference instructions", wasm({ bodies: [body([0xd0, 0x70, 0xd1])] })],
    ["sign-extension opcode", wasm({ bodies: [body([0x41, 42, 0xc0])] })],
    ["typed select", wasm({ bodies: [body([0x41, 42, 0x41, 41, 0x41, 1, 0x1c, 1, i32])] })],
    ["engine metadata", wasm({ custom: [section(0, ascii("target_features"))] })],
  ]);
  for (const [label, bytes] of fixtures) {
    assert.equal(WebAssembly.validate(bytes), true, label);
    assert.equal(closedMain(bytes), false, label);
  }
});

test("invalid inputs and mutable backing stores are ineligible", () => {
  const badCode = wasm({ bodies: [body([0x20, 1])] });
  const truncated = wasm().subarray(0, -1);
  const bytes = wasm();
  const shared = new Uint8Array(new SharedArrayBuffer(bytes.length));
  const resizable = new Uint8Array(new ArrayBuffer(bytes.length, { maxByteLength: bytes.length + 1 }));
  shared.set(bytes);
  resizable.set(bytes);
  for (const input of [badCode, truncated]) {
    assert.equal(WebAssembly.validate(input), false);
    assert.equal(closedMain(input), false);
  }
  for (const input of [undefined, [], bytes.buffer, new DataView(bytes.buffer), shared, resizable]) {
    assert.equal(closedMain(input), false);
  }
});
