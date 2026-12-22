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
        for (const {path, symbol, startLine, endLine} of occurrences) {
            assert(Object.hasOwn(files, path), 'unselected path: ' + path);
            assert.ok(typeof symbol === 'string' && symbol.length);
            assert.ok(Number.isInteger(startLine) && startLine > 0);
            assert.ok(Number.isInteger(endLine) && endLine >= startLine);
            assert.ok(endLine <= files[path].trimEnd().split('\n').length);
            const key = JSON.stringify([path, symbol, startLine, endLine]);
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
