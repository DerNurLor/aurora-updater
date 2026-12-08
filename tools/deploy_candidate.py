#!/usr/bin/env python3
"""Deploy or roll back a validated Aurora candidate, without sudo or package operations.
Only user-owned source and executable are changed. All external system services and
package transaction scopes must be quiescent before the deployment gate is acquired.
"""
import argparse
import fcntl
import hashlib
import json
import os
import re
import stat
import subprocess
import tempfile
import time
from pathlib import Path

HOME=Path.home()
STATE=Path(os.environ.get('XDG_STATE_HOME') or HOME/'.local/state')/'aurora-updater'
LIVE=HOME/'aurora-updater'
BIN=HOME/'.local/bin/aurora-updater'
REPO=HOME/'aurora-updater-github'
BASE='3e715f471150c337391ac3bcbc881faeb03de93b'
ENGINE='4e322c94ac639c65948c783e2e97df12f5a9698de4dcfb81a6a6fc6e798a76ce'
HELPER='b32fb4abaf3a6cb265e73d2fa41633fc3cfcd11995a708ed5994c0dc152f0567'
# The installed binary/source baselines were independently verified in user reports.
KNOWN={
    '48b3fe2':'1de7ab9b566cec5303adb2bcc6af5890ab3aa32ac98a6470fff884f64657bd5a',
    'f3968a90cdb42963bdc65238e2725836d6ebd0e7':'ca9ec8253e416b3f7a7474f183159724ab2d4f0c4cdeed2a70b9a690c3bb0310',
    BASE:'b8eb0301f2f60e40e86f4238adf82723ecb9be2c64c2f3de500293c23fc475e2',
}
LOCKS=('manual.lock','operation.lock','gui.lock','tray-panel.lock','daemon.lock')
UNITS={'aurora-updater.service','aurora-transaction.scope','aurora-arg.scope','aurora-auth-lifetime.scope'}
BLOCKED={'pacman','paru','yay','makepkg','cc1','cc1plus','rustc','cargo','cargo-c','ninja','cmake','checkupdates','reflector','cachyos-rate-mi'}
REQUESTS=('request-update','request-mirrors','request-auth','request-auth-close','request-check')

def require(value,message):
    if not value: raise RuntimeError(message)

def sha(data): return hashlib.sha256(data).hexdigest()
def regular(path):
    require(path.is_file() and not path.is_symlink(),'Not a regular file: '+str(path))
    return path.read_bytes()

def git(*args):
    return subprocess.check_output(['git','-C',str(REPO),*args],stderr=subprocess.PIPE,timeout=30)

def source_name(name):
    return name in {'Cargo.toml','Cargo.lock','root-helper.sh'} or re.fullmatch(r'src/[A-Za-z0-9_]+\.(?:rs|py)',name) is not None

def tree(commit):
    names=git('ls-tree','-r','--name-only',commit,'--','src','Cargo.toml','Cargo.lock','root-helper.sh').decode().splitlines()
    require(names and all(source_name(n) for n in names),'Unexpected source path in Git')
    result={name:git('cat-file','blob',f'{commit}:{name}') for name in names}
    require({'Cargo.toml','Cargo.lock','root-helper.sh'}<=result.keys(),'Incomplete source tree')
    return result

def source_set():
    require(LIVE.is_dir() and not LIVE.is_symlink() and (LIVE/'src').is_dir() and not (LIVE/'src').is_symlink(),'Invalid live source root')
    return {'Cargo.toml','Cargo.lock','root-helper.sh'}|{str(p.relative_to(LIVE)) for p in (LIVE/'src').iterdir() if p.suffix in ('.rs','.py')}

def identify():
    digest=sha(regular(BIN))
    for commit,h in KNOWN.items():
        if digest!=h: continue
        src=tree(commit)
        require(source_set()==set(src),'Unexpected live source set')
        for name,data in src.items(): require(regular(LIVE/name)==data,'Live source differs: '+name)
        return commit,src
    raise RuntimeError('Installed binary is not one of the previously verified baselines; do not overwrite it')

def units():
    result=subprocess.check_output(['systemctl','--user','list-units','--all','--plain','--no-legend','--no-pager','aurora*'],text=True,timeout=10)
    active=[]
    for row in result.splitlines():
        parts=row.split()
        if parts and parts[0] in UNITS:
            require(len(parts)>=4,'Malformed unit status')
            if parts[2]!='inactive': active.append(parts[0])
    return active

def processes():
    found=[]
    for path in Path('/proc').iterdir():
        if not path.name.isdigit(): continue
        try: name=(path/'comm').read_text().strip()
        except OSError: continue
        if name in BLOCKED or name=='aurora-updater': found.append((path.name,name))
    return found

