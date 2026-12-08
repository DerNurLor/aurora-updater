import importlib.util
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT=Path(__file__).resolve().parents[1]
def load(name,path):
    spec=importlib.util.spec_from_file_location(name,path); module=importlib.util.module_from_spec(spec); spec.loader.exec_module(module); return module
b=load('build_env',ROOT/'src/build_env.py')
p=load('profile_runtime',ROOT/'tools/profile_runtime.py')
g=load('pgp_review',ROOT/'tools/pgp_review.py')
class Tests(unittest.TestCase):
    def test_java_exact(self):
        self.assertEqual(b.java_version('makedepends = java-environment=25','x86_64'),25)
        self.assertEqual(b.java_version('checkdepends_x86_64 = java-environment=21','x86_64'),21)
    def test_ambiguous_java_not_guessed(self):
        self.assertIsNone(b.java_version('makedepends = java-environment=25\nmakedepends = java-environment=21','x86_64'))
        self.assertIsNone(b.java_version('makedepends = java-environment>=25','x86_64'))
        self.assertIsNone(b.java_version('depends = java-runtime=25','x86_64'))
    def test_other_arch_ignored(self):
        self.assertIsNone(b.java_version('makedepends_aarch64 = java-environment=25','x86_64'))
    def test_scoped_environment(self):
        env={'PATH':'/home/example/.cargo/bin:/usr/bin','RUSTUP_TOOLCHAIN':'nightly','RUSTC':'bad','JAVA_HOME':'bad','SUDO_ASKPASS':'/usr/bin/false','MAKEFLAGS':'-j3','GNUPGHOME':'/home/example/.gnupg'}
        result=b.environment(env,'makedepends = java-environment=25','x86_64',exists=lambda _:True)
        self.assertEqual(result['RUSTC'],'/usr/bin/rustc'); self.assertEqual(result['CARGO'],'/usr/bin/cargo'); self.assertEqual(result['JAVA_HOME'],'/usr/lib/jvm/java-25-openjdk')
        self.assertNotIn('RUSTUP_TOOLCHAIN',result); self.assertEqual(result['SUDO_ASKPASS'],env['SUDO_ASKPASS']); self.assertEqual(result['MAKEFLAGS'],'-j3'); self.assertEqual(result['GNUPGHOME'],env['GNUPGHOME']); self.assertEqual(env['RUSTC'],'bad')
    def test_missing_java_no_invention(self):
        result=b.environment({'JAVA_HOME':'bad'},'makedepends = java-environment=25','x86_64',exists=lambda _:False)
        self.assertNotIn('JAVA_HOME',result); self.assertNotIn('RUSTC',result); self.assertEqual(result['PATH'],b.SYSTEM_PATH)
    def test_metadata_bounded(self):
        with tempfile.TemporaryDirectory() as d:
            d=Path(d); f=d/'.SRCINFO'; f.write_text('makedepends = java-environment=25')
            self.assertTrue(b.metadata(d,[])); self.assertEqual(b.metadata(d,['-p','other']),'')
            f.write_bytes(b'a'*(1024*1024+1)); self.assertEqual(b.metadata(d,[]),'')
    def test_metadata_no_symlink(self):
        with tempfile.TemporaryDirectory() as d:
            d=Path(d); (d/'other').write_text('x'); (d/'.SRCINFO').symlink_to('other'); self.assertEqual(b.metadata(d,[]),'')
    def test_profile_groups(self):
        self.assertEqual(p.group('0::/user/aurora-arg.scope','/usr/bin/rustc'),'workers')
        self.assertEqual(p.group('0::/user/aurora-auth-lifetime.scope','/usr/bin/python3'),'runtime')
        self.assertEqual(p.group('0::/user/app.scope','/home/x/.local/bin/aurora-updater'),'runtime')
        self.assertIsNone(p.group('0::/user/other-aurora-arg.scope','/usr/bin/rustc'))
    def test_profile_pid_reuse_missing(self):
        a={(1,'old'):('runtime','aurora',100),(2,'s'):('runtime','daemon',100)}
        z={(1,'new'):('runtime','aurora',200),(2,'s'):('runtime','daemon',100+p.HZ)}
        r=p.summarize(a,z,10,lambda pid:10 if pid==2 else None)['runtime']
        self.assertEqual(r['observed_cpu_percent_one_core'],10); self.assertEqual(r['memory_unavailable'],1); self.assertEqual(r['cpu_unavailable'],1); self.assertEqual(r['departed_processes'],1)
    def test_fingerprint_full_only(self):
        self.assertEqual(g.fingerprint('a'*40),'A'*40)
        for v in ('1234567890ABCDEF','zz'*20,'--key'):
            with self.assertRaises(ValueError): g.fingerprint(v)
    def test_key_parser_only_primary(self):
        f='A'*40; s='B'*40
        text='pub:-:::::::::\nfpr:::::::::'+f+':\nsub:-:::::::::\nfpr:::::::::'+s+':\n'
        self.assertEqual(g.parse_records(text),[(f,'-')])
    def test_reject_secret(self):
        with self.assertRaises(ValueError): g.parse_records('sec:-:::::::::')
if __name__=='__main__': unittest.main(verbosity=2)
