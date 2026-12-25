'use strict';

const {call, tools, ToolError} = require('./workspace.cjs');
const {ConfigurationError, LimitError} = require('../ai.cjs');
const versions = ['2025-11-25', '2025-06-18', '2025-03-26'];
const validId = id => typeof id === 'string' || Number.isSafeInteger(id);
const error = (id, code, message) => ({jsonrpc: '2.0', id, error: {code, message}});

class Session {
    constructor(config) {
        this.config = config;
        this.tools = tools(config.permissions);
    }

    async handle(message) {
        if (message?.jsonrpc !== '2.0' || typeof message.method !== 'string'
            || (Object.hasOwn(message, 'id') && !validId(message.id))) {
            return error(null, -32600, 'Invalid request');
        }
        const {id, method, params} = message;
        if (id === undefined) {
            if (method === 'notifications/initialized' && this.version) this.ready = true;
            if (method === 'notifications/cancelled' && this.pending && params?.requestId === this.pending.id) {
                this.pending.controller.abort();
            }
            return;
        }
        const ok = result => ({jsonrpc: '2.0', id, result});
        if (method === 'ping') return ok({});
        if (method === 'initialize' && !this.version) {
            this.version = versions.includes(params?.protocolVersion) ? params.protocolVersion : versions[0];
            return ok({
                protocolVersion: this.version, capabilities: {tools: {}},
                serverInfo: {name: 'watt-sandbox', version: '0.1.0'},
            });
        }
        if (!this.ready) return error(id, -32002, 'Initialize the session first');
        if (method === 'tools/list') return ok({tools: this.tools});
        if (method !== 'tools/call') return error(id, -32601, 'Unknown method');
        if (this.pending) return error(id, -32001, 'Another tool call is in progress');
        const controller = new AbortController();
        this.pending = {id, controller};
        const timer = setTimeout(() => controller.abort(), this.config.timeout);
        try {
            const result = await call(this, params?.name, params?.arguments ?? {}, controller.signal);
            return ok({
                content: [{type: 'text', text: JSON.stringify(result)}],
                structuredContent: result, isError: Boolean(result.exitStatus),
            });
        } catch (e) {
            if (controller.signal.aborted) return error(id, -32800, 'Cancelled or timed out');
            // Native errors may carry private paths or process details.
            const text = e instanceof ToolError || e instanceof ConfigurationError || e instanceof LimitError ? e.message : 'Workspace operation failed.';
            return ok({content: [{type: 'text', text}], isError: true});
        } finally {
            clearTimeout(timer);
            this.pending = undefined;
        }
    }
}

module.exports = {Session, error};
