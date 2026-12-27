'use strict';

// Acceptance tests for the proposed offline interface. No provider, token
// or network is available in the tested command's environment.
const test = require('node:test');
const assert = require('node:assert/strict');
const {project} = require('./review-project.cjs');
const {copies, blocks, controls, moduleOf, distance, rays} = require('./lint-fixtures.cjs');

function analyze(p, files) {
    const args = ['lint', '--duplicates', ...Object.keys(files), '--json'];
    const json = p.cli(...args);
    assert.equal(p.cli(...args), json, 'repeat the exact report without timestamps or randomness');
    const {revision, groups} = JSON.parse(json);
    assert.ok(typeof revision === 'string' && revision.length);
    assert.ok(Array.isArray(groups));
    for (const {kind, unit, occurrences} of groups) {
        assert.ok(['exact', 'parameterizable'].includes(kind));
        assert.ok(['function', 'block'].includes(unit));
        assert.ok(occurrences.length >= 2);
        assert.deepEqual(occurrences, occurrences.toSorted((a, b) =>
            a.path.localeCompare(b.path, 'en') || a.startLine - b.startLine));
        const seen = new Set();
        for (const o of occurrences) {
            const {path, symbol, startLine, endLine} = o;
            assert(Object.hasOwn(files, path), 'unselected path: ' + path);
            assert.ok(typeof symbol === 'string' && symbol.length);
            assert.ok(Number.isInteger(startLine) && startLine > 0);
            assert.ok(Number.isInteger(endLine) && endLine >= startLine);
            assert.ok(endLine <= files[path].trimEnd().split('\n').length);
            const key = JSON.stringify(o);
            assert(!seen.has(key), 'repeated occurrence: ' + key);
            seen.add(key);
        }
    }
    return {revision, groups};
}

function members(group) {
    return group.occurrences.map(o => o.path + ':' + o.symbol.replace(/^\$/, '')).sort();
}

test('renamed bindings, CRLF, nested comments and all exact occurrences', t => {
    const p = project(t, {...copies, 'unselected.watt': copies['first.watt']});
    const lint = () => p.cli('lint', 'first.watt', '--json');
    const before = lint();
    const code = p.build('first.watt').score(8, 3);
    const wasm = p.read('app.wasm');
    const {groups} = analyze(p, copies);
    const first = 'first.watt:score';
    const match = groups.find(g => g.kind === 'exact' && g.unit === 'function' && members(g).includes(first));
    assert.ok(match, 'missing exact group');
    assert.deepEqual(members(match), ['first.watt:again', first, 'second.watt:weight']);
    for (const {path, symbol, startLine, endLine} of match.occurrences) {
        const lines = copies[path].split(/\r?\n/);
        const name = symbol.replace(/^\$/, '');
        assert(lines[startLine - 1].includes('(func $' + name + ' '));
        assert.equal(endLine, startLine + (name === 'weight' ? 5 : 4));
    }
    assert(groups.some(g => g.kind === 'parameterizable' && g.unit === 'function' &&
        members(g).includes('third.watt:variant') && members(g).some(v => v.startsWith('first.watt:'))));
    assert.equal(lint(), before);
    assert.equal(p.build('first.watt').score(8, 3), code);
    assert.deepEqual(p.read('app.wasm'), wasm);
    for (const [file, text] of Object.entries(copies)) assert.equal(p.read(file).toString(), text);
});

test('a shared block does not make different enclosing functions identical', t => {
    const {groups} = analyze(project(t, blocks), blocks);
    const group = groups.find(g => g.unit === 'block' && g.kind === 'exact' &&
        members(g).includes('left.watt:left') && members(g).includes('right.watt:right'));
    assert(group, 'missing shared block');
    for (const o of group.occurrences) assert.deepEqual([o.startLine, o.endLine], [4, 8]);
    assert(!groups.some(g => g.unit === 'function' && g.kind === 'exact'));
});

for (const [description, a, b] of controls) {
    test('reject an exact match for ' + description, t => {
        const files = {'a.watt': a, 'b.watt': b};
        const {groups} = analyze(project(t, files), files);
        assert(!groups.some(g => g.unit === 'function' && g.kind === 'exact'), description);
    });
}

