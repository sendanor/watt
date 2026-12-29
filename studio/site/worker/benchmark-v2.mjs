// C0's fixed benchmark rows cross the Wasmi boundary as little-endian bytes.
// Never convert a floating-point or wide Wasm value to a JavaScript number.
import { maxDiskBytes } from "./disk.mjs";

export const fixedVersion = "watt.bench.v2";
const utf8 = new TextEncoder();
const code = new Map([["i32", 127], ["i64", 126], ["f32", 125], ["f64", 124], ["v128", 123]]);
const width = type => type === "v128" ? 16 : type.endsWith("64") ? 8 : 4;
const stride = types => types.reduce((n, type) => n + width(type), 0);
const valid = value => {
  if (!value) throw Error("Invalid fixed benchmark metadata.");
};
const scalar = n => Number.isInteger(n) && n === (n | 0);
const keys = (value, names) => valid(value && Object.keys(value).length === names.length &&
  names.every(name => Object.hasOwn(value, name)));

function tuple(types, bits) {
  valid(Array.isArray(bits) && bits.length === types.length);
  const bytes = new Uint8Array(stride(types));
  let next = 0;
  for (const [i, type] of types.entries()) {
    const word = bits[i];
    valid(typeof word === "string" && word.length === width(type) * 2 + 2 && /^0x[0-9a-f]+$/.test(word));
    for (let j = word.length; j > 2; j -= 2) bytes[next++] = parseInt(word.slice(j - 2, j), 16);
  }
  return bytes;
}

function readRow(types, bytes, offset) {
  return types.map(type => {
    const size = width(type);
    let word = "0x";
    for (let i = size - 1; i >= 0; i--) word += bytes[offset + i].toString(16).padStart(2, "0");
    offset += size;
    return word;
  });
}

// Preserve serde's field order on replay, including the scalar cases of a
// mixed suite. Unknown fields and a scalar disguised as a fixed case fail.
export function declarations(cases) {
  const names = new Set();
  return cases.map(entry => {
    const { target, name, signature, args, expected, input, range } = entry;
    valid(typeof target === "string" && typeof name === "string" && name &&
      utf8.encode(name).length <= 128 && !/[\x00-\x1f\x7f-\x9f]/u.test(name) && !names.has(name));
    names.add(name);
    if (!signature) {
      keys(entry, ["target", "name", "input", "expected", "range"]);
      valid(scalar(input) && (expected === null || scalar(expected)) && Array.isArray(range) &&
        range.length === 2 && range.every(scalar) && range[0] <= range[1]);
      return { target, name, input, expected, range };
    }
    keys(entry, ["target", "name", "signature", "args", "expected"]);
    keys(signature, ["params", "results"]);
    const { params, results } = signature;
    for (const types of [params, results]) valid(Array.isArray(types) && types.every(type => code.has(type)));
    valid(!(params.length === 1 && results.length === 1 && params[0] === "i32" && results[0] === "i32"));
    tuple(params, args);
    if (expected !== null) tuple(results, expected);
    return { target, name, signature: { params, results }, args, expected };
  });
}

// Reconstruct the exact five forwarding sections and one custom section
// from src/measure/bench.rs. The Worker never instantiates these bytes.
// Wasmi alone links the target and the verified wrapper.
export function fixedHarness(cases) {
  const types = [], imports = [], functions = [], exports = [], body = [];
  function append(out, bytes) {
    for (const b of bytes) out.push(b);
  }
  function uint(out, n) {
    while (n >= 128) {
      out.push((n & 127) | 128);
      n >>>= 7;
    }
    out.push(n);
  }
  function block(out, bytes) {
    uint(out, bytes.length);
    append(out, bytes);
  }
  const label = (out, text) => block(out, utf8.encode(text));
  for (const [i, { name, target, signature }] of cases.entries()) {
    const { params, results } = signature ?? { params: ["i32"], results: ["i32"] };
    types.push(96);
    block(types, params.map(type => code.get(type)));
    block(types, results.map(type => code.get(type)));
    label(imports, "target");
    label(imports, target);
    imports.push(0, i);
    functions.push(i);
    label(exports, "bench_" + name);
    exports.push(0, cases.length + i);
    const instructions = [0];
    for (let j = 0; j < params.length; j++) {
      instructions.push(32);
      uint(instructions, j);
    }
    instructions.push(16, i, 11);
    block(body, instructions);
  }
  // The trusted driver already limited the case count to 32. All case
  // indices, counts and function indices therefore use a single byte.
  const bytes = [0, 97, 115, 109, 1, 0, 0, 0];
  for (const [id, entries] of [[1, types], [2, imports], [3, functions], [7, exports], [10, body]]) {
    bytes.push(id);
    uint(bytes, entries.length + 1);
    bytes.push(cases.length);
    append(bytes, entries);
  }
  const metadata = utf8.encode(JSON.stringify(cases));
  bytes.push(0);
  uint(bytes, fixedVersion.length + 1 + metadata.length);
  label(bytes, fixedVersion);
  append(bytes, metadata);
  return Uint8Array.from(bytes);
}

