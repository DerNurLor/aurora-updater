import contextlib
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

source = Path(sys.argv.pop(1))
spec = importlib.util.spec_from_file_location('lifetime', source)
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)


class LifetimeTests(unittest.TestCase):
    @contextlib.contextmanager
    def pipe(self):
        r,w = os.pipe()
        try: yield m.Protocol(r),w
        finally:
            os.close(r)
            if w is not None:
                try: os.close(w)
                except OSError: pass

    def controller(self, actions=()):
        a, status, protocol, clock = Mock(),Mock(),Mock(),Mock(return_value=100)
        a.sudo.return_value=True
        protocol.next.side_effect=actions
        return m.Controller(a,'/usr/bin/aurora-updater',{'AURORA_AUTH_SESSION':'1'},status,protocol,clock=clock)

    def test_pipe_fragmentation_and_eof(self):
        with self.pipe() as (p,w):
            os.write(w,b'up'); self.assertIsNone(p.next(.01))
            os.write(w,b'date\nmirrors\n'); self.assertEqual(p.next(.01),'update'); self.assertEqual(p.next(.01),'mirrors')
            os.close(w); self.assertEqual(p.next(.01),'close')

    def test_pipe_rejects_bad_action(self):
        with self.pipe() as (p,w):
            os.write(w,b'update --overwrite\n')
            with self.assertRaises(ValueError): p.next(.01)

    def test_pipe_rejects_long_request(self):
        with self.pipe() as (p,w):
            os.write(w,b'a'*65+b'\n'); self.assertIsNone(p.next(.01))
            with self.assertRaises(ValueError): p.next(.01)

    def test_pipe_rejects_truncated_request(self):
        with self.pipe() as (p,w):
            os.write(w,b'mirror'); os.close(w)
            self.assertIsNone(p.next(.01))
            with self.assertRaises(ValueError): p.next(.01)

    def test_fixed_command(self):
        cmd=m.worker_command('/bin/aurora-updater','update')
        self.assertEqual(cmd[-3:],['/bin/aurora-updater','manual','update'])
        self.assertIn('--unit=aurora-transaction.scope',cmd)
        for action in ['sh','update --noconfirm','add-repository','/tmp/p']:
            with self.assertRaises(ValueError): m.worker_command('/bin/aurora-updater',action)
        with self.assertRaises(ValueError): m.worker_command('relative','update')

    def test_two_requests_one_controller(self):
        c=self.controller(['update','mirrors','close'])
        c.job=Mock(side_effect=[1,0])
        with patch.object(m,'emit') as emit:
            self.assertEqual(c.serve(),0)
        self.assertEqual([x.args[0] for x in emit.call_args_list],['READY','RESULT 1','RESULT 0'])
        self.assertEqual([x.args[0] for x in c.job.call_args_list],['update','mirrors'])

    def test_expired_before_job(self):
        c=self.controller(); c.auth.sudo.return_value=False
        with patch.object(m.subprocess,'Popen') as launch:
            self.assertEqual(c.job('update'),125); launch.assert_not_called()
        self.assertFalse(c.healthy)

    def test_expired_idle_ends_without_new_prompt(self):
        c=self.controller([None]); c.clock.return_value=120; c.auth.sudo.return_value=False
        with patch.object(m,'emit'):
            self.assertEqual(c.serve(),125)
        c.auth.sudo.assert_called_once_with(['-n','-v'],timeout=5)

    def test_scope_busy_blocks_job(self):
        c=self.controller()
        with patch.object(m,'idle',return_value=False),patch.object(m.subprocess,'Popen') as launch:
            self.assertEqual(c.job('update'),125); launch.assert_not_called()

    def test_wait_for_descendants_after_worker(self):
        c=self.controller(); child=Mock(); child.wait.return_value=17
        proc=Mock(); proc.__enter__=Mock(return_value=child); proc.__exit__=Mock(return_value=False)
        with patch.object(m,'idle',side_effect=[True,False,True]),patch.object(m.subprocess,'Popen',return_value=proc),patch.object(m.time,'sleep') as sleep:
            self.assertEqual(c.job('mirrors'),17); sleep.assert_called_once_with(m.REFRESH)
        child.kill.assert_not_called(); child.terminate.assert_not_called()

    def test_revocation_during_job_does_not_interrupt(self):
        c=self.controller(); c.auth.sudo.side_effect=[True,False]; c.clock.side_effect=[100,120,120,140,140,160]
        child=Mock(); child.wait.side_effect=[subprocess.TimeoutExpired('worker',1),3]
        proc=Mock(); proc.__enter__=Mock(return_value=child); proc.__exit__=Mock(return_value=False)
        with patch.object(m,'idle',return_value=True),patch.object(m.subprocess,'Popen',return_value=proc):
            self.assertEqual(c.job('update'),3)
        self.assertFalse(c.healthy); child.kill.assert_not_called(); child.terminate.assert_not_called()

    def test_status_uses_current_boot_and_owner(self):
        with tempfile.TemporaryDirectory() as d:
            with patch.object(m,'status_path',return_value=Path(d)/'state.json'):
                status=m.Status(os.getpid()); status.write('ready'); v=json.loads(status.path.read_text())
                self.assertEqual(v['pid'],os.getpid()); self.assertEqual(v['start'],m.proc_identity(os.getpid())); self.assertEqual(v['phase'],'ready')
                status.write('running'); self.assertEqual(json.loads(status.path.read_text())['phase'],'running')
                self.assertEqual(list(Path(d).iterdir()),[status.path]); self.assertEqual(status.path.stat().st_mode & 0o777,0o600)

    def test_real_private_pipe_protocol_with_disposable_worker(self):
        # Execute the real line reader and controller in a separate unprivileged-model process.
        # The executor is replaced by /usr/bin/true: never run package tools or sudo.
        code = '''import importlib.util,sys,types
spec=importlib.util.spec_from_file_location('m',sys.argv[1]); m=importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
m.idle=lambda: True
m.worker_command=lambda exe,action:['/usr/bin/true']
a=types.SimpleNamespace(sudo=lambda *args,**kw:True)
s=types.SimpleNamespace(write=lambda phase:None)
raise SystemExit(m.Controller(a,'/unused',{},s,m.Protocol(sys.stdin.fileno())).serve())'''
        p=subprocess.run([sys.executable,'-I','-S','-c',code,str(source)],input=b'update\nmirrors\nclose\n',capture_output=True,timeout=10)
        self.assertEqual(p.returncode,0,p.stderr); self.assertEqual(p.stdout.splitlines(),[b'READY',b'RESULT 0',b'RESULT 0'])


if __name__=='__main__': unittest.main(verbosity=2)
