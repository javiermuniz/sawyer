"""Host trial controller and unprivileged sidecar relay. Only the host authenticates to Lattis."""

from contextlib import closing, contextmanager
from http.client import HTTPConnection, HTTPException
from http.server import BaseHTTPRequestHandler
import json
from pathlib import Path
import re
import select
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time


HOST = '127.0.0.1'
PORT = 8181
ALIAS = f'http://{HOST}:{PORT}'
CATALOG = '/agent/model-catalog'
RESPONSES = '/v1/responses'
PINS = {'X-Lattis-Pin-Provider': 'openai', 'X-Lattis-Pin-Model': 'gpt-6.3-astra',
        'X-Lattis-Pin-Effort': 'medium'}
TIMEOUT = None  # The worker deadline ends the relay. Do not disconnect a quiet response.
BLOCK = 65536


def _id(value):
    if not isinstance(value, str) or not re.fullmatch(
            r'[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}', value):
        raise ValueError('Invalid benchmark ID')
    return value


def _endpoint(url):
    # Do not normalize userinfo, escapes, whitespace or alternate host names.
    match = isinstance(url, str) and re.fullmatch(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})/?', url)
    if not match or int(match[1]) > 65535:
        raise ValueError('Invalid local endpoint')
    return int(match[1])


def _json(response):
    limit = 1 << 20
    data = response.read(limit + 1)
    if len(data) > limit or response.length:
        raise ValueError('Invalid local response size')
    result = json.loads(data)
    if not isinstance(result, dict):
        raise ValueError('Expected a JSON object')
    return result


def profile(socket_path, model):
    with closing(HTTPConnection(HOST, timeout=15)) as conn:
        conn.sock = socket.socket(socket.AF_UNIX)
        conn.sock.settimeout(15)
        conn.sock.connect(str(socket_path))
        conn.request('GET', CATALOG)
        with conn.getresponse() as response:
            if response.status != 200:
                raise ValueError('Trial catalog unavailable')
            entry, = _json(response)['models']
    if (entry['id'] != model or entry['api'] != 'openai-responses' or entry['baseUrl'] != ALIAS
            or entry['reasoning'] is not True):
        raise ValueError('Unexpected trial catalog')
    limits = {key: entry[key] for key in ('contextWindow', 'maxTokens')}
    if not all(type(v) is int and v > 0 for v in limits.values()):
        raise ValueError('Missing model limits')
    return limits


class Coordinator:
    def __init__(self, control_url: str, data_dir: Path, binary: Path, *, token=None):
        self.port = _endpoint(control_url)
        self.data_dir = data_dir.resolve()
        self.binary = binary.resolve()
        if token is not None and not re.fullmatch(r'[!-~]{12,4096}', token):
            raise ValueError('Invalid daemon token')
        self.token = token
        self.auth = {'Authorization': 'Bearer ' + token} if token else {}

    def check_build(self, version):
        with closing(HTTPConnection(HOST, self.port, timeout=15)) as conn:
            conn.request('GET', '/health')
            with conn.getresponse() as response:
                info = _json(response) if response.status == 200 else {}
        if info.get('status') != 'ok' or version != f"lattisd {info.get('version')} ({info.get('build')})":
            raise ValueError('Daemon and exporter builds differ')

    def _control(self, path, payload=None):
        # HTTPConnection uses neither environment proxies nor redirect handlers.
        method = 'DELETE' if payload is None else 'POST'
        body = None if payload is None else json.dumps(payload).encode()
        try:
            with closing(HTTPConnection(HOST, self.port, timeout=15)) as conn:
                conn.request(method, '/control/workloads' + path, body,
                             {**self.auth, 'Content-Type': 'application/json'})
                with conn.getresponse() as response:
                    if method == 'DELETE' and response.status == 204:
                        return
                    if method == 'POST' and response.status in (200, 201):
                        return _json(response)
                    raise RuntimeError(f'Workload control {method} failed: HTTP {response.status}')
        except (OSError, HTTPException, ValueError, RecursionError):
            pass
        raise RuntimeError(f'Workload control {method} failed')

    def create(self) -> str:
        return _id(self._control('', {}).get('workload_id'))

    @contextmanager
    def trial(self, workload_id, agent, version, configuration, ttl_secs, *, admission=None):
        path = f'/{_id(workload_id)}/trials'
        if type(ttl_secs) is not int or not 1 <= ttl_secs <= 3600:
            raise ValueError('Invalid recording interval')
        deadline = time.monotonic() + ttl_secs
        result = self._control(path, dict(agent=agent, version=version, configuration=configuration,
                                          ttl_secs=ttl_secs))
        trial_id = _id(result.get('trial_id'))
        try:
            if result.keys() != {'trial_id'}:
                raise ValueError('Unexpected trial response')
            with tempfile.TemporaryDirectory(dir='/tmp') as directory:
                socket_path = Path(directory) / 'gateway.sock'
                with _Mapper(str(socket_path), _Request) as server:
                    server.port, server.auth = self.port, self.auth
                    server.trial_id, server.deadline = trial_id, deadline
                    server.markers = [trial_id.encode(), f'{HOST}:{self.port}'.encode()]
                    if self.token:
                        server.markers.append(self.token[:12].encode())
                    server.closing = threading.Event()
                    server.admission = admission
                    server.dispatch = threading.Lock()
                    # Docker can remap the relay UID. The private parent excludes other host users.
                    # Only the relay sees the socket mount. The measured worker never sees it.
                    socket_path.chmod(0o622)
                    thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
                    thread.start()
                    try:
                        yield trial_id, socket_path
                    finally:
                        server.closing.set()
                        server.shutdown()
                        thread.join()
                if admission is not None and time.monotonic() >= deadline:
                    admission.stopped = True
        finally:
            self._control(f'{path}/{trial_id}')

    def export(self, workload_id, trial_id=None) -> bytes:
        args = [self.binary, 'usage', 'export', '--workload', _id(workload_id)]
        if trial_id is not None:
            args.extend(['--trial', _id(trial_id)])
        try:
            result = subprocess.run(args, env={'LATTIS_DATA_DIR': str(self.data_dir)},
                                    stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                    stdout=subprocess.PIPE, timeout=60)
            if result.returncode == 0:
                return result.stdout
        except (OSError, subprocess.TimeoutExpired):
            pass
        raise RuntimeError('Offline receipt export failed')


