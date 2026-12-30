"""One session schedule for disk and tmpfs. Validation and build trees are separate."""
import json
import os
import shutil
import subprocess
from contextlib import contextmanager
from time import perf_counter_ns as now
from corpus import M, save, digest, sha

LANGS = ['WATT','Blood','Rust','C','Go']
ERRORS = dict(WATT='type mismatch', Blood='type_mismatch', Rust='E0308',
              C='invalid operands', Go='mismatched types')


def order(s):
    offsets=[0,1,4,2,3]
    if s>=5:
        offsets.reverse()
    return [LANGS[(s+i)%5] for i in offsets]


def schedule(full):
    for lang in LANGS:
        for phase in ('check','build'):
            yield lang,phase,'initial',-1
    for s in range(10):
        for lang in order(s):
            for phase in ('build','check'):
                for edit in ('good','noop','type','wrong','repair'):
                    yield lang,phase,edit,s
    if full:
        for lang in LANGS:
            yield lang,'release','release',-1


def change(lang, raw, edit, s):
    if s<0:
        return raw,65536
    limit=11*s+dict(good=64000,noop=64000,type=61000,wrong=62000,repair=62000)[edit]
    x=limit+int(edit=='wrong')
    token={'WATT':'(i64.const 65536)','Blood':'>= 65536','Go':'rowStart >= 65536',
           'C':'row_start >= 65536','Rust':'row_start >= 65536'}[lang]
    text=raw.decode()
    assert text.count(token)==(3 if lang in ('WATT','Blood') else 1)
    value=token.replace('65536',str(x))
    text=text.replace(token,value)
    if edit=='type':
        bad=dict(WATT=f'(i32.const {x})',Blood=f'>= ({x}u64 > 0u64)',Rust=f'row_start >= ({x} > 0)',
                 Go=f'rowStart >= ({x} > 0)',C=f'row_start >= (struct threshold {{ int v; }}){{{x}}}')
        text=text.replace(value,bad[lang],1)
    return text.encode(),limit


@contextmanager
def worker(r):
    with subprocess.Popen([r.node,'--no-warnings','worker.mjs'],cwd=r.work,text=True,
                          stdin=subprocess.PIPE,stdout=subprocess.PIPE,env=r.env) as p:
        def receive(cmd=None,**args):
            if cmd:
                print(json.dumps(dict(cmd=cmd,**args)),file=p.stdin,flush=True)
            return json.loads(p.stdout.readline())
        assert receive()['ready']
        try:
            yield receive
        finally:
            p.stdin.close()
            assert p.wait(timeout=30)==0


def load(host,lang,file,t,wrong,limit):
    row=host('load',lang=lang,file=str(file))
    row['to_quick_ns']=now()-t
    quick=row['quick']
    if wrong:
        assert quick['count']==20 and quick['case_id']=='limit-over-eof'
        assert int(quick['expected'])==2**64-1 and int(quick['got'])==2**32+limit+1
    else:
        assert quick['case_id'] is None and (quick['count'],quick['rejected'])==(26,12)
        row.update(host())
        row['to_full_ns']=now()-t
        rest=row['rest']
        assert rest['case_id'] is None and (rest['count'],rest['rejected'])==(59066,46857)
    row.update(host())
    assert sha(file)==row['sha']
    return row


