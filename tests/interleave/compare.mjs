// Measure already checked modules outside the compiler. Keep every pair,
// including slowdowns, and alternate the first module to counter order bias.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { cpus } from 'node:os';

const [baseline, candidate, count = '2000'] = process.argv.slice(2);
const calls = Number(count);
assert(baseline && candidate && Number.isSafeInteger(calls) && calls > 0 && calls <= 1_000_000,
  'usage: node compare.mjs OFF.wasm CANDIDATE.wasm [calls per batch]');
const modules = [baseline, candidate].map(path => {
  const bytes = readFileSync(path);
  const compiled = new WebAssembly.Module(bytes);
  assert.deepEqual(WebAssembly.Module.imports(compiled), []);
  const { main } = new WebAssembly.Instance(compiled).exports;
  assert.equal(main(), 42);
  return { path, sha256: createHash('sha256').update(bytes).digest('hex'), bytes: bytes.length, main };
});

function batch(index) {
  const { main } = modules[index];
  let total = 0;
  const start = process.hrtime.bigint();
  for (let i = 0; i < calls; i++) total += main();
  const elapsed = Number(process.hrtime.bigint() - start);
  assert.equal(total, calls * 42);
  return elapsed;
}
const pairs = [];
for (let i = -4; i < 20; i++) {
  const first = i & 1;
  const times = [];
  times[first] = batch(first);
  times[1-first] = batch(1-first);
  if (i >= 0) pairs.push({ first, ns: times, ratio: times[1] / times[0] });
}
const ratios = pairs.map(p => p.ratio).sort((a,b) => a-b);
const median = (ratios[9] + ratios[10]) / 2;
console.log(JSON.stringify({
  node: process.version, v8: process.versions.v8, cpu: cpus()[0]?.model,
  platform: process.platform, arch: process.arch, calls, warmupPairs: 4, modules,
  pairs, medianCandidateOverBaseline: median,
  medianTimeChangePercent: (median - 1) * 100,
  slowerPairs: ratios.filter(ratio => ratio > 1).length,
}, null, 2));
