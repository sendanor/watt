'use strict';

// Embedded in the trusted host. The only guest-controlled field is prompt.
// Do not forward provider errors, account metadata or intermediate messages.
const {strict: assert} = require('node:assert');
const {spawn} = require('node:child_process');
const fs = require('node:fs');
const {tmpdir} = require('node:os');
const {join} = require('node:path');
// TODO(QA): Allow validated host settings for provider timeouts, response
// bytes and output tokens. Keep bounded defaults and report the active limit.
const timeout = 90_000;
const maxWireBytes = 2 << 20;

// Only host configuration can select an endpoint. A custom base has its own
// optional credential, so a change of destination cannot forward the default key.
function configuration(provider, env) {
    const model = env.WATT_MODEL || undefined;
    if (provider !== 'openai') return {provider, model};
    const base = env.WATT_OPENAI_BASE_URL;
    const api = env.WATT_OPENAI_API ?? 'responses';
    assert(api === 'responses' || api === 'chat');
    if (base !== undefined) {
        const url = new URL(base);
        assert(!url.username && !url.password && !url.search && !url.hash);
        assert(url.protocol === 'https:' || (url.protocol === 'http:'
            && ['127.0.0.1','[::1]','localhost'].includes(url.hostname)));
    }
    const key = base === undefined ? env.OPENAI_API_KEY : env.WATT_OPENAI_API_KEY;
    return {provider, model, base, api, key};
}

async function openai({key, base, api, model, prompt, instructions, signal}, send) {
    assert(model && (base !== undefined || key));
    assert(!key || (!prompt.includes(key) && !model.includes(key)));
    const chat = api === 'chat';
    const endpoint = (base ?? 'https://api.openai.com/v1').replace(/\/+$/, '')
        + (chat ? '/chat/completions' : '/responses');
    const max = instructions ? 4096 : 1024;
    const body = chat ? {
        model, max_tokens:max, messages:[
            ...(instructions ? [{role:'system',content:instructions}] : []),
            {role:'user',content:prompt}
        ],
        response_format:instructions ? {type:'json_object'} : undefined
    } : {
        model, input:prompt, store:false, max_output_tokens:max, instructions,
        text:instructions ? {format:{type:'json_object'}} : undefined
    };
    const headers = {'Content-Type':'application/json'};
    if (key) headers.Authorization = 'Bearer ' + key;
    const reply = await send(endpoint, {
        method:'POST', redirect:'error', signal:AbortSignal.any([signal, AbortSignal.timeout(instructions ? 60000 : timeout)]),
        headers, body:JSON.stringify(body)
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
    const tokens = data.usage?.total_tokens;
    if (chat) {
        const choice = data.choices[0];
        assert(choice.finish_reason === 'stop' && choice.message.role === 'assistant');
        return {text:choice.message.content, tokens};
    }
    assert(data.status === 'completed');
    const text = data.output.filter(item => item.type === 'message' && item.role === 'assistant')
        .flatMap(item => item.content).filter(part => part.type === 'output_text')
        .map(part => part.text).join('');
    return {text, tokens};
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

async function turn(child, cwd, {prompt, model, instructions}) {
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
        developerInstructions: instructions ?? 'Return a concise plain text answer.'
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
    let answer, tokens;
    for await (const message of incoming) {
        assert(message.id === undefined);
        const {method, params} = message;
        if (params?.threadId !== threadId) continue;
        if (method === 'thread/tokenUsage/updated' && params.turnId === turn.id) {
            tokens = params.tokenUsage.total.totalTokens;
        }
        if (method === 'item/completed' && params.turnId === turn.id) {
            const item = params.item;
            if (item.type === 'agentMessage' && (item.phase === 'final_answer' || item.phase == null)) {
                answer = item.text;
            }
        }
        if (method === 'turn/completed' && params.turn.id === turn.id) {
            assert(params.turn.status === 'completed');
            return {text:answer, tokens};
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

async function complete(request, {send = globalThis.fetch, launch = spawn} = {}) {
    request.signal ??= new AbortController().signal;
    request.signal.throwIfAborted();
    let result;
    switch (request.provider) {
        case 'echo': result = {text:request.prompt}; break;
        case 'openai': result = await openai(request, send); break;
        case 'codex': result = await codex(request, launch); break;
        default: throw new Error('Unknown provider');
    }
    const {text, tokens} = result;
    assert(typeof text === 'string' && text.length > 0 && (!request.key || !text.includes(request.key)));
    if (request.instructions) assert(Number.isSafeInteger(tokens) && tokens > 0);
    return result;
}

async function main(request, adapters) {
    return (await complete(request, adapters)).text;
}

module.exports = {main, complete, configuration};
