import json, os, sys, time, subprocess, tempfile, math
from pathlib import Path
UNIT='aurora-arg.scope'
ROOT=Path('/sys/fs/cgroup')
GIB=1024**3
PROFILES={'Eco':(.25,.25,.30,15,20),'Balanced':(.50,.50,.40,10,40),'Adaptive':(.40,.85,.40,10,40),'Performance':(.80,.90,.60,5,80),'Unrestricted':(1.,1.,1.,0,100)}

def read(path):
    try: return path.read_text().strip()
    except OSError: return ''
def data(path):
    try: return json.loads(read(path))
    except (ValueError,TypeError): return None
def publish(path,obj):
    fd,name=tempfile.mkstemp(prefix='.arg-',dir=path.parent)
    try:
        with os.fdopen(fd,'w') as f: json.dump(obj,f); f.flush()
        os.replace(name,path)
    finally:
        if os.path.exists(name): os.unlink(name)
def numbers(text):
    result={}
    for line in text.splitlines():
        parts=line.replace(':',' ',1).split()
        if len(parts)>=2 and parts[1].isdigit(): result[parts[0]]=int(parts[1])
    return result
def psi(text,kind='some'):
    for line in text.splitlines():
        if line.startswith(kind+' '):
            for field in line.split()[1:]:
                if field.startswith('avg10='):
                    try:
                        val=float(field[6:]); return val if math.isfinite(val) and val>=0 else None
                    except ValueError: pass
    return None
def cgpath(rel):
    if not rel.startswith('/') or '..' in Path(rel).parts: raise ValueError('invalid cgroup path')
    return ROOT/rel.lstrip('/')
def current_cgroup():
    for line in read(Path('/proc/self/cgroup')).splitlines():
        if line.startswith('0::'): return cgpath(line[3:])
    raise RuntimeError('cgroup v2 is required')
def hardware():
    cores=float(len(os.sched_getaffinity(0))); mem=numbers(read(Path('/proc/meminfo')))
    total=mem.get('MemTotal',0)*1024; available=mem.get('MemAvailable',0)*1024
    if not total or not available: raise RuntimeError('cannot determine memory budget')
    cg=current_cgroup()
    for parent in (cg,*cg.parents):
        if parent!=ROOT and ROOT not in parent.parents: break
        cpu=read(parent/'cpu.max').split()
        if len(cpu)==2 and cpu[0].isdigit() and cpu[1].isdigit() and int(cpu[1])>0: cores=min(cores,int(cpu[0])/int(cpu[1]))
        cap=read(parent/'memory.max')
        if cap.isdigit():
            total=min(total,int(cap)); used=read(parent/'memory.current')
            if used.isdigit(): available=min(available,max(0,int(cap)-int(used)))
    return max(.01,cores),total,available

