"""Use only synthetic loopback listeners and a temporary exporter."""

from contextlib import closing, contextmanager, redirect_stderr
from http.client import HTTPConnection, IncompleteRead
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch
import uuid

import gateway


WORKLOAD = str(uuid.uuid4())
TRIAL = str(uuid.uuid4())
TOKEN = 'synthetic-private-abcdef'
ROOT = '/control/workloads'
TRIALS = f'{ROOT}/{WORKLOAD}/trials'
DELETE = ('DELETE', f'{TRIALS}/{TRIAL}')
EVENT = b'data: {"usage":{"output_tokens":12}}\n\n'
DONE = b'data: [DONE]\n\n'


@contextmanager
def serve(server):
    with server:
        thread = threading.Thread(target=server.serve_forever, args=(.01,), daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        payload = self.rfile.read(int(self.headers.get('Content-Length', '0')))
        self.server.calls.append((self.command, self.path, self.headers, payload))
        status, content = self.server.reply(self.command, self.path)
        self.send_response(status, TOKEN)
        self.send_header('X-Private', TOKEN)
        self.send_header('Location', self.server.url + '/redirected/' + TOKEN)
        if isinstance(content, tuple):
            self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
            self.send_header('Transfer-Encoding', 'chunked')
            self.end_headers()
            for piece in content:
                self.wfile.write(b'%x\r\n' % len(piece) + piece + b'\r\n')
                if not self.server.proceed.wait(4):
                    return
            self.wfile.write(b'0\r\n\r\n')
        else:
            if isinstance(content, dict):
                content = json.dumps(content).encode()
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(content)))
            self.end_headers()
            self.wfile.write(content)

    do_POST = do_DELETE = do_GET


def mock(reply):
    server = ThreadingHTTPServer(('127.0.0.1', 0), Mock)
    server.url = f'http://127.0.0.1:{server.server_port}'
    server.reply = reply
    server.calls = []
    server.proceed = threading.Event()
    server.proceed.set()
    return serve(server)


