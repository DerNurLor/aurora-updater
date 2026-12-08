"""User-owned Aurora lifetime session. Never execute this module as root.
Protocol is a private inherited pipe, NOT a privileged RPC endpoint.
The sudo trust boundary is identical to V3.2.1, but the ticket lives longer.
"""
import json
import os
import select
import subprocess
import sys
import tempfile
import time
import types
from pathlib import Path

SYSTEMD_RUN = '/usr/bin/systemd-run'
SYSTEMCTL = '/usr/bin/systemctl'
SCOPES = ('aurora-transaction.scope', 'aurora-arg.scope')
REFRESH = 10


def note(message):
    print('[AUTH-LIFETIME] ' + str(message), file=sys.stderr, flush=True)


def emit(message):
    print(message, flush=True)


def proc_identity(pid):
    # /proc/PID/stat comm may contain spaces and parentheses.
    raw = Path(f'/proc/{pid}/stat').read_text()
    return raw[raw.rfind(')') + 2:].split()[19]


def status_path():
    return Path(os.environ.get('XDG_STATE_HOME') or (Path.home()/'.local/state'))/'aurora-updater'/'auth-lifetime.json'


class Status:
    def __init__(self, owner):
        self.owner = int(owner)
        self.start = proc_identity(self.owner)
        self.boot = Path('/proc/sys/kernel/random/boot_id').read_text().strip()
        self.path = status_path()
        self.last_phase = None
        self.last_write = 0.0

    def write(self, phase):
        # Diagnostic only, never a source of authorization.
        now = time.monotonic()
        if phase == self.last_phase and now - self.last_write < 5: return
        try:
            record = {'phase': phase, 'time': time.time(), 'pid': self.owner,
                      'start': self.start, 'boot': self.boot}
            fd, name = tempfile.mkstemp(prefix='.auth-lifetime-', dir=self.path.parent)
            try:
                with os.fdopen(fd, 'w') as stream:
                    json.dump(record, stream); stream.flush()
                os.replace(name, self.path)
                self.last_phase, self.last_write = phase, now
            finally:
                try: os.unlink(name)
                except FileNotFoundError: pass
        except OSError as exc:
            note('Status unavailable: ' + type(exc).__name__)


def scope_idle(unit):
    try:
        out = subprocess.run([SYSTEMCTL,'--user','list-units','--all','--type=scope',
                              '--plain','--no-legend','--no-pager',unit],
                             stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=8)
        if out.returncode: return False
        for row in out.stdout.splitlines():
            parts = row.split()
            if not parts or parts[0] != unit: continue
            if len(parts) < 3 or parts[2] not in ('inactive','failed'): return False
            cg = subprocess.run([SYSTEMCTL,'--user','show','--property=ControlGroup','--value',unit],
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=8)
            if cg.returncode: return False
            rel = cg.stdout.strip()
            if rel:
                if not rel.startswith('/') or '..' in Path(rel).parts: return False
                path = Path('/sys/fs/cgroup')/rel.lstrip('/')/'cgroup.events'
                try:
                    if 'populated 0' not in path.read_text().splitlines(): return False
                except FileNotFoundError: pass
        return True
    except (OSError,subprocess.SubprocessError): return False


def idle():
    return all(scope_idle(unit) for unit in SCOPES)


def worker_command(executable, action):
    if action not in ('update','mirrors') or not os.path.isabs(executable):
        raise ValueError('Invalid lifetime worker request')
    return [SYSTEMD_RUN,'--user','--scope','--quiet','--collect','--expand-environment=no',
            '--unit=aurora-transaction.scope','--',executable,'manual',action]


class Protocol:
    """Strict bounded line reader. No shell, paths, flags or package names from IPC."""
    def __init__(self, fd):
        self.fd = fd
        self.buffer = b''

    def next(self, timeout):
        if b'\n' not in self.buffer:
            if not select.select([self.fd], [], [], timeout)[0]: return None
            chunk = os.read(self.fd, 64)
            if not chunk:
                if self.buffer: raise ValueError('Incomplete lifetime request')
                return 'close'
            self.buffer += chunk
        if len(self.buffer) > 64: raise ValueError('Oversized lifetime request')
        if b'\n' not in self.buffer: return None
        line, self.buffer = self.buffer.split(b'\n',1)
        if line not in (b'update', b'mirrors', b'close'):
            raise ValueError('Unknown lifetime request')
        return line.decode('ascii')


