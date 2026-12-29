// Generate a standard WAT interoperability check for four one-block BLAKE3 hashes.
// Reference algorithm https://github.com/BLAKE3-team/BLAKE3/blob/master/reference_impl/reference_impl.rs
// Unkeyed hash prefixes https://github.com/BLAKE3-team/BLAKE3/blob/master/test_vectors/test_vectors.json
const lengths = [0, 1, 63, 64];
const hashes = [
  'af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262',
  '2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213',
  'e9bc37a594daad83be9470df7f7b3798297c3d834ce80ba85d6e207627b7db7b',
  '4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98',
].map(hex => Buffer.from(hex, 'hex'));
const iv = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
  0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
const permutation = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
const words = Array.from({length: 16}, (_, i) => i);
const inputs = Buffer.alloc(256);
for (const [lane, length] of lengths.entries()) {
  for (let i = 0; i < length; i++) inputs[16 * (i >> 2) + 4 * lane + i % 4] = i % 251;
}
const bytes = Array.from(inputs, b => '\\' + b.toString(16).padStart(2, '0')).join('');
const lines = [
  ';; @copyright 2026 Sendanor <info@sendanor.fi>',
  ';; @license MIT',
  '(module',
  '  ;; Each word spans four little-endian lanes for input lengths 0, 1, 63 and 64.',
  '  ;; Inputs [0,256) are read on every invocation. Digests overwrite [256,384).',
  '  (memory (export "memory") 1 1)',
  '  (data (i32.const 0) "' + bytes + '")',
  '  ;; @returns {i32} 42 if all four BLAKE3 digests match, otherwise 0.',
  '  (func $main (export "main") (result i32)',
];
const state = words.map(i => '$v' + i);
const message = words.map(i => '$m' + i);
for (const name of [...state, ...message, '$difference']) lines.push('    (local ' + name + ' v128)');
const emit = (...ops) => lines.push(...ops.map(op => '    ' + op));
const read = i => 'local.get ' + state[i];
const set = (i, ...ops) => emit(...ops, 'local.set ' + state[i]);
const vector = lanes => 'v128.const i32x4 ' + lanes.join(' ');

// The entire message is one root block. Both counter halves are zero.
const flags = 1 | 2 | 8; // CHUNK_START | CHUNK_END | ROOT
const initial = [...iv, ...iv.slice(0, 4), 0, 0, lengths, flags];
for (const i of words) {
  set(i, vector(i === 14 ? lengths : lengths.map(() => initial[i])));
  emit('i32.const ' + 16 * i, 'v128.load', 'local.set ' + message[i]);
}

// Each assignment consumes only local reads and constants, leaving an empty stack.
function xorRotate(a, b, amount) {
  set(a, read(a), read(b), 'v128.xor');
  set(a, read(a), 'i32.const ' + amount, 'i32x4.shr_u',
    read(a), 'i32.const ' + (32 - amount), 'i32x4.shl', 'v128.or');
}
function mix(a, b, c, d, x, y) {
  for (const [word, first, second] of [[x, 16, 12], [y, 8, 7]]) {
    set(a, read(a), read(b), 'i32x4.add', 'local.get ' + word, 'i32x4.add');
    xorRotate(d, a, first);
    set(c, read(c), read(d), 'i32x4.add');
    xorRotate(b, c, second);
  }
}
let schedule = message;
for (let round = 0; round < 7; round++) {
  for (let diagonal = 0; diagonal <= 1; diagonal++) {
    for (let i = 0; i < 4; i++) {
      const row = n => 4 * n + (i + n * diagonal) % 4;
      const j = diagonal * 8 + 2 * i;
      mix(i, row(1), row(2), row(3), schedule[j], schedule[j + 1]);
    }
  }
  schedule = permutation.map(i => schedule[i]);
}

// The first eight output words give the default 32-byte digest.
for (let i = 0; i < 8; i++) {
  set(i, read(i), read(i + 8), 'v128.xor');
  emit('i32.const ' + (256 + 16 * i), read(i), 'v128.store');
  emit('local.get $difference', read(i), vector(hashes.map(h => h.readUInt32LE(4 * i))),
    'v128.xor', 'v128.or', 'local.set $difference');
}
emit('i32.const 0', 'i32.const 42', 'local.get $difference', 'v128.any_true', 'select');
lines.push('  )', ')');
console.log(lines.join('\n'));