test('different inline cases do not hide a matching production function', t => {
    const withCase = (name, args, result) => moduleOf(distance(name, 'x', 'y', 'd')
        .replace('    (local $d', `    (test (args ${args}) (expect ${result}))\n    (local $d`));
    const files = {'a.watt': withCase('first', '8 3', 39), 'b.watt': withCase('second', '4 2', 14)};
    const p = project(t, files);
    for (const file of Object.keys(files)) assert.match(p.cli('test', file), /^PASS /m);
    const {groups} = analyze(p, files);
    assert(groups.some(g => g.kind === 'exact' && g.unit === 'function' &&
        members(g).join(',') === 'a.watt:first,b.watt:second'));
});

test('a rounded radius and a sum of squares are not scalar substitutions', t => {
    const files = {'rays.watt': rays(false), 'empty.watt': moduleOf('')};
    const {groups} = analyze(project(t, files), files);
    assert(!groups.some(g => g.unit === 'function'));
});

test('similar tests or comment text alone do not form implementation groups', t => {
    const cases = [1, 2, 3, 4].map(n => `(test (args ${n}) (expect ${n}))`).join('\n    ');
    const f = body => moduleOf(`  ;; ${distance('decoy','x','y','d').replaceAll('\n', ' ')}
  (func $oracle (export "oracle") (param $v i32) (result i32)
    ${cases}
    ${body})`);
    const files = {'a.watt': f('(local.get $v)'), 'b.watt': f('(i32.mul (local.get $v) (i32.const 1))')};
    assert.deepEqual(analyze(project(t, files), files).groups, []);
});

test('declared types start unnamed groups even when followed by a scalar', t => {
    const body = 'local.get 0 drop i32.const 5';
    const files = {
        'named.watt': moduleOf(`(func $one (export "one") (param $v i32) (result i32) ${body})`),
        'wide.watt': moduleOf(`(distinct $Id i64)
  (func $two (export "two") (param $Id i32) (result i32) ${body})`),
    };
    const p = project(t, files);
    assert.equal(p.build('named.watt').one.length, 1);
    assert.equal(p.build('wide.watt').two.length, 2);
    assert.deepEqual(analyze(p, files).groups, []);
});

test('local groups starting with a type do not introduce a named scalar', t => {
    const files = {
        'a.watt': moduleOf('(func $one (local $v i32) local.get 0 drop)'),
        'b.watt': moduleOf('(alias $Wide i64) (func $two (local $Wide i32) local.get 0 drop)'),
    };
    assert.deepEqual(analyze(project(t, files), files).groups, []);
});

for (const operand of ['local', 'branch']) {
    test(`WAT hexadecimal and separated indices preserve ${operand} identity`, t => {
        const files = {};
        for (const [i, index] of ['0', '0x0', '0_0', '0x0_0'].entries()) {
            const local = operand === 'local' ? index : '$v';
            const depth = operand === 'branch' ? index : '$done';
            files[`f${i}.watt`] = moduleOf(`(func $f${i} (param $v i32)
  (block $done (br_if ${depth} (local.get ${local}))))`);
        }
        const {groups} = analyze(project(t, files), files);
        const exact = groups.find(g => g.kind === 'exact' && g.unit === 'function');
        assert.deepEqual(exact?.occurrences.map(o => o.path), Object.keys(files));
    });
}

test('two spellings of a single input cannot produce a self-match', t => {
    const p = project(t, {'one.watt': moduleOf(distance('score', 'x', 'y', 'd'))});
    assert.throws(() => p.cli('lint', '--duplicates', 'one.watt', './one.watt', '--json'),
        error => error.status === 2 && /repeat|same file/i.test(error.stderr.toString()));
});

test('two outer blocks on one line remain distinct occurrences', t => {
    const block = '(block (local.set $x (i32.add (local.get $x) (i32.const 5))) ' +
        '(local.set $x (i32.mul (local.get $x) (i32.const 7))))';
    for (const separator of ['\n    ', ' ']) {
        const files = {
            'blocks.watt': moduleOf(`(func $f (param $x i32) (result i32)
    ${block}${separator}${block} local.get $x)`),
            'empty.watt': moduleOf(''),
        };
        const {groups} = analyze(project(t, files), files);
        const pair = groups.find(g => g.kind === 'exact' && g.unit === 'block');
        assert.equal(pair?.occurrences.length, 2);
        const [first, second] = pair.occurrences;
        assert.notDeepEqual(first, second);
        assert.equal(second.startLine - first.startLine, separator.includes('\n') ? 1 : 0);
    }
});

