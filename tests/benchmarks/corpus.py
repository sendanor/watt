"""One front door. No execution or timings without an explicit run."""
import argparse
import csv
import gzip
import hashlib
import json
import os
from pathlib import Path
from contextlib import nullcontext
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]
SUITE = ROOT / 'watt-benchmarks'
M = json.loads((ROOT / 'manifest.json').read_text())
TARGETS = dict(line.split('  ')[::-1] for line in (ROOT / 'targets.sha256').read_text().splitlines())
if not __debug__:
    raise SystemExit('Run with assertions enabled.')


def digest(data):
    return hashlib.sha256(data).hexdigest()


def sha(path):
    return digest(Path(path).read_bytes())


def save(path, data):
    with path.open('x') as out:
        json.dump(data, out, indent=2)
        out.write('\n')


def check_sources():
    files = {}
    for line in (ROOT / 'sources.sha256').read_text().splitlines():
        key, name = line.split('  ')
        if name == '../../bootstrap/compiler.watt':
            # Integration can move HEAD. Only the archived compiler belongs to this receipt.
            here = sha(ROOT/name)
            if here != key:
                blob = subprocess.check_output(['git','show',M['watt']+':bootstrap/compiler.watt'],cwd=REPO)
                assert digest(blob)==key
            print('compiler.watt historical',key,'checkout',here)
        else:
            assert sha(ROOT / name) == key, name
        files[name] = key
    actual = {str(f.relative_to(ROOT)) for f in ROOT.rglob('*') if f.is_file()
              and '__pycache__' not in f.parts and f.name not in ['sources.sha256', 'README.md']}
    assert actual == {k for k in files if not k.startswith('../')}, actual ^ set(files)
    return files


def prepare(dest):
    # Recreate source and input bytes without invoking a compiler or a timed driver.
    for name in ['matched','modules','watt-benchmarks']:
        shutil.copytree(ROOT / name, dest / name)
    for name in ['ready.cjs','vectors.mjs','worker.mjs','manifest.json']:
        shutil.copyfile(ROOT / name, dest / name)
    base = dest / 'watt-benchmarks'
    raw = gzip.decompress((base/'cases/csv.jsonl.gz').read_bytes())
    assert digest(raw) == M['csv']['small']
    (base/'cases/csv.jsonl').write_bytes(raw)
    subprocess.run([sys.executable,'-B',ROOT/'assemble.py'],cwd=dest,check=True)
    for name, key in M['generated'].items():
        assert sha(dest/'matched/upstream'/name) == key, name
    subprocess.run(['node','harness/fixtures.mjs'],cwd=base,check=True,stdout=subprocess.PIPE)
    for name, key in M['files'].items():
        assert sha(base/'fixtures'/name) == key
    subprocess.run(['node','vectors.mjs','verify'],cwd=dest,check=True)


def import_targets(path, dest, groups):
    # Targets only, never dispatch an archived test runner.
    if not groups:
        return
    if not path or (not path.is_dir() and sha(path) != M['history']['map']):
        raise ValueError('Provide the pinned target fixture ZIP with --targets')
    with (nullcontext(None) if path.is_dir() else zipfile.ZipFile(path)) as archive:
        for name, key in TARGETS.items():
            group, tail = name.split('/',1)
            if group not in groups:
                continue
            assert '..' not in Path(name).parts and not Path(name).is_absolute()
            content = (path/name).read_bytes() if archive is None else archive.read('WATT-dd29455e-testikartta/'+name)
            assert digest(content) == key
            if dest:
                target = dest / name
                target.parent.mkdir(parents=True,exist_ok=True)
                target.write_bytes(content)


def plan(args):
    p = M['profiles'][args.profile]
    if args.mode=='run' and args.profile not in ('published24','edit','schedule'):
        raise ValueError('Inventory only. See README for open reviews.')
    backend = args.backend or p['backend']
    engine = args.engine or p['engines'][0]
    if engine not in p['engines'] or backend != p['backend']:
        raise ValueError('Unsupported backend/engine for this cohort')
    if (args.profile == 'edit') != bool(args.storage):
        raise ValueError('Only edit requires --storage zfs or tmpfs')
    return dict(profile=args.profile, backend=backend, engine=engine, storage=args.storage,
                contract=p, tasks=[k for k,v in M['workloads'].items() if v['profile']==args.profile])


