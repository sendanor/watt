'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const {join, resolve} = require('node:path');
const {tmpdir} = require('node:os');
const {spawn, execFileSync} = require('node:child_process');
const {once} = require('node:events');
const {randomBytes} = require('node:crypto');
const {createInterface} = require('node:readline');

const watt = resolve(process.env.WATT || 'target/debug/watt');
const version = '2025-11-25';
const main = 'src/main.watt', lib = 'lib/math.watt';
const token = randomBytes(32).toString('hex');
const message = (id, method, params) => ({jsonrpc:'2.0', id, method, params});
const init = message(0, 'initialize', {protocolVersion: version, capabilities: {}, clientInfo: {name:'fixture',version:'1'}});
const ready = message(undefined, 'notifications/initialized');
const tool = (id, name, args) => message(id, 'tools/call', {name, arguments: args});

function project(t, dir = false) {
    const tmp = fs.mkdtempSync(join(tmpdir(), 'watt-client-'));
    t.after(() => fs.rmSync(tmp, {recursive:true, force:true}));
    const disk = join(tmp, 'project');
    const cli = (...args) => execFileSync(watt, ['disk', ...args], {encoding:'utf8'});
    cli('create', ...dir ? ['--dir'] : [], disk);
    for (const path of [main, lib]) cli('put', disk, path, 'examples/link/' + path);
    return {disk, tmp, cli};
}

function server(t, disk, ...options) {
    return configuredServer(t, {}, disk, ...options);
}

function configuredServer(t, settings, disk, ...options) {
    const child = spawn(process.execPath, ['scripts/mcp/server.cjs','--disk',disk,...options],
        {env:{...process.env,WATT:watt,WATT_MCP_TOKEN:token,...settings}});
    t.after(async () => {
        if (child.exitCode === null && child.signalCode === null) {
            const done = once(child, 'exit');
            if (options.includes('--http')) child.kill();
            else child.stdin.end();
            await done;
        }
    });
    return child;
}

async function stdio(t, disk, ...options) {
    return client(server(t, disk, ...options));
}

async function client(child) {
    const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]();
    const send = msg => child.stdin.write((typeof msg === 'string' ? msg : JSON.stringify(msg)) + '\n');
    const next = async () => JSON.parse((await lines.next()).value);
    const request = async msg => { send(msg); return next(); };
    assert.equal((await request(message(1,'tools/list'))).error.code,-32002);
    assert.equal((await request(init)).result.protocolVersion,version);
    send(ready);
    assert.deepEqual((await request(message(2,'ping'))).result,{});
    let id = 10;
    const call = async (name, args, fails = false) => {
        const response = await request(tool(++id,name,args));
        assert.equal(response.id,id);
        assert.equal(response.result?.isError,fails,JSON.stringify(response));
        return response.result.structuredContent ?? response.result.content[0].text;
    };
    return {child, send, next, request, call};
}

test('terminating stdio mid-build removes only that request workspace', async t => {
    const {disk, tmp} = project(t);
    const scratch = join(tmp, 'scratch');
    fs.mkdirSync(scratch);
    const keep = join(scratch, 'keep.wasm');
    fs.writeFileSync(keep, 'unrelated');
    const marker = join(tmp, 'started');
    const host = join(tmp, 'host');
    // Simulate a long-running compiler without consuming CPU. Notify only
    // after a partial artifact exists in the server's private directory.
    fs.writeFileSync(host, '#!' + process.execPath + '\n' +
        "const fs = require('node:fs');\n" +
        "fs.writeFileSync('partial.wasm', 'partial');\n" +
        "fs.writeFileSync(" + JSON.stringify(marker) + ", process.cwd());\n" +
        "setInterval(() => {}, 1000);\n", {mode:0o700});
    const child = spawn(process.execPath, ['scripts/mcp/server.cjs','--disk',disk,'--execute'], {
        env:{...process.env,WATT:host,TMPDIR:scratch},
    });
    t.after(() => { if (child.exitCode === null) child.kill(); });
    const done = once(child, 'exit');
    const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]();
    for (const msg of [init,ready,tool(1,'build',{path:main})]) child.stdin.write(JSON.stringify(msg)+'\n');
    assert.equal(JSON.parse((await lines.next()).value).result.protocolVersion, version);
    for (let i=0; i<500 && !fs.existsSync(marker); i++) await new Promise(resolve=>setTimeout(resolve,10));
    assert.ok(fs.existsSync(join(fs.readFileSync(marker,'utf8'),'partial.wasm')));
    child.kill('SIGTERM');
    assert.equal(JSON.parse((await lines.next()).value).error.code,-32800);
    assert.deepEqual(await done,[0,null]);
    assert.deepEqual(fs.readdirSync(scratch),['keep.wasm']);
    assert.equal(fs.readFileSync(keep,'utf8'),'unrelated');
});

