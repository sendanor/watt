'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const {EventEmitter} = require('node:events');
const {PassThrough} = require('node:stream');
const fs = require('node:fs');
const {main} = require('../scripts/ai.cjs');

const prompt = 'Why λ?';
const key = 'synthetic-key';
const request = {provider:'openai', key, model:'fixture', prompt};

test('fixed OpenAI destination and plain text responses', async () => {
    const reply = text => Response.json({status:'completed',output:[
        {type:'reasoning'}, {type:'message',role:'assistant',content:[{type:'output_text',text}]}
    ]});
    const result = await main(request, {send: async (url, options) => {
        assert.equal(url,'https://api.openai.com/v1/responses');
        assert.equal(options.headers.Authorization,'Bearer '+key);
        assert.equal(options.redirect,'error');
        assert.deepEqual(JSON.parse(options.body),{input:prompt,model:'fixture',store:false,max_output_tokens:1024});
        return reply('λ');
    }});
    assert.equal(result,'λ');
    for (const response of [reply(key), reply(''), Response.json({status:'incomplete'}),
        new Response('private failure',{status:401}), new Response('x'.repeat(3<<20))]) {
        await assert.rejects(main(request,{send:async()=>response}));
    }
    await assert.rejects(main({...request,prompt:key}));
    await assert.rejects(main({...request,signal:AbortSignal.abort()}));
    await assert.rejects(main({provider:'other'}));
    assert.equal(await main({provider:'echo',prompt}),prompt);
});

function fixture(scenario) {
    const lines = [];
    const child = new EventEmitter();
    child.stdin = new PassThrough();
    child.stdout = new PassThrough();
    child.kill = () => {child.killed=true;};
    function send(message) {
        const line = JSON.stringify(message)+'\n';
        child.stdout.write(line.slice(0,5));
        child.stdout.write(line.slice(5));
    }
    child.stdin.on('data', bytes => {
        const message = JSON.parse(bytes);
        lines.push(message);
        const {id} = message;
        if (scenario==='error') return child.emit('error',new Error('No executable'));
        if (scenario==='overflow') return child.stdout.write('a'.repeat(3<<20));
        if (id===1) send({id,result:{userAgent:'test'}});
        if (id===2) send({id,result:{account:{type:scenario==='key'?'apiKey':'chatgpt'}}});
        if (id===3) {
            send({method:'thread/started'});
            send({id,result:{
                isolatedDynamicTools:scenario!=='legacy', modelProvider:'openai',
                thread:{id:'t',ephemeral:true,environments:[]}, instructionSources:[],
                sandbox:{type:'readOnly',networkAccess:false},approvalPolicy:'never'
            }});
        }
        if (id===4) {
            send({id,result:{turn:{id:'u'}}});
            if (scenario==='request') send({id:9,method:'item/commandExecution/requestApproval'});
            const item={type:'agentMessage',phase:'final_answer',text:scenario?.text??'final'};
            const usage=(turnId,totalTokens)=>send({method:'thread/tokenUsage/updated',
                params:{threadId:'t',turnId,tokenUsage:{total:{totalTokens}}}});
            if (scenario?.tokens) usage('u',scenario.tokens);
            usage('other',99999);
            const event=params=>send({method:'item/completed',params:{threadId:'t',turnId:'u',item,...params}});
            event({});
            event({threadId:'different',item:{...item,text:'wrong'}});
            event({turnId:'different',item:{...item,text:'wrong'}});
            event({item:{...item,phase:'commentary',text:'internal'}});
            if (scenario==='eof') return child.stdout.end();
            send({method:'turn/completed',params:{threadId:'t',turn:{id:'u',status:scenario==='failed'?'failed':'completed'}}});
        }
    });
    function launch(command, args, options) {
        assert.equal(command,'codex');
        assert.deepEqual(args,['app-server','--listen','stdio://','--disable','hooks']);
        assert.deepEqual(fs.readdirSync(options.cwd),[]);
        assert(!options.env.OPENAI_API_KEY && !options.env.WATT_MCP_TOKEN);
        return child;
    }
    return {launch,lines,child};
}

test('Codex uses a fresh isolated turn with no tools or host instructions', async () => {
    const f = fixture();
    assert.equal(await main({provider:'codex',prompt},f),'final');
    const [init,ready,account,thread,turn] = f.lines;
    assert(init.params.capabilities.experimentalApi);
    assert.equal(ready.method,'initialized');
    assert.equal(account.method,'account/read');
    assert.equal(thread.method,'thread/start');
    assert.equal(thread.params.isolatedDynamicTools,true);
    assert.deepEqual(thread.params.dynamicTools,[]);
    assert.deepEqual(thread.params.environments,[]);
    assert.equal(thread.params.approvalPolicy,'never');
    assert.equal(turn.method,'turn/start');
    assert.deepEqual(turn.params.input,[{type:'text',text:prompt,text_elements:[]}]);
    assert(!fs.existsSync(thread.params.cwd));
    assert(f.child.killed);
});