class Controller:
    def __init__(self, auth, executable, env, status, protocol, *, clock=time.monotonic):
        self.auth, self.executable, self.env = auth, executable, env
        self.status, self.protocol, self.clock = status, protocol, clock
        self.healthy = True
        self.next_refresh = clock() + REFRESH

    def refresh(self, phase, force=False):
        if self.healthy and (force or self.clock() >= self.next_refresh):
            self.healthy = self.auth.sudo(['-n','-v'], timeout=5)
            self.next_refresh = self.clock() + REFRESH
            if not self.healthy:
                note('Authorization expired or revoked; no new dialog or retry.')
        self.status.write(phase if self.healthy else 'expired')
        return self.healthy

    def job(self, action):
        if not self.refresh('ready',True): return 125
        if not idle():
            note('Existing transaction scope: no new job started.')
            return 125
        command = worker_command(self.executable, action)
        # stdout is reserved for protocol replies. Existing Rust worker writes its own log.
        self.status.write('running')
        try:
            with subprocess.Popen(command, env=self.env, stdin=subprocess.DEVNULL,
                                  stdout=sys.stderr, stderr=sys.stderr, close_fds=True) as child:
                while True:
                    try:
                        code = child.wait(timeout=REFRESH)
                        break
                    except subprocess.TimeoutExpired:
                        self.refresh('running')
        except OSError as exc:
            note('Worker could not start: ' + str(exc)); code = 125
        # A detached descendant must not lose authorization or be killed merely because
        # the Rust worker exited. Never issue systemctl stop/kill or remove Pacman locks.
        while not idle():
            self.refresh('running')
            time.sleep(REFRESH)
        self.refresh('ready')
        return code if 0 <= code <= 255 else (128 - code if -127 <= code < 0 else 125)

    def serve(self):
        self.status.write('ready')
        emit('READY')
        while self.refresh('ready'):
            action = self.protocol.next(1)
            if action is None: continue
            if action == 'close': return 0
            code = self.job(action)
            # Broken pipe means daemon exited. Job has already drained its scopes.
            emit(f'RESULT {code}')
            if not self.healthy: return 125
        return 125


def load_auth(source):
    module = types.ModuleType('aurora_transaction_auth')
    exec(compile(source,'<embedded auth_session.py>','exec'),module.__dict__)
    module.note = note  # prevent existing informational output corrupting IPC
    return module


def run(source, executable, owner):
    if os.geteuid() == 0: raise RuntimeError('Never run lifetime controller as root')
    auth = load_auth(source)
    status = Status(owner)
    status.write('authorizing')
    def session():
        return auth.session([executable], runner=lambda command, env:
            Controller(auth, command[0], env, status, Protocol(sys.stdin.fileno())).serve())
    try:
        code = auth.private_tty(session)
        return code
    finally:
        status.write('closed')


def probe(source):
    if os.geteuid() == 0: raise RuntimeError('Probe must run as normal user')
    auth = load_auth(source)
    def twice():
        def checks(command, env):
            if not auth.nested_probe(): return 125
            time.sleep(12)
            if not auth.sudo(['-n','-v']) or not auth.nested_probe(): return 125
            note('Two nested scopes shared one authorization; no package operations.')
            return 0
        rc = auth.session([], runner=checks)
        if rc == 0 and auth.sudo(['-n','-v']):
            auth.sudo(['-k']); raise RuntimeError('Session was not invalidated')
        return rc
    return auth.private_tty(twice)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == '--probe': return probe(sys.argv[2])
    if len(sys.argv) != 4: raise RuntimeError('Invalid lifetime controller invocation')
    return run(*sys.argv[1:])


if __name__ == '__main__':
    try: sys.exit(main())
    except (BrokenPipeError, OSError, RuntimeError, ValueError) as exc:
        note(str(exc)); sys.exit(125)
