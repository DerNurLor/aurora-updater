#!/usr/bin/env python3
"""Read-only package planner. Never commits a libalpm transaction."""
import argparse
import ctypes as C
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from collections import defaultdict
from pathlib import Path

NAME = re.compile(r"[A-Za-z0-9@._+][A-Za-z0-9@._+-]*\Z")
DEP = re.compile(r"([A-Za-z0-9@._+][A-Za-z0-9@._+-]*)(?:(>=|<=|=|>|<)([^\s]+))?\Z")
MISSING = re.compile(r"error: missing '([^']+)' dependency for '([^']+)'\Z")
MAX_PACKAGES = 1024
RPC = "https://aur.archlinux.org/rpc/v5/info"

class EngineError(Exception):
    pass

def require(value, message):
    if not value:
        raise EngineError(message)
    return value

def dep_parts(value):
    m = DEP.fullmatch(value)
    require(m, f"Unrecognized dependency expression: {value!r}")
    return m.groups()

def valid_name(value):
    return isinstance(value, str) and len(value) <= 150 and NAME.fullmatch(value) is not None

def command(args, timeout=45):
    try:
        return subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True,
                              text=True, errors='strict', timeout=timeout,
                              env={**os.environ, 'LC_ALL':'C'})
    except (OSError, UnicodeError, subprocess.TimeoutExpired) as e:
        raise EngineError(f"{args[0]}: {e}") from e

class Alpm:
    def __init__(self):
        self.lib = C.CDLL('/usr/lib/libalpm.so')
        p, s, i = C.c_void_p, C.c_char_p, C.c_int
        self.init = self.fn('alpm_initialize',p,s,s,C.POINTER(i))
        self.release = self.fn('alpm_release',i,p)
        self.errno = self.fn('alpm_errno',i,p)
        self.strerror = self.fn('alpm_strerror',s,i)
        self.localdb = self.fn('alpm_get_localdb',p,p)
        self.valid = self.fn('alpm_db_get_valid',i,p)
        self.cache = self.fn('alpm_db_get_pkgcache',p,p)
        self.getpkg = self.fn('alpm_db_get_pkg',p,p,s)
        self.register = self.fn('alpm_register_syncdb',p,p,s,i)
        self.version = self.fn('alpm_pkg_vercmp',i,s,s)
        self.find = self.fn('alpm_find_satisfier',p,p,s)
        self.depstr = self.fn('alpm_dep_compute_string',p,p)
        self.next = self.fn('alpm_list_next',p,p)
        self.libc = C.CDLL(None)
        self.libc.free.argtypes = [p]
        self.libc.free.restype = None
        self.getters = {key:self.fn('alpm_pkg_get_'+key, s,p) for key in ('name','version','arch')}
        self.lists = {key:self.fn('alpm_pkg_get_'+key,p,p) for key in ('depends','provides','conflicts','replaces')}
        # Respect pacman's configured root and database path; do not assume alternate roots are safe.
        root = command(['/usr/bin/pacman-conf','RootDir'])
        db = command(['/usr/bin/pacman-conf','DBPath'])
        require(root.returncode == db.returncode == 0, 'Cannot read pacman configuration')
        require(root.stdout.strip() == '/', 'Alternate pacman roots are not supported')
        path = db.stdout.strip()
        require(path == '/var/lib/pacman/' or path == '/var/lib/pacman', 'Alternate pacman DBPath is not supported')
        self.dbpath = Path(path)
        require((self.dbpath/'local').is_dir(), 'Local package database missing')
        arches=command(['/usr/bin/pacman-conf','Architecture'])
        require(arches.returncode==0 and arches.stdout.strip(),'Cannot read configured architectures')
        self.arches=set(arches.stdout.split())|{'any'}
        self.assert_unlocked()
        error = i()
        self.handle = self.init(b'/',os.fsencode(path),C.byref(error))
        require(self.handle, f'libalpm initialization failed: {self.strerror(error.value)!r}')
        self.repos = {}
    def fn(self,name,restype,*args):
        f = getattr(self.lib,name); f.restype=restype; f.argtypes=list(args); return f
    def close(self):
        if self.handle:
            self.release(self.handle); self.handle=None
    def assert_unlocked(self):
        require(not (self.dbpath/'db.lck').exists(), 'Pacman database is locked')
    def error(self):
        return self.strerror(self.errno(self.handle)).decode('utf-8','replace')
    def walk(self, ptr):
        while ptr:
            # alpm_list_t publicly exposes data as its first member.
            yield C.cast(ptr,C.POINTER(C.c_void_p)).contents.value
            ptr=self.next(ptr)
    def deps(self,ptr):
        out=[]
        for item in self.walk(ptr):
            value=self.depstr(item)
            require(value,'libalpm dependency conversion failed')
            try: out.append(C.string_at(value).decode())
            finally: self.libc.free(value)
        return sorted(set(out))
    def package(self,ptr,source):
        result={key:(fn(ptr) or b'').decode() for key,fn in self.getters.items()}
        require(valid_name(result['name']) and result['version'],'Invalid libalpm package record')
        result.update({key:self.deps(fn(ptr)) for key,fn in self.lists.items()})
        result.update(source=source,make=[],check=[])
        return result
    def installed(self):
        self.assert_unlocked()
        db=self.localdb(self.handle)
        require(db and self.valid(db)==0, f'Invalid local database: {self.error()}')
        cache=self.cache(db)
        require(cache, f'Cannot read local package cache: {self.error()}')
        packages=[self.package(p,'installed') for p in self.walk(cache)]
        # Independent native missing-dependency check, cached per expression.
        missing=set(); memo={}
        for p in packages:
            for dep in p['depends']:
                if dep not in memo: memo[dep]=bool(self.find(cache,dep.encode()))
                if not memo[dep]: missing.add((p['name'],dep))
        self.assert_unlocked()
        return packages,missing
    def repository(self,repo,name):
        require(valid_name(repo) and valid_name(name),'Invalid repository target')
        if repo not in self.repos:
            # This handle is read-only. Signature policy here affects only reading
            # sync metadata; no packages are downloaded or installed by this helper.
            db=self.register(self.handle,repo.encode(),0)
            require(db and self.valid(db)==0,f'Cannot open sync database {repo}: {self.error()}')
            self.repos[repo]=db
        p=self.getpkg(self.repos[repo],name.encode())
        require(p,f'Repository metadata missing: {repo}/{name}')
        record=self.package(p,repo)
        require(record['arch'] in self.arches or ('auto' in self.arches and record['arch']==os.uname().machine),f'Architecture mismatch: {repo}/{name}: {record["arch"]}')
        return record
    def compare(self,a,b): return self.version(a.encode(),b.encode())