def run(r):
    base=r.work/'05-feedback'
    root=r.work/'projects'
    full=r.plan['storage']=='zfs'
    actual=subprocess.check_output(['findmnt','-no','FSTYPE','-T',r.work],text=True).strip()
    assert actual==r.plan['storage'], actual
    env=r.env.copy()
    for key in ('CARGO_TARGET_DIR','RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS','RUSTC_WRAPPER','GOFLAGS','BLOOD_NO_VERDICT_CACHE'):
        env.pop(key,None)
    env.update(M['edit_environment'])
    if not full:
        env.update(TMPDIR=str(r.work),TMP=str(r.work),TEMP=str(r.work))
    for phase in ['check','build','release']:
        shutil.copytree(base/'src',root/phase)
        (root/('cache-'+phase)).mkdir(mode=0o700)
    for key in ['GOARCH','GOOS','GOCACHE','XDG_CACHE_HOME']:
        env.pop(key,None)
    subprocess.run(['go','build','-trimpath','-o',root/'checkgo',base/'tooling/checkgo.go'],cwd=r.work,env=env,check=True)
    save(r.out/'environment.json',dict(storage=actual,full=full,commands=M['edit_commands'],settings=M['edit_environment']))
    seen={lang:set() for lang in LANGS}
    with worker(r) as host, (r.out/'actions.jsonl').open('x') as log:
        for lang,phase,edit,s in schedule(full):
            src,=list((base/'src'/lang).glob('scan.*'))
            payload,limit=change(lang,src.read_bytes(),edit,s)
            cwd=root/phase/lang
            path=cwd/src.name
            opts=dict(env,GOCACHE=str(root/'gocache'),XDG_CACHE_HOME=str(root/('cache-'+phase)))
            if lang=='Go':
                opts.update(GOOS='wasip1',GOARCH='wasm')
            argv=[v.replace('<work>',str(root)) for v in M['edit_commands'][lang][phase]]
            if lang=='WATT':
                argv[0]=str(r.cli)
            out=cwd/'scan.wasm'
            if lang=='Rust':
                out=cwd/'target/wasm32-unknown-unknown'/('release' if phase=='release' else 'debug')/'csvfeedback.wasm'
            test=phase!='check' and edit!='type'
            if test:
                assert host('prepare',limit=limit)['prepared']==limit
            if edit=='noop':
                assert path.read_bytes()==payload
            else:
                if s>=0:
                    assert path.read_bytes()!=payload
                tmp=cwd/'.editing'
                tmp.write_bytes(payload)
                tmp.replace(path)
            start=now()
            proc=subprocess.run(argv,cwd=cwd,env=opts,capture_output=True,timeout=240)
            elapsed=now()-start
            data={}
            if edit=='type':
                msg=(proc.stderr+proc.stdout).decode(errors='replace')
                assert proc.returncode>0 and ERRORS[lang] in msg, msg[:300]
                data['diagnostic']=next(l for l in msg.splitlines() if ERRORS[lang] in l)
            else:
                assert proc.returncode==0,proc.stderr[:500]
                if test:
                    data=load(host,lang,out,start,edit=='wrong',limit)
                    if edit in ('good','release'):
                        data['loaded_suite_ns']=host('suite')['ns']
                    if edit=='good':
                        good=data['sha']
                    if edit=='noop':
                        assert data['sha']==good
                    if edit in ('good','repair','wrong'):
                        seen[lang].add(data['sha'])
                    if edit=='release':
                        shutil.copyfile(out,r.out/(lang+'.wasm'))
            if phase=='check' and lang=='Blood':
                data['blood']=json.loads(proc.stdout)
                assert data['blood']['ok']==(edit!='type')
                assert data['blood']['seal_hit']==(edit=='noop')
            print(json.dumps(dict(lang=lang,phase=phase,edit=edit,session=s,limit=limit,
                  source_sha=digest(payload),command_ns=elapsed,exit=proc.returncode,**data)),file=log,flush=True)
    assert all(len(v)==30 for v in seen.values())
    if not full:
        return
    with worker(r) as host:
        host('prepare',limit=64000)
        for lang in LANGS:
            stale=load(host,lang,r.out/(lang+'.wasm'),now(),True,64000)
            save(r.out/(lang+'-stale.json'),stale)
    with (r.out/'runtime.jsonl').open('x') as log:
        for s in range(10):
            with worker(r) as host:
                host('prepare',limit=65536)
                for lang in order(s):
                    result=load(host,lang,r.out/(lang+'.wasm'),now(),False,65536)
                    k=dict(WATT=192,Blood=192,Rust=24,C=24,Go=10)[lang]
                    ns=[host('bench',iterations=k)['ns'] for _ in range(9)]
                    print(json.dumps(dict(session=s,lang=lang,sha=result['sha'],reps=k,ns=ns)),file=log,flush=True)