test('WATT scalar keys agree with native groups and original byte spans', t => {
    const {resolve} = require('node:path');
    const p = project(t, copies);
    p.cli('build', '--root', resolve('bootstrap'), resolve('bootstrap/source.watt'), '-o', 'source.wasm');
    p.cli('build', '--root', resolve('bootstrap'), resolve('bootstrap/shell.watt'), '-o', 'shell.wasm');
    p.cli('disk', 'create', 'dev', 'shell.wasm', 'source.wasm', ...Object.keys(copies));
    const before = p.read('dev');
    const shell = (path, pin) => p.cli('run', '--shell', '--disk', 'dev', 'shell.wasm', '--',
        'exec', 'source.wasm', 'index-entry', path, 'duplicates', pin);
    const {groups} = analyze(p, copies);
    assert.deepEqual(groups.map(g => g.kind).sort(), ['exact', 'parameterizable']);
    const files = new Map();
    for (const path of Object.keys(copies)) {
        const row = JSON.parse(p.cli('run', '--wasi', '--root', '.', 'source.wasm', '--',
            'index-entry', path, 'duplicates', ''));
        assert.equal(row.skipped, 0);
        const pin = require('node:crypto').createHash('sha256').update(copies[path]).digest('hex');
        assert.deepEqual(JSON.parse(shell(path, pin)), row);
        files.set(path, row.functions);
    }
    assert.throws(() => shell('first.watt', '0'.repeat(64)), error => error.status === 2);
    assert.deepEqual(p.read('dev'), before);
    for (const {kind, occurrences} of groups) {
        const rows = occurrences.map(({path, symbol, start, end, startLine}) => {
            const row = files.get(path).find(candidate => candidate.symbol === symbol);
            assert.deepEqual([row.span.start, row.span.end, row.span.line], [start, end, startLine]);
            return row;
        });
        for (const row of rows) assert.deepEqual(row.shape, rows[0].shape);
        assert.equal(new Set(rows.map(row => JSON.stringify(row.values))).size, kind === 'exact' ? 1 : 2);
    }
});

test('WATTLE and native comparison preserve outer regions and relative branch targets', t => {
    const {resolve} = require('node:path');
    const files = {...blocks,
        'labels.watt': moduleOf(`(func $shadow (param $v i32) (block $x (loop $x (br_if $x (local.get $v)))))
          (func $inner (param i32) (block (loop (br_if 0x0_0 (local.get 0)))))
          (func $outer (param i32) (block (loop (br_if 1 (local.get 0)))))
          (func $siblings (block (br 0)) (block (br 0)))`)};
    const p = project(t, files);
    for (const name of ['shell', 'source'])
        p.cli('build', '--root', resolve('bootstrap'), resolve('bootstrap', name + '.watt'), '-o', name + '.wasm');
    const paths = Object.keys(files);
    p.cli('disk', 'create', 'dev', 'shell.wasm', 'source.wasm', ...paths);
    const before = p.read('dev');
    const {groups} = analyze(p, files);
    const regions = [];
    for (const path of paths) {
        const pin = require('node:crypto').createHash('sha256').update(files[path]).digest('hex');
        const index = JSON.parse(p.cli('run', '--shell', '--disk', 'dev', 'shell.wasm', '--',
            'exec', 'source.wasm', 'index-entry', path, 'duplicates', pin));
        assert.equal(index.skipped, 0);
        for (const {symbol, signature, blocks} of index.functions) {
            for (const {shape, values, span} of blocks)
                regions.push({path, symbol, span, key: JSON.stringify([signature, shape, values])});
        }
    }
    assert.equal(regions.length, 7);
    const exact = groups.filter(g => g.unit === 'block' && g.kind === 'exact');
    assert.equal(exact.length, 3);
    for (const region of regions) {
        const id = o => [o.path, o.symbol, o.span.start, o.span.end];
        const peers = regions.filter(other => other.key === region.key);
        const native = exact.find(g => g.occurrences.some(o =>
            o.path === region.path && o.start === region.span.start));
        if (peers.length === 1) assert.equal(native, undefined);
        else assert.deepEqual(native.occurrences.map(o => [o.path, o.symbol, o.start, o.end]), peers.map(id));
    }
    assert.deepEqual(p.read('dev'), before);
});

