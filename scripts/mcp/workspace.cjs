'use strict';

const {createHash, randomUUID} = require('node:crypto');
const {execFile} = require('node:child_process');
const fs = require('node:fs/promises');
const {tmpdir} = require('node:os');
const {dirname, join} = require('node:path');
const {promisify} = require('node:util');
const ai = require('../ai.cjs');
const {architecture} = require('./approval.cjs');

const execute = promisify(execFile);
const digest = data => createHash('sha256').update(data).digest('hex');
const source = name => /\.watt?$/.test(name) && !/[\\:\x00-\x1f\x7f]/.test(name)
    && !name.split('/').some(part => !part || part === '.' || part === '..');
const definitions = [
    ['list_files', 'List WAT and WATT source paths and the current disk revision.', 'read', []],
    ['read_source', 'Read UTF-8 source at a relative project path.', 'read', ['path']],
    ['review', 'Inspect tests, contracts, coverage, benchmarks and dependencies without running the source.', 'read', ['path']],
    ['query', 'Inspect source symbols and fields without compiling. Optionally select a symbol or a unique constant operand.', 'read', ['path'], ['symbol', 'select']],
    ['architecture', 'Preview selected modules. Send only after explicit user approval of the preview revision.', 'architecture', ['paths'], ['approve','diskRevision']],
    ['explain', 'Send the selected source to the configured AI for a read-only explanation. Optional lines is N or N-M (1-based, inclusive). No compilation.', 'explain', ['path'], ['lines', 'question', 'revision']],
    ['preview_edit', 'Check new or replacement source against a disk revision. Review the diff, tests, contracts, coverage and workloads before applying.', 'write', ['path', 'revision', 'text']],
    ['apply_edit', 'Commit a preview once if the disk revision still matches.', 'write', ['preview']],
    ['build', 'Build a source entry. Keep its Wasm for get_artifact.', 'execute', ['path'], ['compiler']],
    ['test', 'Run inline tests, optionally combined with an external suite.', 'execute', ['path'], ['suite', 'compiler', 'coverage']],
    ['run', 'Run the pure zero-argument i32 main without WASI.', 'execute', ['path'], ['compiler']],
    ['get_artifact', 'Read the most recent build from this session as base64 Wasm.', 'execute', ['artifact']],
];

class ToolError extends Error {}

function tools(permissions) {
    return definitions.filter(([, , grant]) => permissions.has(grant))
        .map(([name, description, , required, optional = []]) => ({
            name, description,
            inputSchema: {
                type: 'object', additionalProperties: false, required,
                properties: Object.fromEntries([...required, ...optional].map(key => [key, key === 'paths' ? {type:'array', items:{type:'string'}, minItems:2, uniqueItems:true} : {type: key === 'coverage' ? 'boolean' : 'string'}])),
            },
        }));
}

function validate(list, name, args) {
    const tool = list.find(t => t.name === name);
    if (!tool) throw new ToolError('Tool unavailable or permission denied.');
    const {required, properties} = tool.inputSchema;
    if (!args || typeof args !== 'object' || Array.isArray(args)
        || required.some(key => !Object.hasOwn(args, key))
        || Object.entries(args).some(([key, value]) => !Object.hasOwn(properties, key)
            || (key === 'paths' ? !Array.isArray(value) || !value.every(path =>
                typeof path === 'string' && path.isWellFormed() && source(path))
                : key === 'coverage' ? typeof value !== 'boolean' : typeof value !== 'string' || !value.isWellFormed())
            || (['path', 'suite', 'compiler'].includes(key) && !source(value)))) {
        throw new ToolError('Invalid tool arguments or source path.');
    }
}

// One contiguous hunk keeps time and space linear even for large rewrites.
function diff(before, after) {
    // Keep the existing LF and CRLF representation. If a standalone CR
    // occurs, retain terminators so edits between newline styles stay visible.
    const bareCr = /\r(?!\n)/;
    const boundary = bareCr.test(before) || bareCr.test(after) ? /(?<=\n)|(?<=\r)(?!\n)/ : '\n';
    const a = before.split(boundary), b = after.split(boundary);
    let start = 0, end = a.length, next = b.length;
    while (start < Math.min(end, next) && a[start] === b[start]) start++;
    while (end > start && next > start && a[end - 1] === b[next - 1]) { end--; next--; }
    return {line: start + 1, removed: a.slice(start, end), added: b.slice(start, next)};
}