def check_no_transaction():
    s=json.loads(regular(STATE/'state.json'))
    require(s.get('busy') is False,'Aurora is busy; finish the operation first')
    require(not Path('/var/lib/pacman/db.lck').exists(),'Pacman database is locked')
    require(not any((STATE/name).exists() for name in REQUESTS),'Queued Aurora request exists')
    require(not any(name in BLOCKED for _,name in processes()),'Package/build/check process active')
    require(not any(u in ('aurora-transaction.scope','aurora-arg.scope') for u in units()),'Transaction scope active')

def gate():
    check_no_transaction()
    # Native Quit protocol, not systemctl kill/stop. Pending auth needs user cancellation.
    if units() or any(name=='aurora-updater' for _,name in processes()):
        print('Requesting normal Aurora shutdown; no running transaction will be terminated.',flush=True)
        for name in ('tray-exit','tray-close','tray-panel-close'):
            atomic(STATE/name,b'',0o600)
        end=time.monotonic()+30
        while time.monotonic()<end:
            if not units() and not any(name=='aurora-updater' for _,name in processes()): break
            time.sleep(.25)
        else: raise RuntimeError('Graceful exit not confirmed; close any authorization dialog, then rerun. No files replaced.')
    locks=[]
    try:
        for name in LOCKS:
            fd=os.open(STATE/name,os.O_RDWR|os.O_CREAT|os.O_NOFOLLOW,0o600)
            locks.append(fd)
            require(stat.S_ISREG(os.fstat(fd).st_mode),'Invalid lock: '+name)
            fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
        check_no_transaction()
        require(not units(),'Aurora unit still active')
        require(not processes(),'Aurora or package process still active')
        return locks
    except BaseException:
        for fd in locks: os.close(fd)
        raise

def atomic(path,data,mode):
    require(path.parent.is_dir() and not path.parent.is_symlink(),'Invalid destination directory: '+str(path.parent))
    require(not path.is_symlink(),'Refusing symlink: '+str(path))
    fd,name=tempfile.mkstemp(prefix='.aurora-deploy-',dir=path.parent)
    try:
        with os.fdopen(fd,'wb') as out:
            out.write(data); out.flush(); os.fchmod(out.fileno(),mode); os.fsync(out.fileno())
        os.replace(name,path)
        dfd=os.open(path.parent,os.O_DIRECTORY|os.O_RDONLY)
        try: os.fsync(dfd)
        finally: os.close(dfd)
    finally:
        if os.path.exists(name): os.unlink(name)

def verify_system():
    require(sha(regular(STATE/'engine-v2.py'))==ENGINE,'Engine V2 changed')
    require(sha(regular(Path('/usr/local/libexec/aurora-update')))==HELPER,'Root helper differs from reviewed baseline')

def candidate(release):
    require(release.is_dir() and not release.is_symlink(),'Invalid candidate directory')
    meta=json.loads(regular(release/'candidate.json'))
    commit=meta.get('commit',''); binary=regular(release/'aurora-updater')
    require(re.fullmatch(r'[0-9a-f]{40}',commit) is not None,'Invalid candidate commit')
    require(meta.get('base')==BASE and meta.get('rust_tests',0)>=91 and meta.get('python_tests',0)>=71,'Incomplete validation evidence')
    require(sha(binary)==meta.get('sha256'),'Candidate SHA256 mismatch')
    require(git('rev-parse','refs/heads/develop/v3.5').decode().strip()==commit,'Candidate is not current develop/v3.5')
    subprocess.run(['git','-C',str(REPO),'merge-base','--is-ancestor',BASE,commit],check=True,timeout=20)
    require(sha(git('cat-file','blob',f'{commit}:engine/engine-v2.py'))==ENGINE,'Candidate Engine V2 changed')
    return commit,binary,tree(commit)

def live_path(name): return BIN if name=='@binary' else LIVE/name

def backup_path(backup,name): return backup/'binary'/'aurora-updater' if name=='@binary' else backup/'project'/name