test('WATTLE resolves aliases and module slots without sharing state across files', t => {
    const {resolve} = require('node:path');
    const read = kind => require('node:fs').readFileSync(resolve('tests', 'duplicate-' + kind + '.txt'), 'utf8');
    // Change only one use at a time before mixing escapes in all three
    // namespaces. Keep the nine-function coverage fixture unchanged.
    const extra = String.raw`  (func $quotedCall (result i32) call $"tick" global.get $first i32.load $mem offset=4 align=2)
  (func $quotedGlobal (result i32) call $tick global.get $"first" i32.load $mem offset=4 align=2)
  (func $quotedMemory (result i32) call $tick global.get $first i32.load $"mem" offset=4 align=2)
  (func $escaped (result i32) call $"t\69ck" global.get $"fi\72st" i32.load $"m\65m" offset=4 align=2)
  (func $quotedWrite (param i32) (global.set $"s\65cond" (local.get 0))
    (i32.store (global.get $first) (local.get 0)))
`;
    const state = read('state').replace('  (func $named', () => extra + '  (func $named');
    const files = {'left.wat':state, 'right.wat':state,
        'units.watt':read('types'), 'copy.watt':read('types')};
    const p = project(t, files);
    for (const name of ['shell', 'source'])
        p.cli('build', '--root', resolve('bootstrap'), resolve('bootstrap', name + '.watt'), '-o', name + '.wasm');
    const paths = Object.keys(files);
    p.cli('disk', 'create', 'dev', 'shell.wasm', 'source.wasm', ...paths);
    const before = p.read('dev');
    const {groups} = analyze(p, files);
    assert.equal(groups.length, 6);
    for (const file of ['left.wat', 'right.wat']) {
        p.cli('check', file);
        const exact = groups.filter(g => g.kind === 'exact' && g.occurrences[0].path === file);
        assert.deepEqual(exact.map(members).sort(), [
            ['copy', 'quotedWrite', 'write'],
            ['escaped', 'implicit', 'indexed', 'named', 'quotedCall', 'quotedGlobal', 'quotedMemory'],
        ].map(names => names.map(name => file + ':' + name)));
    }
    const keys = new Map();
    for (const path of paths) {
        const pin = require('node:crypto').createHash('sha256').update(files[path]).digest('hex');
        const index = JSON.parse(p.cli('run', '--shell', '--disk', 'dev', 'shell.wasm', '--',
            'exec', 'source.wasm', 'index-entry', path, 'duplicates', pin));
        assert.equal(index.skipped, 0);
        for (const {shape, values, symbol} of index.functions) {
            const key = JSON.stringify([shape, values]);
            if (!keys.has(key)) keys.set(key, []);
            keys.get(key).push(path + ':' + symbol.slice(1));
        }
    }
    const matches = [...keys.values()].filter(items => items.length > 1).map(items => items.sort());
    assert.deepEqual(matches.sort(), groups.map(members).sort());
    assert.deepEqual(p.read('dev'), before);
});

