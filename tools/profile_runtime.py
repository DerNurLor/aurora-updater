#!/usr/bin/env python3
"""On-demand PSS/CPU sampling for Aurora; no background profiler, no sudo."""
import argparse
import json
import os
import time
from pathlib import Path

HZ=os.sysconf('SC_CLK_TCK')
WORKERS=('aurora-arg.scope','aurora-transaction.scope')
RUNTIME=('aurora-updater.service','aurora-auth-lifetime.scope')

def group(cgroup,exe):
    units=set(cgroup.replace('\n','/').split('/'))
    if any(n in units for n in WORKERS): return 'workers'
    if any(n in units for n in RUNTIME): return 'runtime'
    if exe and Path(exe).name=='aurora-updater': return 'runtime'
    return None

def snapshot(proc=Path('/proc')):
    result={}
    for path in proc.iterdir():
        if not path.name.isdigit(): continue
        try:
            raw=(path/'stat').read_text(); end=raw.rfind(')'); fields=raw[end+2:].split()
            try: exe=os.readlink(path/'exe')
            except OSError: exe=''
            kind=group((path/'cgroup').read_text(),exe)
            if kind is None: continue
            result[(int(path.name),fields[19])]=(kind,raw[raw.index('(')+1:end],int(fields[11])+int(fields[12]))
        except (OSError,ValueError,IndexError): continue
    return result

def pss(pid):
    try:
        for line in Path(f'/proc/{pid}/smaps_rollup').read_text().splitlines():
            if line.startswith('Pss:'): return int(line.split()[1])/1024
    except (OSError,ValueError,IndexError): pass
    return None

def summarize(before,after,elapsed,read_pss=pss):
    report={}
    for kind in ('runtime','workers'):
        rows=[]; total=cpu=0.0; memory_missing=cpu_missing=0
        for key,(group_name,name,ticks) in sorted(after.items()):
            if group_name!=kind: continue
            mem=read_pss(key[0]); prev=before.get(key)
            usage=(ticks-prev[2])/HZ/elapsed*100 if prev and prev[0]==kind and ticks>=prev[2] else None
            if mem is None: memory_missing+=1
            else: total+=mem
            if usage is None: cpu_missing+=1
            else: cpu+=usage
            rows.append({'pid':key[0],'name':name,'pss_mib':mem,'cpu_percent_one_core':usage})
        departed=sum(1 for k,v in before.items() if v[0]==kind and k not in after)
        report[kind]={'observed_pss_mib':round(total,3),'observed_cpu_percent_one_core':round(cpu,4),
                      'memory_unavailable':memory_missing,'cpu_unavailable':cpu_missing,'departed_processes':departed,'processes':rows}
    return report

def main():
    parser=argparse.ArgumentParser(description=__doc__); parser.add_argument('--seconds',type=int,default=30); args=parser.parse_args()
    if not 5<=args.seconds<=300: parser.error('seconds must be 5–300')
    a=snapshot(); t=time.monotonic(); time.sleep(args.seconds); b=snapshot(); elapsed=time.monotonic()-t
    r=summarize(a,b,elapsed); print(json.dumps({'sample_seconds':round(elapsed,3),'groups':r,
        'limitations':'PSS excludes inaccessible allocations/GPU; CPU excludes processes that start and exit between snapshots. Runtime includes daemon scan children. Workers measured separately.'},indent=2))
    rt=r['runtime']
    if not rt['processes']: print('BUDGET: NOT MEASURABLE (Aurora not running)')
    elif rt['memory_unavailable']: print('BUDGET: INCOMPLETE (unreadable PSS)')
    else: print('BUDGET: '+('observed within 100 MiB' if rt['observed_pss_mib']<=100 else 'observed exceeds 100 MiB'))

if __name__=='__main__': main()
