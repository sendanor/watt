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
            const item={type:'agentMessage',phase:'final_answer',text:'final'};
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
