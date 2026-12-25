'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const {join,resolve} = require('node:path');
const {tmpdir} = require('node:os');
const {main} = require('../scripts/agent.cjs');

const watt=resolve(process.env.WATT || 'target/debug/watt');
const fixture=file=>fs.readFileSync('examples/'+file,'utf8');
const add=fixture('agent/math.watt');
const subtract=add.replace('i32.add','i32.sub');
const checks=fixture('agent/checks.watt');
const reuse={reuse:{file:'math.watt',export:'add'}};
const api='dummy-provider-secret', mcp='independent-dummy-token';
const generation=['generate','Use add','--use','math.watt','--suite','checks.watt','--output','out.watt'];
const offline=[...generation,'--mock','reply.json'];
const online=[...generation,'--openai','test-model'];

function project(t) {
    const dir=fs.mkdtempSync(join(tmpdir(),'watt-agent-test-'));
    t.after(()=>fs.rmSync(dir,{recursive:true,force:true}));
    const put=(name,data)=>fs.writeFileSync(join(dir,name),typeof data==='string'?data:JSON.stringify(data));
    const read=name=>fs.readFileSync(join(dir,name),'utf8');
    const exists=name=>fs.existsSync(join(dir,name));
    put('math.watt',add);
    put('checks.watt',checks);
    put('reply.json',[reuse]);
    async function run(args,expected=0,fetch=async()=>{throw new Error('No network');},env={}) {
        const out=[];
        const log=s=>out.push(s);
        const code=await main([watt,...args,'--root',dir],{log,error:log,env:{OPENAI_API_KEY:api,WATT_MCP_TOKEN:mcp,...env},fetch});
        const text=out.join('\n');
        assert.equal(code,expected,text);
        assert(!text.includes(api) && !text.includes(mcp));
        return args.includes('--json')&&code!==2?JSON.parse(text):text;
    }
    return {dir,put,read,exists,run};
}

test('index origins and checked reuse, including invalid paths and pins',async t=>{
    const p=project(t);
    const listing=await p.run(['index','math.watt','--json']);
    assert.equal(listing.entries[0].symbols[0].name,'add');
    assert.match(await p.run(['index','math.watt']),/math.watt@[a-f0-9]{64}/);
    assert.match(await p.run(['index','math.watt@stale'],2),/PIN_MISMATCH/);
    assert.match(await p.run([...offline,'--write']),/Published/);
    assert.match(p.read('out.watt'),/import-source/);
    assert.match(await p.run(offline),/Preview passed/);
    fs.symlinkSync('math.watt',join(p.dir,'alias.watt'));
    await p.run(['index','alias.watt'],2);
    await p.run(['index','../math.watt'],2);
    await p.run(['index','missing.watt'],2);
    p.put('out.watt',add);
    p.put('math.watt',add.replace('param $a i32','param $a i64').replace('(local.get $a)','(i32.wrap_i64 (local.get $a))'));
    assert.match(await p.run([...offline,'--write'],1),/compatible indexed export/);
    p.put('math.watt',add);
    p.put('reply.json',[{path:'checks.watt',source:subtract}]);
    assert.match(await p.run([...offline,'--write'],1),/WRITE_DENIED/);
    assert.equal(p.read('checks.watt'),checks);
});

test('retry a malformed draft and independent failure, resume with the same pins',async t=>{
    const p=project(t);
    p.put('reply.json',[{source:'(module'},{source:subtract},{source:add}]);
    const args=[...offline,'--write','--session','session.json'];
    const bad=await p.run([...args,'--iterations','2','--json'],1);
    assert.match(bad.attempts[0].diagnostic,/failed/);
    assert.match(bad.attempts[1].diagnostic,/FAIL test_add/);
    assert(!p.exists('out.watt'));
    assert.match(await p.run([...args,'--resume','--iterations','3']),/Published/);
    assert.equal(p.read('out.watt'),add);
    assert.match(await p.run([...args,'--resume'],2),/STALE_SESSION/);
    assert.match(await p.run([...offline,'--tokens','0'],1),/BUDGET_EXHAUSTED/);
    assert.match(await p.run([...online,'--price','10','--budget','0'],1),/BUDGET_EXHAUSTED/);
    await p.run([...offline,'--iterations','33'],2);
    await p.run([...offline,'--tokens','-1'],2);
    await p.run([...offline,'--budget','1'],2);
    await p.run([...offline,'--resume'],2);
    p.put('reply.json','{');
    assert.match(await p.run(offline,2),/Malformed JSON/);
});