test('the public WATTLE lint command groups files deterministically without writes', t => {
    const {resolve} = require('node:path');
    // Slot 0 belongs to the specialization even though its template is not
    // an ordinary function body in the duplicate analysis.
    const slots = `(module
      (generic $fn (param $T scalar) (func $fn (result i32) i32.const 5))
      (specialize $first $fn i32)
      (func $other (result i32) i32.const 11)
      (func $indexed (export "indexed") (result i32) call 0 i32.const 1 i32.add)
      (func $actual (export "actual") (result i32) call $first i32.const 1 i32.add)
      (func $decoy (export "decoy") (result i32) call $other i32.const 1 i32.add)
      (func $last (export "last") (result i32) call 1 i32.const 1 i32.add))`;
    // Both files declare Length at the same byte. In each file Metres
    // aliases its own Length, while Time has a separate identity.
    const units = require('node:fs').readFileSync('tests/duplicate-types.txt', 'utf8')
        .replace('(module', '(module ;; unités').replaceAll('\n', '\r\n');
    const escaped = units
        .replace('(alias $Metres $Length)', String.raw`(alias $"M\65tres" $"L\65ngth")`)
        .replace('(param $v $Length) (result $Length)',
            String.raw`(param $v $"L\65ngth") (result $"L\65ngth")`)
        .replace('(wrap $Length (unwrap $Length', String.raw`(wrap $"L\65ngth" (unwrap $"L\65ngth"`);
    assert.notEqual(escaped, units);
    // Benchmark inputs are absent from production code. Changing the
    // operation on the same two operands must still change the group.
    const measured = require('node:fs').readFileSync('examples/measure/square.watt', 'utf8');
    const plain = measured.split('\n').filter(line => !line.trimStart().startsWith('(benchmark ')).join('\n');
    assert.notEqual(plain, measured);
    const doubled = moduleOf('(func $double (export "double") (param $x i32) (result i32) ' +
        '(i32.add (local.get $x) (local.get $x)))');
    // Keep the flat reinterpret and folded conversion identical. Saturating
    // the same infinity instead of trapping must separate the two bodies.
    const floats = require('node:fs').readFileSync('examples/compat/floats.wat', 'utf8');
    const saturated = floats.replace('i32.trunc_f32_s', 'i32.trunc_sat_f32_s');
    const files = {...copies, ...blocks, 'slots.watt': slots, 'units.watt': units, 'escaped.watt': escaped,
        'floats.wat': floats, 'saturated.wat': saturated,
        'measured.watt': measured, 'plain.watt': plain, 'doubled.watt': doubled,
        'state.wat': require('node:fs').readFileSync('tests/duplicate-state.txt', 'utf8')};
    const p = project(t, {...files, 'unselected.watt':copies['first.watt'], 'bad.watt':'(module'});
    assert.equal(p.build('measured.watt').square(43), 1849);
    const production = p.read('app.wasm');
    assert.equal(p.build('plain.watt').square(43), 1849);
    assert.deepEqual(p.read('app.wasm'), production);
    assert.equal(p.build('doubled.watt').double(43), 86);
    const original = p.build('floats.wat');
    const changed = p.build('saturated.wat');
    for (const f of [original, changed]) {
        assert.equal(f.payload(), 0x7fc00001);
        assert.equal(f.convert(), 42);
    }
    assert.throws(() => original.trap(), WebAssembly.RuntimeError);
    assert.equal(changed.trap(), 0x7fffffff);
    const {indexed, actual, decoy, last} = p.build('slots.watt');
    assert.deepEqual([indexed(), actual(), decoy(), last()], [6, 6, 12, 12]);
    p.cli('check', 'escaped.watt');
    for (const name of ['shell', 'source'])
        p.cli('build', '--root', resolve('bootstrap'), resolve('bootstrap', name + '.watt'), '-o', name + '.wasm');
    const paths = Object.keys(files);
    p.cli('disk', 'create', 'dev', 'shell.wasm', 'source.wasm', ...paths, 'unselected.watt', 'bad.watt');
    const before = p.read('dev');
    const lint = (...args) => p.cli('run', '--shell', '--disk', 'dev', 'shell.wasm', '--', 'lint', ...args);
    const expected = analyze(p, files);
    const floatBytes = Buffer.from(floats);
    const numeric = name => expected.groups.filter(group => group.occurrences.some(o =>
        o.path === 'floats.wat' && floatBytes.subarray(o.start, o.end).toString().includes(`(export "${name}")`)));
    for (const name of ['payload', 'convert']) {
        assert.deepEqual(numeric(name).map(g => [g.kind, g.unit, g.occurrences.map(o => o.path)]),
            [['exact', 'function', ['floats.wat', 'saturated.wat']]]);
    }
    assert.deepEqual(numeric('trap'), []);
    const squares = expected.groups.filter(group => group.occurrences.some(o => o.path === 'plain.watt'));
    assert.deepEqual(squares.map(g => [g.kind, g.unit, members(g)]),
        [['exact', 'function', ['measured.watt:square', 'plain.watt:square']]]);
    const pairs = expected.groups.filter(group => group.kind === 'exact' && group.unit === 'function'
        && group.occurrences.some(item => item.path === 'slots.watt'));
    assert.deepEqual(pairs.map(members).sort(), [
        ['slots.watt:actual', 'slots.watt:indexed'],
        ['slots.watt:decoy', 'slots.watt:last'],
    ]);
    for (const path of ['units.watt', 'escaped.watt']) {
        const groups = expected.groups.filter(g => g.occurrences.some(o => o.path === path));
        assert.deepEqual(groups.map(members), [[path + ':a', path + ':b']]);
        const [group] = groups;
        assert.equal(group.kind, 'exact');
        assert.equal(group.unit, 'function');
        const lines = files[path].split('\r\n');
        const bytes = Buffer.from(files[path]);
        for (const {symbol, start, end, startLine, endLine} of group.occurrences) {
            const first = lines.findIndex(line => line.includes('(func ' + symbol + ' '));
            assert.deepEqual([startLine, endLine], [first + 1, first + 2]);
            const source = lines.slice(first, first + 2).join('\r\n').trim();
            assert.equal(bytes.subarray(start, end).toString(), source);
        }
    }
    assert.deepEqual(JSON.parse(lint('--duplicates', ...paths, '--json')), expected);
    assert.deepEqual(JSON.parse(lint('--json', '--duplicates', ...paths.toReversed())), expected);
    for (const file of ['first.watt', './first.watt', 'bad.watt', 'missing.watt', 'second.watt@pin']) {
        assert.throws(() => lint('--duplicates', 'first.watt', file, '--json'),
            error => error.status === 2 && !error.stdout.length && !/command trapped|wasm backtrace/i.test(error.stderr));
    }
    assert.deepEqual(p.read('dev'), before);
});

