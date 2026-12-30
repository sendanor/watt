"""Four-argument ABI. All entries use the same source variants on both engines."""
from corpus import M, sha, save
from statistics import median
import json


def assess(row):
    invalid=[]
    for arm, name in enumerate(row['src']):
        samples=[x for x in row['samples'] if x['arm']==arm]
        timed=[x for x in samples if x['phase']=='measure']
        assert len(timed)==24 and all(x['k']==row['k'] for x in timed)
        ratios=[]
        for i in range(3):
            pair={x['k']:x['ms'] for x in samples if x['phase']=='scale' and x['index']==i}
            ratios.append(pair[10*row['k']]/pair[row['k']])
        if min(x['ms'] for x in timed)<25 or not 8.5<=median(ratios)<=11.5:
            invalid.append(name)
    return invalid


def run(r):
    root=r.work
    compiler=root/'matched/upstream'
    files={'blood':root/'watt-benchmarks/blood/official.wasm'}
    for name, key in M['published_modules'].items():
        if name!='blood':
            unit, policy=name.rsplit('-',1)
            src=(compiler if unit+'.watt' in M['generated'] else root/'modules')/(unit+'.watt')
            files[name]=root/(name+'.wasm')
            r.compile(src,files[name],'C0',flags=['--interleave='+policy,'--no-cache'])
        assert sha(files[name])==key, name
    for key,engine in r.engines.items():
        controls(r,files,key,engine)
    timed(r,files)


def controls(r,files,key,engine):
    for name in ('combined','four','linear','compactfour'):
        assert sha(files[name+'-auto'])==sha(files[name+'-off'])
        result=r.call([engine,'matched/check/final.mjs',files[name+'-off'].name])
        save(r.out/(key+'-'+name+'-checks.json'),json.loads(result.stdout))
    result=r.call([engine,'matched/compat/combined-check.mjs'])
    save(r.out/(key+'-compatible.json'),json.loads(result.stdout))


def timed(r,files):
    tasks=r.plan['tasks']
    withheld={}
    for s in range(3):
        for j,key in enumerate(tasks[2*s:]+tasks[:2*s]):
            spec=M['workloads'][key]
            names=spec['source']
            reverse=bool((s+j)%2)
            paths=[str(files[n].relative_to(r.work)) for n in (names[::-1] if reverse else names)]
            task=key.split('.')[1]
            assert len({sha(files[n]) for n in names})==len(names)
            engines=list(r.engines.items())
            for rt,engine in (engines[::-1] if reverse else engines):
                record=json.loads(r.call([engine,'ready.cjs',s,task,json.dumps(paths),json.dumps(reverse)]).stdout)
                save(r.out/f'{rt}-{task}-{s}.json',record)
                invalid=assess(record['tasks']['release/'+task])
                if invalid:
                    withheld.setdefault(rt+"/"+key,[]).append([s,invalid])
    save(r.out/'withheld.json',withheld)