class Index:
    def __init__(self,packages,cmp):
        self.cmp=cmp; self.by_name={}; self.by_cap=defaultdict(list)
        for p in packages:
            require(p['name'] not in self.by_name,f"Duplicate package: {p['name']}")
            self.by_name[p['name']]=p
            self.by_cap[p['name']].append((p,p['version']))
            for cap in p['provides']:
                name,op,version=dep_parts(cap)
                # libalpm versioned provisions must be exact; unversioned
                # provisions do not satisfy a versioned requirement.
                require(op in (None,'='),f'Unexpected provision: {cap}')
                self.by_cap[name].append((p,version))
        self.memo={}
    def providers(self,dep):
        if dep in self.memo:return self.memo[dep]
        name,op,version=dep_parts(dep); result={}
        for pkg,v in self.by_cap.get(name,[]):
            if op:
                if v is None:continue
                c=self.cmp(v,version)
                if not {'=':c==0,'>':c>0,'<':c<0,'>=':c>=0,'<=':c<=0}[op]:continue
            result[pkg['name']]=pkg
        self.memo[dep]=sorted(result)
        return self.memo[dep]
    def missing(self):
        return {(p['name'],d) for p in self.by_name.values() for d in p['depends'] if not self.providers(d)}

def digest(packages):
    payload=json.dumps(sorted(packages,key=lambda p:p['name']),sort_keys=True,separators=(',',':'),ensure_ascii=False)
    return hashlib.sha256(payload.encode()).hexdigest()