test('same-owner writes retain order, target and width in both public reports', t => {
    // All variants share the same memory and globals. A file identity alone
    // cannot distinguish their effects. Observe each with fresh initial state.
    const set = '(global.set $value (local.get $x))';
    const store = '(i32.store (i32.const 0) (global.get $value))';
    const variants = {
        write: [set, store],
        indexed: ['(global.set 0 (local.get 0))', '(i32.store (i32.const 0) (global.get 0))'],
        reordered: [store, set],
        retargeted: [set.replace('$value', '$other'), store],
        narrow: [set, store.replace('i32.store', 'i32.store8')],
    };
    const source = `(module
        (memory (export "memory") 1)
        (global $value (export "value") (mut i32) (i32.const 7))
        (global $other (export "other") (mut i32) (i32.const 0))
        ${Object.entries(variants).map(([name, body]) =>
            `(func $${name} (export "${name}") (param $x i32) ${body.join(' ')})`).join('\n')})`;
    const files = {'effects.wat': source, 'empty.wat': '(module)'};
    const p = project(t, files);
    p.cli('build', 'effects.wat', '-o', 'effects.wasm');
    const module = new WebAssembly.Module(p.read('effects.wasm'));
    const observe = name => {
        const {exports} = new WebAssembly.Instance(module);
        exports[name](0x1234);
        return [exports.value.value, exports.other.value, new DataView(exports.memory.buffer).getUint32(0, true)];
    };
    assert.deepEqual(observe('write'), [0x1234, 0, 0x1234]);
    assert.deepEqual(observe('indexed'), observe('write'));
    assert.deepEqual(observe('reordered'), [0x1234, 0, 7]);
    assert.deepEqual(observe('retargeted'), [7, 0x1234, 7]);
    assert.deepEqual(observe('narrow'), [0x1234, 0, 0x34]);
    const expected = analyze(p, files);
    assert.deepEqual(expected.groups.map(g => [g.kind, g.unit, members(g)]),
        [['exact', 'function', ['effects.wat:indexed', 'effects.wat:write']]]);
    const {resolve} = require('node:path');
    for (const name of ['shell', 'source'])
        p.cli('build', '--root', resolve('bootstrap'), resolve('bootstrap', name + '.watt'), '-o', name + '.wasm');
    p.cli('disk', 'create', 'dev', 'shell.wasm', 'source.wasm', ...Object.keys(files));
    const actual = p.cli('run', '--shell', '--disk', 'dev', 'shell.wasm', '--',
        'lint', '--duplicates', ...Object.keys(files), '--json');
    assert.deepEqual(JSON.parse(actual), expected);
});