test('reject unconfirmed isolation, wrong accounts, server requests and broken streams', async () => {
    for (const scenario of ['key','legacy','error','overflow','request','eof','failed']) {
        const f = fixture(scenario);
        await assert.rejects(main({provider:'codex',prompt},f));
        assert(f.child.killed);
        if (['key','legacy','error','overflow'].includes(scenario)) {
            assert(!JSON.stringify(f.lines).includes(prompt));
        }
    }
});

test('WASI command reaches an isolated App Server process through the embedded adapter',t=>{
    const {execFileSync}=require('node:child_process');
    const {join,resolve}=require('node:path');
    const dir=fs.mkdtempSync(join(require('node:os').tmpdir(),'watt-provider-'));
    t.after(()=>fs.rmSync(dir,{recursive:true,force:true}));
    const watt=resolve(process.env.WATT || 'target/debug/watt');
    const module=join(dir,'ask.wasm');
    execFileSync(watt,['build','examples/ask.watt','-o',module]);
    fs.symlinkSync(process.execPath,join(dir,'node'));
    // A private PATH guarantees this test cannot start a real model session.
    fs.writeFileSync(join(dir,'codex'),`#!/usr/bin/env node
const assert=require('node:assert/strict');
assert.equal(process.env.OPENAI_API_KEY,undefined);
assert.equal(process.env.WATT_MCP_TOKEN,undefined);
assert.equal(process.env.NODE_OPTIONS,undefined);
assert.deepEqual(process.argv.slice(2),['app-server','--listen','stdio://','--disable','hooks']);
require('node:readline').createInterface({input:process.stdin}).on('line',line=>{
    const {id,method,params}=JSON.parse(line);
    const send=result=>console.log(JSON.stringify({id,result}));
    if(method==='initialize') send({});
    if(method==='account/read') send({account:{type:'chatgpt'}});
    if(method==='thread/start') {
        assert.equal(params.model,'test-model');
        send({isolatedDynamicTools:true,thread:{id:'t',ephemeral:true,environments:[]},
            instructionSources:[],modelProvider:'openai',approvalPolicy:'never',
            sandbox:{type:'readOnly',networkAccess:false}});
    }
    if(method==='turn/start'){
        assert.equal(params.input[0].text,'What is 6 times 7?');
        send({turn:{id:'u'}});
        console.log(JSON.stringify({method:'item/completed',params:{threadId:'t',turnId:'u',
            item:{type:'agentMessage',phase:'final_answer',text:'42'}}}));
        console.log(JSON.stringify({method:'turn/completed',params:{threadId:'t',turn:{id:'u',status:'completed'}}}));
    }
});`,{mode:0o700});
    const result=execFileSync(watt,['run','--wasi','--allow-ai','codex',module],{
        encoding:'utf8',input:'What is 6 times 7?\n',timeout:6000,
        env:{PATH:dir,HOME:dir,CODEX_HOME:dir,WATT_MODEL:'test-model',
            OPENAI_API_KEY:'fake',WATT_MCP_TOKEN:'fake',NODE_OPTIONS:'--invalid'}
    });
    assert.equal(result,'42\n');
});

test('OpenAI API selection is explicit and credentials stay with their endpoint',async()=>{
    const {configuration}=require('../scripts/ai.cjs');
    const base='http://127.0.0.1:8000/v1';
    const env={WATT_MODEL:'local',OPENAI_API_KEY:key,WATT_OPENAI_BASE_URL:base,WATT_OPENAI_API_KEY:'other'};
    const config=configuration('openai',env);
    assert.equal(await main({...config,prompt},{send:async(url,r)=>{
        assert.equal(url,base+'/responses');
        assert.equal(r.headers.Authorization,'Bearer other');
        return Response.json({status:'completed',output:[{type:'message',role:'assistant',content:[{type:'output_text',text:'ok'}]}]});
    }}),'ok');
    for (const address of ['http://example.org','https://user:pass@example.org','https://example.org/?key=x','file:///tmp/x','']) {
        assert.throws(()=>configuration('openai',{...env,WATT_OPENAI_BASE_URL:address}));
    }
    assert.throws(()=>configuration('openai',{...env,WATT_OPENAI_API:'guess'}));
    await assert.rejects(main({...config,api:'chat',prompt},{send:async()=>Response.json({choices:[{finish_reason:'length'}]})}));
});

