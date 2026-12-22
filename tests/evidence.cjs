'use strict';

const {test} = require('node:test');
const assert = require('node:assert/strict');
const {reviewFindings} = require('../scripts/mcp/evidence.cjs');

const sources = new Map([['a.watt', ';; UI\r\n(module)\r\n'], ['b.watt', '(module)'], ['empty.watt', '']]);
const a = {path: 'a.watt', startLine: 1, endLine: 2};
const b = {path: 'b.watt', startLine: 1, endLine: 1};
const issue = {
    scenario: 'Access expires at tick 10.', impact: 'Command denied while button active.',
    uncertainty: 'The button could show a preview.', change: 'Use a common expiry check.',
    falsificationTest: 'Verify the button is disabled at tick 10.', evidence: [a, b],
};
const parse = reply => reviewFindings(reply, sources, ['fake-key']);
const reject = reply => assert.throws(() => parse(reply), {message: 'Invalid architecture review response.'});

test('accept empty results and references to physical lines in selected modules', () => {
    for (const findings of [[], [issue]]) assert.deepEqual(parse(JSON.stringify({findings})), findings);
});

test('reject the entire reply on malformed content, extra authority or escaped credentials', () => {
    for (const reply of ['fake-key', 'null', '[]', '{}', '{"findings":true}', '{"findings":[],"edits":[]}']) reject(reply);
    for (const change of [{scenario: '  '}, {impact: null}, {change: 'fake-key'}, {evidence: {}}, {edit: true}]) {
        reject(JSON.stringify({findings: [issue, {...issue, ...change}]}).replace('fake-key', 'fake-\\u006bey'));
    }
});

test('require two distinct selected modules and valid inclusive ranges', () => {
    for (const change of [{path: '../a.watt'}, {path: 'empty.watt', endLine: 1}, {endLine: 3},
        {startLine: 0}, {startLine: 2, endLine: 1}, {startLine: 1.5}, {endLine: '2'}, {extra: 1}, b]) {
        reject(JSON.stringify({findings: [{...issue, evidence: [{...a, ...change}, b]}]}));
    }
});
