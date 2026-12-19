"""Exercise an extracted binary without a provider account or a user profile."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread


class Provider(BaseHTTPRequestHandler):
    def reply(self, mime, body):
        self.send_response(200)
        self.send_header('Content-Type', mime)
        self.end_headers()
        self.wfile.write(body.encode())

    def do_GET(self):
        if self.path != '/agent/model-catalog':
            return self.send_error(404)
        model = dict(id='fixture', name='fixture', api='openai-completions', provider='openai',
                     baseUrl=self.server.url, reasoning=False, input=['text'], contextWindow=100000,
                     maxTokens=512, cost=dict(input=0, output=0, cacheRead=0, cacheWrite=0))
        self.reply('application/json', json.dumps(dict(version=1, models=[model])))

    def do_POST(self):
        if self.path != '/v1/chat/completions':
            return self.send_error(404)
        messages = json.loads(self.rfile.read(int(self.headers['Content-Length'])))['messages']
        self.server.requests.append(messages)
        if len(self.server.requests) == 1:
            function = dict(name='exec', arguments=json.dumps(dict(code='String(6 * 7);')))
            tool = dict(index=0, id='multiply', type='function', function=function)
            delta, reason = dict(role='assistant', tool_calls=[tool]), 'tool_calls'
        else:
            delta, reason = dict(role='assistant', content='fixture complete'), 'stop'
        chunk = dict(id='fixture', choices=[dict(index=0, delta=delta, finish_reason=reason)])
        self.reply('text/event-stream', f'data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n')


def session(binary, cwd, env, url, saved=None):
    args = [binary, 'acp', '--model-catalog-url', url + '/agent/model-catalog', '--no-context-files',
            '--no-skills', '--code-mode', '--tools', 'read,exec', '--allow-tools', 'exec']
    updates = []

    def call(method, **params):
        proc.stdin.write(json.dumps(dict(jsonrpc='2.0', method=method, id=method, params=params)) + '\n')
        proc.stdin.flush()
        for line in proc.stdout:
            row = json.loads(line)
            if row.get('id') == method:
                return row['result']
            if 'id' in row:
                raise ValueError('Unexpected ACP request')
            if row['method'] == 'session/update':
                updates.append(row['params']['update'])
        raise ValueError('ACP closed before response')

    with subprocess.Popen(args, cwd=cwd, env=env, text=True, encoding='utf-8',
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            call('initialize', protocolVersion=1, clientCapabilities={'_meta': {'dev.sawyer/host': 1}})
            if saved:
                call('session/load', sessionId=saved, cwd=cwd, mcpServers=[])
            else:
                saved = call('session/new', cwd=cwd, mcpServers=[])['sessionId']
                result = call('session/prompt', sessionId=saved, prompt=[dict(type='text', text='multiply')])
                if result['stopReason'] != 'end_turn':
                    raise ValueError('Unexpected stop reason')
            call('session/close', sessionId=saved)
            proc.stdin.close()
            if proc.wait(timeout=10) or not any(u.get('toolCallId') == 'multiply' and
                                                u.get('status') == 'completed' for u in updates):
                raise ValueError('Missing completed tool call')
            return saved
        finally:
            if proc.poll() is None:
                proc.kill()


def exercise(binary, previous=None):
    with tempfile.TemporaryDirectory() as cwd, ThreadingHTTPServer(('127.0.0.1', 0), Provider) as server:
        server.url = f'http://127.0.0.1:{server.server_port}'
        server.requests = []
        Thread(target=server.serve_forever, daemon=True).start()
        env = dict(HOME=cwd, USERPROFILE=cwd, SAWYER_CONFIG_DIR=cwd)
        if 'SystemRoot' in os.environ:
            env['SystemRoot'] = os.environ['SystemRoot']
        try:
            saved = session(previous or binary, cwd, env, server.url)
            session(binary, cwd, env, server.url, saved)
            if previous:
                session(previous, cwd, env, server.url, saved)
            if len(server.requests) != 2 or not any(m['role'] == 'tool' and m['content'] == '42'
                                                   for m in server.requests[1]):
                raise ValueError('Missing JavaScript result in provider request')
            result = subprocess.check_output(
                [binary, '--print', '--no-session', '--no-tools', '--no-context-files', '--no-skills',
                 '--model-catalog-url', server.url + '/agent/model-catalog', 'hello'],
                cwd=cwd, env=env, text=True, timeout=30, stdin=subprocess.DEVNULL)
            if result.strip() != 'fixture complete' or len(server.requests) != 3:
                raise ValueError('Unexpected standalone output')
        finally:
            server.shutdown()


if __name__ == '__main__':
    exercise(*(str(Path(arg).resolve()) for arg in sys.argv[1:]))