// Include brackets and commas for empty rows too. Check the remaining
// fields with the actual serialized UTF-8 bytes before returning a report.
export function reserveRows(cases, calls) {
  let total = utf8.encode(JSON.stringify(cases)).length;
  for (const { signature } of cases) if (signature) {
    const types = signature.results;
    const row = types.length ? 1 + 5 * types.length + 2 * stride(types) : 2;
    total += row + 1 + calls * (row + 1);
  }
  if (total > maxDiskBytes) throw Error("Benchmark results exceed the Studio report limit.");
}

export function checkReportSize(json) {
  if (utf8.encode(json).length > maxDiskBytes) throw Error("Benchmark report exceeds the Studio report limit.");
}

function fold(sum, bytes) {
  for (const byte of bytes) sum = BigInt.asIntN(64, sum * 31n + BigInt(byte));
  return sum;
}

export function checkFixed(entry, row, calls) {
  const check = bits => {
    const bytes = tuple(entry.signature.results, bits);
    if (entry.expected !== null && bits.some((word, i) => entry.expected[i] !== word))
      throw Error("Invalid fixed benchmark result.");
    return bytes;
  };
  check(row.result);
  if (!Array.isArray(row.results) || row.results.length !== calls) throw Error("Invalid benchmark result count.");
  let sum = 0n;
  for (const bits of row.results) sum = fold(sum, check(bits));
  if (String(sum) !== row.checksum) throw Error("Invalid benchmark checksum.");
}

export function runFixed(vm, meter, entry, iterations, samples, retain, check) {
  const { signature: { params, results }, args, expected } = entry;
  const operands = tuple(params, args);
  const expectation = expected === null ? new Uint8Array() : tuple(results, expected);
  const size = operands.length + expectation.length;
  const input = vm.prepare(size);
  const buffer = new Uint8Array(vm.memory.buffer, input, size);
  buffer.set(operands);
  buffer.set(expectation, operands.length);
  vm.bench_bind2(expected !== null);
  check();
  // Reuse the existing 1 MiB host transfer buffer. Large text-only samples
  // use multiple spans. Sum just the measured intervals of each sample.
  const width = stride(results);
  const capacity = width ? Math.min(iterations, Math.floor(1048576 / width)) : iterations;
  const output = vm.prepare(width * capacity);
  const view = count => new Uint8Array(vm.memory.buffer, output, width * count);
  vm.bench_batch2(1);
  check();
  const result = readRow(results, view(1), 0);
  for (let i = 0; i < 32; i++) {
    vm.bench_batch2(1);
    check();
  }
  const rows = retain ? new Array(iterations * samples) : null;
  let sum = 0n;
  const times = [];
  meter.reset();
  for (let i = 0; i < samples; i++) {
    let elapsed = 0;
    for (let first = 0; first < iterations; first += capacity) {
      const count = Math.min(capacity, iterations - first);
      const start = performance.now();
      vm.bench_batch2(count);
      const interval = performance.now() - start;
      check();
      // A timed span cannot compensate for a stalled clock in another span.
      if (!(interval > 0) || !Number.isFinite(interval)) throw Error("Benchmark clock did not advance.");
      elapsed += interval;
      const bytes = view(count);
      sum = fold(sum, bytes);
      if (rows) {
        for (let index = 0; index < count; index++)
          rows[i * iterations + first + index] = readRow(results, bytes, width * index);
      }
    }
    const ns = Math.round(elapsed * 1e6);
    if (!(ns > 0) || !Number.isSafeInteger(ns)) throw Error("Benchmark clock did not advance.");
    meter.record(ns / iterations);
    times.push(ns / iterations);
  }
  return { name: entry.name, result, ...(rows ? { results: rows } : {}),
    checksum: String(sum), samples_ns_per_op: times, median_ns_per_op: meter.median(),
    mad_ns_per_op: meter.mad(), ops_per_second: meter.rate() };
}
