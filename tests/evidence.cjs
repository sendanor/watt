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

test('review evidence counts CR, LF and CRLF as physical line boundaries', () => {
    for (const [source, endLine] of [
        [';; UI 🌍\r(module)\r', 2],
        [';; UI 🌍\r\n(module)\r', 2],
        [';; UI 🌍\r\n\r(module)', 3],
        ['\r', 1],
    ]) {
        const selected = new Map([...sources, ['a.watt', source]]);
        const reply = last => JSON.stringify({findings: [{...issue, evidence: [{...a, endLine: last}, b]}]});
        assert.equal(reviewFindings(reply(endLine), selected, [])[0].evidence[0].endLine, endLine);
        assert.throws(() => reviewFindings(reply(endLine + 1), selected, []), /Invalid architecture review response/);
    }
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

const {architecture} = require('../scripts/mcp/approval.cjs');

test('bind approval to server, selected snapshot, analysis, prompt and provider before spending calls', async () => {
    const config = {permissions:new Set(['architecture']), provider:'openai', disk:'project', calls:1};
    const env = {WATT_MODEL:'fixture', WATT_OPENAI_API_KEY:'fake-key', WATT_OPENAI_BASE_URL:'http://localhost/v1'};
    const paths = ['a.watt', 'b.watt'];
    const signal = new AbortController().signal;
    const entries = new Map([...sources, ['private.watt', 'fake-key']]);
    let analysis = [], instructions = 'Review JSON', requests = 0;
    const prepare = async selected => ({prompt:JSON.stringify(selected), instructions, analysis, omitted:[]});
    const send = async (url, options) => {
        requests++;
        assert.equal(url, 'http://localhost/v1/responses');
        assert.equal(options.redirect, 'error');
        const body = JSON.parse(options.body);
        assert.equal(body.store, false);
        assert.deepEqual(JSON.parse(body.input), paths.map(path => [path, sources.get(path)]));
        return Response.json({status:'completed', usage:{total_tokens:10}, output:[
            {type:'message',role:'assistant',content:[{type:'output_text',text:'{"findings":[]}'}]},
        ]});
    };
    const run = (args, grant = config, settings = env) =>
        architecture(grant, entries, {paths, ...args}, prepare, signal, settings, {send});
    const {revision:approve} = await run();
    assert.equal((await run()).revision, approve);
    const mounted = await run({diskRevision:"first"});
    assert.notEqual(mounted.revision, approve);
    await assert.rejects(run({approve:mounted.revision, diskRevision:"second"}), /Stale/);
    await assert.rejects(run({approve:mounted.revision}), /Stale/);
    await assert.rejects(run({}, {...config, permissions:new Set()}), /unavailable/);
    await assert.rejects(run({}, config, {}), /WATT_MODEL/);
    await assert.rejects(run({}, config, {WATT_MODEL:'fixture'}), /OPENAI_API_KEY/);
    await assert.rejects(run({paths:paths.slice(1)}), /two modules/);
    for (const path of ['missing.watt', paths[0], 'private.watt'])
        await assert.rejects(run({paths:[...paths, path]}), /selection|Credential/);
    await assert.rejects(run({approve}, {...config}), /Stale/);
    await assert.rejects(run({approve, paths:paths.toReversed()}), /Stale/);
    for (const change of [{WATT_MODEL:'other'}, {WATT_OPENAI_API:'chat'}, {WATT_OPENAI_BASE_URL:undefined,OPENAI_API_KEY:'other-key'}])
        await assert.rejects(run({approve}, config, {...env,...change}), /Stale/);
    entries.set(paths[0], 'changed');
    await assert.rejects(run({approve}), /Stale/);
    entries.set(paths[0], sources.get(paths[0]));
    analysis = ['new'];
    await assert.rejects(run({approve}), /Stale/);
    analysis = [];
    instructions = 'Changed JSON';
    await assert.rejects(run({approve}), /Stale/);
    instructions = 'Review JSON';
    assert.equal(requests, 0);
    assert.equal(config.calls, 1);
    const [first, second] = await Promise.allSettled([run({approve}), run({approve})]);
    assert.deepEqual(first.value.findings, []);
    assert.match(second.reason.message, /budget/);
    assert.equal(requests, 1);
    assert.equal(config.calls, 0);
});