test('report test edits and a weaker acceptance rule apart from implementation',async t=>{
    const p=project(t);
    const original=';; @coverage lines >= 100%\n'+add.replace('    (i32.add','    (test (args 1 1) (expect 2))\n    (i32.add');
    p.put('out.watt',original);
    p.put('reply.json',[{source:original.replace('100%','90%').replace('1 1','2 1').replace('expect 2','expect 3')}]);
    const result=await p.run([...offline,'--json']);
    const attempt=result.attempts[0];
    assert.deepEqual(attempt.changes.map(c=>c.kind),['TESTS_CHANGED','ACCEPTANCE_CRITERIA_CHANGED']);
    assert.equal(attempt.changes[1].from,100);
    assert.equal(attempt.changes[1].to,90);
    assert.equal(p.read('out.watt'),original);
    assert.match(await p.run(offline),/ACCEPTANCE_CRITERIA_CHANGED/);
    p.put('reply.json',[{edits:[{id:'add/test/0/expect',old:'2',value:'3'}]}]);
    assert.match(await p.run([...offline,'--write'],1),/FAIL/);
    assert.equal(p.read('out.watt'),original);
    p.put('reply.json',[{edits:[{id:'add/doc/description/0',old:'Add two integers with i32 wraparound.',value:'Add two integers.'}]}]);
    await p.run([...offline,'--write']);
    assert.equal(p.read('out.watt'),original.replace(' with i32 wraparound',''));
});

test('recheck actual proofs and refuse an incorrect arithmetic replacement',async t=>{
    const p=project(t);
    p.put('checks.watt',fixture('proof/identity-spec.watt'));
    p.put('reply.json',[{source:fixture('proof/inline.watt')}]);
    const good=await p.run([...offline,'--json']);
    assert.match(good.attempts[0].proof,/wasm identity proved/);
    assert.equal(good.attempts[0].changes.find(c=>c.kind==='CONTRACT_CHANGED').implication,'unknown');
    p.put('claims.watt',p.read('checks.watt'));
    p.put('reply.json',[{source:fixture('proof/identity.wat')}]);
    await p.run([...offline,'--claims','claims.watt']);
    p.put('reply.json',[{source:'(module (func (export "identity") (param i32) (result i32) i32.const 0))'}]);
    assert.match(await p.run([...offline,'--claims','claims.watt','--write'],1),/prove failed/);
    assert(!p.exists('out.watt'));
});

test('simulated speedups require correct results, comparable work and proof',async t=>{
    const p=project(t);
    const args=['optimize','--target','cpu','--baseline','base.json','--mock-candidates','rows.json'];
    p.put('base.json',fixture('agent/baseline.json'));
    p.put('rows.json',fixture('agent/candidates.json'));
    assert.match(await p.run(args),/A PASS\nB FAIL/);
    const candidate={result:1764,proof:true,samples_ns_per_op:[49,50,51]};
    p.put('rows.json',[{...candidate,proof:false},{...candidate,iterations:100},{...candidate,samples_ns_per_op:[97,99,100]}]);
    const r=await p.run([...args,'--json'],1);
    assert.deepEqual(r.candidates.map(c=>c.passed),[false,false,false]);
    assert.equal(r.candidates[0].faster,true);
    assert.equal(r.candidates[1].compatible,false);
    await p.run([...args,'--write'],2);
});

test('real optimizer runs the unchanged suite and refuses an altered result',async t=>{
    const p=project(t);
    p.put('checks.watt','(interface $S (func $square (param i32) (result i32))) (test-suite $T (target $S) (test $square (args 42) (expect 1764)))');
    p.put('bench.watt',fixture('measure/square-bench.watt'));
    p.put('out.watt',fixture('square/a.wat'));
    // Pass both fixed fixtures but diverge on the actual timed workload.
    const faulty='(module (func (export "square") (param i32) (result i32) (select (i32.const 1764) (i32.const 1849) (i32.eq (local.get 0) (i32.const 42)))))';
    p.put('reply.json',[{source:faulty}]);
    const args=['optimize','out.watt','--benchmark','bench.watt','--suite','checks.watt','--mock','reply.json','--write'];
    assert.match(await p.run(args,1),/No conclusive improvement/);
    assert.equal(p.read('out.watt'),fixture('square/a.wat'));
    p.put('reply.json',[{source:fixture('square/bad.wat')}]);
    assert.match(await p.run(args,1),/FAIL test_square/);
});