def snapshot(alpm):
    packages,native=alpm.installed()
    model=Index(packages,alpm.compare).missing()
    require(native==model,'Native libalpm and projected dependency model disagree; refusing to guess')
    result=command(['/usr/bin/pacman','-Dk'],60)
    reported=set(); unexpected=[]
    for line in (result.stdout+'\n'+result.stderr).splitlines():
        line=line.strip()
        if not line:continue
        match=MISSING.fullmatch(line)
        if match: reported.add((match[2],match[1]))
        elif result.returncode!=0 or line.lower().startswith(('error:','warning:')):unexpected.append(line)
    require(not unexpected,'Database integrity error: '+'; '.join(unexpected))
    require((result.returncode==0 and not native and not reported) or (0<result.returncode<124 and bool(native) and native==reported),
            f'Unrecognized database check result (exit {result.returncode}, native={sorted(native)}, reported={sorted(reported)})')
    alpm.assert_unlocked()
    return {'fingerprint':digest(packages),'issues':[list(x) for x in sorted(native)],'packages':packages}

def rpc(names):
    result={}
    for start in range(0,len(names),25):
        chunk=names[start:start+25]; errors=[]
        for attempt,transport in enumerate(([],['-4','--http1.1'],['-4','--http1.1'])):
            args=['/usr/bin/curl','-q','--fail','--silent','--show-error','--connect-timeout','4','--max-time','12','--max-filesize','2097152','--proto','=https','--get',*transport]
            for name in chunk: args+=['--data-urlencode',f'arg[]={name}']
            args+=[RPC]
            try:
                p=command(args,15)
                require(p.returncode==0,p.stderr.strip() or f'curl exit {p.returncode}')
                data=json.loads(p.stdout)
                rows=data.get('results')
                require(data.get('version')==5 and data.get('type')=='multiinfo' and isinstance(rows,list) and data.get('resultcount')==len(rows),'Invalid AUR RPC response')
                require(sorted(x['Name'] for x in rows)==sorted(chunk),'Incomplete or unexpected AUR metadata')
                result.update({x['Name']:x for x in rows});break
            except (EngineError,ValueError,TypeError,KeyError) as e:
                errors.append(str(e))
                if attempt<2:time.sleep(2+attempt*3)
        else: raise EngineError('AUR metadata query failed: '+'; '.join(errors))
    return result

def aur_record(value):
    p={'name':value['Name'],'version':value['Version'],'arch':'unknown','source':'AUR'}
    require(valid_name(p['name']) and isinstance(p['version'],str) and p['version'],'Invalid AUR metadata')
    for key,remote in [('depends','Depends'),('provides','Provides'),('conflicts','Conflicts'),('replaces','Replaces'),('make','MakeDepends'),('check','CheckDepends')]:
        data=value.get(remote) or []
        require(isinstance(data,list) and all(isinstance(s,str) for s in data),f'Invalid {remote} for {p["name"]}')
        for dep in data:dep_parts(dep)
        p[key]=sorted(set(data))
    return p

def parse_plan(lines):
    aur={};repo={}
    for line in lines:
        f=line.split()
        require(len(f)==4 and f[0] in ('AUR','REPO','INSTALL') and f[1] in ('TARGET','DEP','MAKE') and all(valid_name(x) for x in f[2:]), f'Unsupported plan record: {line}')
        table=aur if f[0]=='AUR' else repo
        key=f[3]; identity=f[2]
        if key in table:require(table[key][0]==identity,f'Ambiguous package source: {key}')
        old=table.get(key,(identity,set()))
        table[key]=(identity,old[1]|{f[1]})
    require(not set(aur)&set(repo),'Ambiguous AUR/repository package')
    require(len(aur)+len(repo)<=MAX_PACKAGES,'Plan exceeds package limit')
    return aur,repo