class GatewayTests(unittest.TestCase):
    def setUp(self):
        self.driven = self.enterContext(mock(lambda *_: (200, b'{}')))
        self.base = self.driven.url + '/t/' + TOKEN
        self.control = self.enterContext(mock(self.reply))
        self.coordinator = gateway.Coordinator(self.control.url, Path('.'), Path('unused'))

    def reply(self, method, path):
        if (method, path) == ('POST', ROOT):
            return 201, dict(workload_id=WORKLOAD)
        if (method, path) == ('POST', TRIALS):
            return 200, dict(trial_id=TRIAL, base_url=self.base)
        if (method, path) == DELETE:
            return 204, b''
        return 404, TOKEN.encode()

    def trial(self):
        return self.coordinator.trial(WORKLOAD, 'sawyer', '0.2.1', 'minimal', 60)

    def connect(self):
        trial, path = self.enterContext(self.trial())
        self.assertEqual(trial, TRIAL)
        relay = gateway._Loopback(('127.0.0.1', 0), gateway._Relay)
        relay.path = str(path)
        self.enterContext(serve(relay))
        return self.enterContext(closing(HTTPConnection(*relay.server_address, timeout=2)))

    def test_control_and_exception_cleanup(self):
        with patch.dict(os.environ, {'http_proxy': 'http://127.0.0.1:1', 'no_proxy': ''}):
            self.assertEqual(self.coordinator.create('synthetic'), WORKLOAD)
            with self.assertRaises(KeyboardInterrupt):
                with self.trial() as (trial, path):
                    self.assertEqual(trial, TRIAL)
                    self.assertTrue(path.is_socket())
                    self.assertEqual(path.parent.stat().st_mode & 0o777, 0o700)
                    self.assertNotIn(TOKEN, str(path))
                    raise KeyboardInterrupt
        self.assertFalse(path.exists())
        create, issue, revoke = self.control.calls
        self.assertEqual(json.loads(create[3]), dict(account_id='synthetic'))
        self.assertEqual(json.loads(issue[3]), dict(agent='sawyer', version='0.2.1', configuration='minimal', ttl_secs=60))
        self.assertEqual(revoke[:2], DELETE)
        for _, _, headers, _ in self.control.calls:
            self.assertNotIn('Origin', headers)
            self.assertEqual(headers['Content-Type'], 'application/json')

    def test_control_address(self):
        for url in ['http://localhost:1234', 'http://127.0.0.1:1@elsewhere', 'http://127.0.0.1:65536',
                    'http://127.0.0.1:2/other', 'https://127.0.0.1:3']:
            with self.assertRaises(ValueError):
                gateway.Coordinator(url, Path('.'), Path('unused'))

    def test_revoke_setup_failure(self):
        for url in ['http://localhost:9000', self.control.url, 'http://127.0.0.1:9000@elsewhere',
                    'http://127.0.0.1:9000/../control', 'https://127.0.0.1:9000']:
            self.base = url + '/t/' + TOKEN
            with self.assertRaises(ValueError) as error, self.trial():
                self.fail('Accepted invalid grant')
            self.assertNotIn(TOKEN, str(error.exception))
            self.assertEqual(self.control.calls[-1][:2], DELETE)

    def test_control_failure_and_revoke_failure(self):
        self.control.reply = lambda *_: (307, TOKEN.encode())
        with self.assertRaises(RuntimeError) as error:
            self.coordinator.create('synthetic')
        self.assertNotIn(TOKEN, str(error.exception))
        self.assertEqual(len(self.control.calls), 1)
        self.control.reply = self.reply
        with self.assertRaises(RuntimeError), self.trial():
            self.control.reply = lambda *_: (500, TOKEN.encode())
        self.assertEqual(self.control.calls[-1][:2], DELETE)

    def test_catalog(self):
        self.driven.reply = lambda *_: (200, dict(version=1, models=[dict(id='test', baseUrl=self.base)]))
        client = self.connect()
        client.request('GET', gateway.CATALOG)
        response = client.getresponse()
        self.assertNotIn(TOKEN, response.reason + str(response.headers))
        self.assertEqual(json.load(response), dict(version=1, models=[dict(id='test', baseUrl=gateway.ALIAS)]))
        self.assertEqual(self.driven.calls[0][:2], ('GET', '/t/' + TOKEN + gateway.CATALOG))

    def test_unexpected_catalog_secret(self):
        self.driven.reply = lambda *_: (200, dict(models=[dict(baseUrl=self.base, debug=TOKEN)]))
        client = self.connect()
        client.request('GET', gateway.CATALOG)
        response = client.getresponse()
        self.assertEqual(response.status, 502)
        self.assertEqual(response.read(), b'')

    def test_stream_before_completion(self):
        self.driven.reply = lambda *_: (200, (EVENT, DONE))
        self.driven.proceed.clear()
        client = self.connect()
        body = b'{ "prompt_cache_key": "unchanged", "store": false }'
        try:
            client.request('POST', gateway.RESPONSES, body, {'Authorization': 'private', 'Host': 'elsewhere',
                                                            'Cookie': 'private', 'Accept': 'text/event-stream'})
            response = client.getresponse()
            self.assertEqual(response.read(len(EVENT)), EVENT)
        finally:
            self.driven.proceed.set()
        self.assertEqual(response.read(), DONE)
        self.assertNotIn(TOKEN, response.reason + str(response.headers))
        (method, path, headers, payload), = self.driven.calls
        self.assertEqual((method, path, payload), ('POST', '/t/' + TOKEN + gateway.RESPONSES, body))
        self.assertNotIn('private', str(headers))
        self.assertEqual(headers['Host'], self.driven.url[7:])

    def test_json_bytes_and_zstd(self):
        data = b' { "usage" : {"input_tokens":123} }\n'
        self.driven.reply = lambda *_: (200, data)
        client = self.connect()
        client.request('POST', gateway.RESPONSES, b'opaque', {'Content-Encoding': 'zstd'})
        self.assertEqual(client.getresponse().read(), data)
        self.assertEqual(self.driven.calls[0][2]['Content-Encoding'], 'zstd')
        self.assertEqual(self.driven.calls[0][3], b'opaque')

    def test_reject_other_routes_and_ambiguous_framing(self):
        client = self.connect()
        with redirect_stderr(io.StringIO()) as logs:
            for method, path in [('GET', ROOT), ('POST', gateway.CATALOG), ('GET', gateway.RESPONSES),
                                 ('GET', '/' + gateway.CATALOG), ('GET', gateway.CATALOG + '?x'),
                                 ('POST', self.control.url + ROOT), ('CONNECT', TOKEN)]:
                client.request(method, path)
                response = client.getresponse()
                self.assertGreaterEqual(response.status, 400)
                self.assertEqual(response.read(), b'')
            client.request('POST', gateway.RESPONSES, b'{}', {'Transfer-Encoding': 'chunked', 'Content-Length': '2'})
            self.assertEqual(client.getresponse().status, 400)
        self.assertEqual(logs.getvalue(), '')
        self.assertFalse(self.driven.calls)
        self.assertEqual(len(self.control.calls), 1)

    def test_no_redirect_or_secret_error(self):
        client = self.connect()
        for status in (307, 403):
            self.driven.reply = lambda *_: (status, self.base.encode())
            client.request('POST', gateway.RESPONSES, b'{}')
            response = client.getresponse()
            self.assertEqual(response.status, 502 if status == 307 else status)
            self.assertNotIn(TOKEN, response.reason + str(response.headers))
            self.assertEqual(response.read(), b'')
        self.assertEqual(len(self.driven.calls), 2)

    def test_secret_across_stream_chunks(self):
        self.driven.reply = lambda *_: (200, (EVENT + TOKEN[:8].encode(), TOKEN[8:].encode()))
        client = self.connect()
        client.request('POST', gateway.RESPONSES, b'{}')
        with self.assertRaises(IncompleteRead) as error:
            client.getresponse().read()
        self.assertEqual(error.exception.partial, EVENT)

    @patch.dict(os.environ, {'SYNTHETIC_PRIVATE': 'not-for-export'})
    def test_offline_export(self):
        with tempfile.TemporaryDirectory() as directory:
            data = Path(directory)
            binary = data / 'fake-export'
            binary.write_text('#!/bin/sh\n[ -n "$SYNTHETIC_PRIVATE" ] && exit 1\n'
                              'printf "%s\\n%s\\n" "$LATTIS_DATA_DIR" "$*"\n')
            binary.chmod(0o700)
            coordinator = gateway.Coordinator(self.control.url, data, binary)
            for trial in [TRIAL, None]:
                extra = f' --trial {trial}' if trial else ''
                self.assertEqual(coordinator.export(WORKLOAD, trial),
                                 f'{data}\nusage export --workload {WORKLOAD}{extra}\n'.encode())
            binary.write_text(f'#!/bin/sh\necho {TOKEN}\necho {TOKEN} >&2\nexit 1\n')
            with self.assertRaises(RuntimeError) as error:
                coordinator.export(WORKLOAD)
            self.assertNotIn(TOKEN, str(error.exception))
            with self.assertRaises(ValueError):
                coordinator.export('--help')
        self.assertFalse(self.control.calls)