function model(action,total_tokens=50) {
    return Response.json({status:'completed',usage:{total_tokens},output:[
        {type:'reasoning'}, {type:'message',role:'assistant',content:[{type:'output_text',text:JSON.stringify(action)}]},
    ]});
}

test('Responses API requests include pinned sources and diagnostics and keep keys private',async t=>{
    const p=project(t);
    let calls=0;
    async function respond(url,request) {
        assert.equal(url,'https://api.openai.com/v1/responses');
        assert.equal(request.headers.Authorization,'Bearer '+api);
        assert.equal(request.redirect,'error');
        assert(!request.body.includes(api) && !request.body.includes(mcp));
        const body=JSON.parse(request.body);
        assert.equal(body.model,'test-model');
        assert.equal(body.store,false);
        const prompt=JSON.parse(body.input);
        assert.equal(prompt.index.entries[0].symbols[0].name,'add');
        if (++calls===1) return model({source:subtract});
        assert.match(prompt.previous.diagnostic,/FAIL test_add/);
        return model(reuse);
    }
    const report=await p.run([...online,'--json','--session','session.json'],0,respond);
    assert.equal(calls,2);
    assert.equal(report.tokens,100);
    assert(!p.read('session.json').includes(api));
    assert.match(await p.run([...online,'--tokens','15000'],1,async()=>model(reuse,20000)),/BUDGET_EXHAUSTED/);
    assert.match(await p.run(online,2),/Host request failed/);
    await p.run(online,2,async()=>Response.json({status:'failed'}));
    await p.run(online,2,async()=>model({source:api}));
    p.put('math.watt',';; '+mcp+'\n'+add);
    await p.run(online,2);
});

test('MCP requires explicit host and tool grants and never accepts a remote write',async t=>{
    const p=project(t);
    const action={tool:'read_source',arguments:{path:'lib.watt'}};
    const grant=['--mcp-port','8787','--allow-tool','read_source'];
    p.put('reply.json',[action,reuse]);
    assert.match(await p.run(offline,2),/MCP_DENIED/);
    assert.match(await p.run([...offline,'--mcp-port','8787'],2),/MCP_DENIED/);
    p.put('reply.json',[{tool:'apply_edit',arguments:{}}]);
    assert.match(await p.run([...offline,...grant,'--allow-tool','apply_edit'],2),/MCP_DENIED/);
    for (const [tool, args] of [
        ['query',{path:'lib.watt',symbol:5}],
        ['query',{path:'lib.watt',compiler:'other.watt'}],
        ['review',{path:'lib.watt',symbol:'x'}],
        ['list_files',{path:'lib.watt'}],
        ['query',{select:'x'}],
    ]) {
        p.put('reply.json',[{tool,arguments:args}]);
        assert.match(await p.run([...offline,...grant,'--allow-tool',tool],2),/Invalid tool arguments/);
    }
    const messages=[];
    let turns=0;
    async function reply(url,request) {
        if (url.startsWith('https:')) {
            if (++turns===1) return model(action);
            assert.equal(JSON.parse(JSON.parse(request.body).input).feedback.text,add);
            assert(!request.body.includes(mcp));
            return model(reuse);
        }
        assert.equal(url,'http://127.0.0.1:8787/mcp');
        assert.equal(request.headers.Authorization,'Bearer '+mcp);
        assert.equal(request.redirect,'error');
        if (request.method==='DELETE') {
            messages.push('DELETE');
            return new Response(null,{status:204});
        }
        const msg=JSON.parse(request.body);
        messages.push(msg.method);
        if (msg.method==='initialize') return Response.json({result:{protocolVersion:'2025-11-25'}},
            {headers:{'Mcp-Session-Id':'session-id'}});
        assert.equal(request.headers['Mcp-Session-Id'],'session-id');
        if (msg.method==='notifications/initialized') return new Response(null,{status:202});
        assert.deepEqual(msg.params,{name:action.tool,arguments:action.arguments});
        return Response.json({id:2,result:{structuredContent:{text:add}}});
    }
    assert.match(await p.run([...online,...grant],0,reply),/MCP read_source/);
    assert.deepEqual(messages,['initialize','notifications/initialized','tools/call','DELETE']);
    for (const [name,args] of [
        ['query',{path:'lib.watt',symbol:'add'}],
        ['review',{path:'lib.watt'}],
        ['list_files',{}],
    ]) {
        turns=0;
        action.tool=name;
        action.arguments=args;
        assert.match(await p.run([...online,...grant,'--allow-tool',name],0,reply),new RegExp('MCP '+name));
    }
});