class Run:
    def __init__(self, args):
        self.plan = plan(args)
        self.out = args.out.resolve()
        if self.out.is_relative_to(REPO):
            raise ValueError('Keep evidence outside the checkout')
        self.out.mkdir(parents=True,exist_ok=False)
        self.work = self.out/'work'
        self.work.mkdir()
        self.cli = args.watt.resolve(strict=True)
        self.node = Path(shutil.which('node')).resolve()
        self.engine = Path(args.runtime).resolve(strict=True) if args.runtime else self.node
        self.env = os.environ.copy()
        for key in ['NODE_OPTIONS','WATT_BUILD_CACHE_DIR','WATT_TEST_CACHE_DIR']:
            self.env.pop(key,None)
        self.env['WATT'] = str(self.cli)
        self.env['PYTHONDONTWRITEBYTECODE'] = '1'
        files = check_sources()
        tools = {str(t):sha(t) for t in (self.cli,self.node,self.engine,Path(sys.executable))}
        assert sha(self.cli) == M['cli'], 'WATT release pin differs'
        for exe, name in [(self.node,'node'),(self.engine,self.plan['engine'])]:
            assert sha(exe)==M['engines'][name]['sha256'], (exe,name)
        for tool in {'edit':['clang','wasm-ld','rustc','cargo','go','blood'],
                     'parity':['wasm2wat']}.get(args.profile,[]):
            path = shutil.which(tool)
            tools[tool] = dict(path=path,sha256=sha(path),version=subprocess.check_output(
                [path,'version' if tool=='go' else '--version'],text=True).splitlines()[0])
        if args.profile=='edit':
            assert sha(sys.executable)==M['python_sha256']
            for key, pin in M['edit_tools'].items():
                assert tools[key]['sha256']==pin['sha256'], key
        self.engines = {self.plan['engine']:self.engine}
        if args.bun:
            assert args.profile=='published24' and self.plan['engine']=='node26'
            self.engines['bun']=args.bun.resolve(strict=True)
            tools[str(args.bun)] = sha(args.bun)
            assert sha(args.bun)==M['engines']['bun']['sha256']
        save(self.out/'receipt.json',dict(engines=list(self.engines),plan=self.plan,tools=tools,pinned_sources=files,checkout_compiler=sha(REPO/'bootstrap/compiler.watt'),
             host=platform.uname()._asdict(),cpu=sorted(os.sched_getaffinity(0)),start=time.time(),
             candidate=subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip()))
        if args.profile=='edit':
            import_targets(args.targets,self.work,['05-feedback'])
        if args.profile !='schedule':
            prepare(self.work)
        self.args=args

    def call(self, cmd, cwd=None, reject=False):
        cmd=list(map(str,cmd))
        started=time.time()
        p=subprocess.run(cmd,cwd=cwd or self.work,env=self.env,capture_output=True,timeout=600)
        with (self.out/'commands.jsonl').open('a') as f:
            print(json.dumps(dict(command=cmd,cwd=str(cwd or self.work),start=started,end=time.time(),
                 status=p.returncode,stdout=p.stdout.decode(),stderr=p.stderr.decode())),file=f)
        if p.returncode and not (reject and p.returncode in (1,2) and (p.stderr or p.stdout)):
            raise RuntimeError((cmd,p.returncode,p.stderr[-500:]))
        return p

    def compile(self, src, dest, backend, flags=()):
        assert backend=='C0' and not dest.exists()
        self.call([self.cli,'build',src,'-o',dest,*flags])
        with (self.out/'artifacts.jsonl').open('a') as f:
            print(json.dumps(dict(source=str(src),source_sha256=sha(src),backend=backend,
                     module=str(dest),sha256=sha(dest),size=dest.stat().st_size,flags=flags)),file=f)

    def execute(self):
        name=self.args.profile
        if name=='schedule':
            self.call([self.cli,'lint','tests/interleave/lint.wat','--json','--strict'],REPO)
            for i in range(2):
                self.call([self.node,'tests/interleave/auto-pairs.mjs',self.cli,self.out/f'policy{i}'],REPO)
        elif name=='published24':
            from published import run
            run(self)
        elif name=='edit':
            from feedback import run
            run(self)
        save(self.out/'completed.json',dict(end=time.time(),profile=name))


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('mode',choices=['check','plan','run'])
    parser.add_argument('profile',choices=list(M['profiles']),nargs='?')
    for key in ('targets','out','watt','runtime','bun','evidence'):
        parser.add_argument('--'+key,type=Path)
    parser.add_argument('--storage',choices=['tmpfs','zfs'])
    parser.add_argument('--engine',choices=['node','node26','bun'])
    parser.add_argument('--backend',choices=['C0','C1','matrix'])
    a=parser.parse_args()
    if a.mode=='check':
        from verify import check
        check(a)
    elif not a.profile:
        parser.error('Choose a profile')
    elif a.mode=='plan':
        print(json.dumps(plan(a),indent=2))
    elif not a.out or not a.watt:
        parser.error('run needs --out and --watt')
    else:
        Run(a).execute()


if __name__=='__main__':
    sys.modules['corpus']=sys.modules[__name__]
    main()