def policy(name,cores,total,available):
    start,ceiling,frac,nice,weight=PROFILES[name]
    if name=='Unrestricted': return None,None,None,nice,weight
    budget=max(256*1024**2,min(int(total*frac),max(256*1024**2,available-GIB)))
    jobs=max(1,min(max(1,math.floor(cores*start)),max(1,budget//(1536*1024**2))))
    return max(1,round(cores*start*100)),budget,jobs,nice,weight

def settings(directory):
    p=data(directory/'resource-policy.json')
    if not isinstance(p,dict): p={}
    name=p.get('profile')
    if not isinstance(name,str) or name not in PROFILES: name='Adaptive'
    flags={k:p.get(k) is not False for k in ('protect_desktop','memory_pressure','disk_pressure','respect_battery','thermal_aware','idle_acceleration')}
    return name,flags
def host_cpu():
    first=read(Path('/proc/stat')).splitlines()
    if not first or not first[0].startswith('cpu '): return None
    try:
        a=list(map(int,first[0].split()[1:9])); return sum(a),a[3]+a[4]
    except (ValueError,IndexError): return None

def metrics(path):
    mem=numbers(read(Path('/proc/meminfo')))
    def intfile(name):
        v=read(path/name); return int(v) if v.isdigit() else None
    return {'available':mem.get('MemAvailable',0)*1024,'total':mem.get('MemTotal',0)*1024,
      'cpu_psi':psi(read(Path('/proc/pressure/cpu'))),'memory_psi':psi(read(Path('/proc/pressure/memory')),'full'),
      'io_psi':psi(read(Path('/proc/pressure/io')),'full'),'memory':intfile('memory.current'),
      'swap':intfile('memory.swap.current'),'memory_events':numbers(read(path/'memory.events')),
      'build_memory_psi':psi(read(path/'memory.pressure'),'full'),'usage':numbers(read(path/'cpu.stat')).get('usage_usec'),'host_ticks':host_cpu()}
def thermal():
    values=[]
    for zone in Path('/sys/class/thermal').glob('thermal_zone*'):
        kind=read(zone/'type').lower(); value=read(zone/'temp')
        if ('cpu' in kind or 'x86_pkg' in kind or 'k10temp' in kind) and value.isdigit(): values.append(int(value)/1000)
    for hw in Path('/sys/class/hwmon').glob('hwmon*'):
        if read(hw/'name') in ('k10temp','coretemp','zenpower','cpu_thermal'):
            for f in hw.glob('temp*_input'):
                v=read(f)
                if v.isdigit() and 0<int(v)<150000: values.append(int(v)/1000)
    return max(values) if values else None

def battery():
    for p in Path('/sys/class/power_supply').glob('*'):
        if read(p/'type')=='Battery' and read(p/'status')=='Discharging': return True
    return False

def adjust(name,cores,old,good,m,temp,on_battery,flags=None):
    flags=flags or {}
    enabled=lambda key: flags.get(key,True)
    if not enabled('thermal_aware'): temp=None
    if not enabled('respect_battery'): on_battery=False
    start,ceiling,*_=PROFILES[name]
    if name=='Unrestricted': return None,0,'Unrestricted'
    floor=max(1,round(cores*15)); upper=max(floor,round(cores*ceiling*100))
    if on_battery: upper=min(upper,max(floor,round(cores*25)))
    if old is None: old=max(floor,round(cores*start*100))
    critical=(m['available']<max(512*1024**2,m['total']*.06) or (m['memory_psi'] or 0)>=5 or (m.get('build_memory_psi') or 0)>=10 or m.get('oom_growth',0)>0 or (enabled('disk_pressure') and (m['io_psi'] or 0)>=10) or (temp is not None and temp>=90))
    moderate=(m['available']<max(GIB,m['total']*.12) or (enabled('memory_pressure') and (m['memory_psi'] or 0)>=1) or (enabled('disk_pressure') and (m['io_psi'] or 0)>=3) or (enabled('protect_desktop') and ((m['cpu_psi'] or 0)>=40 or (m.get('foreground') or 0)>=65)) or (temp is not None and temp>=82))
    if critical: return floor,0,'Critical pressure'
    if moderate: return max(floor,min(upper,int(old*.7))),0,'Protect desktop'
    if any(m[k] is None for k in ('cpu_psi','memory_psi','io_psi')) or not m['total']: return min(upper,old,max(floor,round(cores*start*100))),0,'Telemetry incomplete'
    good+=1
    if name=='Adaptive' and good>=5 and enabled('idle_acceleration'): return min(upper,old+max(1,round(cores*5))),0,'Recovering'
    target=upper if name!='Adaptive' and good>=5 else min(upper,old)
    return target,good,'Normal'

def ctl(args):
    return subprocess.run(['/usr/bin/systemctl','--user',*args],capture_output=True,text=True,timeout=5,check=True)
def get_scope(unit=UNIT):
    out=ctl(['show','--property=ControlGroup','--value',unit]).stdout.strip()
    if not out or Path(out).name!=unit: return None
    return cgpath(out)
def guard(quota,budget,unit=UNIT,weight=None):
    path=current_cgroup()
    if path.name!=unit: raise RuntimeError('AUR helper is outside the expected scope')
    if quota is not None:
        q=read(path/'cpu.max').split()
        if len(q)!=2 or not all(v.isdigit() for v in q) or int(q[1])<=0 or int(q[0])*100>int(q[1])*(quota+1): raise RuntimeError('CPU quota not enforced')
        high=read(path/'memory.high')
        if not high.isdigit() or int(high)>budget+4096: raise RuntimeError('MemoryHigh not enforced')
        cw=read(path/'cpu.weight'); iw=read(path/'io.weight').splitlines()
        io=next((v.split()[1] for v in iw if v.startswith('default ') and len(v.split())==2),None)
        if not cw.isdigit() or io is None or not io.isdigit(): raise RuntimeError('Required cgroup controller unavailable')
        if weight is not None and (int(cw)!=weight or int(io)!=weight): raise RuntimeError('CPU/I/O weights not enforced')
    return path

def main_run(directory,attempt,command):
    name,_=settings(directory); cores,total,available=hardware()
    quota,budget,jobs,nice,weight=policy(name,cores,total,available)
    if name!='Unrestricted' and available<1536*1024**2: raise RuntimeError('insufficient available memory to start AUR')
    # Use the same embedded source as the scoped child, supplied by the Rust caller.
    source=command.pop(0)
    flags=['/usr/bin/systemd-run','--user','--scope','--quiet','--collect','--expand-environment=no','--unit='+UNIT,'-p','CPUAccounting=yes','-p','MemoryAccounting=yes','-p','IOAccounting=yes','-p',f'CPUWeight={weight}','-p',f'IOWeight={weight}']
    if quota is not None: flags+=['-p',f'CPUQuota={quota}%','-p',f'MemoryHigh={budget}']
    flags+=['--',sys.executable,'-c',source,'inner',str(quota or 0),str(budget or 0),str(jobs or 0),str(nice),str(weight),*command]
    tele=directory/'resource-status.json'; good=0; last_usage=None; last_time=None; current=quota; current_weight=weight; last_host=None; last_oom=None
    publish(tele,{'attempt':attempt,'active':True,'profile':name,'quota':quota,'jobs':jobs,'status':'Starting isolated scope','time':time.time()})
    print(f'[ARG] profile={name} CPUQuota={quota} MemoryHigh={budget} jobs={jobs}',flush=True)
    proc=subprocess.Popen(flags,stdin=subprocess.DEVNULL)
    try:
        while True:
            try: return proc.wait(timeout=3)
            except subprocess.TimeoutExpired: pass
            try:
                path=get_scope()
                if path is None: continue
                m=metrics(path); now=time.monotonic(); cpu=None
                if last_usage is not None and m['usage'] is not None and m['usage']>=last_usage and now>last_time: cpu=round((m['usage']-last_usage)/(now-last_time)/10000/cores,1)
                host=m.pop('host_ticks'); foreground=None; host_load=None
                if host and last_host and host[0]>last_host[0] and host[1]>=last_host[1]:
                    host_load=max(0.0,min(100.0,100*(1-(host[1]-last_host[1])/(host[0]-last_host[0]))))
                    if cpu is not None: foreground=max(0.,host_load-cpu*cores/max(1,os.cpu_count() or 1))
                last_host=host
                oom=m['memory_events'].get('oom_kill')
                m['oom_growth']=max(0,oom-last_oom) if oom is not None and last_oom is not None else 0
                last_oom=oom
                m['foreground']=foreground; m['host_cpu']=host_load
                last_usage=m['usage']; last_time=now
                # Changes to job count and memory budget are applied at the next invocation only.
                selected,flags=settings(directory)
                # Never remove the original memory limit or process isolation mid-transaction.
                if name=='Unrestricted' or selected=='Unrestricted': selected=name
                temp=thermal(); on_battery=battery()
                proposed,good,reason=adjust(selected,cores,current,good,m,temp,on_battery,flags)
                target_weight=PROFILES[selected][4]
                if proposed is not None and reason in ('Critical pressure','Protect desktop'):
                    target_weight=min(target_weight,10)
                changes=[]
                if proposed!=current and proposed is not None: changes.append(f'CPUQuota={proposed}%')
                if proposed is not None and target_weight!=current_weight:
                    changes += [f'CPUWeight={target_weight}',f'IOWeight={target_weight}']
                if changes:
                    ctl(['set-property','--runtime',UNIT,*changes]); current=proposed; current_weight=target_weight
                q=read(path/'cpu.max').split(); actual=None
                if len(q)==2 and q[0].isdigit() and q[1].isdigit() and int(q[1])>0: actual=round(int(q[0])*100/int(q[1]),1)
                publish(tele,dict(m,attempt=attempt,active=True,profile=selected,quota=actual,cpu=cpu,jobs=jobs,memory_high=budget,temperature=temp,on_battery=on_battery,status=reason,time=time.time()))
            except Exception as e:
                # A monitoring failure must never terminate a running package transaction.
                try: publish(tele,{'attempt':attempt,'active':True,'profile':name,'status':'Telemetry unavailable: '+str(e)[:160],'time':time.time()})
                except OSError: pass
    finally:
        try: publish(tele,{'attempt':attempt,'active':False,'profile':name,'status':'Scope command exited','time':time.time()})
        except OSError: pass

def inner(quota,budget,jobs,nice,weight,command):
    guard(quota or None,budget or None,weight=weight)
    if nice: os.nice(nice)
    if jobs:
        os.environ.update(MAKEFLAGS=f'-j{jobs}',NPROC=str(jobs),CMAKE_BUILD_PARALLEL_LEVEL=str(jobs),CARGO_BUILD_JOBS=str(jobs),NINJAFLAGS=f'-j{jobs}',GOMAXPROCS=str(jobs),MAX_JOBS=str(jobs))
    os.execv(command[0],command)

def probe_child(unit,folder):
    p=guard(50,128*1024**2,unit,20)
    child=subprocess.run([sys.executable,'-c','import pathlib,sys; print(pathlib.Path("/proc/self/cgroup").read_text()); sys.exit(0)'],capture_output=True,text=True,check=True,timeout=5)
    if not any(line.startswith('0::') and Path(line[3:]).name==unit for line in child.stdout.splitlines()): raise RuntimeError('Child escaped the scope')
    (folder/'ready').touch()
    deadline=time.monotonic()+15
    while not (folder/'changed').exists():
        if time.monotonic()>deadline: raise RuntimeError('Dynamic quota probe timed out')
        time.sleep(.1)
    guard(25,128*1024**2,unit,10)
    raise SystemExit(17)

def probe(source):
    unit=f'aurora-arg-probe-{os.getpid()}.scope'
    with tempfile.TemporaryDirectory(prefix='aurora-arg-probe-') as name:
        folder=Path(name)
        args=['/usr/bin/systemd-run','--user','--scope','--quiet','--collect','--expand-environment=no','--unit='+unit,'-p','CPUQuota=50%','-p','MemoryHigh=128M','-p','CPUWeight=20','-p','IOWeight=20','-p','CPUAccounting=yes','-p','MemoryAccounting=yes','-p','IOAccounting=yes','--',sys.executable,'-c',source,'probe-child',unit,name]
        proc=subprocess.Popen(args,stdin=subprocess.DEVNULL)
        deadline=time.monotonic()+12
        try:
            while not (folder/'ready').exists():
                if proc.poll() is not None or time.monotonic()>deadline: raise RuntimeError('Scope preflight could not start')
                time.sleep(.1)
            ctl(['set-property','--runtime',unit,'CPUQuota=25%','CPUWeight=10','IOWeight=10'])
            (folder/'changed').touch()
            if proc.wait(timeout=10)!=17: raise RuntimeError('Scope exit code or dynamic controls not preserved')
        finally:
            # This is a disposable probe, never a package transaction. No systemctl stop is needed.
            if proc.poll() is None:
                (folder/'changed').touch()
                try: proc.wait(timeout=20)
                except subprocess.TimeoutExpired: pass
    print('[OK] Live scope isolation, descendant containment, CPU/memory/I/O limits, dynamic controls and exit code',flush=True)

def tests():
    import unittest
    class Test(unittest.TestCase):
        def test_policy(self):
            self.assertEqual(policy('Adaptive',12,15*GIB,10*GIB)[:3],(480,6*GIB,4))
        def test_small(self): self.assertEqual(policy('Eco',.5,2*GIB,GIB)[2],1)
        def test_unrestricted(self): self.assertEqual(policy('Unrestricted',12,15*GIB,10*GIB)[:3],(None,None,None))
        def test_psi(self): self.assertEqual(psi('some avg10=2.50 avg60=0 total=1'),2.5); self.assertIsNone(psi('some avg10=nan'))
        def test_critical(self):
            m=dict(available=GIB//4,total=15*GIB,cpu_psi=0,memory_psi=0,io_psi=0); self.assertEqual(adjust('Adaptive',12,480,3,m,None,False),(180,0,'Critical pressure'))
        def test_recover(self):
            m=dict(available=8*GIB,total=15*GIB,cpu_psi=0,memory_psi=0,io_psi=0); self.assertEqual(adjust('Adaptive',12,480,4,m,None,False)[0],540)
        def test_battery(self):
            m=dict(available=8*GIB,total=15*GIB,cpu_psi=0,memory_psi=0,io_psi=0); self.assertEqual(adjust('Adaptive',12,480,0,m,None,True)[0],300)
        def test_no_telemetry(self):
            m=dict(available=8*GIB,total=15*GIB,cpu_psi=None,memory_psi=0,io_psi=0); self.assertEqual(adjust('Adaptive',12,480,4,m,None,False)[0],480)
        def test_path(self):
            with self.assertRaises(ValueError): cgpath('/../bad')
        def test_settings(self):
            with tempfile.TemporaryDirectory() as d:
                p=Path(d); publish(p/'resource-policy.json',{'profile':'Eco','memory_pressure':False}); name,flags=settings(p); self.assertEqual(name,'Eco'); self.assertFalse(flags['memory_pressure']); self.assertTrue(flags['thermal_aware'])
        def test_critical_always_on(self):
            m=dict(available=GIB//4,total=15*GIB,cpu_psi=0,memory_psi=0,io_psi=0); self.assertEqual(adjust('Adaptive',12,480,3,m,None,False,{'memory_pressure':False})[0],180)
        def test_no_acceleration(self):
            m=dict(available=8*GIB,total=15*GIB,cpu_psi=0,memory_psi=0,io_psi=0); self.assertEqual(adjust('Adaptive',12,480,4,m,None,False,{'idle_acceleration':False})[0],480)
        def test_publish(self):
            with tempfile.TemporaryDirectory() as d:
                p=Path(d)/'state'; publish(p,{'x':1}); self.assertEqual(data(p),{'x':1})
    result=unittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.loadTestsFromTestCase(Test))
    if not result.wasSuccessful(): raise SystemExit(1)
if __name__=='__main__':
    try:
        if sys.argv[1]=='--self-test': tests()
        elif sys.argv[1]=='--probe': probe(Path(__file__).read_text())
        elif sys.argv[1]=='probe-child': probe_child(sys.argv[2],Path(sys.argv[3]))
        elif sys.argv[1]=='inner': inner(*map(int,sys.argv[2:7]),sys.argv[7:])
        elif sys.argv[1]=='run': raise SystemExit(main_run(Path(sys.argv[2]),int(sys.argv[3]),sys.argv[4:]))
        else: raise RuntimeError('unknown ARG mode')
    except (OSError,ValueError,RuntimeError,subprocess.SubprocessError) as e:
        print('[ARG] '+str(e),file=sys.stderr,flush=True); raise SystemExit(1)
