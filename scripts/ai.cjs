'use strict';

// Embedded in the trusted host. The only guest-controlled field is prompt.
// Do not forward provider errors, account metadata or intermediate messages.
const {strict: assert} = require('node:assert');
const {spawn} = require('node:child_process');
const fs = require('node:fs');
const {tmpdir} = require('node:os');
const {join} = require('node:path');
const timeout = 90_000;
const maxWireBytes = 2 << 20;

async function openai({key, model, prompt, signal}, send) {
    assert(key && model && !prompt.includes(key) && !model.includes(key));
    const reply = await send('https://api.openai.com/v1/responses', {
        method: 'POST', redirect: 'error', signal: AbortSignal.any([signal, AbortSignal.timeout(timeout)]),
        headers: {'Content-Type': 'application/json', Authorization: 'Bearer ' + key},
        body: JSON.stringify({model, input: prompt, store: false, max_output_tokens: 1024})
    });
    assert(reply.ok);
    let size = 0;
    const chunks = [];
    for await (const chunk of reply.body) {
        size += chunk.length;
        assert(size <= maxWireBytes);
        chunks.push(chunk);
    }
    const data = JSON.parse(Buffer.concat(chunks).toString());
    assert(data.status === 'completed');
    const text = data.output.filter(item => item.type === 'message' && item.role === 'assistant')
        .flatMap(item => item.content).filter(part => part.type === 'output_text')
        .map(part => part.text).join('');
    assert(!text.includes(key));
    return text;
}

// Bound the entire JSONL stream, including incomplete lines and notifications.
async function* messages(stream) {
    let line = '', size = 0;
    for await (const chunk of stream.setEncoding('utf8')) {
        size += Buffer.byteLength(chunk);
        assert(size <= maxWireBytes);
        const lines = (line + chunk).split('\n');
        line = lines.pop();
        for (const complete of lines) yield JSON.parse(complete);
    }
}

async function turn(child, cwd, {prompt, model}) {
    const incoming = messages(child.stdout);
    const send = value => child.stdin.write(JSON.stringify(value) + '\n');
    async function rpc(id, method, params) {
        send({id, method, params});
        for (;;) {
            const {value} = await incoming.next();
            assert(value);
            if (value.id === undefined) continue;
            // Never handle server requests for approval, credentials or tools.
            assert(value.id === id && !value.method && value.result);
            return value.result;
        }
    }

    await rpc(1, 'initialize', {clientInfo: {name: 'watt', version: '0.1.0'},
        capabilities: {experimentalApi: true}});
    send({method: 'initialized', params: {}});
    const {account} = await rpc(2, 'account/read', {refreshToken: false});
    assert(account?.type === 'chatgpt');
    const session = await rpc(3, 'thread/start', {
        cwd, model, modelProvider: 'openai', ephemeral: true, sandbox: 'read-only',
        approvalPolicy: 'never', isolatedDynamicTools: true, dynamicTools: [], environments: [],
        baseInstructions: 'Answer the user as a text assistant. No tools are available.',
        developerInstructions: 'Return a concise plain text answer.'
    });
    // Older servers can silently ignore experimental fields. Require explicit
    // confirmation of isolation before sending a single byte of guest input.
    assert(session.isolatedDynamicTools === true && session.thread.ephemeral === true
        && session.thread.environments.length === 0 && session.instructionSources.length === 0
        && session.modelProvider === 'openai' && session.approvalPolicy === 'never'
        && session.sandbox.type === 'readOnly' && session.sandbox.networkAccess === false);
    const threadId = session.thread.id;
    assert(threadId);
    const {turn} = await rpc(4, 'turn/start', {threadId,
        input: [{type: 'text', text: prompt, text_elements: []}]});
    assert(turn.id);
    let answer;
    for await (const message of incoming) {
        assert(message.id === undefined);
        const {method, params} = message;
        if (params?.threadId !== threadId) continue;
        if (method === 'item/completed' && params.turnId === turn.id) {
            const item = params.item;
            if (item.type === 'agentMessage' && (item.phase === 'final_answer' || item.phase == null)) {
                answer = item.text;
            }
        }
        if (method === 'turn/completed' && params.turn.id === turn.id) {
            assert(params.turn.status === 'completed');
            return answer;
        }
    }
    throw new Error('Incomplete turn');
}

async function codex(request, launch) {
    const cwd = fs.mkdtempSync(join(tmpdir(), 'watt-ai-'));
    try {
        const env = {};
        for (const name of ['PATH','HOME','CODEX_HOME','XDG_RUNTIME_DIR','DBUS_SESSION_BUS_ADDRESS']) {
            if (process.env[name]) env[name] = process.env[name];
        }
        const child = launch('codex', ['app-server', '--listen', 'stdio://', '--disable', 'hooks'],
            {cwd, env, stdio: ['pipe', 'pipe', 'ignore'], signal: request.signal, timeout, killSignal: 'SIGKILL'});
        // A missing executable or broken pipe ends the response stream.
        const stop = () => child.stdout.destroy();
        child.on('error', stop);
        child.stdin.on('error', stop);
        try {
            return await turn(child, cwd, request);
        } finally {
            child.kill('SIGKILL');
        }
    } finally {
        fs.rmSync(cwd, {recursive: true, force: true});
    }
}

async function main(request, {send = globalThis.fetch, launch = spawn} = {}) {
    request.signal ??= new AbortController().signal;
    request.signal.throwIfAborted();
    let text;
    switch (request.provider) {
        case 'echo': text = request.prompt; break;
        case 'openai': text = await openai(request, send); break;
        case 'codex': text = await codex(request, launch); break;
        default: throw new Error('Unknown provider');
    }
    assert(typeof text === 'string' && text.length > 0);
    return text;
}

module.exports = {main};