test('stdio client repairs a linked library and reopens its saved project', async t => {
    const {disk} = project(t, true);
    const {call, child, request} = await stdio(t, disk, '--write','--execute');
    assert.equal((await request(message(3,'tools/list'))).result.tools.length,10);
    const {paths,revision} = await call('list_files');
    assert.deepEqual(paths,[lib,main]);
    const entry = await call('read_source',{path:main});
    const library = await call('read_source',{path:lib});
    assert.match(entry.text,/expect 8/);
    const original = await call('test',{path:main});
    assert.equal(original.exitStatus,0);
    const edit = await call('preview_edit',{path:lib,revision,text:library.text.replace('i32.add','i32.sub')});
    assert.deepEqual(edit.changes,{});
    assert.match(edit.diff.added[0],/i32.sub/);
    assert.deepEqual(await call('read_source',{path:lib}),library);
    await call('apply_edit',{preview:edit.preview});
    await call('apply_edit',{preview:edit.preview},true);
    await call('build',{path:main});
    const failed = await call('test',{path:main},true);
    assert.equal(failed.exitStatus,1);
    assert.equal(failed.suite_sha256,original.suite_sha256);
    const failure = failed.run.failures[0];
    assert.equal(failure.actual,2);
    assert.equal(failure.expected,8);
    assert.equal(failure.span.line,5);
    assert.equal(failure.file,main);
    assert.equal(failure.target,'main');
    assert.equal((await call('run',{path:main})).stdout,'2\n');
    const repair = await call('preview_edit',{path:lib,revision:failed.revision,text:library.text});
    await call('apply_edit',{preview:repair.preview});
    assert.equal((await call('test',{path:main})).suite_sha256,original.suite_sha256);
    const {artifact} = await call('build',{path:main});
    const {wasm} = await call('get_artifact',{artifact});
    const bytes = Buffer.from(wasm,'base64');
    assert.equal((await WebAssembly.instantiate(bytes)).instance.exports.main(),8);
    child.stdin.end();
    await once(child,'exit');
    const reopened = await stdio(t,disk,'--execute');
    assert.equal((await reopened.call('run',{path:main})).stdout,'8\n');
    await reopened.call('get_artifact',{artifact},true);
});

test('read-only WATT inspection ignores project tools and does not compile imports', async t => {
    const {disk,cli,tmp} = project(t);
    const {call} = await stdio(t,disk);
    const path = '-draft.watt';
    const src = '(module (import-source "missing.watt" "dep" (func)) (func $f (export "offset") (result i32) (test (args) (expect 3)) (i32.add (i32.const 1) (i32.const 2))))';
    const draft = join(tmp,'input');
    fs.writeFileSync(draft,src);
    cli('put',disk,path,draft);
    cli('put',disk,'source.wasm',draft);
    const saved = fs.readFileSync(disk);
    const {revision} = await call('list_files');
    const view = await call('review',{path});
    assert.equal(view.revision,revision);
    assert.deepEqual(view.report.dependencies,['missing.watt']);
    assert.equal(view.report.tests.length,1);
    const select = '(select (export "offset") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))';
    const selected = await call('query',{path,symbol:'f',select});
    assert.equal(selected.report.node.id,'f/code/const/1');
    assert.equal(selected.report.node.value,'2');
    assert.equal((await call('query',{path:main})).report.file,main);
    assert.match(await call('query',{path,symbol:'missing'},true),/Cannot inspect/);
    assert.match(await call('query',{path,symbol:'f\0x'},true),/Invalid/);
    assert.match(await call('review',{path,compiler:lib},true),/Invalid/);
    assert.deepEqual(fs.readFileSync(disk),saved);
});

test('edit previews report the same physical line across newline styles', async t => {
    const {disk, cli, tmp} = project(t);
    const files = {
        lf: ['\n', '\n', '\n', '\n'],
        crlf: ['\r\n', '\r\n', '\r\n', '\r\n'],
        cr: ['\r', '\r', '\r', '\r'],
        mixed: ['\r\n', '\r', '\n', '\r'],
    };
    const body = ['(module', '  ;; 🌍', '  (func (result i32)', '    (i32.const 5)))'];
    for (const [name, endings] of Object.entries(files)) {
        const path = name + '.watt';
        const input = join(tmp, path);
        fs.writeFileSync(input, body.map((line, i) => line + endings[i]).join(''));
        cli('put', disk, path, input);
    }
    const before = fs.readFileSync(disk);
    const {call} = await stdio(t, disk, '--write');
    for (const [name, endings] of Object.entries(files)) {
        const path = name + '.watt';
        const {text, revision} = await call('read_source', {path});
        const {diff} = await call('preview_edit', {path, revision, text:text.replace('const 5', 'const 6')});
        const removed = body[3] + endings[3].replace('\n', '');
        assert.deepEqual(diff, {line:4, removed:[removed], added:[removed.replace('const 5', 'const 6')]}, path);
    }
    const path = 'mixed.watt';
    const {text, revision} = await call('read_source', {path});
    for (const ending of ['\n', '\r\n']) {
        const {diff} = await call('preview_edit', {path, revision, text:text.replace('🌍\r', '🌍' + ending)});
        assert.deepEqual(diff, {line:2, removed:['  ;; 🌍\r'], added:['  ;; 🌍' + ending]});
    }
    assert.deepEqual(fs.readFileSync(disk), before);
});