test('a concurrent editor wins even if the draft passes',async t=>{
    const p=project(t);
    p.put('out.watt',add);
    const result=await p.run([...online,'--write'],2,async()=>{
        p.put('out.watt',';; editor\n'+add);
        return model(reuse);
    });
    assert.match(result,/STALE_REVISION/);
    assert.equal(p.read('out.watt'),';; editor\n'+add);
});

test('changing only a time limit does not establish a performance improvement',async t=>{
    const p=project(t);
    const base={...JSON.parse(fixture('agent/baseline.json')),iterations:1000,max_ns:90};
    p.put('base.json',base);
    p.put('rows.json',[{...base,id:'threshold',proof:true,max_ns:110},
        {...base,id:'shorter',samples_ns_per_op:[1,2,3],iterations:100,proof:true}]);
    const args=['optimize','--target','cpu','--baseline','base.json','--mock-candidates','rows.json'];
    const r=await p.run([...args,'--json'],1);
    assert.deepEqual(r.candidates[0].changes,[{kind:'ACCEPTANCE_CRITERIA_CHANGED',from:90,to:110,old_passed:false,new_passed:true}]);
    assert.equal(r.candidates[0].faster,false);
    assert.equal(r.candidates[1].compatible,false);
    const output=await p.run(args,1);
    assert.match(output,/WORKLOAD_CHANGED/);
    assert.match(output,/ACCEPTANCE_CRITERIA_CHANGED/);
});

test('explain uses only the configured MCP tool without reading local code', async () => {
    const out=[];
    const host={env:{WATT_MCP_PORT:'7878',WATT_MCP_TOKEN:mcp},log:s=>out.push(s),error:s=>out.push(s),
        fetch:async(url,request)=>{
            assert.equal(url,'http://127.0.0.1:7878/mcp');
            if(request.method==='DELETE')return new Response(null,{status:204});
            const msg=JSON.parse(request.body);
            if(msg.method==='initialize')return Response.json({result:{protocolVersion:'2025-11-25'}},
                {headers:{'Mcp-Session-Id':'session'}});
            if(msg.method==='notifications/initialized')return new Response(null,{status:202});
            if(msg.params.name==='architecture') {
                assert.deepEqual(msg.params.arguments,{paths:['ui.watt','cmd.watt'],approve:'revision'});
                return Response.json({id:2,result:{structuredContent:{revision:'revision',findings:[]}}});
            }
            assert.deepEqual(msg.params,{name:'explain',arguments:{path:'broken.watt',lines:'2-3',question:'What?'}});
            return Response.json({id:2,result:{structuredContent:{explanation:'Reads the input.'}}});
        }};
    const review=[watt,'review','--architecture','ui.watt','cmd.watt','--json','--approve','revision'];
    assert.equal(await main(review,host),0);
    assert.deepEqual(JSON.parse(out.pop()),{revision:'revision',findings:[]});
    assert.equal(await main([...review,'--approve','again'],host),2);
    const args=[watt,'explain','broken.watt','--lines','2-3','--question','What?'];
    assert.equal(await main(args,host),0);
    assert.equal(out.pop(),'Reads the input.');
    assert.equal(await main([...args,'--json'],host),0);
    assert.equal(JSON.parse(out.pop()).explanation,'Reads the input.');
    assert.equal(await main([...args,'--write'],host),2);
    assert.equal(await main([watt,'explain'],host),2);
    let requests=0;
    for (const extra of [['--lines=4'],['--question','Other'],['--json','--json'],
        ['--mcp-port','7878','--mcp-port=7879'],['--mcp-port=']]) {
        assert.equal(await main([...args,...extra],{...host,fetch:()=>{requests++;}}),2);
    }
    assert.equal(requests,0);
    assert.equal(await main(args,{...host,fetch:async()=>{throw new Error('Offline');}}),2);
});

