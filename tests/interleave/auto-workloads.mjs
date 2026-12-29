// Generate C0 scheduling workloads and an independent scalar BigInt oracle.
// Three vector chains, each carrying four different input words, are kept
// contiguous in source order. The loop and its counter update bound the window.
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const [directory, ...extra] = process.argv.slice(2);
if (!directory || extra.length) throw new Error('usage: node auto-workloads.mjs DIRECTORY');
const seeds = Array.from({ length: 12 }, (_, i) => Math.imul(0x9e3779b9, i + 1));
const rounds = 128;

// Evaluate a single input through all iterations, independently of SIMD
// packing and instruction ordering. Each arithmetic result wraps at 32 bits.
function oracle(kind) {
  const word = n => BigInt.asUintN(32, n);
  let checksum = 0n;
  for (const seed of seeds) {
    let x = word(BigInt(seed));
    for (let n = 128n; n > 0n; n--) {
      if (kind === 'horner') {
        const point = 2n * n + 3n;
        for (let k = 1n; k <= 6n; k++) x = word(x * point + k);
      } else if (kind === 'rotate' || kind === 'shallow') {
        const steps = kind === 'shallow' ? 2n : 6n;
        for (let k = 1n; k <= steps; k++) {
          const bits = 3n * k + 1n;
          x = word(((x << bits) | (x >> (32n - bits))) + n * k);
        }
      } else {
        for (let step = 0; step < 4; step++) {
          x = word(x ^ (x << 13n));
          x ^= x >> 17n;
          x = word(x ^ (x << 5n));
        }
      }
    }
    checksum = word(checksum * 31n + x);
  }
  return Number(BigInt.asIntN(32, checksum));
}

function workload(kind) {
  // Deep cases have 36 vector assignments and depth 12. The shallow
  // control has depth 4. Scalar repeats the same 12 xorshift streams.
  const scalar = kind === 'scalar';
  const lanes = scalar ? 1 : 4;
  const names = Array.from({ length: seeds.length / lanes }, (_, i) => '$x' + i);
  const lines = [
    ';; @copyright 2026 Sendanor <info@sendanor.fi>',
    ';; @license MIT',
    '(module',
    '  ;; @returns {i32} Wrapping checksum of all twelve final words.',
    '  (func $main (export "main") (result i32)',
    '    (local $n i32) (local $sum i32)',
  ];
  for (const name of names) lines.push(`    (local ${name} ${scalar ? 'i32' : 'v128'})`);
  for (const [i, name] of names.entries()) {
    const words = seeds.slice(i * lanes, (i + 1) * lanes);
    lines.push(`    (local.set ${name} (${scalar ? 'i32.const' : 'v128.const i32x4'} ${words.join(' ')}))`);
  }
  lines.push(`    (local.set $n (i32.const ${rounds}))`, '    (loop $step');
  for (const name of names) {
    const x = `(local.get ${name})`;
    const set = value => lines.push(`      (local.set ${name} ${value})`);
    if (kind === 'horner') {
      const point = '(i32x4.splat (i32.add (i32.shl (local.get $n) (i32.const 1)) (i32.const 3)))';
      for (let k = 1; k <= 6; k++) {
        set(`(i32x4.mul ${x} ${point})`);
        set(`(i32x4.add ${x} (i32x4.splat (i32.const ${k})))`);
      }
    } else if (kind === 'rotate' || kind === 'shallow') {
      for (const shift of [4, 7, 10, 13, 16, 19].slice(0, kind === 'shallow' ? 2 : 6)) {
        const left = `(i32x4.shl ${x} (i32.const ${shift}))`;
        const right = `(i32x4.shr_u ${x} (i32.const ${32 - shift}))`;
        set(`(v128.or ${left} ${right})`);
        set(`(i32x4.add ${x} (i32x4.splat (i32.mul (local.get $n) (i32.const ${(shift - 1) / 3}))))`);
      }
    } else {
      const xor = scalar ? 'i32.xor' : 'v128.xor';
      const op = scalar ? 'i32' : 'i32x4';
      for (let step = 0; step < 4; step++) {
        for (const shift of [13, -17, 5]) {
          set(`(${xor} ${x} (${op}.${shift < 0 ? 'shr_u' : 'shl'} ${x} (i32.const ${Math.abs(shift)})))`);
        }
      }
    }
  }
  lines.push('      (br_if $step (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))');
  for (const name of names) {
    for (let lane = 0; lane < lanes; lane++) {
      const get = `(local.get ${name})`;
      const word = scalar ? get : `(i32x4.extract_lane ${lane} ${get})`;
      lines.push(`    (local.set $sum (i32.add (i32.mul (local.get $sum) (i32.const 31)) ${word}))`);
    }
  }
  lines.push('    (local.get $sum)))');
  return lines.join('\n') + '\n';
}

mkdirSync(directory, { recursive: true });
const expected = {};
for (const kind of ['xorshift', 'rotate', 'horner', 'shallow', 'scalar']) {
  writeFileSync(join(directory, kind + '.wat'), workload(kind));
  expected[kind] = oracle(kind);
}
writeFileSync(join(directory, 'expected.json'), JSON.stringify(expected, null, 2) + '\n');