test('scopes, review, stale writes and cancellation preserve disk bytes', async t => {
    const {disk,cli,tmp} = project(t);
    const reader = await stdio(t,disk);
    assert.equal((await reader.request(message(3,'tools/list'))).result.tools.length,4);
    for (const name of ['preview_edit','apply_edit','run','test','build','get_artifact','shell']) {
        assert.match(await reader.call(name,{},true),/permission denied/);
    }
    for (const args of [{path:'/etc/passwd.watt'}, {path:'../private.watt'}, {path:main,disk:tmp}, {path:42}, {}, []]) {
        assert.match(await reader.call('read_source',args,true),/Invalid/);
    }
    await reader.call('read_source',{path:'unknown.watt'},true);
    assert.equal((await reader.request('{')).error.code,-32700);
    assert.equal((await reader.request([])).error.code,-32600);
    assert.equal((await reader.request(message(4,'unknown'))).error.code,-32601);
    const editor = await stdio(t,disk,'--write','--execute');
    const {call,send,next} = editor;
    const {text,revision} = await call('read_source',{path:main});
    const invalid = await call('preview_edit',{revision,path:main,text:'('},true);
    assert.equal(invalid.exitStatus,2);
    const revised = ';; @coverage lines >= 100%\n' + text.replace('(test','(effects) (test').replace('expect 8','expect 2');
    const preview = await call('preview_edit',{revision,path:main,text:revised});
    assert.deepEqual(Object.keys(preview.changes),['tests','contracts','coverage']);
    assert.equal(preview.changes.coverage.after,100);
    // A changed benchmark argument is a workload edit, even when neither
    // the executable body nor the correctness tests change.
    const benchmark = 'square.watt';
    cli('put', disk, benchmark, 'examples/measure/square.watt');
    const original = await call('read_source', {path:benchmark});
    const workload = await call('preview_edit', {path:benchmark, revision:original.revision,
        text:original.text.replace('(benchmark "small" (args 42) (expect 1764)',
            '(benchmark "small" (args 2) (expect 4)')});
    assert.deepEqual(Object.keys(workload.changes), ['workloads']);
    assert.match(workload.changes.workloads.before[0][2], /args 42/);
    assert.match(workload.changes.workloads.after[0][2], /args 2/);
    assert.deepEqual(await call('read_source',{path:benchmark}),original);
    cli('put',disk,'other.watt','examples/contracts/clamp.watt');
    assert.match(await call('apply_edit',{preview:workload.preview},true),/Stale/);
    assert.match(await call('preview_edit',{path:main,revision,text},true),/Stale/);
    cli('put',disk,'bounds.watt','examples/contracts/clamp-tests.watt');
    assert.equal((await call('test',{path:'other.watt',suite:'bounds.watt'})).run.coverage.covered,3);
    const created = await call('preview_edit',{path:'new/app.watt',revision:(await call('list_files')).revision,text});
    await call('apply_edit',{preview:created.preview});
    assert.equal((await call('read_source',{path:'new/app.watt'})).text,text);
    const big = join(tmp,'large.watt');
    fs.writeFileSync(big,';; ' + 'x'.repeat(256*1024));
    cli('put',disk,'large.watt',big);
    assert.ok((await call('read_source',{path:'large.watt'})).text.length > 256*1024);
    const limited = await stdio(t,disk,'--timeout','1','--execute');
    assert.equal((await limited.request(tool(9,'run',{path:main}))).error.code,-32800);
    const loop = '(module (func (export "main") (result i32) (loop br 0) i32.const 0))';
    const unbounded = await call('preview_edit',{path:'loop.watt',revision:(await call('list_files')).revision,text:loop});
    await call('apply_edit',{preview:unbounded.preview});
    const saved = fs.readFileSync(disk);
    assert.match((await call('run',{path:'loop.watt'},true)).stderr,/fuel/);
    const invalidLink = '(module (import-source "../../outside.watt" "f" (func)))';
    const rejected = await call('preview_edit',{path:'escape.watt',revision:(await call('list_files')).revision,text:invalidLink},true);
    assert.equal(rejected.exitStatus,2);
    assert.equal(rejected.stderr.includes(tmp),false);
    assert.equal((await call('test',{path:lib},true)).exitStatus,2);
    send(tool(99,'run',{path:main}));
    send(tool(100,'build',{path:main}));
    send(message(undefined,'notifications/cancelled',{requestId:99}));
    const replies = [await next(), await next()];
    assert.deepEqual(replies.map(r=>r.error.code).sort(),[-32001,-32800].sort());
    assert.deepEqual(fs.readFileSync(disk),saved);
    const absent = await stdio(t,join(tmp,'absent'));
    assert.equal(await absent.call('list_files',{},true),'Cannot open workspace.');
});

test('Streamable HTTP authenticates every request and isolates sessions', async t => {
    const {disk} = project(t);
    const child = server(t,disk,'--http','0','--execute');
    const [banner] = await once(child.stderr,'data');
    const url = banner.toString().trim().split(' ').at(-1);
    assert.match(url,/^http:\/\/127\.0\.0\.1:\d+\/mcp$/);
    const headers = {authorization:'Bearer '+token, accept:'application/json, text/event-stream','content-type':'application/json'};
    const send = (msg,extra={},method='POST') => fetch(url,{method,headers:{...headers,...extra},body:JSON.stringify(msg)});
    assert.equal((await fetch(url + '/other')).status,404);
    assert.equal((await send(init,{authorization:'Bearer wrong'})).status,401);
    assert.equal((await send({method:'initialize'})).status,400);
    assert.equal((await send(init,{origin:'https://invalid.example'})).status,403);
    assert.equal((await send(init,{accept:'text/plain'})).status,406);
    assert.equal((await send(init,{'content-type':'text/plain'})).status,415);
    assert.equal((await send(undefined,{},'GET')).status,405);
    assert.equal((await send(tool(3,'list_files'))).status,400);
    assert.equal((await fetch(url,{method:'POST',headers,body:'{'})).status,400);
    const start = await send(init);
    const key = start.headers.get('mcp-session-id');
    assert.ok(key);
    const auth = {'mcp-session-id':key,'mcp-protocol-version':version};
    assert.equal((await send(ready,auth)).status,202);
    assert.equal((await send(ready,{...auth, 'mcp-protocol-version':'bad'})).status,400);
    const read = tool(3,'read_source',{path:lib});
    assert.equal((await send(read,{...auth,authorization:'Bearer second-user'})).status,401);
    assert.equal((await send(read,{...auth,'mcp-session-id':'other'})).status,404);
    assert.match((await (await send(read,auth)).json()).result.structuredContent.text,/i32.add/);
    const result = await (await send(tool(6,'run',{path:main}),auth)).json();
    assert.equal(result.result.structuredContent.stdout,'8\n');
    const write = await (await send(tool(7,'apply_edit',{preview:'x'}),auth)).json();
    assert.equal(write.result.isError,true);
    const build = await (await send(tool(4,'build',{path:main}),auth)).json();
    const second = {...auth,'mcp-session-id':(await send(init)).headers.get('mcp-session-id')};
    await send(ready,second);
    const get = tool(5,'get_artifact',{artifact:build.result.structuredContent.artifact});
    assert.equal((await (await send(get,second)).json()).result.isError,true);
    assert.equal((await send(undefined,auth,'DELETE')).status,204);
    assert.equal((await send(read,auth)).status,404);
});

