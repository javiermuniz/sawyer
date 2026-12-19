"""Check one executable or run a pin -> candidate -> pin session round trip."""
import argparse
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'support'))
from interactive_parent import Provider
from terminal_driver import Terminal


class Endpoint(Provider):
    def do_GET(self):
        self.server.paths.append(self.path)
        if self.path != '/agent/model-catalog' or self.server.failed:
            self.send_error(503)
            return
        model = dict(id='managed', name='Hosted', api='openai-completions', provider='openai',
                     baseUrl='http://127.0.0.1:1', reasoning=False, input=['text'],
                     cost=dict(input=0, output=0, cacheRead=0, cacheWrite=0),
                     contextWindow=32768, maxTokens=512,
                     compat=dict(sendSessionIdHeader=True, sendSessionAffinityHeaders=True))
        body = json.dumps(dict(version=1, models=[model])).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        self.server.paths.append(self.path)
        self.server.headers.append(self.headers)
        super().do_POST()


@contextmanager
def endpoint():
    with ThreadingHTTPServer(('127.0.0.1', 0), Endpoint) as server:
        server.url = f'http://127.0.0.1:{server.server_port}'
        server.paths, server.requests, server.headers = [], [], []
        server.failed = False
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def check(cwd, host, personal, candidate, pin, restore):
    env = dict(HOME=str(cwd), PATH=os.defpath, TERM='xterm-256color', LANG='C.UTF-8',
               SAWYER_CONFIG_DIR=str(cwd), SAWYER_SESSION_DIR=str(cwd / 'sessions'),
               TEST_KEY='synthetic-personal')
    catalog = host.url + '/agent/model-catalog'
    managed = dict(env, SAWYER_MODEL_CATALOG_URL=catalog)
    args = ['--no-tools', '--no-skills', '--no-context-files']
    resume = ['--resume', 'contract-session']

    def run(binary, environment, *flags, code=0):
        result = subprocess.run([binary, *args, *flags], env=environment, cwd=cwd,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
        assert result.returncode == code, result
        return result

    settings = cwd / 'settings.json'
    profile = dict(api='openai-completions', model='personal', baseUrl=personal.url,
                   apiKeyEnv='TEST_KEY', contextWindow=32768, maxTokens=512)
    settings.write_text(json.dumps(dict(providerProfile=profile)))
    standalone = dict(env, LATTIS_DAEMON_URL=host.url, SAWYER_CONTEXT_URL=host.url + '/context',
                      SAWYER_SURFACE_MCP_URL=host.url + '/surface',
                      SAWYER_MCP_TOKEN_ENV='TEST_GRANT', TEST_GRANT='synthetic-host')
    run(candidate, standalone, '--no-session', '-p', 'personal-only')
    run(candidate, dict(standalone, SAWYER_MODEL_CATALOG_URL=catalog),
        '--direct-provider', '--no-session', '-p', 'personal-override')
    assert not host.paths, host.paths
    assert len(personal.requests) == 2
    for request, headers in zip(personal.requests, personal.headers):
        assert headers['Authorization'] == 'Bearer synthetic-personal'
        assert 'synthetic-host' not in str(headers)
        assert request['model'] == 'personal'
    direct_paths = ['/v1/chat/completions'] * 2

    host.failed = True
    failure = run(candidate, managed, '--json', 'must-not-fall-back', code=2)
    assert failure.stdout == b''
    assert failure.stderr == b'sawyer: model catalog request returned HTTP 503.\n', failure
    assert host.paths == ['/agent/model-catalog'], host.paths
    assert personal.paths == direct_paths, personal.paths

    host.failed = False
    settings.write_text(json.dumps(dict(providerProfile=dict(profile, api='invalid'))))
    invalid = run(candidate, env, '--list-models', code=2)
    assert b'providerProfile' in invalid.stderr, invalid
    listing = run(candidate, env, '--model-catalog-url', catalog, '--list-models')
    assert listing.stdout == b'managed\tHosted\n', listing

    run(pin, managed, *resume, '-p', 'before-upgrade')
    if restore:
        shutil.copytree(cwd / 'sessions', cwd / 'snapshot')
    with Terminal([candidate, *args, *resume, '-i', 'seeded-turn'], cwd, managed) as terminal:
        terminal.until(b'parent-answer-2')
        assert b'\x1b]5524;state;' in terminal.screen
        terminal.send(b'\x04')
        terminal.wait_success()
    original = ['before-upgrade', 'parent-answer-1']
    upgraded = original + ['seeded-turn', 'parent-answer-2']

    def history():
        return [m['content'] for m in host.requests[-1]['messages'] if m['role'] != 'system']

    assert history() == upgraded[:-1], history()
    if restore:
        # A previous reader must refuse a newer checkpoint without sending any history.
        refused = run(pin, managed, *resume, '--json', 'not-a-downgrade', code=2)
        assert b'unsupported checkpoint schema' in refused.stderr, refused
        assert len(host.requests) == 2
        # Keep the upgraded files separate. Do not merge two stores.
        (cwd / 'sessions').rename(cwd / 'upgraded')
        (cwd / 'snapshot').rename(cwd / 'sessions')
    reopened = run(pin, managed, *resume, '--json', 'after-rollback')
    assert [json.loads(line) for line in reopened.stdout.splitlines()]
    assert len(host.requests) == 3
    for request, headers in zip(host.requests, host.headers):
        assert request['model'] == 'managed'
        assert headers['x-sawyer-session-id'] == 'contract-session', headers
        assert 'synthetic-personal' not in str(headers)
    expected = original if restore else upgraded
    assert history() == expected + ['after-rollback'], history()
    assert personal.paths == direct_paths, personal.paths


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('candidate', type=os.path.abspath)
    parser.add_argument('--pin', type=os.path.abspath)
    parser.add_argument('--restore', action='store_true', help='restore the pre-upgrade snapshot')
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder, endpoint() as host, endpoint() as personal:
        check(Path(folder), host, personal, options.candidate,
              options.pin or options.candidate, options.restore)