// The same bundled WATT tool prepares Studio and disk explanations.
// Keep provider access, secrets, cancellation and call limits on the host.
async function explain(config, inspect, text, {lines, question = ''}, signal) {
    if (lines !== undefined && (!lines || lines.includes('\0') || lines.length > 32))
        throw new ToolError('Invalid source line range.');
    const raw = process.env.WATT_EXPLAIN_BYTES ?? '8192';
    const limit = Number(raw);
    if (!/^[0-9]+$/.test(raw) || limit < 1 || limit > 0xffffffff) {
        throw new ToolError('WATT_EXPLAIN_BYTES must be an integer from 1 to 4294967295.');
    }
    const result = await inspect('explain', text, {path:'input', lines, question, limit});
    if (result.exitStatus) throw new ToolError(result.stderr.trim() || 'Cannot prepare explanation.');
    const split = result.stdout.indexOf('\n');
    const range = result.stdout.slice(0,split), prompt = result.stdout.slice(split+1);
    const {OPENAI_API_KEY, WATT_OPENAI_API_KEY, WATT_MCP_TOKEN} = process.env;
    const secrets = [OPENAI_API_KEY, WATT_OPENAI_API_KEY, WATT_MCP_TOKEN];
    if (split < 1 || !prompt || secrets.some(s => s && prompt.includes(s))) {
        throw new ToolError('Select a smaller, nonempty excerpt without credentials.');
    }
    // Independently bound older inspectors before charging a call.
    const size = Buffer.byteLength(prompt);
    if (size > limit) throw new ToolError(`WATT_EXPLAIN_BYTES: need ${size} bytes, allowed ${limit} bytes.`);
    signal.throwIfAborted();
    if (config.calls <= 0) throw new ToolError('Explanation budget exhausted.');
    const settings = ai.configuration(config.provider, process.env);
    config.calls--;
    const explanation = await ai.main({...settings, prompt, signal});
    if (secrets.some(s => s && explanation.includes(s))) throw new ToolError('Credential in reply.');
    return {lines:range, explanation};
}

