import hashlib,json,os,pathlib,subprocess,sys,time,uuid
root=pathlib.Path(sys.argv[1]); py=sys.argv[2]; token=uuid.uuid4().hex; units={}
def emit(event,**fields):
    print(json.dumps({'event':event,**fields},sort_keys=True),flush=True)
def command(*args,timeout=6):
    p=subprocess.run(args,capture_output=True,text=True,timeout=timeout)
    if p.returncode: raise RuntimeError(f'{args}: {p.returncode} {p.stdout} {p.stderr}')
    return p.stdout
props=['Id','ControlGroup','InvocationID','ActiveState','SubState','MainPID','Delegate','ExitType','KillMode','TimeoutStopUSec','MemoryMax','TasksMax','CPUQuotaPerSecUSec']
def show(unit):
    out=command('systemctl','--user','show','--no-pager',*[x for prop in props for x in ('-p',prop)],unit)
    return dict(line.split('=',1) for line in out.splitlines() if '=' in line)
def cg(state): return pathlib.Path('/sys/fs/cgroup')/state['ControlGroup'].lstrip('/')
def wait_for(p,timeout=5):
    start=time.monotonic()
    while time.monotonic()-start<timeout:
        if p(): return
        time.sleep(.04)
    raise RuntimeError('bounded wait expired')
def procinfo(pid):
    p=pathlib.Path('/proc')/str(pid)
    try:
        stat=(p/'stat').read_text().rsplit(')',1)[1].split()
        return {'state':stat[0],'start':stat[19],'cgroup':(p/'cgroup').read_text().strip()}
    except FileNotFoundError: return None
def alive(info):
    p=procinfo(info['pid']); return p is not None and p['start']==info['start'] and p['state']!='Z'
def retired(info):
    p=procinfo(info['pid']); return p is None or p['start']!=info['start']
def launch(role):
    unit=f'watt-retire-{token}-{role}.service'; units[role]=unit
    command('systemd-run','--user','--quiet','--collect',f'--unit={unit}','--service-type=exec',
        '--property=ExitType=cgroup','--property=KillMode=control-group','--property=TimeoutStopSec=1500ms',
        '--property=SendSIGKILL=yes','--property=RuntimeMaxSec=25s','--property=CPUQuota=50%',
        '--property=MemoryMax=64M','--property=TasksMax=8','--property=Delegate=no','--property=NoNewPrivileges=yes',
        '--property=StandardOutput=null','--property=StandardError=null','--',py,str(root/'worker.py'),str(root),role)
    s=show(unit); c=cg(s); assert s['Id']==unit and s['InvocationID'] and c.is_dir()
    assert s['Delegate']=='no' and s['ExitType']=='cgroup' and s['KillMode']=='control-group'
    assert (c/'memory.max').read_text().strip()=='67108864' and (c/'pids.max').read_text().strip()=='8'
    return s,c.stat().st_ino

def identity_matches(unit,s,inode):
    now=show(unit)
    if any(now.get(k)!=s[k] for k in ('Id','InvocationID','ControlGroup')): return False
    try: return cg(now).stat().st_ino==inode
    except FileNotFoundError: return False

def stop_exact(unit,s,inode):
    if not identity_matches(unit,s,inode): return None
    t=time.monotonic(); command('systemctl','--user','stop',unit,timeout=6)
    c=cg(s)
    def empty():
        if not c.exists():return True
        try:return 'populated 0' in (c/'cgroup.events').read_text() and not (c/'cgroup.procs').read_text().strip()
        except FileNotFoundError:return True
    wait_for(empty,3)
    return {'elapsed_s':time.monotonic()-t,'cgroup_removed':not c.exists(),'empty':empty()}

try:
    emit('start',token=token,uid=os.getuid(),systemd=command('systemctl','--version').splitlines()[0])
    a,ai=launch('a'); b,bi=launch('b')
    for file in ('direct.json','descendant.json','sibling.json'):wait_for(lambda:(root/file).exists())
    direct=json.loads((root/'direct.json').read_text()); desc=json.loads((root/'descendant.json').read_text()); sibling=json.loads((root/'sibling.json').read_text())
    assert direct['status']==0 and direct['stdout_eof'] and direct['stderr_eof'] and direct['descendant_pid']==desc['pid']
    assert procinfo(direct['pid']) is None, 'direct child not reaped'
    assert desc['pid']==desc['pgid']==desc['sid'] and alive(desc) and alive(sibling)
    assert desc['cgroup']=='0::'+a['ControlGroup'] and sibling['cgroup']=='0::'+b['ControlGroup'] and a['ControlGroup']!=b['ControlGroup']
    assert str(desc['pid']) in (cg(a)/'cgroup.procs').read_text().split() and str(sibling['pid']) in (cg(b)/'cgroup.procs').read_text().split()
    assert 'populated 1' in (cg(a)/'cgroup.events').read_text()
    emit('direct_reaped_descendant_still_live',direct=direct,descendant=desc,a_identity=a,a_inode=ai,a_cgroup_procs=(cg(a)/'cgroup.procs').read_text(),a_events=(cg(a)/'cgroup.events').read_text(),b_identity=b,b_inode=bi,b_cgroup_procs=(cg(b)/'cgroup.procs').read_text(),a_cgroup_procs_writable=os.access(cg(a)/'cgroup.procs',os.W_OK),a_parent_procs_writable=os.access(cg(a).parent/'cgroup.procs',os.W_OK))
    stale=dict(a); stale['InvocationID']=b['InvocationID']
    assert stop_exact(units['a'],stale,ai) is None and alive(desc)
    assert stop_exact(units['a'],a,bi) is None and alive(desc)
    emit('stale_generation_refused',wrong_invocation=True,wrong_inode=True,descendant_still_live=True)
    result=stop_exact(units['a'],a,ai); assert result is not None and result['elapsed_s']<6 and result['empty']
    wait_for(lambda:retired(desc),3)
    assert alive(sibling) and identity_matches(units['b'],b,bi) and 'populated 1' in (cg(b)/'cgroup.events').read_text()
    emit('a_retired_sibling_continues',**result,descendant_reaped=retired(desc),b_alive=alive(sibling),b_state=show(units['b']))
    result=stop_exact(units['b'],b,bi); assert result is not None and result['empty']; wait_for(lambda:retired(sibling),3)
    emit('b_retired',**result,sibling_reaped=retired(sibling))
    emit('pass',scope='disposable user systemd worker containment; trusted same-UID operator, not hostile UID boundary')
finally:
    # Generated fresh names are never reused; cleanup touches only our units.
    for u in units.values():
        subprocess.run(['systemctl','--user','stop',u],capture_output=True,timeout=6,check=False)
