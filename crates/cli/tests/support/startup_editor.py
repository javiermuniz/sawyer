"""Control startup with an MCP barrier instead of relying on disk latency."""
import json
import os
from pathlib import Path
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from terminal_driver import Terminal


class Server(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        mime = 'application/json'
        status = 200
        if self.path == '/v1/chat/completions':
            self.server.requests.append(request)
            mime = 'text/event-stream'
            body = (b'data: {"choices":[{"index":0,"delta":{"role":"assistant",'
                    b'"content":"draft-accepted"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
        elif request['method'] == 'notifications/initialized':
            status, body = 202, b''
        else:
            if request['method'] == 'initialize':
                result = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}},
                          'serverInfo': {'name': 'fixture', 'version': '1'}}
            else:
                assert request['method'] == 'tools/list'
                self.server.listing.set()
                assert self.server.release.wait(12)
                if self.server.cancelled:
                    return
                result = {'tools': []}
            response = {'result': result}
            if self.server.fail and request['method'] == 'tools/list':
                response = {'error': {'code': -32603, 'message': 'fixture refused discovery'}}
            body = json.dumps({'jsonrpc': '2.0', 'id': request['id'], **response}).encode()
        self.send_response(status)
        self.send_header('Content-Type', mime)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def check(binary, home, scenario):
    home.mkdir()
    with ThreadingHTTPServer(('127.0.0.1', 0), Server) as server:
        server.requests = []
        server.release = threading.Event()
        server.listing = threading.Event()
        server.fail = scenario == 'error'
        server.cancelled = scenario == 'quit'
        base = f'http://127.0.0.1:{server.server_port}'
        profile = {'api': 'openai-completions', 'model': 'fixture', 'contextWindow': 32768,
                   'maxTokens': 512, 'baseUrl': base}
        (home / 'settings.json').write_text(json.dumps({'providerProfile': profile}))
        config = home / 'mcp.json'
        config.write_text(json.dumps({'mcpServers': {'barrier': {'url': base + '/mcp'}}}))
        env = {'HOME': str(home), 'SAWYER_CONFIG_DIR': str(home), 'TERM': 'xterm-256color',
               'PATH': os.environ['PATH'], 'LANG': 'C.UTF-8'}
        argv = [binary, '--no-skills', '--no-context-files', '--mcp-config', str(config)]
        with Terminal(argv, home, env) as term:
            worker = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
            worker.start()
            try:
                term.until(b'Starting')
                assert server.listing.wait(5), term.screen[-500:]
                if server.cancelled:
                    term.send(b'\x04')
                    term.wait_success()
                    assert not server.requests and b'\x1b]5524;' not in term.screen
                    return
                term.send(b'\x1b[200~ping\x1b[201~')
                term.until(b'ping')
                term.send(b'\x1b[D\r')
                term.until(b'Enter')
                assert b'\x1b]5524;' not in term.screen and not server.requests
                server.release.set()
                if server.fail:
                    term.until(b'not sent or saved')
                    term.until(b'barrier')
                    assert b'\x1b[?2004l' in term.screen
                    assert b'\x1b]5524;' not in term.screen and not server.requests
                    return
                term.until(b'\x1b]5524;state;{"state":"idle"}')
                assert term.screen.count(b'\x1b[6n') == 1
                assert not server.requests
                # The cursor was before the final g. Only this Enter can submit.
                term.command('X', b'\x1b]5524;state;{"state":"busy"}')
                term.until(b'\x1b]5524;state;{"state":"idle"}')
                assert len(server.requests) == 1
                assert server.requests[0]['messages'][-1]['content'] == 'pinXg'
                term.send(b'\x04')
                term.wait_success()
            finally:
                server.release.set()
                server.shutdown()
                worker.join()


for case in ['ready', 'error', 'quit']:
    check(sys.argv[1], Path(sys.argv[2]) / case, case)
