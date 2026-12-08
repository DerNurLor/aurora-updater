#!/usr/bin/python3 -I
"""Per-makepkg toolchain environment. Does not source PKGBUILD or change global settings."""
import os
import re
import sys
from pathlib import Path

SYSTEM_PATH = '/usr/bin:/bin'
CLEAR = ('RUSTUP_TOOLCHAIN','RUSTC','RUSTC_WRAPPER','RUSTC_WORKSPACE_WRAPPER','CARGO','CARGO_BUILD_RUSTC','CARGO_BUILD_RUSTC_WRAPPER','CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER','JAVA_HOME','JDK_HOME','CLASSPATH','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS')

def java_version(text, arch):
    # Only exact version constraints; range/provider ambiguity is not guessed.
    # .SRCINFO is data, never shell code. Split packages may have conflicting
    # requirements, in which case makepkg retains system defaults.
    versions = set()
    for line in text.splitlines():
        key, sep, value = line.strip().partition(' = ')
        if not sep or key not in ('makedepends','checkdepends',f'makedepends_{arch}',f'checkdepends_{arch}'):
            continue
        m = re.fullmatch(r'java-environment=([1-9][0-9]{0,2})',value.strip())
        if m: versions.add(int(m[1]))
    return next(iter(versions)) if len(versions)==1 else None

def metadata(cwd, args):
    # Do not accidentally use metadata for a different PKGBUILD selected by -p.
    if any(a=='-p' or a.startswith('--buildscript') or (a.startswith('-p') and not a.startswith('--')) for a in args):
        return ''
    try:
        p=cwd/'.SRCINFO'
        if p.is_symlink() or not p.is_file(): return ''
        with p.open('rb') as f: data=f.read(1024*1024+1)
        return data.decode('utf-8') if len(data)<=1024*1024 else ''
    except (OSError,UnicodeError): return ''

def environment(base, text, arch, jvm=Path('/usr/lib/jvm'), exists=Path.is_file):
    env=dict(base)
    for key in CLEAR: env.pop(key,None)
    env['PATH']=SYSTEM_PATH
    # Keep English build output while preserving Unicode
    # filenames and native encodings in build tools.
    env['LANG']='C.UTF-8'
    env['LC_ALL']='C.UTF-8'
    env['LANGUAGE']='C'
    # Prefer distribution tools; makepkg/PKGBUILD can still intentionally override.
    if exists(Path('/usr/bin/rustc')) and exists(Path('/usr/bin/cargo')):
        env.update(RUSTC='/usr/bin/rustc',CARGO='/usr/bin/cargo',RUSTC_WRAPPER='',RUSTC_WORKSPACE_WRAPPER='')
    version=java_version(text,arch)
    if version is not None:
        home=jvm/f'java-{version}-openjdk'
        if exists(home/'bin/java') and exists(home/'bin/javac'):
            env['JAVA_HOME']=str(home)
            env['PATH']=str(home/'bin')+':'+SYSTEM_PATH
    return env

def main():
    if os.geteuid()==0:
        print('[BUILD-ENV] Refusing root makepkg',file=sys.stderr); return 125
    args=sys.argv[1:]
    text=metadata(Path.cwd(),args)
    env=environment(os.environ,text,os.uname().machine)
    if not any(a in ('--printsrcinfo','--packagelist','--version','--help','-h','-V') for a in args):
        print('[BUILD-ENV] system PATH; Java='+env.get('JAVA_HOME','distribution default'),file=sys.stderr,flush=True)
    os.execve('/usr/bin/makepkg',['/usr/bin/makepkg',*args],env)
    return 125

if __name__=='__main__': sys.exit(main())
