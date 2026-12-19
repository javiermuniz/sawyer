"""Exercise the published Bash installer on a disposable macOS app link."""

import errno
import os
from pathlib import Path
import pty
import select
import subprocess
import tempfile


SCRIPT = Path(__file__).resolve().parents[2] / 'website/public/install.sh'
PROMPT = b'[y/N] '


def terminal(env, answer, change=None):
    pid, fd = pty.fork()
    if not pid:
        # The script, not the answer, must arrive over the pipe.
        os.execve('/bin/bash', ['bash', '-c', 'cat "$1" | /bin/bash', 'test', str(SCRIPT)], env)
    output = bytearray()
    answered = False
    try:
        while True:
            if not select.select([fd], [], [], 210)[0]:
                raise TimeoutError('Timed out waiting for the installer')
            try:
                data = os.read(fd, 8192)
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            if not data:
                break
            output.extend(data)
            if not answered and PROMPT in output:
                if change:
                    change()
                os.write(fd, answer + b'\n')
                answered = True
    finally:
        os.close(fd)
        _, status = os.waitpid(pid, 0)
    assert answered, output
    return status, output


def check(home):
    env = {'HOME': str(home), 'PATH': '/usr/bin:/bin:/usr/sbin:/sbin'}
    app = home / 'Applications/Example App.app/Contents/MacOS/sawyer'
    app.parent.mkdir(parents=True)
    app.write_text('original app binary')
    app.chmod(0o755)
    dest = home / '.local/bin/sawyer'
    dest.parent.parent.mkdir(mode=0o700)
    dest.parent.mkdir(mode=0o700)
    dest.symlink_to(app)
    original = dest.lstat().st_ino
    result = subprocess.run(['/bin/bash'], env=env, input=SCRIPT.read_bytes(), start_new_session=True,
                            capture_output=True, timeout=15)
    assert result.returncode and b'interactive terminal' in result.stderr, result.stderr
    for answer in [b'', b'n', b'not yes']:
        status, output = terminal(env, answer)
        assert status and b'Cancelled' in output and str(app).encode() in output, output
        assert dest.is_symlink() and dest.lstat().st_ino == original

    def replace():
        dest.unlink()
        dest.write_text('unrelated file')

    status, output = terminal(env, b'y', replace)
    assert status and b'link changed' in output and dest.read_text() == 'unrelated file', output
    dest.unlink()
    dest.symlink_to(app)
    broken = home / 'curl'
    broken.write_text('#!/bin/sh\nexit 1\n')
    broken.chmod(0o700)
    status, output = terminal({**env, 'PATH': str(home) + ':' + env['PATH']}, b'yes')
    assert status and b'Downloading Sawyer' in output and dest.is_symlink(), output
    status, output = terminal(env, b'y')
    assert not status and not dest.is_symlink(), output
    assert subprocess.check_output([dest, '--version'], env=env).strip() == b'sawyer 0.2.0-beta.1'
    assert app.read_text() == 'original app binary'
    assert not (dest.parent / '.sawyer-install.lock').exists()
    print('Confirmed link replacement passed. The original app file did not change.')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='Sawyer app test ', dir=Path.home()) as folder:
        check(Path(folder))
