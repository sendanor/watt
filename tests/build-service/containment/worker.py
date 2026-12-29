import json, os, pathlib, signal, subprocess, sys, time
root=pathlib.Path(sys.argv[1]); role=sys.argv[2]
def info():
    p=pathlib.Path('/proc/self')
    return {'pid':os.getpid(),'pgid':os.getpgid(0),'sid':os.getsid(0),'start':(p/'stat').read_text().rsplit(')',1)[1].split()[19],'cgroup':(p/'cgroup').read_text().strip()}
def record(name,value):
    (root/name).write_text(json.dumps(value,sort_keys=True)+'\n')
if role=='direct':
    pid=os.fork()
    if pid:
        print(pid,flush=True)
        os._exit(0)
    os.setsid()
    signal.signal(signal.SIGTERM,signal.SIG_IGN)
    for i in (0,1,2):
        os.close(i)
    record('descendant.json',info())
    while True: time.sleep(.2)
elif role=='a':
    p=subprocess.Popen([sys.executable,__file__,str(root),'direct'],stdout=subprocess.PIPE,stderr=subprocess.PIPE)
    stdout,stderr=p.communicate(timeout=4)
    assert p.returncode==0 and not stderr
    record('direct.json',{'pid':p.pid,'status':p.returncode,'stdout_eof':True,'stderr_eof':True,'descendant_pid':int(stdout)})
elif role=='b':
    record('sibling.json',info())
    while True: time.sleep(.2)
else: raise RuntimeError(role)
