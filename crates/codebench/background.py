"""Measure scheduling with a local scripted provider, not a paid model. Linux only."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'cli/tests/support'))
from terminal_driver import Terminal


class Provider(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        payload = self.rfile.read(int(self.headers['Content-Length']))
        self.server.requests.append(payload)
        messages = json.loads(payload)['messages']
        index = len(self.server.requests)
        mode = self.server.mode
        delay = self.server.delay_ms
        command = f'echo start >> launches; sleep {(delay + 1500) / 1000}; echo finished-$((6*7))'
        reason = 'tool_calls'
        name = 'bash'
        if index == 1:
            args = {'command': command}
            if mode == 'explicit':
                args['run_in_background'] = True
            elif mode != 'foreground':
                args['yield_time_ms'] = delay
        elif index == 2:
            args = {'command': 'sleep 0.7; echo independent'}
        elif index == 3 and mode in ('explicit', 'yield'):
            name = 'manage_job'
            args = {'action': 'wait', 'job_id': re.search(r'job_[0-9a-f]+', str(messages))[0]}
        else:
            reason = 'stop'
            text = 'bench-complete' if 'finished-42' in str(messages) else 'bench-independent-done'
            delta = {'role': 'assistant', 'content': text}
        if reason == 'tool_calls':
            delta = {'role': 'assistant', 'tool_calls': [{'index': 0, 'type': 'function', 'id': f'call-{index}',
                     'function': {'name': name, 'arguments': json.dumps(args)}}]}
        chunk = {'id': 'fixture', 'model': 'fixture', 'object': 'chat.completion.chunk', 'created': 10,
                 'choices': [{'index': 0, 'delta': delta, 'finish_reason': reason}]}
        data = f'data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n'.encode()
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def measure(binary, server, mode):
    with tempfile.TemporaryDirectory() as tmp:
        server.mode = mode
        server.requests = []
        profile = {'api': 'openai-completions', 'model': 'fixture', 'contextWindow': 32768,
                   'maxTokens': 512, 'baseUrl': f'http://127.0.0.1:{server.server_port}'}
        Path(tmp, 'settings.json').write_text(json.dumps({'providerProfile': profile}))
        env = {'HOME': tmp, 'PATH': os.environ['PATH'], 'SAWYER_CONFIG_DIR': tmp,
               'TERM': 'xterm-256color', 'LANG': 'C.UTF-8'}
        argv = [binary, '--no-session', '--no-skills', '--no-context-files', '--tools', 'bash,manage_job', '-i', 'benchmark']
        start = time.monotonic()
        with Terminal(argv, tmp, env) as terminal:
            while b'bench-complete' not in terminal.screen:
                if time.monotonic() - start > server.delay_ms / 1000 + 12:
                    raise RuntimeError((mode, terminal.screen[-1400:]))
                terminal.read_output()
            elapsed = time.monotonic() - start
            terminal.send(b'\x04')
            terminal.wait_success()
        requests = server.requests
        assert Path(tmp, 'launches').read_text().splitlines() == ['start']
        assert requests[-1].count(b'finished-42') == 1 and b'independent' in requests[-1]
        assert len(requests) == (3 if mode == 'foreground' else 4), len(requests)
        return {'mode': mode, 'seconds': round(elapsed, 3), 'requests': len(requests),
                'request_bytes': sum(map(len, requests))}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--yield-ms', type=int, default=15000)
    args = parser.parse_args()
    with http.server.HTTPServer(('127.0.0.1', 0), Provider) as server:
        server.delay_ms = args.yield_ms
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for mode in ('foreground', 'explicit', 'yield', 'notification'):
            print(json.dumps(measure(str(args.binary.resolve()), server, mode)), flush=True)
        server.shutdown()