test('a cancelled MCP tool reports its deadline without forwarding remote text', async () => {
    const out = [];
    let closed = false;
    const host = {
        env: {WATT_MCP_PORT:'7878', WATT_MCP_TOKEN:mcp},
        log: text => out.push(text),
        error: text => out.push(text),
        fetch: async (_url, request) => {
            if (request.method === 'DELETE') {
                closed = true;
                return new Response(null, {status:204});
            }
            const {method, id} = JSON.parse(request.body);
            if (method === 'initialize') {
                return Response.json({result:{protocolVersion:'2025-11-25'}},
                    {headers:{'Mcp-Session-Id':'session'}});
            }
            if (method === 'notifications/initialized') return new Response(null, {status:202});
            return Response.json({id,error:{code:-32800,message:'Private server text '+mcp}});
        },
    };
    assert.equal(await main([watt,'explain','main.watt'], host), 2);
    assert.equal(out[0], 'MCP tool was cancelled or reached its deadline.');
    assert(!out.join('\n').includes(mcp));
    assert.equal(closed, true);
});

test('explicit providers, isolated endpoints and pinned resume settings',async t=>{
    const p=project(t);
    const args=[...generation,'--provider','openai','--model','test-model','--json'];
    const env={WATT_OPENAI_BASE_URL:'http://127.0.0.1:8080/v1/',WATT_OPENAI_API:'chat'};
    const report=await p.run([...args,'--session','local.json'],0,async(url,r)=>{
        assert.equal(url,'http://127.0.0.1:8080/v1/chat/completions');
        assert.equal(r.headers.Authorization,undefined);
        assert.equal(r.redirect,'error');
        const body=JSON.parse(r.body);
        assert.equal(body.model,'test-model');
        assert.equal(body.messages[0].role,'system');
        assert.equal(JSON.parse(body.messages[1].content).task,'Use add');
        assert.equal(body.response_format.type,'json_object');
        return Response.json({choices:[{finish_reason:'stop',message:{role:'assistant',content:JSON.stringify(reuse)}}],
            usage:{total_tokens:83}});
    },env);
    assert.equal(report.provider,'openai');
    assert.equal(report.tokens,83);
    assert(!p.exists('out.watt'));
    for (const change of [{WATT_OPENAI_API:'responses'},{WATT_OPENAI_BASE_URL:'http://localhost:3333/v1'}]) {
        assert.match(await p.run([...args,'--session','local.json','--resume'],2,undefined,{...env,...change}),/STALE_SESSION/);
    }
    assert.match(await p.run([...generation,'--provider','codex','--model','test-model','--session','local.json','--resume'],2),/STALE_SESSION/);
    assert.match(await p.run(args,2,undefined,{WATT_OPENAI_BASE_URL:'invalid'}),/WATT_OPENAI_BASE_URL/);
    assert.match(await p.run(args,2,undefined,{OPENAI_API_KEY:undefined}),/OPENAI_API_KEY/);
    assert.match(await p.run([...generation,'--provider','openai'],2),/WATT_MODEL/);
    assert.match(await p.run([...offline,'--provider','mock']),/Preview passed/);
    for (const invalid of [['--provider','bogus'],['--provider','mock'],['--mock','reply.json','--provider','codex'],
        ['--provider','openai','--openai','a'],['--provider','mock','--provider','codex'],['--model','a']]) {
        await p.run([...generation,...invalid],2);
    }
    await p.run(['index','math.watt','--provider','codex'],2);
    await p.run(args,2,async()=>model({...reuse,source:add}));
    await p.run(args,2,async()=>model(reuse,0));
    assert.match(await p.run([...generation,'--provider','codex','--iterations','0'],1),/BUDGET_EXHAUSTED/);
});
