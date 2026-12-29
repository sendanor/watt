// Run from the repository root with a matching CLI. Each invocation gets a
// new workspace. Preserve every elapsed time, including warm-ups and ties.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { cpus } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const [exe, out, ...extra] = process.argv.slice(2);
assert(exe && out && !extra.length, 'usage: node auto-pairs.mjs WATT FRESH_DIRECTORY');
assert(!process.env.WATT_BUILD_CACHE_DIR && !process.env.WATT_TEST_CACHE_DIR);
const watt = resolve(exe);
const lab = fileURLToPath(new URL('.', import.meta.url));
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const now = process.hrtime.bigint;
function run(executable, args) {
  const started = now();
  const result = spawnSync(executable, args, { cwd: out });
  const ns = Number(now() - started);
  if (result.error) throw result.error;
  assert.equal(result.status, 0, String(result.stderr));
  return { ns, stdout: result.stdout };
}
const script = (name, ...args) => run(process.execPath, [join(lab, name + '.mjs'), ...args]).stdout;
mkdirSync(out);
script('auto-workloads', '.');
writeFileSync(join(out, 'blake3.wat'), script('blake3'));
const expected = JSON.parse(readFileSync(join(out, 'expected.json')));
expected.blake3 = 42;
const read = file => readFileSync(join(out, file));
const report = { watt: sha(readFileSync(watt)), node: process.version,
  v8: process.versions.v8, cpu: cpus()[0]?.model, cases: {} };
const order = ['off', 'auto'];
function paired(sample) {
  const pairs = [];
  for (let i = -4; i < 20; i++) {
    const first = order[i & 1], second = order[1 - (i & 1)];
    pairs.push({ i, first, [first]: sample(first), [second]: sample(second) });
  }
  return pairs;
}
for (const [name, value] of Object.entries(expected)) {
  const source = name + '.wat';
  const original = sha(read(source));
  const binary = policy => name + '-' + policy + '.wasm';
  function build(policy) {
    const target = binary(policy);
    const option = policy === 'implicit' ? [] : ['--interleave=' + policy];
    const { ns } = run(watt, ['build', source, '--no-cache', ...option, '-o', target]);
    return { ns, bytes: read(target) };
  }
  const bytes = Object.fromEntries(order.map(p => [p, build(p).bytes]));
  assert.deepEqual(build('implicit').bytes, bytes.auto);
  assert.deepEqual(build('1').bytes, bytes.off);
  assert.equal(bytes.off.length, bytes.auto.length);
  const selected = !bytes.off.equals(bytes.auto);
  assert.equal(selected, !['scalar', 'shallow'].includes(name), name + ' policy');
  if (selected) assert.deepEqual(build('3').bytes, bytes.auto);
  for (const p of order) {
    assert.equal(String(run(watt, ['run', binary(p)]).stdout).trim(), String(value));
    if (name === 'blake3') script('verify', binary(p));
  }
  const compile = paired(p => {
    const actual = build(p);
    assert.deepEqual(actual.bytes, bytes[p]);
    return actual.ns;
  });
  assert.equal(sha(read(source)), original);
  const calls = name === 'blake3' ? 100000 : 10000;
  const main = Object.fromEntries(order.map(p => {
    const mod = new WebAssembly.Module(bytes[p]);
    assert.deepEqual(WebAssembly.Module.imports(mod), []);
    return [p, new WebAssembly.Instance(mod).exports.main];
  }));
  function batch(p) {
    const invoke = main[p];
    let sum = 0;
    const start = now();
    for (let i = 0; i < calls; i++) sum += invoke();
    const ns = Number(now() - start);
    assert.equal(sum, calls * value);
    return ns;
  }
  const v8 = paired(batch);
  report.cases[name] = { original, off: sha(bytes.off), auto: sha(bytes.auto),
    selected, size: bytes.off.length, value, compile, calls, v8 };
  writeFileSync(join(out, 'pairs.json'), JSON.stringify(report, null, 2) + '\n');
  console.log(name, value, bytes.off.length, selected ? 'scheduled' : 'unchanged');
}
