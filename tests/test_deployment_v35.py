import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
ROOT=Path(__file__).resolve().parents[1]
spec=importlib.util.spec_from_file_location('deploy_candidate',ROOT/'tools/deploy_candidate.py'); d=importlib.util.module_from_spec(spec); spec.loader.exec_module(d)
class DeploymentTests(unittest.TestCase):
    def test_source_names(self):
        for name in ('Cargo.toml','Cargo.lock','root-helper.sh','src/runtime.rs','src/build_env.py'): self.assertTrue(d.source_name(name))
        for name in ('../etc/passwd','src/../../x.py','src/sub/x.rs','/tmp/x.rs','src/a.sh'): self.assertFalse(d.source_name(name))
    def test_atomic_write(self):
        with tempfile.TemporaryDirectory() as t:
            p=Path(t)/'app'; d.atomic(p,b'old',0o600); d.atomic(p,b'new',0o755)
            self.assertEqual(p.read_bytes(),b'new'); self.assertEqual(p.stat().st_mode&0o777,0o755)
    def test_symlink_not_overwritten(self):
        with tempfile.TemporaryDirectory() as t:
            p=Path(t)/'real'; p.write_bytes(b'old'); s=Path(t)/'link'; s.symlink_to(p)
            with self.assertRaises(RuntimeError): d.atomic(s,b'new',0o600)
            self.assertEqual(p.read_bytes(),b'old'); self.assertTrue(s.is_symlink())
    def test_busy_refuses_before_shutdown(self):
        with tempfile.TemporaryDirectory() as t:
            p=Path(t); (p/'state.json').write_text('{"busy":true}')
            with patch.object(d,'STATE',p):
                with self.assertRaisesRegex(RuntimeError,'busy'): d.gate()
            self.assertFalse((p/'tray-exit').exists())
    def test_invalid_state_refuses(self):
        with tempfile.TemporaryDirectory() as t:
            p=Path(t); (p/'state.json').write_text('{}')
            with patch.object(d,'STATE',p):
                with self.assertRaisesRegex(RuntimeError,'busy'): d.gate()
    def fixture(self,tmp):
        root=Path(tmp); live=root/'live'; state=root/'state'; binary=root/'bin'/'aurora-updater'
        (live/'src').mkdir(parents=True); (state/'backups').mkdir(parents=True); binary.parent.mkdir()
        old={'Cargo.toml':b'toml','Cargo.lock':b'lock','root-helper.sh':b'helper','src/base.rs':b'old'}
        new={**old,'src/base.rs':b'new','src/new.rs':b'added'}
        for n,v in old.items(): (live/n).write_bytes(v)
        binary.write_bytes(b'old binary')
        return live,state,binary,old,new
    def test_deploy_and_rollback(self):
        with tempfile.TemporaryDirectory() as t:
            live,state,binary,old,new=self.fixture(t)
            with patch.multiple(d,LIVE=live,STATE=state,BIN=binary,KNOWN={'old':d.sha(b'old binary')}), patch.object(d,'candidate',return_value=('new',b'new binary',new)),patch.object(d,'identify',return_value=('old',old)),patch.object(d,'verify_system'),patch.object(d,'gate',return_value=[]),patch.object(d,'tree',side_effect=lambda c:old if c=='old' else new):
                d.deploy(Path(t)); self.assertEqual(binary.read_bytes(),b'new binary'); self.assertEqual((live/'src/new.rs').read_bytes(),b'added')
                backup=next((state/'backups').iterdir()); d.rollback(backup)
                self.assertEqual(binary.read_bytes(),b'old binary'); self.assertEqual((live/'src/base.rs').read_bytes(),b'old'); self.assertFalse((live/'src/new.rs').exists())
    def test_restore_on_deployment_failure(self):
        with tempfile.TemporaryDirectory() as t:
            live,state,binary,old,new=self.fixture(t); real=d.atomic
            def fail(path,data,mode):
                if path==binary and data==b'new binary': raise OSError('simulated write failure')
                return real(path,data,mode)
            with patch.multiple(d,LIVE=live,STATE=state,BIN=binary), patch.object(d,'candidate',return_value=('new',b'new binary',new)),patch.object(d,'identify',return_value=('old',old)),patch.object(d,'verify_system'),patch.object(d,'gate',return_value=[]),patch.object(d,'atomic',side_effect=fail):
                with self.assertRaises(OSError): d.deploy(Path(t))
                self.assertEqual(binary.read_bytes(),b'old binary'); self.assertEqual((live/'src/base.rs').read_bytes(),b'old'); self.assertFalse((live/'src/new.rs').exists())
if __name__=='__main__': unittest.main(verbosity=2)
