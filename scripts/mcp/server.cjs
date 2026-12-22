#!/usr/bin/env node
'use strict';

const {createServer} = require('node:http');
const {randomUUID, timingSafeEqual, createHash} = require('node:crypto');
const {resolve} = require('node:path');
const {parseArgs} = require('node:util');
const {Session, error} = require('./protocol.cjs');

const {MAX_STRING_LENGTH} = require('node:buffer').constants;
// Node schedules a 1 ms timer on overflow. Reject it before serving a disk.
const maxTimer = 2147483647;
function positive(key, raw, max = Number.MAX_SAFE_INTEGER) {
    const n = Number(raw);
    if (!/^[0-9]+$/.test(raw) || !Number.isSafeInteger(n) || n < 1 || n > max) {
        throw new Error(`${key} must be a positive decimal integer up to ${max}.`);
    }
    return n;
}

function transport(values) {
    const setting = (key, fallback, max) => positive(key, process.env[key] ?? fallback, max);
    const ceiling = setting('WATT_MCP_MAX_TIMEOUT_MS', 60000, maxTimer);
    const timeout = positive('--timeout', values.timeout ?? Math.min(10000, ceiling), maxTimer);
    if (timeout > ceiling) throw new Error(`--timeout requested ${timeout} ms, allowed ${ceiling} ms.`);
    const requestTimeout = setting('WATT_MCP_REQUEST_TIMEOUT_MS', 15000, maxTimer);
    return {
        timeout, requestTimeout,
        headersTimeout: setting('WATT_MCP_HEADERS_TIMEOUT_MS', Math.min(10000, requestTimeout), requestTimeout),
        messageBytes: setting('WATT_MCP_MESSAGE_BYTES', 5 << 20, MAX_STRING_LENGTH),
        idle: setting('WATT_MCP_SESSION_IDLE_MS', 900000),
        sessions: setting('WATT_MCP_SESSIONS', 8),
        connections: setting('WATT_MCP_CONNECTIONS', 32),
    };
}

function oversized(size, limit) {
    return error(null, -32700, `Message received at least ${size} bytes, allowed ${limit} bytes.`);
}
const decode = bytes => JSON.parse(new TextDecoder('utf-8', {fatal: true}).decode(bytes));
const hash = text => createHash('sha256').update(text).digest();

function stdio(config) {
    const session = new Session(config);
    // Let the active tool's finally block remove its private workspace.
    // An atomic publication already in progress is allowed to finish.
    function stop() {
        process.stdin.destroy();
        session.pending?.controller.abort();
    }
    for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, stop);
    let chunks = [], size = 0;
    function write(result) {
        if (result && !process.stdout.write(JSON.stringify(result) + '\n')) process.stdin.pause();
    }
    process.stdout.on('drain', () => process.stdin.resume());
    // Read cancellations while the one active tool is awaiting the host.
    process.stdin.on('data', data => {
        let start = 0;
        for (;;) {
            const end = data.indexOf(10, start);
            const part = data.subarray(start, end === -1 ? data.length : end);
            size += part.length;
            if (size <= config.messageBytes) chunks.push(part);
            if (end === -1) return;
            try {
                if (size > config.messageBytes) write(oversized(size, config.messageBytes));
                else session.handle(decode(Buffer.concat(chunks))).then(write);
            } catch {
                write(error(null, -32700, 'Invalid JSON'));
            }
            chunks = [];
            size = 0;
            start = end + 1;
        }
    });
}