async function call(session, name, args, signal) {
    validate(session.tools, name, args);
    if (name === 'get_artifact') {
        if (session.build?.artifact !== args.artifact) throw new ToolError('Unknown artifact.');
        return session.build;
    }

    const {watt, disk} = session.config;
    const temp = await fs.mkdtemp(join(tmpdir(), 'watt-mcp-'));
    const root = join(temp, 'src');
    // Keep host credentials, stdio and executable lookup outside the guest.
    // The client supplies neither a command nor an option, even for "-x.watt".
    async function cli(argv, {publish = false, maxBuffer = 8 << 20, limit} = {}) {
        signal.throwIfAborted();
        const result = await execute(watt, argv, {
            cwd: root, signal: publish ? undefined : signal,
            killSignal: 'SIGKILL', env: limit ? {WATT_EXPLAIN_BYTES:String(limit)} : {}, maxBuffer,
        }).catch(error => {
            if (![1, 2].includes(error.code)) throw error;
            return error;
        });
        if (!publish) signal.throwIfAborted();
        return {exitStatus: result.code ?? 0, stdout: result.stdout, stderr: result.stderr.replaceAll(root, '.')};
    }
    // The operator owns the tool. A read grant never launches a disk binary.
    // The tool sees a single scratch file, even during a multi-file edit.
    const inspection = join(temp, 'inspection');
    const inspector = join(temp, 'source.wasm');
    let ready = false;
    async function inspect(command, text, {path, symbol, select, lines, question, limit}) {
        if (!ready) {
            const bootstrap = join(__dirname, '..', '..', 'bootstrap');
            const build = await cli(['build', '--root', bootstrap, join(bootstrap, 'source.watt'), '-o', inspector]);
            if (build.exitStatus) throw new ToolError('Cannot prepare WATT source tools.');
            await fs.mkdir(dirname(join(inspection, path)), {recursive:true});
            ready = true;
        }
        const argv = [command, path];
        if (command === 'explain') {
            await fs.writeFile(join(inspection,'question'), question);
            argv.push(lines ?? '', 'question');
        }
        for (const [option, value] of [['--symbol',symbol], ['--select',select]]) {
            if (value === undefined) continue;
            if (value.includes('\0') || Buffer.byteLength(value) > 3500) throw new ToolError('Invalid query argument.');
            argv.push(option, value);
        }
        await fs.writeFile(join(inspection, path), text);
        return cli(['run','--wasi','--root',inspection,inspector,'--',...argv], command === 'explain' ? {limit, maxBuffer:Math.max(8 << 20, limit + 22)} : {});
    }
    try {
        await fs.mkdir(root);
        // Select under one disk revision. A draft can add imports absent
        // from the saved source. Only the server chooses its host path.
        const draft = join(temp, 'draft');
        if (name === 'preview_edit') await fs.writeFile(draft, args.text);
        const selection = name === 'list_files' || name === 'apply_edit' ? ['--paths']
            : name === 'architecture' ? ['--select', ...args.paths]
            : name === 'preview_edit' ? ['--preview', args.path, draft]
            : ['build','test','run'].includes(name)
                ? ['--project', ...[args.path, args.compiler, args.suite].filter(Boolean)]
                : ['--select', args.path];
        const snapshot = await cli(['disk', 'snapshot', disk, ...selection], {maxBuffer: 100 << 20});
        if (snapshot.exitStatus) throw new ToolError('Cannot open workspace.');
        const {revision, files, paths} = JSON.parse(snapshot.stdout);
        const entries = new Map(files);
        if (name === 'architecture') {
            if (args.diskRevision !== undefined && args.diskRevision !== revision) throw new ToolError('Stale disk revision.');
            const report = await architecture(session.config, entries, args, async selected => {
                const analysis = [], omitted = ['Only selected sources and their local review reports are included. No execution or history.'];
                const paths = new Set(args.paths);
                let instructions;
                for (const [path, text] of selected) {
                    const result = await inspect('architecture-entry', text, {path:'input'});
                    const split = result.stdout.indexOf('\n');
                    if (result.exitStatus || split < 1) throw new ToolError('Cannot prepare architecture review.');
                    instructions = result.stdout.slice(0, split);
                    const report = JSON.parse(result.stdout.slice(split + 1));
                    analysis.push({path, report});
                    for (const dependency of report.dependencies) {
                        const target = require('node:path').posix.join(dirname(path), dependency);
                        if (!paths.has(target)) omitted.push({path, dependency});
                    }
                }
                const prompt = JSON.stringify({sources:selected, analysis, omitted});
                return {instructions, prompt, analysis, omitted};
            }, signal);
            return args.diskRevision === undefined ? report : {...report, diskRevision:revision};
        }
        if (name === 'list_files') return {revision, paths};
        if (name === 'apply_edit') {
            const edit = session.edit;
            if (edit?.preview !== args.preview) throw new ToolError('Unknown preview.');
            session.edit = undefined;
            if (edit.revision !== revision) throw new ToolError('Stale revision.');
            const file = join(temp, 'replacement');
            await fs.writeFile(file, edit.text);
            // Publication is a short, atomic disk transaction. Once it starts,
            // let the host finish even if the client disconnects.
            const saved = await cli(['disk', 'put', disk, edit.path, file, '--revision', revision],
                {publish: true});
            if (saved.exitStatus) throw new ToolError('Disk changed or write denied.');
            return {path: edit.path, saved: true};
        }

        const {path, suite, compiler} = args;
        if ((!entries.has(path) && name !== 'preview_edit') || (suite !== undefined && !entries.has(suite))) {
            throw new ToolError('Source file not found.');
        }
        const original = entries.get(path) ?? '';
        if (name === 'read_source') return {revision, path, text: original};
        if (name === 'review' || name === 'query') {
            const result = await inspect(name, original, args);
            if (result.exitStatus) throw new ToolError('Cannot inspect source. Check the syntax and selector.');
            return {revision, path, report: JSON.parse(result.stdout)};
        }
        if (name === 'explain') {
            if (args.revision !== undefined && args.revision !== revision) throw new ToolError('Stale revision.');
            return {revision, path, ...await explain(session.config, inspect, original, args, signal)};
        }
        if (name === 'preview_edit' && revision !== args.revision) throw new ToolError('Stale revision.');

        // Materialize only the selected disk's text snapshot under a fresh
        // private root. No tool can write artifacts back as project inputs.
        for (const [file, text] of entries) {
            signal.throwIfAborted();
            if (!source(file)) throw new ToolError('Invalid disk entry.');
            const dest = join(root, file);
            await fs.mkdir(dirname(dest), {recursive: true});
            await fs.writeFile(dest, text, {flag: 'wx'});
        }
        const input = './' + path;
        if (name === 'preview_edit') {
            const before = await inspect('review', original, args);
            await fs.mkdir(dirname(join(root, path)), {recursive:true});
            await fs.writeFile(join(root, path), args.text);
            const check = await cli(['check', input]);
            if (check.exitStatus) return check;
            const after = await inspect('review', args.text, args);
            if (after.exitStatus) return after;
            const previous = before.exitStatus ? {tests: [], contracts: [], coverage: null, workloads: []} : JSON.parse(before.stdout);
            const current = JSON.parse(after.stdout);
            const changes = {};
            for (const key of ['tests', 'contracts', 'coverage', 'workloads']) {
                if (JSON.stringify(previous[key]) !== JSON.stringify(current[key])) {
                    changes[key] = {before: previous[key] ?? null, after: current[key]};
                }
            }
            const preview = randomUUID();
            session.edit = {preview, revision, path, text: args.text};
            return {preview, revision, path, changes, diff: diff(original, args.text)};
        }
        if (compiler !== undefined) {
            if (!entries.has(compiler)) throw new ToolError('Choose a compiler source on this disk.');
            // The operator's checkout supplies both trusted bootstrap programs.
            // No executable, mount, option or command string comes from the client.
            const scratch = join(temp, 'sandbox');
            const home = join(scratch, 'files');
            const bootstrap = join(__dirname, '..', '..', 'bootstrap');
            const seed = ['shell', 'compiler'].map(tool =>
                ['build', '--root', bootstrap, join(bootstrap, tool + '.watt'), '-o', join(home, tool + '.wasm')]);
            const shell = ['run', '--shell', '--disk', scratch, 'shell.wasm', '--'];
            const command = [...shell, '--compiler', 'candidate.wasm', name, input];
            if (name === 'build') command.push('result.wasm');
            if (args.coverage) command.push('--coverage');
            if (suite !== undefined) command.push('--suite', './' + suite);
            const created = await cli(['disk', 'create', '--dir', scratch]);
            if (created.exitStatus) return {revision, ...created};
            await fs.cp(root, home, {recursive: true});
            for (const argv of [...seed, [...shell, 'build', './' + compiler, '-o', 'candidate.wasm'], command]) {
                const result = await cli(argv);
                if (result.exitStatus || (argv === command && name !== 'build')) return {revision, ...result};
            }
            return remember(await fs.readFile(join(home, 'result.wasm')), {exitStatus:0, stdout:'', stderr:''});
        }
        if (name === 'run') return {revision, ...await cli(['run', input])};
        if (name === 'test') {
            const report = join(temp, 'report.json');
            const extra = suite === undefined ? [] : ['--suite', './' + suite];
            if (args.coverage) extra.push('--coverage');
            const result = await cli(['test', input, ...extra, '--report', report]);
            if (result.exitStatus === 2) return {revision, ...result};
            const {run, suite_sha256} = JSON.parse(await fs.readFile(report, 'utf8'),
                (_, value, context) => typeof value === 'number' && !Number.isSafeInteger(value) ? context.source : value);
            for (const failure of run.failures) failure.file ??= path;
            return {revision, ...result, run, suite_sha256};
        }

        // All other tool names return above or fail argument validation.
        const output = join(temp, 'out.wasm');
        const result = await cli(['build', input, '-o', output]);
        if (result.exitStatus) return {revision, ...result};
        return remember(await fs.readFile(output), result);

        function remember(data, status) {
            if (data.length > 4 << 20) throw new ToolError('Artifact exceeds 4 MiB.');
            const info = {revision, artifact: digest(data), bytes: data.length};
            session.build = {...info, wasm: data.toString('base64')};
            return {...info, ...status};
        }
    } finally {
        await fs.rm(temp, {recursive: true, force: true});
    }
}

module.exports = {call, tools, ToolError};
