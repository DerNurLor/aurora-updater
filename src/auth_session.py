"""Aurora manual authorization: existing sudo policy, private controlling tty."""
import errno
import fcntl
import os
import pty
import select
import signal
import stat
import subprocess
import sys
import termios
import time
from pathlib import Path

SUDO = '/usr/bin/sudo'
HELPER = '/usr/local/libexec/aurora-update'
MARKER = 'AURORA_AUTH_SESSION'


def note(message):
    print('[AUTH] ' + message, flush=True)


def sudo(args, timeout=10, env=None):
    try:
        return subprocess.run([SUDO, *args], stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                              timeout=timeout, env=env).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def private_tty(function):
    """Keep the PTY master alive; ordinary output remains on original pipes."""
    master, slave = pty.openpty()
    try:
        pid = os.fork()
    except BaseException:
        os.close(master); os.close(slave); raise
    if pid == 0:
        rc = 125
        try:
            os.close(master)
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            os.tcsetpgrp(slave, os.getpgrp())
            signal.signal(signal.SIGHUP, signal.SIG_IGN)
            os.close(slave)
            rc = function()
        except RuntimeError as exc:
            note(str(exc))
        except Exception as exc:
            note('Session failed: ' + type(exc).__name__)
        os._exit(int(rc) & 255)
    os.close(slave)
    try:
        while True:
            got, status = os.waitpid(pid, os.WNOHANG)
            if got:
                code = os.waitstatus_to_exitcode(status)
                return code if code >= 0 else 128-code
            if select.select([master], [], [], 1.0)[0]:
                try:
                    if not os.read(master, 16384): time.sleep(.5)
                except OSError as exc:
                    if exc.errno != errno.EIO: raise
                    time.sleep(.5)
    finally:
        os.close(master)


def other_session_authorized():
    # This process has a different controlling terminal and session ID.
    rc = private_tty(lambda: 0 if sudo(['-n','-v']) else 1)
    if rc not in (0, 1): raise RuntimeError('Cannot test independent session')
    return rc == 0


def askpass():
    for name in ('/usr/bin/ksshaskpass', '/usr/bin/ssh-askpass', '/usr/lib/ssh/ssh-askpass'):
        try:
            m = os.stat(name)
            if stat.S_ISREG(m.st_mode) and m.st_uid == 0 and not m.st_mode & 0o022 and os.access(name, os.X_OK):
                return name
        except OSError: pass
    raise RuntimeError('No trusted graphical sudo askpass program')


def nested_probe():
    # Real sudo invocation in a separate cgroup, but with inherited terminal.
    command = ['/usr/bin/systemd-run','--user','--scope','--quiet','--collect',
               '--expand-environment=no',f'--unit=aurora-auth-probe-{os.getpid()}.scope',
               '--',SUDO,'-n','--','/usr/bin/true']
    try:
        return subprocess.run(command, stdin=subprocess.DEVNULL, timeout=20).returncode == 0
    except (OSError, subprocess.SubprocessError): return False


def arg_idle():
    try:
        out = subprocess.run(['/usr/bin/systemctl','--user','list-units','--all',
            '--type=scope','--plain','--no-legend','--no-pager','aurora-arg.scope'],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, timeout=8)
        return out.returncode == 0 and not any(line.split()[:1] == ['aurora-arg.scope'] for line in out.stdout.splitlines())
    except (OSError, subprocess.SubprocessError): return False


def transaction_idle():
    # The PTY parent and its ancestors are control processes, not the worker.
    # Do not close the terminal with any other process still in the transaction scope.
    try:
        rel = next(x[3:] for x in Path('/proc/self/cgroup').read_text().splitlines() if x.startswith('0::'))
        path = Path(rel)
        if not path.is_absolute() or '..' in path.parts or path.name != 'aurora-transaction.scope':
            return False
        group = Path('/sys/fs/cgroup') / rel.lstrip('/')
        ancestors = {os.getpid()}
        pid = os.getppid()
        while pid > 0 and pid not in ancestors:
            ancestors.add(pid)
            status = Path(f'/proc/{pid}/status').read_text()
            pid = int(next(line.split()[1] for line in status.splitlines() if line.startswith('PPid:')))
        def on_error(error): raise error
        members = set()
        for directory, _, _ in os.walk(group, onerror=on_error):
            members.update(map(int, (Path(directory)/'cgroup.procs').read_text().split()))
        if not group.is_dir() or os.getpid() not in members: return False
        return not (members - ancestors)
    except (OSError,ValueError,StopIteration): return False