class _Bounded(socketserver.ThreadingMixIn):
    daemon_threads = True

    def server_activate(self):
        self.slots = threading.BoundedSemaphore(16)
        super().server_activate()

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        super().process_request(request, client_address)

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()

    def handle_error(self, request, client_address):
        # Never print transport exceptions, paths or request data.
        pass


class _Mapper(_Bounded, socketserver.UnixStreamServer):
    # server_close joins outstanding handlers before the controller closes the trial.
    daemon_threads = False

    def active(self):
        return not self.closing.is_set() and time.monotonic() < self.deadline


def _checked_blocks(response, markers):
    # Hold only a possible marker prefix. An SSE event must not wait for the next event.
    prefixes = {marker[:n] for marker in markers for n in range(1, len(marker))}
    longest = max(map(len, markers)) - 1
    pending = b''
    while block := response.read1(BLOCK):
        data = pending + block
        if any(marker in data for marker in markers):
            raise ValueError('Private endpoint in response')
        keep = min(len(data), longest)
        while keep and data[-keep:] not in prefixes:
            keep -= 1
        cut = len(data) - keep
        if cut:
            yield data[:cut]
        pending = data[cut:]
    if response.length:
        raise ValueError('Short response')
    if pending:
        yield pending


class _Request(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    timeout = 30

    def log_message(self, *args):
        pass

    def send_error(self, code, *args):
        self.close_connection = True
        self.send_response_only(code)
        self.send_header('Connection', 'close')
        self.send_header('Content-Length', '0')
        self.end_headers()

    def _body(self, remaining):
        while remaining:
            data = self.rfile.read1(min(remaining, BLOCK))
            if not data:
                raise ValueError('Short request')
            remaining -= len(data)
            yield data

    def do_GET(self):
        self._forward(CATALOG)

    def do_POST(self):
        self._forward(RESPONSES)

    def _forward(self, target):
        self.close_connection = True
        if self.requestline != f'{self.command} {target} HTTP/1.1':
            return self.send_error(404)
        lengths = self.headers.get_all('Content-Length', [])
        if 'Transfer-Encoding' in self.headers or len(lengths) > 1:
            return self.send_error(400)
        # Build fresh headers. Never forward worker credentials, pins or attribution.
        headers = {**self.server.auth, 'Connection': 'close'}
        body = None
        if target == CATALOG:
            if lengths not in ([], ['0']):
                return self.send_error(400)
        else:
            if not lengths or not re.fullmatch('[1-9][0-9]{0,8}', lengths[0]):
                return self.send_error(400)
            headers.update({'Content-Type': 'application/json', 'Content-Length': lengths[0]})
            encoding = self.headers.get('Content-Encoding', 'identity')
            if encoding not in ('identity', 'zstd'):
                return self.send_error(415)
            if encoding == 'zstd':
                headers['Content-Encoding'] = 'zstd'
            if self.headers.get('Accept') == 'text/event-stream':
                headers['Accept'] = 'text/event-stream'
            body = self._body(int(lengths[0]))
            headers.update(PINS)
            headers['X-Lattis-Trial'] = self.server.trial_id

        if target == CATALOG:
            return self._send(target, body, headers)
        with self.server.dispatch:
            if not self.server.active():
                return self.send_error(403)
            if self.server.admission is not None and not self.server.admission.admit():
                return self.send_error(403)
            self._send(target, body, headers)

    def _send(self, target, body, headers):
        # The ledger export can outlast the remaining recording interval.
        if not self.server.active():
            return self.send_error(403)
        self.started = False
        try:
            with closing(HTTPConnection(HOST, self.server.port, timeout=max(1, self.server.deadline - time.monotonic()))) as conn:
                conn.request(self.command, target, body, headers)
                with conn.getresponse() as response:
                    self._reply(target, response)
        except (OSError, HTTPException, ValueError, KeyError, TypeError, RecursionError):
            # Leave a partial stream incomplete. Never append an HTTP error to an SSE event.
            if target == RESPONSES and self.server.admission is not None:
                self.server.admission.stopped = True
            if not self.started:
                self.send_error(502)

    def _reply(self, target, response):
        if response.status != 200 or response.getheader('Content-Encoding', 'identity') != 'identity':
            return self.send_error(response.status if 400 <= response.status <= 599 else 502)
        media = response.headers.get_content_type()
        markers = self.server.markers
        if target == CATALOG:
            catalog = _json(response)
            if catalog.get('version') != 1:
                raise ValueError('Unsupported catalog')
            # The ordinary catalog can include unrelated or private model names.
            model, = (m for m in catalog['models'] if m['id'] == PINS['X-Lattis-Pin-Model'])
            data = json.dumps(dict(version=1, models=[dict(model, baseUrl=ALIAS)])).encode()
            if any(marker in data for marker in markers):
                return self.send_error(502)
            blocks = [data]
            media = 'application/json'
        elif media in ('application/json', 'text/event-stream'):
            blocks = _checked_blocks(response, markers)
        else:
            return self.send_error(502)
        self.started = True
        self.send_response_only(200)
        self.send_header('Content-Type', media)
        self.send_header('Connection', 'close')
        self.send_header('Transfer-Encoding', 'chunked')
        # A timed-out worker cannot read the response. Keep reading from Lattis
        # so it can record final usage. Never suppress upstream read failures.
        try:
            self.end_headers()
            connected = True
        except OSError:
            connected = False
        for block in blocks:
            if time.monotonic() >= self.server.deadline:
                raise TimeoutError('Recording expired during response')
            if connected:
                try:
                    self.wfile.write(b'%x\r\n' % len(block) + block + b'\r\n')
                except OSError:
                    connected = False
        if connected:
            try:
                self.wfile.write(b'0\r\n\r\n')
            except OSError:
                pass


class _Loopback(_Bounded, socketserver.TCPServer):
    pass


class _Relay(socketserver.BaseRequestHandler):
    def handle(self):
        with socket.socket(socket.AF_UNIX) as upstream:
            upstream.settimeout(TIMEOUT)
            upstream.connect(self.server.path)
            self.request.settimeout(TIMEOUT)
            peers = {self.request: upstream, upstream: self.request}
            while peers:
                ready, _, _ = select.select(list(peers), [], [], TIMEOUT)
                if not ready:
                    return
                for source in ready:
                    data = source.recv(BLOCK)
                    if data:
                        peers[source].sendall(data)
                    else:
                        peers.pop(source).shutdown(socket.SHUT_WR)
                        if source is upstream:
                            return


if __name__ == '__main__':
    if len(sys.argv) != 3 or sys.argv[1] != 'relay':
        sys.exit('Usage: gateway.py relay /path/to/socket')
    if not Path(sys.argv[2]).is_socket():
        sys.exit('Missing private relay socket')
    with _Loopback((HOST, PORT), _Relay) as relay:
        relay.path = sys.argv[2]
        print('{"ready":true}', flush=True)
        relay.serve_forever()
