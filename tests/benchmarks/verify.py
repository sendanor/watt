"""Read-only replay of receipts. No compiler, guest or timer is invoked."""
import csv
import json
from pathlib import Path
from statistics import median
import subprocess
import tempfile
from zipfile import ZipFile
from corpus import ROOT, M, TARGETS, check_sources, sha, digest, prepare, import_targets
from feedback import schedule, change, LANGS
from published import assess, timed
from types import SimpleNamespace


def evidence(path, work, tasks, answers):
    assert sha(path) == M['history']['measurements']
    with ZipFile(path) as z:
        def read(name):
            return z.read('results/out/'+name)

        def record(name):
            return json.loads(read(name))

        bins = M['published_modules']
        for name, key in bins.items():
            assert digest(read(name+'.wasm')) == key
        if work:
            # Exercise path handling and dispatch using archived replies only.
            modules = {'blood':work/'watt-benchmarks/blood/official.wasm'}
            for key in bins:
                if key!='blood':
                    modules[key]=work/(key+'.wasm')
                    modules[key].write_bytes(read(key+'.wasm'))
            def replay(argv):
                engine, script, session, task, names, rev = argv
                assert (work/script).is_file()
                doc = read(f'{engine}-{task}-{session}.json')
                row = json.loads(doc)['tasks']['release/'+task]
                assert [sha(work/name) for name in json.loads(names)] == [
                    bins[Path(name).stem] for name in row['src']]
                return SimpleNamespace(stdout=doc)
            fake = SimpleNamespace(call=replay,work=work,out=work,engines={'node':'node','bun':'bun'},
                                   plan={'tasks':['upstream.'+t for t in tasks]})
            timed(fake,modules)
            assert json.loads((work/'withheld.json').read_bytes())=={}
        for rt in ['node','bun']:
            for unit in ['four','linear','compactfour','combined']:
                check = record(f'{rt}-{unit}-check.txt')
                assert check['pairedCases'] == 3560
                assert check['modules']['WATT']['sha256'] == bins[unit+'-off']
                assert check['modules']['Blood']['sha256'] == bins['blood']
            controls = record(rt+'-compat-check.txt')['results']
            assert [x['cases'] for x in controls] == [65081,65081,1089]
            assert all(x['disagreements']==0 for x in controls)
            for i, task in enumerate(tasks):
                spec = M['workloads']['upstream.'+task]
                times = {key:[] for key in spec['source']}
                assert len(set(bins[k] for k in times)) == len(times)
                for s in range(3):
                    doc = record(f'{rt}-{task}-{s}.json')
                    assert doc['version'].lstrip('v') == M['engines']['node26' if rt=='node' else rt]['version']
                    row = doc['tasks']['release/'+task]
                    assert row['k']==spec['passes'] and row['answer']==answers[task]
                    names = [Path(p).stem for p in row['src']]
                    assert names == (spec['source'][::-1] if (s+i)%2 else spec['source'])
                    assert not assess(row), (task,s,assess(row))
                    for arm, name in enumerate(names):
                        ms = [x['ms']/row['k'] for x in row['samples']
                              if x['phase']=='measure' and x['arm']==arm]
                        times[name].append(median(ms))
                print(rt,task, {n:round(median(v),3) for n,v in times.items()})
        for group in ('fb1','fb2','memory1','memory2'):
            full = group.startswith('fb')
            meta = record(group+'/environment.json')
            assert meta['commands']==M['edit_commands']
            assert len(meta['affinity'])==int(group[-1])
            if full:
                samples = list(map(json.loads, read(group+'/runtime.jsonl').splitlines()))
                assert len(samples)==50
                for item in samples:
                    assert digest(read(group+'/artifacts/'+item['lang']+'.wasm'))==item['sha']
                    assert len(item['ns'])==9
            rows = list(map(json.loads, read(group+'/actions.jsonl').splitlines()))
            times = {k:[] for k in LANGS}
            for row, event in zip(rows,schedule(full),strict=True):
                lang,phase,edit,s = event
                assert tuple(row[k] for k in ('lang','phase','edit','session'))==event, event
                if (work/'05-feedback').exists():
                    src, = (work/'05-feedback/src'/lang).glob('scan.*')
                    payload,limit = change(lang,src.read_bytes(),edit,s)
                    assert (digest(payload),limit)==(row['source_sha'],row['limit']), event
                assert bool(row['exit']) == (edit=='type')
                if phase=='check' and lang=='Blood':
                    assert row['blood']['seal_hit']==(edit=='noop')
                if phase=='check' or edit=='type':
                    continue
                q = row['quick']
                elapsed=row['command_ns']+row['load_ns']+q['ns']
                assert row['to_quick_ns']>=elapsed
                if edit=='wrong':
                    assert q['count']==20 and q['case_id']=='limit-over-eof'
                    assert int(q['expected'])==2**64-1 and int(q['got'])==2**32+row['limit']+1
                    assert 'rest' not in row and 'to_full_ns' not in row
                    continue
                rest = row['rest']
                assert q['case_id'] is None and rest['case_id'] is None
                assert (q['count'],q['rejected'])==(26,12)
                assert (rest['count'],rest['rejected'])==(59066,46857)
                assert row['to_full_ns']>row['to_quick_ns']
                assert row['to_full_ns']>=elapsed+rest['ns']
                if edit in ('good','release'):
                    assert row['loaded_suite_ns']>0
                if edit=='good':
                    times[lang].append(row['to_full_ns']/1e6)
                if edit=='release':
                    assert digest(read(group+'/artifacts/'+lang+'.wasm'))==row['sha']
            assert all(len(v)==10 for v in times.values())
            print(group,len(rows),{k:round(median(v),3) for k,v in times.items()})


def check(args):
    files = check_sources()
    for name in files:
        if name.endswith(('.mjs','.cjs')):
            subprocess.run(['node','--check',ROOT/name],check=True)
    tasks = [k.split('.')[1] for k,v in M['workloads'].items() if v['profile']=='published24']
    with tempfile.TemporaryDirectory() as d:
        work = Path(d)
        prepare(work)
        answers = {}
        with (work/'watt-benchmarks/fixtures/expected.tsv').open() as f:
            for task,answer,size in list(csv.reader(f,delimiter='\t'))[1:]:
                answers[task]=answer
                source = M['workloads']['upstream.'+task]['input']
                assert (work/'watt-benchmarks/fixtures'/source).stat().st_size==int(size)
        assert list(answers)==tasks and len(tasks)==6
        assert answers['csv_count']=='17577162451458092539'
        assert json.loads((work/M['csv']['expected']).read_bytes())['blood18k']['answer']=='77313706385301'
        if args.targets:
            import_targets(args.targets,work,{k.split('/')[0] for k in TARGETS})
        if args.evidence:
            evidence(args.evidence,work,tasks,answers)
        print('OK',len(files),'source pins,',len(TARGETS) if args.targets else 0,'external targets,',
              'receipts' if args.evidence else 'no receipts')
