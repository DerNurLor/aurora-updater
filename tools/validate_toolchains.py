#!/usr/bin/env python3
"""Read-only toolchain diagnostics; builds disposable Rust metadata only."""
import argparse
import os
import subprocess
import tempfile
from pathlib import Path

def run(cmd,env):
    p=subprocess.run(cmd,env=env,stdin=subprocess.DEVNULL,capture_output=True,text=True,timeout=25)
    print('$',' '.join(cmd)); print((p.stdout+p.stderr).strip()[:3000]); return p.returncode==0

def main():
    parser=argparse.ArgumentParser(description=__doc__); parser.add_argument('--require-i686',action='store_true'); a=parser.parse_args()
    env={'HOME':str(Path.home()),'PATH':'/usr/bin:/bin','LC_ALL':'C'}
    if not Path('/usr/bin/rustc').is_file(): raise SystemExit('Distribution rustc missing')
    ok=run(['/usr/bin/rustc','-vV'],env)
    with tempfile.TemporaryDirectory(prefix='aurora-rust-probe-') as tmp:
        p=Path(tmp); source=p/'probe.rs'; source.write_text('pub fn probe() -> u32 { 42 }\n')
        cmd=['/usr/bin/rustc','--crate-type=lib','--emit=metadata',str(source)]
        native=run(cmd+['-o',str(p/'native.rmeta')],env)
        i686=run(cmd+['--target=i686-unknown-linux-gnu','-o',str(p/'i686.rmeta')],env)
    for home in sorted(Path('/usr/lib/jvm').glob('java-*-openjdk')):
        if (home/'bin/java').is_file(): run([str(home/'bin/java'),'-version'],env)
    print('Native Rust:',native,'i686 Rust:',i686)
    if not ok or not native or (a.require_i686 and not i686): raise SystemExit(1)

if __name__=='__main__': main()
