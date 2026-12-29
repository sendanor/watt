// Build the negative-partial-write-trap.wat fixture using WATT first.
// Independent byte-order oracle: the first eight stores commit before a
// ninth access traps. A speculative vector store cannot replace this.
import fs from 'node:fs';
import assert from 'node:assert/strict';
const [source] = process.argv.slice(2);
assert(source, 'usage: node check-partial-trap.mjs FIXTURE.wasm');
const { instance } = await WebAssembly.instantiate(fs.readFileSync(source));
const { words, memory } = instance.exports;
const bytes = new Uint8Array(memory.buffer);
const expected = [];
for (let i = 0; i < 32; i += 4) expected.push(...bytes.slice(i, i + 4).reverse());
assert.throws(() => words(0), WebAssembly.RuntimeError);
assert.deepEqual([...bytes.slice(65504, 65536)], expected);
console.log('First eight scalar word stores committed and ninth trapped; 32-byte oracle matched.');