def simulate(installed,planned,cmp,baseline):
    before=Index(installed,cmp)
    changes={p['name']:p for p in planned}
    require(len(changes)==len(planned),'Duplicate planned package')
    after=Index([p for p in installed if p['name'] not in changes]+planned,cmp)
    old=set(tuple(x) for x in baseline)
    require(before.missing()==old,'Baseline dependency snapshot changed')
    future=after.missing(); errors=[]
    for pkg,dep in sorted(future-old):errors.append(f'New unsatisfied runtime dependency: {pkg}: {dep}')
    # Reject touching any still-broken package or any provider of the capability
    # involved in a pre-existing issue, unless that issue is resolved.
    for pkg,dep in sorted(future&old):
        cap=dep_parts(dep)[0]
        involved={pkg}|{p['name'] for p,v in before.by_cap.get(cap,[])}|{p['name'] for p,v in after.by_cap.get(cap,[])}
        if involved&changes.keys():errors.append(f'Existing dependency issue affected by plan: {pkg}: {dep}; affected: {", ".join(sorted(involved&changes.keys()))}')
    edges=[]; conflicts=set(); replacements=set()
    for p in after.by_name.values():
        for dep in p['conflicts']:
            for other in after.providers(dep):
                if other!=p['name'] and (p['name'] in changes or other in changes):
                    conflicts.add((p['name'],other,dep))
        if p['name'] not in changes:continue
        for dep in p['replaces']:
            for other in before.providers(dep):
                if other!=p['name']:replacements.add((p['name'],other,dep))
        for kind,key in [('runtime','depends'),('build','make'),('check','check')]:
            for dep in p[key]:
                choices=after.providers(dep); existing=before.providers(dep)
                # Installed provider first, only when still valid in projected state.
                choices=sorted(choices,key=lambda x:(x not in existing,x!=dep_parts(dep)[0],x))
                if not choices:errors.append(f'Unresolved {kind} dependency: {p["name"]}: {dep}')
                edges.append({'from':p['name'],'kind':kind,'dependency':dep,'installed':existing,'projected':choices,'preferred':choices[0] if choices else None})
    for a,b,d in sorted(conflicts):errors.append(f'Projected conflict: {a} / {b} ({d})')
    for a,b,d in sorted(replacements):errors.append(f'Potential replacement requires explicit review: {a} / {b} ({d})')
    return {'nodes':planned,'edges':edges,'existing_issues':[list(x) for x in sorted(old)],'projected_issues':[list(x) for x in sorted(future)],'resolved_issues':[list(x) for x in sorted(old-future)],'errors':sorted(set(errors)),'approved':not errors,'model':'metadata overlay; build dependencies conservatively treated as host-installed; not a built-artifact transaction simulation'}

def main():
    ap=argparse.ArgumentParser();ap.add_argument('action',choices=['snapshot','simulate','verify']);ap.add_argument('--baseline',type=Path);ap.add_argument('--plan',type=Path);ap.add_argument('--output',type=Path,required=True);a=ap.parse_args()
    alpm=Alpm()
    try:
        current=snapshot(alpm)
        if a.action=='snapshot':result=current
        else:
            baseline=json.loads(a.baseline.read_text())
            if a.action=='verify':
                old=set(map(tuple,baseline['issues'])); now=set(map(tuple,current['issues']))
                report=json.loads(a.plan.read_text())
                versions={p['name']:p['version'] for p in current['packages']}
                expected=report['expected_versions']; accepted=report['accepted']
                confirmed=[n for n in accepted if n in versions and n in expected and alpm.compare(versions[n],expected[n])==0]
                result={'new_issues':[list(x) for x in sorted(now-old)],'remaining_issues':[list(x) for x in sorted(now&old)],'resolved_issues':[list(x) for x in sorted(old-now)],'confirmed':confirmed,'pending':[n for n in accepted if n not in confirmed],'approved':not(now-old)}
            else:
                require(current['fingerprint']==baseline['fingerprint'],'Installed packages changed during planning; retry')
                report=json.loads(a.plan.read_text()); aur,repo=parse_plan(report['final_plan'])
                require(set(report['accepted'])<=set(aur),'Requested package missing from final plan')
                values=rpc(sorted(aur)); planned=[aur_record(values[n]) for n in sorted(aur)]
                expected=report.get('expected_versions',{})
                for p in planned:
                    if p['name'] in expected:require(alpm.compare(p['version'],expected[p['name']])==0,f'AUR version changed for {p["name"]}; retry')
                planned.extend(alpm.repository(repo[n][0],n) for n in sorted(repo))
                result=simulate(current['packages'],planned,alpm.compare,current['issues'])
                # Verify database did not change while retrieving metadata.
                fresh=Alpm()
                try:end=snapshot(fresh)
                finally:fresh.close()
                require(end['fingerprint']==current['fingerprint'],'Installed packages changed during simulation; retry')
        tmp=a.output.with_name(a.output.name+'.tmp-'+str(os.getpid()))
        try:
            fd=os.open(tmp,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
            with os.fdopen(fd,'w') as f:json.dump(result,f,ensure_ascii=False,indent=2);f.write('\n')
            os.replace(tmp,a.output)
        finally:
            if tmp.exists():tmp.unlink()
    finally:alpm.close()

if __name__=='__main__':
    try:main()
    except (EngineError,OSError,ValueError,KeyError,TypeError) as e:
        print(f'Engine V2: {e}',file=sys.stderr);sys.exit(1)
