"""Use an isolated home and a local model. No provider connections are necessary."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import termios

sys.path.insert(0, str(Path(__file__).resolve().parent))
from terminal_driver import Terminal

binary = os.path.abspath(sys.argv[1])
with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp)
    env = dict(HOME=tmp, TERM='xterm-256color', SAWYER_CREDENTIAL_STORE='file')
    for args in [[], ['-i'], ['--interactive']]:
        with Terminal([binary, *args], tmp, env) as term:
            term.until(b'Continue with ChatGPT')
            term.until(b'sign in with your browser')
            term.until(b'Continue with Grok')
            term.until(b'API providers bill separately')
            term.until(b'Choose 1')
            term.send(b'99\r')
            term.until(b'Enter a number')
            term.until(b'Choose 1')
            term.send(b'\r')
            term.until(b'Setup cancelled')
    index = home / '.sawyer/accounts/accounts.json'
    assert not index.exists()
    with Terminal([binary], tmp, env) as term:
        for marker, value in [(b'Choose 1', '5'), (b'endpoint', 'http://127.0.0.1:1'),
                              (b'Protocol', 'openai-completions'), (b'Model ID', 'local-demo'),
                              (b'Context window', '8192'), (b'Maximum output', '1024')]:
            term.until(marker)
            term.send(value.encode() + b'\r')
        term.until(b'Selected local')
        term.until(b'\x1b]5524;state;')
        term.send(b'\x04')
        term.wait_success()
    assert b'local-demo' in subprocess.check_output([binary, '--list-models'], cwd=tmp, env=env)
    before = json.loads(index.read_bytes())
    assert not before['host']
    for provider, origin, prompt, bad in [
        ('chatgpt', b'https://auth.openai.com/', b'callback URL (hidden):',
         b'http://127.0.0.1:1/auth/callback?code=synthetic-secret&state=wrong'),
        ('openrouter', b'https://openrouter.ai/auth?', b'one-time code (hidden):', b'sk-synthetic-secret'),
    ]:
        args = [binary, 'login', provider, 'relay', '--remote']
        for answer in (bad, b'', b'\x03'):
            with Terminal(args, tmp, env) as term:
                if provider == 'chatgpt':
                    term.until(b'Type yes to continue:')
                    term.send(b'yes\r')
                term.until(origin)
                term.until(prompt)
                assert b'code_verifier' not in term.screen
                assert not termios.tcgetattr(term.fd)[3] & termios.ECHO
                term.send(answer if answer == b'\x03' else answer + b'\r')
                term.until(b'Sign-in failed' if answer == bad else b'Sign-in cancelled')
                assert termios.tcgetattr(term.fd)[3] & termios.ECHO
                assert b'synthetic-secret' not in term.screen
        with Terminal(args, tmp, dict(env, SAWYER_MODEL_CATALOG_URL='invalid')) as term:
            term.until(b'Manage provider accounts outside the host session')
            assert origin not in term.screen
        after = json.loads(index.read_bytes())
        if provider == 'chatgpt':
            # The client must persist its host ID before the first consent attempt.
            assert after['host']
            before['host'] = after['host']
        assert after == before
        assert not list(index.parent.glob('*.credential'))
    with Terminal([binary, 'login', 'grok', 'relay', '--remote'], tmp, env) as term:
        term.until(b'Grok sign-in needs an xAI OAuth client ID')
        assert b'accounts.x.ai' not in term.screen
        assert b'device_code' not in term.screen
    assert json.loads(index.read_bytes()) == before
    for provider, answer, result in [
        ('openai', b'synthetic-private-value invalid\r', b'Invalid API key.'),
        ('anthropic', b'synthetic-private-value\x03', b'Sign-in cancelled.'),
    ]:
        with Terminal([binary, 'login', provider], tmp, env) as term:
            term.until(b'API key (hidden):')
            assert not termios.tcgetattr(term.fd)[3] & termios.ECHO
            term.send(answer)
            term.until(result)
            assert termios.tcgetattr(term.fd)[3] & termios.ECHO
            assert b'synthetic-private-value' not in term.screen
        assert json.loads(index.read_bytes()) == before
        assert not list(index.parent.glob('*.credential'))
    with Terminal([binary, 'login', 'openrouter'], tmp, env) as term:
        term.until(b'API key (hidden):')
        assert not termios.tcgetattr(term.fd)[3] & termios.ECHO
        term.send(b'synthetic-private-valueX\x7f_Ab9+=\r')
        term.until(b'Selected openrouter')
        assert termios.tcgetattr(term.fd)[3] & termios.ECHO
        term.wait_success()
        assert b'synthetic-private-value' not in term.screen
    assert b'synthetic-private-value' not in index.read_bytes()
    secret, = index.parent.glob('*.credential')
    assert secret.stat().st_mode & 0o777 == 0o600
    assert json.loads(secret.read_bytes())['access'] == 'synthetic-private-value_Ab9+='
    subprocess.run([binary, 'logout'], cwd=tmp, env=env, check=True)
    assert not secret.exists()
