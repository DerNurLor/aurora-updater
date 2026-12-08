import importlib.util, os, sys, subprocess, unittest
from unittest.mock import patch, Mock
spec=importlib.util.spec_from_file_location('auth',sys.argv.pop(1)); a=importlib.util.module_from_spec(spec); spec.loader.exec_module(a)
class Tests(unittest.TestCase):
    def test_tty(self):
        def f():
            with open('/dev/tty','rb',buffering=0) as tty:
                return 0 if os.isatty(tty.fileno()) and os.getsid(0)==os.getpid() else 9
        self.assertEqual(a.private_tty(f),0)
    def test_nested_tty(self):
        self.assertEqual(a.private_tty(lambda:a.private_tty(lambda:23)),23)
    def test_exit(self): self.assertEqual(a.private_tty(lambda:42),42)
    def test_invalid_setup(self):
        with patch.object(a.os,'setsid',side_effect=OSError): self.assertEqual(a.private_tty(lambda:0),125)
    def scenario(self, other, results, nested=True):
        from contextlib import ExitStack
        stack=ExitStack(); self.addCleanup(stack.close)
        stack.enter_context(patch.object(a.os,'geteuid',return_value=1000))
        stack.enter_context(patch.dict(a.os.environ,{'DISPLAY':':0'}))
        stack.enter_context(patch.object(a,'askpass',return_value='/usr/bin/ksshaskpass'))
        stack.enter_context(patch.object(a,'other_session_authorized',side_effect=other))
        s=stack.enter_context(patch.object(a,'sudo',side_effect=results))
        stack.enter_context(patch.object(a,'nested_probe',return_value=nested))
        w=stack.enter_context(patch.object(a,'run_worker',return_value=17))
        return s,w
    def test_cancel(self):
        s,w=self.scenario([False],[False,False]); self.assertEqual(a.session(['worker']),1); w.assert_not_called()
    def test_existing_shared(self):
        s,w=self.scenario([True],[])
        with self.assertRaises(RuntimeError): a.session(['worker'])
        s.assert_not_called(); w.assert_not_called()
    def test_new_shared(self):
        s,w=self.scenario([False,True],[False,True,True,True])
        with self.assertRaises(RuntimeError): a.session(['worker'])
        self.assertEqual(s.call_args.args[0],['-k']); w.assert_not_called()
    def test_scope_failed(self):
        s,w=self.scenario([False,False],[False,True,True,True,True],False)
        with self.assertRaises(RuntimeError): a.session(['worker'])
        self.assertEqual(s.call_args.args[0],['-k']); w.assert_not_called()
    def test_success(self):
        s,w=self.scenario([False,False],[False,True,True,True,True]); self.assertEqual(a.session(['worker']),17)
        self.assertEqual(w.call_args.args[1][a.MARKER],'1'); self.assertEqual(w.call_args.args[1]['SUDO_ASKPASS'],'/usr/bin/false'); self.assertEqual(s.call_args.args[0],['-k'])
    def test_refresh_failure(self):
        worker=Mock(); worker.wait.side_effect=[subprocess.TimeoutExpired('worker',1),subprocess.TimeoutExpired('worker',1),5]
        with patch.object(a.subprocess,'Popen',return_value=worker),patch.object(a,'arg_idle',return_value=True),patch.object(a,'transaction_idle',return_value=True),patch.object(a,'sudo',return_value=False) as s:
            self.assertEqual(a.run_worker(['worker'],{},1),5); s.assert_called_once(); worker.terminate.assert_not_called(); worker.kill.assert_not_called()
    def test_wait_for_descendants(self):
        worker=Mock(); worker.wait.return_value=0
        with patch.object(a.subprocess,'Popen',return_value=worker),patch.object(a,'arg_idle',return_value=True),patch.object(a,'transaction_idle',side_effect=[False,True]),patch.object(a.time,'sleep') as sleep,patch.object(a,'sudo',return_value=True):
            self.assertEqual(a.run_worker(['worker'],{},1),0); sleep.assert_called_once_with(1); worker.kill.assert_not_called()
unittest.main(verbosity=2)