test('OpenAI configuration requires a model and only the default endpoint requires a key', () => {
    const {configuration, ConfigurationError} = require('../scripts/ai.cjs');
    const reports = message => error => error instanceof ConfigurationError && error.message === message;
    assert.throws(() => configuration('openai', {OPENAI_API_KEY:key, WATT_MODEL:' '}),
        reports('Set WATT_MODEL for the OpenAI provider.'));
    assert.throws(() => configuration('openai', {WATT_MODEL:'fixture', OPENAI_API_KEY:' '}),
        reports('Set OPENAI_API_KEY for the default OpenAI endpoint.'));
    assert.equal(configuration('openai', {
        WATT_MODEL:'fixture', OPENAI_API_KEY:key, WATT_OPENAI_BASE_URL:'http://127.0.0.1:8000/v1',
    }).key, undefined);
});

test('Codex authoring repairs failed checks and refuses missing usage or an overrun',async t=>{
    const {join,resolve}=require('node:path');
    const {main:agent}=require('../scripts/agent.cjs');
    const dir=fs.mkdtempSync(join(require('node:os').tmpdir(),'watt-codex-'));
    t.after(()=>fs.rmSync(dir,{recursive:true,force:true}));
    for (const file of ['math.watt','checks.watt']) fs.copyFileSync('examples/agent/'+file,join(dir,file));
    const args=[resolve(process.env.WATT || 'target/debug/watt'),'generate','Add','--root',dir,'--use','math.watt',
        '--suite','checks.watt','--output','out.watt','--provider','codex','--model','test-model','--json'];
    const out=[];
    const log=s=>out.push(s);
    const host={env:{},log,error:log,fetch:()=>assert.fail('unexpected HTTP call')};
    const text=JSON.stringify({reuse:{file:'math.watt',export:'add'}});
    const env={WATT_AI_DRAFT_OUTPUT_TOKENS:'50001'};
    assert.equal(await agent(args,{...host,env,launch:()=>assert.fail('unreserved call')}),1);
    assert.equal(JSON.parse(out.pop()).failure,'BUDGET_EXHAUSTED');
    assert.equal(await agent(args,{...host,env:{WATT_AI_WIRE_BYTES:'0'}}),2);
    assert.match(out.pop(),/WATT_AI_WIRE_BYTES/);
    assert.equal(await agent(args,{...host,env:{WATT_AI_WIRE_BYTES:'1'},launch:fixture().launch}),2);
    assert.match(out.pop(),/allowed 1 bytes/);
    const first=fixture({text:JSON.stringify({source:fs.readFileSync(join(dir,'math.watt'),'utf8').replace('i32.add','i32.sub')}),tokens:111});
    const second=fixture({text,tokens:222});
    const calls=[first,second];
    assert.equal(await agent(args,{...host,launch:(...a)=>calls.shift().launch(...a)}),0);
    const report=JSON.parse(out.pop());
    assert.equal(report.tokens,333);
    assert.equal(report.provider,'codex');
    assert.equal(report.model,'test-model');
    assert(report.passed && !report.published);
    assert.match(first.lines[3].params.developerInstructions,/JSON object/);
    assert.match(JSON.parse(second.lines[4].params.input[0].text).previous.diagnostic,/FAIL test_add/);
    assert(first.child.killed && second.child.killed);
    for (const scenario of [{text},{text:'invalid',tokens:10},'key','legacy','request']) {
        assert.equal(await agent([...args,'--write'],{...host,launch:fixture(scenario).launch}),2);
    }
    assert.equal(await agent([...args,'--write'],{...host,launch:fixture({text,tokens:50001}).launch}),1);
    assert.equal(JSON.parse(out.pop()).failure,'BUDGET_EXHAUSTED');
    assert(!fs.existsSync(join(dir,'out.watt')));
});

