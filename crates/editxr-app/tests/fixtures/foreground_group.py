"""411B-01/02: real controlling PTY, bounded waits, fixture Codex only."""
import errno
import json
import os
from pathlib import Path
import pty
import select
import signal
import subprocess
import sys
import tempfile
import time


def supervise(binary, mode, directory):
    stub = Path(directory, 'codex')
    stub.write_text('#!' + sys.executable + '''
import os, signal, sys, time
end = time.monotonic() + 5
while os.tcgetpgrp(0) != os.getpgrp():
    if time.monotonic() >= end:
        sys.exit(91)
    time.sleep(0.01)
os.write(1, b'fixture Codex received foreground\\n')
if sys.argv[1] == 'signal':
    os.kill(os.getpid(), signal.SIGTERM)
sys.exit(23 if sys.argv[1] == 'error' else 0)
''')
    stub.chmod(0o700)
    env = dict(os.environ, PATH=directory)
    # The supervisor owns the controlling tty, but editxr gets its own group.
    # No shell runs between editxr and our observation (shells restore the tty).
    gate_read, gate_write = os.pipe()
    launch = ('import os,sys; os.read(int(sys.argv[1]),1); '
              'os.close(int(sys.argv[1])); os.execv(sys.argv[2],sys.argv[2:])')
    child = subprocess.Popen([sys.executable, '-c', launch, str(gate_read), binary,
                              'integrations', 'codex', 'spawn', '--', mode],
                             env=env, process_group=0, pass_fds=(gate_read,))
    os.close(gate_read)
    try:
        os.tcsetpgrp(0, child.pid)
        os.write(gate_write, b'x')
        os.close(gate_write)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            pid, status = os.waitpid(child.pid, os.WNOHANG | os.WUNTRACED)
            if pid:
                if os.WIFSTOPPED(status):
                    raise AssertionError('editxr stopped by signal %d (SIGTTOU=%d)' %
                                         (os.WSTOPSIG(status), signal.SIGTTOU))
                child.returncode = os.waitstatus_to_exitcode(status)
                break
            time.sleep(0.01)
        else:
            raise AssertionError('editxr did not exit before fixture deadline')
        expected = 128 + signal.SIGTERM if mode == 'signal' else (23 if mode == 'error' else 0)
        assert child.returncode == expected, (child.returncode, expected)
        actual = os.tcgetpgrp(0)
        assert actual == child.pid, ('foreground group after Codex exit', actual, child.pid)
        return {'mode': mode, 'exit': child.returncode, 'foreground': actual,
                'editxr_group': child.pid, 'stopped': False}
    finally:
        if child.returncode is None:
            # These are only the fixture's own child and descendants.
            child.kill()
            child.wait(timeout=2)


def main():
    binary, mode = sys.argv[1:]
    with tempfile.TemporaryDirectory(prefix='411b-pty-') as directory:
        read_fd, write_fd = os.pipe()
        pid, master = pty.fork()
        if pid == 0:
            os.close(read_fd)
            try:
                result = supervise(binary, mode, directory)
            except BaseException as exc:
                result = {'error': repr(exc)}
            os.write(write_fd, json.dumps(result).encode())
            os.close(write_fd)
            os._exit(0)
        os.close(write_fd)
        result = b''
        output = b''
        deadline = time.monotonic() + 12
        try:
            while time.monotonic() < deadline:
                ready, _, _ = select.select([read_fd, master], [], [], 0.1)
                if master in ready:
                    try:
                        output += os.read(master, 4096)
                    except OSError as exc:
                        if exc.errno != errno.EIO:
                            raise
                if read_fd in ready:
                    chunk = os.read(read_fd, 4096)
                    if not chunk:
                        break
                    result += chunk
            else:
                raise AssertionError('PTY supervisor timed out')
        finally:
            os.close(read_fd)
            os.close(master)
            # The supervisor is always our own forked child.
            done, _ = os.waitpid(pid, os.WNOHANG)
            if not done:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
        data = json.loads(result or b'{}')
        assert 'error' not in data, (data, output.decode(errors='replace'))
        assert data.get('mode') == mode, data
        assert b'fixture Codex received foreground' in output, output
        print(json.dumps(data, sort_keys=True))


if __name__ == '__main__':
    main()
