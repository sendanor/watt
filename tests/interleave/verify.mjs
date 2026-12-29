import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const mod = new WebAssembly.Module(readFileSync(process.argv[2] ?? 'blake3.wasm'));
assert.deepEqual(WebAssembly.Module.imports(mod), []);
const { main, memory } = new WebAssembly.Instance(mod).exports;
const bytes = Buffer.from(memory.buffer);
const lanes = () => Array.from({length: 4}, (_, lane) =>
  Array.from({length: 8}, (_, word) => {
    const start = 256 + word * 16 + lane * 4;
    return bytes.toString('hex', start, start + 4);
  }).join(''));
const expected = [
  'af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262',
  '2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213',
  'e9bc37a594daad83be9470df7f7b3798297c3d834ce80ba85d6e207627b7db7b',
  '4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98',
];
const inputs = Buffer.from(bytes.subarray(0, 256));
assert.equal(main(), 42);
assert.deepEqual(lanes(), expected);
for (let i = 0; i < 4; i++) {
  bytes[4*i] ^= 1;
  assert.equal(main(), 0);
  assert.deepEqual(lanes().map((h, j) => h === expected[j]), expected.map((_, j) => j !== i));
  bytes[4*i] ^= 1;
  assert.equal(main(), 42);
  assert.deepEqual(lanes(), expected);
}
assert.deepEqual(bytes.subarray(0, 256), inputs);
console.log('PASS 4 known answers, 4 independent block mutations and 4 recoveries');