test('WASI and authoring share the configured Chat Completions endpoint over loopback',async t=>{
    const {execFile,execFileSync}=require('node:child_process');
    const {join,resolve}=require('node:path');
    const {promisify}=require('node:util');
    const {once}=require('node:events');
    const watt=resolve(process.env.WATT || 'target/debug/watt');
    const dir=fs.mkdtempSync(join(require('node:os').tmpdir(),'watt-chat-'));
    t.after(()=>fs.rmSync(dir,{recursive:true,force:true}));
    const module=join(dir,'ask.wasm');
    execFileSync(watt,['build','examples/ask.watt','-o',module]);
    const requests=[];
    const server=require('node:http').createServer(async(req,res)=>{
        let body='';
        for await (const chunk of req) body+=chunk;
        requests.push({path:req.url,auth:req.headers.authorization,body:JSON.parse(body)});
        const content=requests.length===1 ? '42' : JSON.stringify({reuse:{file:'math.watt',export:'add'}});
        res.end(JSON.stringify({choices:[{finish_reason:'stop',message:{role:'assistant',content}}],usage:{total_tokens:52}}));
    });
    server.listen(0,'127.0.0.1');
    t.after(()=>server.close());
    await once(server,'listening');
    const env={PATH:process.env.PATH,WATT_OPENAI_BASE_URL:'http://127.0.0.1:'+server.address().port+'/v1',
        WATT_OPENAI_API:'chat',WATT_MODEL:'local',OPENAI_API_KEY:key,
        WATT_AI_OUTPUT_TOKENS:'311', WATT_AI_DRAFT_OUTPUT_TOKENS:'2200'};
    const run=promisify(execFile);
    const guest=run(watt,['run','--wasi','--allow-ai','openai',module],{env,timeout:6000});
    guest.child.stdin.end('What is 6 times 7?\n');
    assert.equal((await guest).stdout,'42\n');
    const preview=await run(watt,['generate','Reuse add','--root','examples/agent','--use','math.watt',
        '--suite','checks.watt','--output','answer.watt','--provider','openai','--json'],{env,timeout:6000});
    assert(JSON.parse(preview.stdout).passed);
    assert.deepEqual(requests.map(r=>r.path),['/v1/chat/completions','/v1/chat/completions']);
    assert(requests.every(r=>!r.auth && r.body.model==='local'));
    assert.deepEqual(requests.map(r=>r.body.max_tokens),[311,2200]);
    assert.equal(requests[0].body.messages[0].role,'user');
    assert.equal(requests[1].body.messages[0].role,'system');
});

test('host provider limits count wire bytes and preserve independent output budgets',async()=>{
    const {configuration,LimitError}=require('../scripts/ai.cjs');
    const config=(env={})=>configuration('openai',{WATT_MODEL:'test',OPENAI_API_KEY:key,...env});
    const json=JSON.stringify({status:'completed',usage:{total_tokens:6},output:[
        {type:'message',role:'assistant',content:[{type:'output_text',text:'λ'}]}
    ]});
    for (const [name,value] of Object.entries({
        WATT_AI_TIMEOUT_MS:'2147483648',WATT_AI_DRAFT_TIMEOUT_MS:'0',
        WATT_AI_OUTPUT_TOKENS:'1.2',WATT_AI_DRAFT_OUTPUT_TOKENS:'1e2',WATT_AI_WIRE_BYTES:key
    })) {
        assert.throws(()=>config({[name]:value}),e=>e instanceof LimitError &&
            e.message.includes(name) && !e.message.includes(key));
    }
    for (const instructions of [undefined,'draft']) {
        const short=config({WATT_AI_TIMEOUT_MS:instructions ? '90000' : '1',
            WATT_AI_DRAFT_TIMEOUT_MS:instructions ? '1' : '60000'});
        const send=async(url,{signal})=>new Promise((resolve,reject)=>{
            const watchdog=setTimeout(()=>reject(new Error('deadline missing')),1000);
            signal.addEventListener('abort',()=>{
                clearTimeout(watchdog);
                reject(signal.reason);
            },{once:true});
        });
        await assert.rejects(main({...short,prompt,instructions},{send}),{name:'TimeoutError'});
    }
    const size=Buffer.byteLength(json);
    const policy=config({WATT_AI_WIRE_BYTES:String(size),WATT_AI_OUTPUT_TOKENS:'45',
        WATT_AI_DRAFT_OUTPUT_TOKENS:'678',WATT_AI_DRAFT_TIMEOUT_MS:'3000'});
    for (const instructions of [undefined,'draft']) {
        assert.equal(await main({...policy,prompt,instructions},{send:async(url,options)=>{
            assert.equal(JSON.parse(options.body).max_output_tokens,instructions ? 678 : 45);
            return new Response(json);
        }}),'λ');
    }
    await assert.rejects(main({...policy,prompt},{send:async()=>new Response(json+' ')}),
        e=>e instanceof LimitError && e.message===`AI response received at least ${size+1} bytes, allowed ${size} bytes.`);
    const large=json+' '.repeat((2<<20)+1-size);
    const send=async()=>new Response(large);
    await assert.rejects(main({...config(),prompt},{send}),/2097153 bytes, allowed 2097152 bytes/);
    assert.equal(await main({...config({WATT_AI_WIRE_BYTES:'2097154'}),prompt},{send}),'λ');
});

test('host Codex stream and process deadlines are independent of the guest',async()=>{
    const {configuration}=require('../scripts/ai.cjs');
    const config=configuration('codex',{WATT_AI_TIMEOUT_MS:'75000',WATT_AI_WIRE_BYTES:'1'});
    const f=fixture();
    await assert.rejects(main({...config,prompt},{launch:(cmd,args,options)=>{
        assert.equal(options.timeout,75000);
        assert.equal(options.env.WATT_AI_TIMEOUT_MS,undefined);
        return f.launch(cmd,args,options);
    }}),/allowed 1 bytes/);
    assert.equal(f.child.killed,true);
});
