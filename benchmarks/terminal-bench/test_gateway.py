"""Use only synthetic loopback listeners and a temporary exporter."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, redirect_stderr
from http.client import HTTPConnection, IncompleteRead
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
import socket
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
        self.control = self.enterContext(mock(self.reply))
        self.coordinator = gateway.Coordinator(self.control.url, Path('.'), Path('unused'), token=TOKEN)
        self.result = dict(trial_id=TRIAL)
        self.content = (200, b'{}')
        self.model = dict(id='gpt-6.3-astra', baseUrl=self.control.url)

    def reply(self, method, path):
        if (method, path) == ('POST', ROOT):
            return 201, dict(workload_id=WORKLOAD)
        if (method, path) == ('POST', TRIALS):
            return 200, self.result
        if path in (gateway.CATALOG, gateway.RESPONSES):
            return self.content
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
            self.assertEqual(self.coordinator.create(), WORKLOAD)
            with self.assertRaises(KeyboardInterrupt):
                with self.trial() as (trial, path):
                    self.assertEqual(trial, TRIAL)
                    self.assertTrue(path.is_socket())
                    self.assertEqual(path.parent.stat().st_mode & 0o777, 0o700)
                    self.assertNotIn(TOKEN, str(path))
                    raise KeyboardInterrupt
        self.assertFalse(path.exists())
        create, issue, finish = self.control.calls
        self.assertEqual(json.loads(create[3]), {})
        self.assertEqual(json.loads(issue[3]), dict(agent='sawyer', version='0.2.1', configuration='minimal', ttl_secs=60))
        self.assertEqual(finish[:2], DELETE)
        for _, _, headers, _ in self.control.calls:
            self.assertEqual(headers['Authorization'], 'Bearer ' + TOKEN)
            self.assertNotIn('X-Lattis-Trial', headers)
            self.assertNotIn('Origin', headers)
            self.assertEqual(headers['Content-Type'], 'application/json')

    def test_control_address(self):
        for url in ['http://localhost:1234', 'http://127.0.0.1:1@elsewhere', 'http://127.0.0.1:65536',
                    'http://127.0.0.1:2/other', 'https://127.0.0.1:3']:
            with self.assertRaises(ValueError):
                gateway.Coordinator(url, Path('.'), Path('unused'))

    def test_invalid_token_or_lifetime(self):
        for token in ['', TOKEN + '\r\nX-Test: forged', ' ' + TOKEN]:
            with self.assertRaises(ValueError):
                gateway.Coordinator(self.control.url, Path('.'), Path('unused'), token=token)
        for ttl in (0, 3601, True):
            with self.assertRaises(ValueError), self.coordinator.trial(WORKLOAD, 'pi', '1.11.0', 'pi', ttl):
                self.fail('Accepted invalid trial lifetime')
        self.assertFalse(self.control.calls)

    def test_close_on_retired_response(self):
        self.result['base_url'] = self.control.url + '/t/' + TOKEN
        with self.assertRaises(ValueError) as error, self.trial():
            self.fail('Accepted retired response')
        self.assertNotIn(TOKEN, str(error.exception))
        self.assertEqual(self.control.calls[-1][:2], DELETE)

    def test_matching_build_required(self):
        self.control.reply = lambda *_: (200, dict(status='ok', version='1', build='abc date'))
        self.coordinator.check_build('lattisd 1 (abc date)')
        with self.assertRaises(ValueError):
            self.coordinator.check_build('lattisd 1 (def date)')
        self.assertNotIn('Authorization', self.control.calls[0][2])

    def test_expired_recording(self):
        with patch('gateway.time') as clock:
            clock.monotonic.return_value = 1
            client = self.connect()
            clock.monotonic.return_value = 61
            client.request('POST', gateway.RESPONSES, b'{}')
            self.assertEqual(client.getresponse().status, 403)
        self.assertEqual(len(self.control.calls), 1)

    def test_control_failure_and_close_failure(self):
        self.control.reply = lambda *_: (307, TOKEN.encode())
        with self.assertRaises(RuntimeError) as error:
            self.coordinator.create()
        self.assertNotIn(TOKEN, str(error.exception))
        self.assertEqual(len(self.control.calls), 1)
        self.control.reply = self.reply
        with self.assertRaises(RuntimeError), self.trial():
            self.control.reply = lambda *_: (500, TOKEN.encode())
        self.assertEqual(self.control.calls[-1][:2], DELETE)

    def test_catalog(self):
        self.content = 200, dict(version=1, models=[dict(id='unrelated'), self.model])
        client = self.connect()
        client.request('GET', gateway.CATALOG)
        response = client.getresponse()
        self.assertNotIn(TOKEN, response.reason + str(response.headers))
        self.assertEqual(json.load(response), dict(version=1, models=[dict(self.model, baseUrl=gateway.ALIAS)]))
        method, path, headers, _ = self.control.calls[-1]
        self.assertEqual((method, path), ('GET', gateway.CATALOG))
        self.assertEqual(headers['Authorization'], 'Bearer ' + TOKEN)
        self.assertFalse(any(k.startswith('X-Lattis-') for k in headers))

    def test_ambiguous_or_missing_model(self):
        client = self.connect()
        for models in ([], [self.model, self.model]):
            self.content = 200, dict(version=1, models=models)
            client.request('GET', gateway.CATALOG)
            self.assertEqual(client.getresponse().status, 502)

    def test_unexpected_catalog_secret(self):
        self.content = 200, dict(version=1, models=[dict(self.model, debug=TOKEN)])
        client = self.connect()
        client.request('GET', gateway.CATALOG)
        response = client.getresponse()
        self.assertEqual(response.status, 502)
        self.assertEqual(response.read(), b'')

    def test_stream_before_completion(self):
        self.content = 200, (EVENT, DONE)
        self.control.proceed.clear()
        client = self.connect()
        body = b'{ "prompt_cache_key": "unchanged", "store": false }'
        try:
            forged = dict.fromkeys(gateway.PINS, 'private')
            forged.update({'Authorization': 'private', 'Host': 'elsewhere', 'Cookie': 'private',
                           'Accept': 'text/event-stream', 'x-lattis-trial': 'private', 'X-Lattis-Trial': 'fake'})
            client.request('POST', gateway.RESPONSES, body, forged)
            response = client.getresponse()
            self.assertEqual(response.read(len(EVENT)), EVENT)
        finally:
            self.control.proceed.set()
        self.assertEqual(response.read(), DONE)
        self.assertNotIn(TOKEN, response.reason + str(response.headers))
        method, path, headers, payload = self.control.calls[-1]
        self.assertEqual((method, path, payload), ('POST', gateway.RESPONSES, body))
        self.assertEqual(headers['Host'], self.control.url[7:])
        self.assertNotIn('Cookie', headers)
        expected = {'X-Lattis-Trial': TRIAL, 'X-Lattis-Pin-Model': 'gpt-6.3-astra',
                    'X-Lattis-Pin-Provider': 'openai', 'X-Lattis-Pin-Effort': 'medium',
                    'Authorization': 'Bearer ' + TOKEN}
        for key, value in expected.items():
            self.assertEqual(headers.get_all(key), [value])

    def test_close_waits_for_stream(self):
        self.content = 200, (EVENT, DONE)
        self.control.proceed.clear()
        closing_mapper = threading.Event()
        close = gateway._Mapper.server_close

        def drain(server):
            closing_mapper.set()
            close(server)

        with patch.object(gateway._Mapper, 'server_close', drain), ThreadPoolExecutor(1) as pool:
            trial = self.trial()
            _, path = trial.__enter__()
            relay = gateway._Loopback(('127.0.0.1', 0), gateway._Relay)
            relay.path = str(path)
            self.enterContext(serve(relay))
            client = self.enterContext(closing(HTTPConnection(*relay.server_address, timeout=3)))
            try:
                client.request('POST', gateway.RESPONSES, b'{}')
                response = client.getresponse()
                self.assertEqual(response.read(len(EVENT)), EVENT)
            finally:
                finished = pool.submit(trial.__exit__, None, None, None)
            try:
                self.assertTrue(closing_mapper.wait(2))
                self.assertFalse(finished.done())
                self.assertNotIn(DELETE, [call[:2] for call in self.control.calls])
            finally:
                self.control.proceed.set()
            self.assertEqual(response.read(), DONE)
            finished.result(timeout=2)
        self.assertEqual(self.control.calls[-1][:2], DELETE)

    def test_worker_timeout_drains_final_usage(self):
        self.content = 200, (b'data: start\n\n', b'data: more\n\n', EVENT, DONE)
        self.control.proceed.clear()
        seen = []
        checked = gateway._checked_blocks

        def observe(response, markers):
            for block in checked(response, markers):
                seen.append(block)
                yield block

        with patch.object(gateway, '_checked_blocks', observe), self.trial() as (_, path):
            with closing(HTTPConnection('localhost', timeout=2)) as client:
                client.sock = socket.socket(socket.AF_UNIX)
                client.sock.settimeout(2)
                client.sock.connect(str(path))
                client.request('POST', gateway.RESPONSES, b'{}')
                with client.getresponse() as response:
                    self.assertEqual(response.read(13), b'data: start\n\n')
            # The worker is gone. Only the host can still receive the final usage.
            self.control.proceed.set()
        self.assertEqual(b''.join(seen), b''.join(self.content[1]))
        self.assertEqual(self.control.calls[-1][:2], DELETE)
        self.assertEqual(sum(path == gateway.RESPONSES for _, path, _, _ in self.control.calls), 1)

    def test_json_bytes_and_zstd(self):
        data = b' { "usage" : {"input_tokens":123} }\n'
        self.content = 200, data
        client = self.connect()
        client.request('POST', gateway.RESPONSES, b'opaque', {'Content-Encoding': 'zstd'})
        self.assertEqual(client.getresponse().read(), data)
        self.assertEqual(self.control.calls[-1][2]['Content-Encoding'], 'zstd')
        self.assertEqual(self.control.calls[-1][3], b'opaque')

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
        self.assertEqual(len(self.control.calls), 1)

    def test_no_redirect_or_secret_error(self):
        client = self.connect()
        for status in (307, 403):
            self.content = status, TOKEN.encode()
            client.request('POST', gateway.RESPONSES, b'{}')
            response = client.getresponse()
            self.assertEqual(response.status, 502 if status == 307 else status)
            self.assertNotIn(TOKEN, response.reason + str(response.headers))
            self.assertEqual(response.read(), b'')
        self.assertEqual(len(self.control.calls), 3)

    def test_secret_across_stream_chunks(self):
        self.content = 200, (EVENT + TOKEN[:8].encode(), TOKEN[8:].encode())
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