function http(config, port) {
    const token = process.env.WATT_MCP_TOKEN;
    if (!/^[A-Za-z0-9._~-]{32,256}$/.test(token ?? '')) {
        throw new Error('Set WATT_MCP_TOKEN to a random secret of at least 32 characters.');
    }
    const expected = hash('Bearer ' + token);
    const sessions = new Map();
    const server = createServer({requestTimeout: config.requestTimeout, headersTimeout: config.headersTimeout}, async (req, res) => {
        const send = (status, body, headers = {}) => {
            res.writeHead(status, {'Cache-Control': 'no-store', 'Content-Type': 'application/json', ...headers});
            res.end(JSON.stringify(body));
        };
        const headers = req.headers;
        if (req.url !== '/mcp') return send(404);
        // Browser origins are never accepted. Deploy one authenticated
        // loopback endpoint per owner and preserve this Host upstream.
        if (headers.origin !== undefined || headers.host !== '127.0.0.1:' + server.address().port) return send(403);
        if (!timingSafeEqual(hash(headers.authorization ?? ''), expected)) {
            return send(401, undefined, {'WWW-Authenticate': 'Bearer realm="watt"'});
        }
        for (const [id, session] of sessions) {
            if (!session.pending && Date.now() - session.last > config.idle) sessions.delete(id);
        }
        const key = headers['mcp-session-id'];
        if (key !== undefined && !sessions.has(key)) return send(404);
        if (req.method === 'DELETE' && key) {
            sessions.get(key).pending?.controller.abort();
            sessions.delete(key);
            return send(204);
        }
        if (req.method !== 'POST') return send(405, undefined, {Allow: 'POST, DELETE'});
        if (headers['content-type']?.split(';')[0].trim() !== 'application/json') return send(415);
        const accepts = (headers.accept ?? '').split(',').map(s => s.split(';')[0].trim());
        if (!accepts.includes('application/json') || !accepts.includes('text/event-stream')) return send(406);
        let message;
        try {
            const chunks = [];
            let size = 0;
            for await (const chunk of req) {
                size += chunk.length;
                if (size > config.messageBytes) return send(413, oversized(size, config.messageBytes));
                chunks.push(chunk);
            }
            message = decode(Buffer.concat(chunks));
        } catch {
            return send(400, error(null, -32700, 'Invalid JSON'));
        }
        if (!key) {
            if (message?.method !== 'initialize') return send(400);
            if (sessions.size >= config.sessions) return send(503,
                error(null, -32001, `Requested ${sessions.size + 1} sessions, allowed ${config.sessions} sessions.`));
            const session = new Session(config);
            const reply = await session.handle(message);
            if (!reply?.result) return send(400);
            const id = randomUUID();
            sessions.set(id, session);
            session.last = Date.now();
            return send(200, reply, {'Mcp-Session-Id': id});
        }
        const session = sessions.get(key);
        if (!session) return send(404);
        if (headers['mcp-protocol-version'] !== session.version) return send(400);
        session.last = Date.now();
        const reply = await session.handle(message);
        send(reply ? 200 : 202, reply);
    });
    process.once('SIGTERM', () => server.close());
    server.maxConnections = config.connections;
    server.listen(port, '127.0.0.1', () => console.error('WATT MCP listening at http://127.0.0.1:' + server.address().port + '/mcp'));
}

function start() {
    const {values} = parseArgs({options: {
        help: {type:'boolean',short:'h'}, version: {type:'boolean',short:'V'},
        'allow-architecture': {type:'boolean'},
        'allow-ai': {type: 'string'}, 'ai-calls': {type: 'string', default: '10'},
        disk: {type: 'string'}, write: {type: 'boolean'}, execute: {type: 'boolean'},
        http: {type: 'string'}, timeout: {type: 'string'},
    }});
    if (values.help) {
        console.log(`Serve one WATT disk over MCP. Default access is read-only over stdio.

Usage
  node scripts/mcp/server.cjs --disk DISK [OPTIONS]

Options
  --write               Preview and commit checked edits
  --execute             Build, test and run pure modules
  --allow-ai PROVIDER   Enable explain with echo (offline), openai or codex
  --allow-architecture  Enable approved multi-file reviews with --allow-ai openai
  --ai-calls N          Limit AI requests across sessions (default 10)
  --http PORT           Listen on loopback. Requires WATT_MCP_TOKEN.
  --timeout MS          Per tool (default 10000, capped by WATT_MCP_MAX_TIMEOUT_MS)
                        Host ceiling defaults to 60000 ms

Example
  node scripts/mcp/server.cjs --disk my-disk`);
        return;
    }
    if (values.version) {
        console.log('watt-sandbox 0.1.0');
        return;
    }
    const provider = values['allow-ai'], calls = positive('--ai-calls', values['ai-calls']);
    if (!values.disk || (values['allow-architecture'] && provider !== 'openai')
        || ![undefined,'echo','codex','openai'].includes(provider)) {
        throw new Error('Usage: node scripts/mcp/server.cjs --disk DISK [OPTIONS]');
    }
    const permissions = new Set(['read']);
    if (values.write) permissions.add('write');
    if (values.execute) permissions.add('execute');
    if (provider) permissions.add('explain');
    if (values['allow-architecture']) permissions.add('architecture');
    const config = {
        disk: resolve(values.disk), watt: resolve(process.env.WATT || 'target/debug/watt'),
        ...transport(values), permissions, provider, calls,
    };
    if (values.http === undefined) stdio(config);
    else http(config, Number(values.http));
}

try {
    start();
} catch (error) {
    console.error(error.code ? 'Invalid server options.' : error.message);
    console.error('Try node scripts/mcp/server.cjs --help for an example.');
    process.exitCode = 2;
}
