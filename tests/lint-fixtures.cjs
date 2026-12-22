'use strict';

// Synthetic programs only. No application sources or credentials are needed.
const moduleOf = body => `(module
${body}
)

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
`;

// Equal declarations may use different local names. Renaming a binding
// must never turn two references to one local into references to two.
function distance(name, x, y, d, {scale = 3, left = x, right = y, trivia = ''} = {}) {
    return `  (func $${name} (export "${name}") (param $${x} i32) (param $${y} i32) (result i32)
    (local $${d} i32)
    (local.set $${d} (i32.sub ${trivia}(local.get $${left}) (local.get $${right})))
    (i32.add (i32.mul (local.get $${d}) (i32.const ${scale}))
      (i32.mul (local.get $${x}) (local.get $${y}))))`;
}

const original = distance('score', 'x', 'y', 'd');
const renamed = distance('weight', 'u', 'v', 'delta', {
    trivia: '(; nested (; λ ;) comment ;)\n      ',
});
const copies = {
    'first.watt': moduleOf(original + '\n' + distance('again', 'x', 'y', 'd')),
    'second.watt': moduleOf('  ;; λ and a decoy (func $not_code)\n\n' + renamed).replaceAll('\n', '\r\n'),
    'third.watt': moduleOf(distance('variant', 'x', 'y', 'd', {scale: 5})),
};

function region(name, tail) {
    return moduleOf(`  (func $${name} (export "${name}") (param $v i32) (result i32)
    (local $a i32)
    (block
      (local.set $a (i32.add (local.get $v) (i32.const 12)))
      (local.set $a (i32.mul (local.get $a) (i32.const 5)))
      (local.set $a (i32.xor (local.get $a) (i32.const 23)))
      (local.set $a (i32.shr_u (local.get $a) (i32.const 1))))
    (${tail} (local.get $a) (local.get $v)))`);
}

const blocks = {'left.watt': region('left', 'i32.add'), 'right.watt': region('right', 'i32.sub')};

function dimension(unit) {
    return moduleOf(`  (distinct $${unit} i32)
  (func $twice (param $x $${unit}) (result $${unit})
    (wrap $${unit} (i32.add (unwrap $${unit} (local.get $x)) (unwrap $${unit} (local.get $x)))))`);
}

function read(offset, source, effect) {
    return moduleOf(`  (memory 1)
  (global $base i32 (i32.const 8))
  (global $limit i32 (i32.const 16))
  (func $read (param $x i32) (result i32)
    ${effect}
    (i32.add (i32.load offset=${offset} (global.get $${source}))
      (i32.mul (local.get $x) (i32.const 2))))`);
}

const normal = read(4, 'base', '');
const external = provider => moduleOf(`  (import "${provider}" "value" (func $get (result i32)))
  (func $calculate (param $v i32) (result i32)
    (i32.add (i32.mul (local.get $v) (i32.const 5)) (call $get)))`);
const jump = label => moduleOf(`  (func $branch (param $v i32) (result i32)
    (block $outer
      (block $inner
        (br_if $${label} (i32.eqz (local.get $v))))
      (return (i32.const 2)))
    (i32.const 1))`);
const controls = [
    ['swapped operands', moduleOf(original), moduleOf(distance('swap', 'x', 'y', 'd', {left: 'y', right: 'x'}))],
    ['different binding', moduleOf(original), moduleOf(distance('same', 'x', 'y', 'd', {right: 'x'}))],
    ['nominal units', dimension('Metres'), dimension('Seconds')],
    ['same spelling with independent nominal origins', dimension('Unit'), dimension('Unit')],
    ['different import origins', external('preview'), external('live')],
    ['branch target', jump('inner'), jump('outer')],
    ['independent memory and global owners', normal, normal],
    ['memory alignment', normal, normal.replace('offset=4', 'offset=4 align=1')],
    ['memory offset', normal, read(8, 'base', '')],
    ['global binding', normal, read(4, 'limit', '')],
    ['added store', normal, read(4, 'base', '(i32.store (i32.const 0) (local.get $x))')],
    ['operation order', region('mix', 'i32.add'), moduleOf(`  (func $mix (param $v i32) (result i32)
    (local $a i32)
    (block
      (local.set $a (i32.mul (local.get $v) (i32.const 5)))
      (local.set $a (i32.add (local.get $a) (i32.const 12)))
      (local.set $a (i32.xor (local.get $a) (i32.const 23)))
      (local.set $a (i32.shr_u (local.get $a) (i32.const 1))))
    (i32.add (local.get $a) (local.get $v)))`)],
];

// For x = z = 1 and rounded r = sqrt(2), r*r rounds above 2 while
// x*x + z*z is exactly 2. Preserve which side of the boundary is taken.
const radius = '(f64.mul (local.get $r) (local.get $r))';
const components = '(f64.add (f64.mul (local.get $x) (local.get $x)) (f64.mul (local.get $z) (local.get $z)))';
const boundary = arg => `(f64.gt (f64.mul (f64.const 0.5) ${arg}) (f64.const 1))`;
function ray(name, square, expected, shared) {
    return `  (func $${name} (export "${name}") (param $x f64) (param $z f64) (param $r f64) (result i32)
    (test (args 1 1 1.4142135623730951) (expect ${expected}))
    ${shared ? `(call $visible ${square})` : boundary(square)})`;
}
function rays(shared) {
    return moduleOf([
        ...(shared ? ['  ;; @param r2 Squared distance in square metres.',
            '  ;; @returns {i32} One above the boundary.',
            `  (func $visible (param $r2 f64) (result i32) ${boundary('(local.get $r2)')})`] : []),
        ray('orbit', radius, 1, shared), ray('plane', components, 0, shared),
    ].join('\n'));
}

module.exports = {moduleOf, distance, copies, blocks, controls, rays};
