"""Check an old or current Sawyer login in a disposable Linux keyring."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from terminal_driver import Terminal


def check(login, tests):
    home = Path.home()
    assert os.environ['SAWYER_TEST_KEYRING_HOME'] == str(home)
    assert os.environ['DBUS_SESSION_BUS_ADDRESS']
    subprocess.run(['gnome-keyring-daemon', '--unlock', '--components=secrets'],
                   input=b'synthetic-test-password', check=True, stdout=subprocess.DEVNULL)
    with Terminal([login, 'login', 'openai', 'keyring-test'], home, os.environ.copy()) as term:
        term.until(b'API key (hidden):')
        term.send(b'synthetic-keyring-value\r')
        term.until(b'Selected keyring-test')
        term.wait_success()
    subprocess.run([tests, '--ignored', '--exact',
                    'accounts::store::tests::platform_secret_service_round_trip'], check=True)
    assert not list((home / '.sawyer/accounts').glob('*.credential'))


if __name__ == '__main__':
    if len(sys.argv) == 4 and sys.argv[1] == '--private-bus':
        check(*sys.argv[2:])
    else:
        login, tests = map(os.path.abspath, sys.argv[1:])
        with tempfile.TemporaryDirectory() as root:
            env = dict(HOME=root, SAWYER_TEST_KEYRING_HOME=root, TERM='xterm-256color',
                       XDG_RUNTIME_DIR=root, PATH='/usr/bin:/bin', LANG='C.UTF-8')
            subprocess.run(['dbus-run-session', '--', sys.executable, '-IB',
                            str(Path(__file__).resolve()), '--private-bus', login, tests],
                           cwd=root, env=env, check=True, timeout=45)