test('an API-key client repairs and tests a project over HTTP without a ChatGPT session', async t => {
    const {disk, tmp, cli} = project(t, true);
    const shell = join(tmp, 'watt.wasm');
    execFileSync(watt, ['build', 'bootstrap/shell.watt', '-o', shell]);
    cli('put', disk, 'watt.wasm', shell);
    const git = (...args) => execFileSync('git', ['-C', disk, ...args], {encoding:'utf8'});
    git('init', '-q');
    git('config', 'user.name', 'WATTLE fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    const original = fs.readFileSync('examples/link/' + lib, 'utf8');
    const broken = original.replace('i32.add', 'i32.sub');
    const draft = join(disk, 'files', lib);
    fs.writeFileSync(draft, broken);
    git('add', '.');
    git('commit', '-qm', 'Fixture with a failing test');

    // The model credential belongs to the client. The MCP server gets a
    // separate bearer token and has no model or ChatGPT configuration.
    const child = configuredServer(t, {
        OPENAI_API_KEY:'', WATT_OPENAI_API_KEY:'', WATT_MODEL:'',
    }, disk, '--http', '0', '--write', '--execute', '--timeout', '30000');
    const [banner] = await once(child.stderr,'data');
    const url = banner.toString().trim().split(' ').at(-1);
    const headers = {
        authorization:'Bearer '+token,
        accept:'application/json, text/event-stream',
        'content-type':'application/json',
    };
    const start = await fetch(url,{method:'POST',headers,body:JSON.stringify(init)});
    assert.equal(start.status,200);
    headers['mcp-session-id'] = start.headers.get('mcp-session-id');
    headers['mcp-protocol-version'] = version;
    const post = msg => fetch(url,{method:'POST',headers,body:JSON.stringify(msg)});
    assert.equal((await post(ready)).status,202);
    let id = 0;
    async function call(name, args, fails = false) {
        const response = await post(tool(++id,name,args));
        assert.equal(response.status,200);
        const {result} = await response.json();
        assert.equal(result.isError,fails);
        return result.structuredContent;
    }
    const saved = await call('read_source',{path:lib});
    assert.equal(saved.text,broken);
    const failing = await call('test',{path:main},true);
    assert.equal(failing.exitStatus,1);
    assert.equal(failing.run.failures[0].actual,2);

    const modelKey = 'synthetic-openai-key';
    const requests = [];
    const provider = require('node:http').createServer(async (req,res) => {
        let body = '';
        for await (const chunk of req) body += chunk;
        requests.push({path:req.url, auth:req.headers.authorization, body:JSON.parse(body)});
        res.setHeader('content-type','application/json');
        res.end(JSON.stringify({status:'completed',output:[{
            type:'message',role:'assistant',content:[{type:'output_text',text:original}],
        }]}));
    });
    provider.listen(0,'127.0.0.1');
    t.after(() => provider.close());
    await once(provider,'listening');
    const endpoint = 'http://127.0.0.1:'+provider.address().port+'/v1/responses';
    const response = await fetch(endpoint,{
        method:'POST',
        headers:{authorization:'Bearer '+modelKey,'content-type':'application/json'},
        body:JSON.stringify({model:'fixture',input:JSON.stringify({
            task:'Repair the library so the existing test passes.', source:saved.text,
            failure:failing.run.failures[0],
        }),store:false}),
    });
    const answer = await response.json();
    assert.equal(requests.length,1);
    assert.equal(requests[0].path,'/v1/responses');
    assert.equal(requests[0].auth,'Bearer '+modelKey);
    assert.equal(JSON.stringify(requests).includes(token),false);
    const text = answer.output[0].content[0].text;
    const preview = await call('preview_edit',{path:lib,revision:saved.revision,text});
    assert.match(preview.diff.added[0],/i32.add/);
    assert.deepEqual(await call('read_source',{path:lib}),saved);
    await call('apply_edit',{preview:preview.preview});
    const passing = await call('test',{path:main});
    assert.equal(passing.exitStatus,0);
    assert.equal(passing.suite_sha256,failing.suite_sha256);
    assert.equal(fs.readFileSync(draft,'utf8'),original);
    assert.equal(cli('snapshot',disk).includes(modelKey),false);
    assert.equal(git('status','--porcelain','--','files/').trim(), 'M files/' + lib);
    const guestGit = (...args) => execFileSync(watt, [
        'run', '--shell', '--disk', disk, '--allow-git', 'watt.wasm', '--', 'git', ...args,
    ], {encoding:'utf8'});
    guestGit('add', lib);
    const commit = guestGit('commit', '-m', 'Repair the linked library').trim();
    assert.equal(git('rev-parse', 'HEAD').trim(), commit);
    assert.equal(git('show', 'HEAD:files/' + lib), original);
    assert.equal(git('diff-tree', '--no-commit-id', '--name-only', '-r', 'HEAD').trim(), 'files/' + lib);
});

test('startup refuses missing disk and missing HTTP secret', () => {
    const start = args => execFileSync(process.execPath,['scripts/mcp/server.cjs', ...args],{
        env:{...process.env,WATT_MCP_TOKEN:''},stdio:'pipe',
    });
    assert.throws(() => start([]), /Usage/);
    assert.throws(() => start(['--http','0','--disk','unused']), /WATT_MCP_TOKEN/);
    assert.throws(() => start(['--unknown']), /Invalid server options/);
    assert.match(start(['--help']).toString(),/--allow-ai/);
    assert.match(start(['--version']).toString(),/watt-sandbox/);
});

test('the embedded authoring agent can inspect source with explicitly granted disk tools', async t => {
    const {disk, tmp, cli} = project(t);
    const child = server(t, disk, '--http', '0');
    const [banner] = await once(child.stderr, 'data');
    const {port} = new URL(banner.toString().trim().split(' ').at(-1));
    const before = cli('snapshot', disk);
    fs.copyFileSync('examples/agent/math.watt', join(tmp, 'math.watt'));
    fs.copyFileSync('examples/agent/checks.watt', join(tmp, 'checks.watt'));
    fs.writeFileSync(join(tmp, 'steps.json'), JSON.stringify([
        {tool:'read_source', arguments:{path:lib}},
        {tool:'review', arguments:{path:lib}},
        {tool:'query', arguments:{path:lib,symbol:'add'}},
        {reuse:{file:'math.watt', export:'add'}},
    ]));
    const out = execFileSync(watt, ['generate', 'Reuse add', '--root', tmp, '--use', 'math.watt',
        '--suite', 'checks.watt', '--output', 'answer.watt', '--mock', 'steps.json', '--json',
        '--mcp-port', port, '--allow-tool', 'read_source', '--allow-tool', 'review', '--allow-tool', 'query'],
        {env:{...process.env, WATT_MCP_TOKEN:token}, encoding:'utf8'});
    assert(!out.includes(token));
    const result = JSON.parse(out);
    assert.deepEqual(result.attempts.slice(0,3).map(a => a.tool), ['read_source','review','query']);
    assert.equal(result.passed, true);
    assert.equal(cli('snapshot', disk), before);
});

test('explain reads only requested lines without parsing or writing, even for broken source', async t=>{
    const {disk,tmp,cli}=project(t);
    const file=join(tmp,'broken.watt');
    fs.writeFileSync(file,'private first line\n(func $broken\r  i32.add\r\nprivate last line');
    cli('put',disk,'broken.watt',file);
    const original=cli('snapshot',disk);
    const args={path:'broken.watt',lines:'2-3',question:'Mitä tapahtuu?'};
    const denied=await stdio(t,disk,'--execute','--write');
    assert.match(await denied.call('explain',args,true),/permission denied/);
    const {call}=await stdio(t,disk,'--allow-ai','echo','--ai-calls','1');
    assert.match(await call('explain',{...args,revision:'old'},true),/Stale revision/);
    for (const lines of ['','1\0-2','0','2-1','1-42','1.5','2-', '3-4x']) {
        assert.match(await call('explain',{...args,lines},true),/line range/);
    }
    await call('explain',{...args,question:'x'.repeat(8193)},true);
    await call('explain',{...args,question:token},true);
    await call('explain',{...args,path:'../outside.watt'},true);
    await call('explain',{...args,provider:'openai'},true);
    const result=await call('explain',args);
    assert.equal(result.lines,'2-3');
    assert.equal(result.path,args.path);
    assert.equal(result.revision,JSON.parse(original).revision);
    assert.match(result.explanation,/Mitä tapahtuu/);
    assert.match(result.explanation,/i32.add/);
    assert(!result.explanation.includes('private'));
    assert.match(await call('explain',args,true),/exhausted/);
    assert.equal(cli('snapshot',disk),original);
    const child=server(t,disk,'--http','0','--allow-ai','echo');
    const [banner]=await once(child.stderr,'data');
    const {port}=new URL(banner.toString().trim().split(' ').at(-1));
    const explain=(...params)=>execFileSync(watt,['explain',args.path,...params],{
        encoding:'utf8',env:{...process.env,WATT_MCP_PORT:port,WATT_MCP_TOKEN:token}});
    assert.match(explain(),/private first line/);
    const line=JSON.parse(explain('--lines','3','--json','--mcp-port',port));
    assert.equal(line.lines,'3-3');
    assert(!line.explanation.includes('broken'));
    assert.equal(cli('snapshot',disk),original);
});

test('agent can rebuild and try a private compiler without changing the project', async t => {
    const {disk,cli}=project(t,true);
    const compiler='local/compiler.watt';
    cli('put',disk,compiler,'bootstrap/compiler.watt');
    cli('put',disk,'add.watt','examples/agent/math.watt');
    cli('put',disk,'spec/checks.watt','examples/agent/checks.watt');
    const {call}=await stdio(t,disk,'--execute','--timeout','30000');
    const before=await call('list_files');
    assert.equal((await call('run',{path:main, compiler})).stdout,'8\n');
    assert.match((await call('test',{path:main, compiler})).stdout,/PASS test_main/);
    const result=await call('build',{path:compiler, compiler});
    assert.ok(result.bytes>20000);
    assert.equal((await call('get_artifact',{artifact:result.artifact})).bytes,result.bytes);
    const merged=await call('test',{path:'add.watt', compiler, suite:'spec/checks.watt', coverage:true});
    assert.match(merged.stdout,/PASS coverage/);
    const measured=await call('test',{path:'add.watt',suite:'spec/checks.watt',coverage:true});
    assert.equal(measured.run.coverage.covered,1);
    await call('test',{path:main,coverage:'true'},true);
    assert.match(merged.stdout,/PASS test_add#2/);
    await call('test',{path:main, compiler, suite:main},true);
    await call('test',{path:main, compiler:'missing.watt'},true);
    await call('run',{path:main, compiler:'../outside.watt'},true);
    await call('run',{path:main, compiler:lib},true);
    assert.deepEqual(await call('list_files'),before);
});

test('a private compiler enforces declared minimums without an explicit measurement request', async t => {
    const {disk,cli}=project(t,true);
    const compiler='local/compiler.watt';
    cli('put',disk,compiler,'bootstrap/compiler.watt');
    cli('put',disk,'clamp.watt','examples/contracts/clamp.watt');
    cli('put',disk,'bounds.watt','examples/contracts/clamp-tests.watt');
    const {call}=await stdio(t,disk,'--execute','--timeout','30000');
    const before=await call('list_files');
    const partial=await call('test',{path:'clamp.watt', compiler},true);
    assert.equal(partial.exitStatus,1);
    assert.match(partial.stdout + partial.stderr,/FAIL coverage 2\/3/);
    const complete=await call('test',{path:'clamp.watt',compiler,suite:'bounds.watt'});
    assert.match(complete.stdout,/PASS coverage 3\/3/);
    assert.equal(complete.exitStatus,0);
    assert.deepEqual(await call('list_files'),before);
});

test('transport settings bound stdio messages and reject timer overflow before startup', () => {
    const json = JSON.stringify(init);
    const bytes = Buffer.byteLength(json);
    const start = (settings, ...args) => execFileSync(process.execPath,
        ['scripts/mcp/server.cjs','--disk','unused',...args], {
            env:{PATH:process.env.PATH,...settings}, stdio:'pipe', encoding:'utf8',
            input:json+' \n'+json+'\n'
        });
    assert.throws(() => start({},'--timeout','60001'), /60001 ms, allowed 60000 ms/);
    assert.throws(() => start({WATT_MCP_MAX_TIMEOUT_MS:'2147483648'}), /2147483647/);
    assert.throws(() => start({WATT_MCP_MESSAGE_BYTES:'1e2'}), /WATT_MCP_MESSAGE_BYTES/);
    assert.throws(() => start({WATT_MCP_REQUEST_TIMEOUT_MS:'500',WATT_MCP_HEADERS_TIMEOUT_MS:'501'}), /WATT_MCP_HEADERS_TIMEOUT_MS/);
    assert.throws(() => start({},'--ai-calls','0'), /--ai-calls/);
    assert.throws(() => start({},'--allow-architecture','--allow-ai','echo'), /Usage/);
    for (const [ceiling, args] of [['1',[]], ['60001',['--timeout','60001']]]) {
        const output = start({WATT_MCP_MESSAGE_BYTES:String(bytes), WATT_MCP_MAX_TIMEOUT_MS:ceiling}, ...args);
        const [large, accepted] = output.trim().split('\n').map(JSON.parse);
        assert.equal(large.error.message, `Message received at least ${bytes+1} bytes, allowed ${bytes} bytes.`);
        assert.equal(accepted.result.protocolVersion, version);
    }
});

test('transport settings bound HTTP messages and active sessions', async t => {
    const body = JSON.stringify(init);
    const bytes = Buffer.byteLength(body);
    const child = configuredServer(t, {WATT_MCP_MESSAGE_BYTES:String(bytes), WATT_MCP_SESSIONS:'1'},
        'unused','--http','0');
    const [banner] = await once(child.stderr,'data');
    const url = banner.toString().trim().split(' ').at(-1);
    const headers = {authorization:'Bearer '+token,accept:'application/json, text/event-stream','content-type':'application/json'};
    const post = data => fetch(url,{method:'POST',headers,body:data});
    const large = await post(body+' ');
    assert.equal(large.status,413);
    assert.equal((await large.json()).error.message, `Message received at least ${bytes+1} bytes, allowed ${bytes} bytes.`);
    const first = await post(body);
    assert.equal(first.status,200);
    const busy = await post(body);
    assert.equal(busy.status,503);
    assert.match((await busy.json()).error.message,/2 sessions, allowed 1/);
    const key = first.headers.get('mcp-session-id');
    assert.equal((await fetch(url,{method:'DELETE',headers:{...headers,'mcp-session-id':key}})).status,204);
    assert.equal((await post(body)).status,200);
});

test('explain reports only wire counts and charges one attempt for a rejected response', async t=>{
    const {disk}=project(t);
    const body=JSON.stringify({error:'private provider details'});
    let calls=0;
    const provider=require('node:http').createServer(async(req,res)=>{
        for await (const chunk of req) assert.ok(chunk.length);
        calls++;
        res.end(body);
    });
    provider.listen(0,'127.0.0.1');
    t.after(()=>provider.close());
    await once(provider,'listening');
    const settings={
        WATT_MODEL:'local',WATT_AI_WIRE_BYTES:'8',
        WATT_OPENAI_BASE_URL:'http://127.0.0.1:'+provider.address().port+'/v1',
        WATT_OPENAI_API_KEY:'',OPENAI_API_KEY:''
    };
    const open=env=>client(configuredServer(t,env,disk,'--allow-ai','openai','--ai-calls','1'));
    const invalid=await open({...settings,WATT_AI_WIRE_BYTES:'0'});
    for (let i=0;i<2;i++) {
        assert.match(await invalid.call('explain',{path:lib},true),/WATT_AI_WIRE_BYTES/);
    }
    assert.equal(calls,0);
    const active=await open(settings);
    const reply=await active.call('explain',{path:lib},true);
    assert.equal(reply,`AI response received at least ${Buffer.byteLength(body)} bytes, allowed 8 bytes.`);
    assert.match(await active.call('explain',{path:lib},true),/budget exhausted/);
    assert.equal(calls,1);
});

test('architecture preview checks paths and reports missing dependencies without reading them', async t => {
    const {disk,cli}=project(t);
    const dir=join(disk,'..');
    const extra=join(dir,'extra.watt');
    fs.writeFileSync(extra,'(module)');
    cli('put',disk,'extra.watt',extra);
    const settings={WATT_MODEL:'local',WATT_OPENAI_BASE_URL:'http://127.0.0.1:1/v1',
        WATT_OPENAI_API_KEY:'',OPENAI_API_KEY:''};
    const {call}=await client(configuredServer(t,settings,disk,'--allow-ai','openai','--allow-architecture','--timeout','30000'));
    for (const paths of [main,[main,1],[main,'../other.watt']])
        assert.match(await call('architecture',{paths},true),/Invalid/);
    assert.match(await call('architecture',{paths:[main,lib],diskRevision:'stale'},true),/Stale/);
    const preview=await call('architecture',{paths:[main,'extra.watt']});
    assert.deepEqual(preview.omitted.at(-1),{path:main,dependency:'../lib/math.watt'});
    assert.deepEqual(preview.files.map(f=>f.path),[main,'extra.watt']);
    fs.writeFileSync(extra,'(module');
    cli('put',disk,'extra.watt',extra);
    assert.match(await call('architecture',{paths:['extra.watt',lib]},true),/Cannot prepare/);
});

test('explain enforces the configured UTF-8 prompt budget before charging a call', async t=>{
    const {disk}=project(t);
    const open=limit=>client(configuredServer(t,{WATT_EXPLAIN_BYTES:limit},disk,'--allow-ai','echo','--ai-calls','1'));
    const args={path:lib,question:'λ"\\'.repeat(1500)};
    const large=await open('16384');
    const {explanation}=await large.call('explain',args);
    const bytes=Buffer.byteLength(explanation);
    assert(bytes>8192);
    const exact=await open(String(bytes));
    const message=await exact.call('explain',{...args,question:args.question+'a'},true);
    assert.match(message,new RegExp(`need at least ${bytes+1} bytes, allowed ${bytes} bytes`));
    assert(!message.includes('λ'));
    assert.equal((await exact.call('explain',args)).explanation,explanation);
    const invalid=await open('4294967296');
    assert.match(await invalid.call('explain',{path:lib},true),/WATT_EXPLAIN_BYTES/);
});

test('single-source reads leave unrelated payloads cold', async t => {
    const {disk, cli} = project(t, true);
    const file = name => join(disk, 'files', name);
    fs.writeFileSync(file('main.watt'), '(module)\n');
    const unrelated = ['cold.bin', 'cold.watt'];
    for (const name of unrelated) {
        fs.writeFileSync(file(name), '(module)' + ' '.repeat((1 << 20) - 8));
        fs.utimesSync(file(name), 1, 2);
    }
    fs.utimesSync(file('main.watt'), 1, 2);
    const {call} = await stdio(t, disk);
    assert.ok((await call('list_files', {})).paths.includes('cold.watt'));
    for (let i = 0; i < 2; i++) {
        assert.equal((await call('read_source', {path:'main.watt'})).text, '(module)\n');
    }
    cli('put', disk, 'other.watt', file('main.watt'));
    // Only use access times where the positive control proves reads update them.
    if (fs.statSync(file('main.watt')).atimeMs > 1000) {
        for (const name of unrelated) assert.equal(fs.statSync(file(name)).atimeMs, 1000, name);
    }
});

test('independent indexed MCP clients never read unrelated blocks', async t => {
    const {disk, tmp, cli} = project(t, true);
    const cold = join(disk, 'files', 'unused.watt');
    fs.writeFileSync(cold, '(module)' + ' '.repeat(1 << 20));
    const mounts = ['first', 'second'].map(part => join(tmp, part));
    for (const [i, mount] of mounts.entries()) {
        fs.writeFileSync(join(disk, 'files', 'main.watt'), '(module)\n' + ' '.repeat(i));
        cli('migrate', disk, mount);
        // Unreadable unrelated content must not prevent a bounded read.
        const image = fs.readFileSync(mount);
        const offset = image.indexOf('(module)          ');
        assert.ok(offset > 0);
        image[offset] ^= 1;
        fs.writeFileSync(mount, image);
    }
    const clients = await Promise.all(mounts.map(mount => stdio(t, mount)));
    for (let i = 0; i < 2; i++) {
        const responses = await Promise.all(clients.map(c => c.call('read_source', {path:'main.watt'})));
        assert.deepEqual(responses.map(r => r.text), ['(module)\n', '(module)\n ']);
    }
    await clients[0].call('read_source', {path:'unused.watt'}, true);
});

test('OpenAI explanation uses the host model key and only the selected lines', async t => {
    const {disk, tmp, cli} = project(t);
    const file = join(tmp, 'excerpt.watt');
    fs.writeFileSync(file, ';; omitted above\n(i32.const 314)\n;; omitted below\n');
    cli('put', disk, 'excerpt.watt', file);
    const original = cli('snapshot', disk);
    const requests = [];
    const provider = require('node:http').createServer(async (req, res) => {
        let body = '';
        for await (const chunk of req) body += chunk;
        requests.push({url:req.url, auth:req.headers.authorization, body:JSON.parse(body)});
        res.setHeader('content-type', 'application/json');
        res.end(JSON.stringify({status:'completed', output:[{
            type:'message', role:'assistant', content:[{type:'output_text', text:'Pushes 314.'}],
        }]}));
    });
    provider.listen(0, '127.0.0.1');
    t.after(() => provider.close());
    await once(provider, 'listening');
    const settings = {
        WATT_OPENAI_BASE_URL:'http://127.0.0.1:' + provider.address().port + '/v1',
        WATT_OPENAI_API:'responses', WATT_MODEL:'fixture', OPENAI_API_KEY:'unused-default-key',
        WATT_OPENAI_API_KEY:'local-model-key', HOME:tmp, CODEX_HOME:tmp,
    };
    const {call} = await client(configuredServer(t, settings, disk,
        '--allow-ai', 'openai', '--ai-calls', '1', '--timeout', '30000'));
    const args = {path:'excerpt.watt', lines:'2', question:'What is pushed?'};
    assert.match(await call('explain', {...args, revision:'old'}, true), /Stale revision/);
    assert.equal(requests.length, 0);
    const answer = await call('explain', args);
    assert.equal(answer.explanation, 'Pushes 314.');
    assert.equal(requests.length, 1);
    const [{url, auth, body}] = requests;
    assert.equal(url, '/v1/responses');
    assert.equal(auth, 'Bearer local-model-key');
    assert.equal(body.model, 'fixture');
    assert.equal(body.store, false);
    assert.match(body.input, /i32.const 314/);
    assert.match(body.input, /What is pushed/);
    assert.doesNotMatch(body.input, /omitted above|omitted below/);
    const payload = JSON.stringify({body, answer});
    for (const secret of [token, settings.OPENAI_API_KEY, settings.WATT_OPENAI_API_KEY]) {
        assert.ok(!payload.includes(secret));
    }
    assert.equal(cli('snapshot', disk), original);
});

for (const [field, overrides] of Object.entries({
    WATT_MODEL: {WATT_MODEL:''},
    OPENAI_API_KEY: {WATT_OPENAI_BASE_URL:undefined},
    WATT_OPENAI_API: {WATT_OPENAI_API:'unsupported'},
    WATT_OPENAI_BASE_URL: {WATT_OPENAI_BASE_URL:'not-a-url'},
})) {
    test('OpenAI explanation reports invalid ' + field + ' before charging a call', async t => {
        const {disk, tmp} = project(t);
        // Even a regression in the default endpoint check must stay offline.
        const guard = join(tmp, 'offline.cjs');
        const marker = join(tmp, 'attempt');
        fs.writeFileSync(guard, "globalThis.fetch = () => { require('node:fs').writeFileSync(" +
            JSON.stringify(marker) + ", 'called'); throw new Error('offline'); };");
        const {call} = await client(configuredServer(t, {
            NODE_OPTIONS:'--require=' + JSON.stringify(guard),
            WATT_OPENAI_BASE_URL:'http://127.0.0.1:1/v1', WATT_OPENAI_API:'responses',
            WATT_MODEL:'fixture', OPENAI_API_KEY:'', WATT_OPENAI_API_KEY:'', ...overrides,
        }, disk, '--allow-ai', 'openai', '--ai-calls', '1', '--timeout', '30000'));
        const errors = [];
        for (let attempt = 0; attempt < 2; attempt++) {
            errors.push(await call('explain', {path:lib}, true));
        }
        assert.equal(fs.existsSync(marker), false);
        assert.ok(errors.every(error => error.includes(field)), JSON.stringify(errors));
    });
}

test('native and private compilers return shared targets without granting execution', async t => {
    const {disk,cli,tmp}=project(t);
    const compiler='local/compiler.watt';
    cli('put',disk,compiler,'bootstrap/compiler.watt');
    const path='shared.wat';
    const source='(module (memory 1 1 shared) (func (export "main") (result i32) i32.const 0 i32.atomic.load))';
    for (const [file,text] of [[path,source],['bad.wat',source.replace('1 1 shared','1 shared')]]) {
        fs.writeFileSync(join(tmp,file),text);
        cli('put',disk,file,join(tmp,file));
    }
    const before=fs.readFileSync(disk);
    const {call}=await stdio(t,disk,'--execute','--timeout','30000');
    for (const options of [{},{compiler}]) {
        const {artifact,bytes}=await call('build',{path,...options});
        const saved=await call('get_artifact',{artifact});
        const binary=Buffer.from(saved.wasm,'base64');
        assert.equal(binary.length,bytes);
        assert.ok(WebAssembly.validate(binary));
        const denied=await call('run',{path,...options},true);
        assert.equal(denied.exitStatus,2);
        assert.match(denied.stderr,/WebAssembly threads must be enabled by a separate runtime profile/);
        const invalid=await call('build',{path:'bad.wat',...options},true);
        assert.equal(invalid.exitStatus,2);
        assert.match(invalid.stderr,/bad\.wat/);
        assert.deepEqual(await call('get_artifact',{artifact}),saved);
        assert.deepEqual(fs.readFileSync(disk),before);
    }
});