def run_worker(command, env, refresh=10):
    worker = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL)
    healthy = True
    def maintain():
        nonlocal healthy
        if healthy and not sudo(['-n','-v'], timeout=5):
            healthy = False
            note('Authorization expired or revoked; no new dialog. Current commands are not interrupted.')
    try:
        while True:
            try:
                result = worker.wait(timeout=refresh)
                break
            except subprocess.TimeoutExpired:
                maintain()
    finally:
        # Also cover failure of the worker itself: both scopes must become quiescent.
        while not arg_idle() or not transaction_idle():
            note('Waiting for transaction descendants before ending authorization.')
            time.sleep(refresh)
            maintain()
    return result if result >= 0 else 128-result


def session(command, probe=False, runner=None):
    if os.geteuid() == 0: raise RuntimeError('Run Aurora as the normal user')
    if not os.environ.get('DISPLAY') and not os.environ.get('WAYLAND_DISPLAY'):
        raise RuntimeError('No graphical session for authorization')
    env = os.environ.copy()
    env.pop(MARKER, None)
    env['SUDO_ASKPASS'] = askpass()
    # Refuse already shared/global or passwordless validation: cannot prove isolation.
    if other_session_authorized() or sudo(['-n','-v']):
        raise RuntimeError('Cannot establish a fresh isolated sudo session under the current sudo policy')
    authenticated = False
    try:
        note('Waiting for administrator authorization in the system dialog.')
        authenticated = sudo(['-A','-v'], timeout=180, env=env)
        if not authenticated:
            note('Authorization cancelled or denied. No package operation started.')
            return 1
        if not sudo(['-n','-v']) or other_session_authorized():
            raise RuntimeError('sudo cache is not confined to this terminal session')
        if not sudo(['-n','--',HELPER,'probe']) or not nested_probe():
            raise RuntimeError('Existing sudo policy or nested scope did not pass authorization probe')
        note('Isolated authorization verified; package commands will be non-interactive.')
        if probe:
            time.sleep(12)
            if not sudo(['-n','-v']):
                raise RuntimeError('sudo policy has too short a cache lifetime for this controller')
            note('Live authorization refresh verified. No package operation started.')
            return 0
        env[MARKER] = '1'
        env['SUDO_ASKPASS'] = '/usr/bin/false'
        return (runner or run_worker)(command, env)
    finally:
        if authenticated:
            if sudo(['-k']):
                note('Authorization session invalidated.')
                if probe and sudo(['-n','-v']):
                    sudo(['-k'])
                    raise RuntimeError('Live probe could not verify expiration of authorization')
            else:
                note('Could not invalidate sudo timestamp; terminal session will end.')
                if probe: raise RuntimeError('Live probe could not invalidate authorization')


def main():
    if sys.argv[1:] == ['--probe']:
        return private_tty(lambda: session([], True))
    if len(sys.argv) != 4 or sys.argv[1] != 'run' or sys.argv[3] not in ('update','mirrors'):
        raise RuntimeError('Invalid authorization invocation')
    executable = sys.argv[2]
    if not os.path.isabs(executable): raise RuntimeError('Invalid worker path')
    rc = private_tty(lambda: session([executable,'manual',sys.argv[3]]))
    if rc:
        try:
            subprocess.Popen(['/usr/bin/notify-send','-u','critical','Aurora Update',
                'Authorization or transaction failed. See Activity / logs.'],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except OSError: pass
    return rc


if __name__ == '__main__':
    try: sys.exit(main())
    except Exception as exc:
        note(str(exc)); sys.exit(1)
