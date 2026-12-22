'use strict';

const {createHash, createHmac, randomBytes} = require('node:crypto');
const ai = require('../ai.cjs');
const {reviewFindings} = require('./evidence.cjs');

// One key per server grant, shared across its short-lived MCP connections.
// Restarting the server or replacing the grant invalidates prior approvals.
const grants = new WeakMap();

// The caller supplies a fresh disk snapshot and the trusted WATT preparation
// capability. Only selected strings cross that boundary. No disk reads after
// approval checking, even if a writer replaces the project during transport.
async function architecture(config, entries, {paths, approve, diskRevision}, prepare, signal, env = process.env, adapters) {
    if (!config.permissions.has('architecture') || config.provider !== 'openai')
        throw new Error('Architecture review unavailable.');
    const settings = ai.configuration(config.provider, env);
    const {provider, base, api, model} = settings;
    if (!model || (!base && !settings.key)) throw new Error('Missing review destination.');
    const endpoint = (base ?? 'https://api.openai.com/v1').replace(/\/+$/, '')
        + (api === 'chat' ? '/chat/completions' : '/responses');
    const destination = {provider, endpoint, model};
    const secrets = [env.OPENAI_API_KEY, env.WATT_OPENAI_API_KEY, env.WATT_MCP_TOKEN];
    function check(text) {
        if (secrets.some(secret => secret && text.includes(secret))) throw new Error('Credential in review.');
    }
    check(endpoint);
    check(model);
    const sources = new Map();
    const files = paths.map(path => {
        const text = entries.get(path);
        if (typeof text !== 'string' || sources.has(path)) throw new Error('Invalid review selection.');
        check(path);
        check(text);
        sources.set(path, text);
        return {path, sha256:createHash('sha256').update(text).digest('hex')};
    });
    if (files.length < 2) throw new Error('Select at least two modules.');
    const {instructions, prompt, omitted, analysis} = await prepare([...sources], signal);
    check(instructions);
    check(prompt);
    check(JSON.stringify({analysis, omitted}));
    if (!grants.has(config)) grants.set(config, randomBytes(32));
    const metadata = {files, destination, omitted, analysis};
    // A remounted shell can agree with the server on a newer snapshot.
    // Bind the original mount even when the selected files did not change.
    // JSON array framing keeps path boundaries and ordering unambiguous.
    const revision = createHmac('sha256', grants.get(config))
        .update(JSON.stringify(['architecture-v2', config.disk, diskRevision, metadata, instructions, prompt])).digest('hex');
    const preview = {revision, ...metadata};
    if (approve === undefined) return preview;
    if (approve !== revision) throw new Error('Stale review approval.');
    signal.throwIfAborted();
    if (config.calls <= 0) throw new Error('Review budget exhausted.');
    config.calls--;
    const reply = await ai.main({...settings, instructions, prompt, signal}, adapters);
    return {...preview, findings:reviewFindings(reply, sources, secrets)};
}

module.exports = {architecture};