def deploy(release):
    commit,binary,new=candidate(release)
    old_commit,old=identify()
    require(old['root-helper.sh']==new['root-helper.sh'],'Root helper source changed')
    require(set(old)<=set(new),'Candidate removes live sources; explicit migration required')
    verify_system()
    locks=gate()
    try:
        confirmed,old_again=identify(); require(confirmed==old_commit and old_again==old,'Baseline changed during shutdown')
        verify_system()
        old_payload={**old,'@binary':regular(BIN)}; new_payload={**new,'@binary':binary}
        backup=Path(tempfile.mkdtemp(prefix='desktop-v35-',dir=STATE/'backups'))
        modes={}
        for name,data in old_payload.items():
            saved=backup_path(backup,name); saved.parent.mkdir(parents=True,exist_ok=True)
            modes[name]=stat.S_IMODE(live_path(name).stat().st_mode)
            atomic(saved,data,modes[name]); require(regular(saved)==data,'Backup mismatch: '+name)
        manifest={'old_commit':old_commit,'new_commit':commit,'old':{n:sha(v) for n,v in old_payload.items()},'new':{n:sha(v) for n,v in new_payload.items()},'modes':modes}
        atomic(backup/'deployment.json',json.dumps(manifest,indent=2).encode(),0o600)
        print('Backup:',backup,flush=True)
        changed=[]
        try:
            for name,data in new_payload.items():
                if old_payload.get(name)==data: continue
                path=live_path(name)
                if name not in old_payload: require(not path.exists() and not path.is_symlink(),'New source collision: '+name)
                changed.append(name) # include failures after an atomic rename
                atomic(path,data,modes.get(name,0o644))
                require(regular(path)==data,'Deployment mismatch: '+name)
            for name,data in new_payload.items(): require(regular(live_path(name))==data,'Final mismatch: '+name)
            rows=[f'{sha(data)}  {str(BIN) if name=="@binary" else name}\n' for name,data in new_payload.items()]
            atomic(backup/'deployed.sha256',''.join(rows).encode(),0o600)
        except BaseException:
            for name in reversed(changed):
                path=live_path(name)
                if name in old_payload: atomic(path,old_payload[name],modes[name])
                elif path.exists(): path.unlink()
            for name,data in old_payload.items(): require(regular(live_path(name))==data,'Restore mismatch: '+name)
            print('Previous source and binary restored.',flush=True)
            raise
        print('[SUCCESS] Aurora deployed:',commit,'SHA256:',sha(binary))
        print('Rollback backup:',backup)
    finally:
        for fd in locks: os.close(fd)

def rollback(backup):
    require(backup.parent.resolve()==(STATE/'backups').resolve() and backup.name.startswith('desktop-v35-') and not backup.is_symlink(),'Unexpected backup path')
    meta=json.loads(regular(backup/'deployment.json'))
    old,new,modes=meta['old'],meta['new'],meta['modes']
    require(all(source_name(n) or n=='@binary' for n in set(old)|set(new)),'Invalid backup source path')
    require('@binary' in old and '@binary' in new and set(old)<=set(new),'Invalid backup manifest')
    require(meta['old_commit'] in KNOWN and old['@binary']==KNOWN[meta['old_commit']],'Unknown backup baseline')
    require({n:sha(v) for n,v in tree(meta['old_commit']).items()}=={n:h for n,h in old.items() if n!='@binary'},'Backup source mismatch with Git')
    require({n:sha(v) for n,v in tree(meta['new_commit']).items()}=={n:h for n,h in new.items() if n!='@binary'},'Deployed source mismatch with Git')
    data={name:regular(backup_path(backup,name)) for name in old}
    require(all(sha(v)==old[n] for n,v in data.items()),'Backup content mismatch')
    require(set(modes)==set(old) and all(type(m) is int and 0<=m<=0o777 for m in modes.values()),'Invalid backup modes')
    locks=gate()
    try:
        verify_system()
        require(source_set()<=set(new)-{'@binary'},'Unexpected live source files')
        # Recovery may encounter a partially deployed tree after a power loss. Never overwrite unrelated changes.
        for name,h in new.items():
            path=live_path(name)
            if not path.exists(): require(name not in old,'Missing original file: '+name); continue
            require(sha(regular(path)) in {h,old.get(name)},'Unknown live file: '+name)
        for name,value in data.items(): atomic(live_path(name),value,modes[name])
        for name in set(new)-set(old):
            path=live_path(name)
            if path.exists(): path.unlink()
        require(all(regular(live_path(n))==v for n,v in data.items()),'Rollback verification failed')
        print('[SUCCESS] Previous source and binary restored:',meta['old_commit'])
    finally:
        for fd in locks: os.close(fd)

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    group=parser.add_mutually_exclusive_group(required=True); group.add_argument('--deploy',type=Path); group.add_argument('--rollback',type=Path)
    args=parser.parse_args()
    require(os.geteuid()!=0,'Run as normal user')
    require(STATE.is_dir() and not STATE.is_symlink() and (STATE/'backups').is_dir(),'Invalid state directory')
    if args.deploy: deploy(args.deploy.expanduser().absolute())
    else: rollback(args.rollback.expanduser().absolute())
if __name__=='__main__': main()
