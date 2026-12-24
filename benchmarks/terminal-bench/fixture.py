"""A synthetic Responses endpoint. It has no upstream transport."""

from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import time

MODEL = 'gpt-6.3-astra'
BASE = 'http://127.0.0.1:8181'
DELAY_MS = 65
MARKER = str(137 * 241)
PROMPT = 'Use one tool to multiply 137 by 241, then reply with just the number.'
MODEL_INFO = dict(id=MODEL, name=MODEL, api='openai-responses', provider='openai',
                  baseUrl=BASE, reasoning=True, input=['text'], contextWindow=128000,
                  maxTokens=4096, cost=dict(input=0, output=0, cacheRead=0, cacheWrite=0))


def emit(data):
    print(json.dumps(data, separators=(',', ':')), flush=True)


def tool_request(names, workspace=False):
    command = 'echo $((137 * 241))'
    if workspace:
        command += ' > result.txt && cat result.txt'
    if 'functions.exec' in names:
        code = 'text(137 * 241)'
        if workspace:
            code = 'text(await tools.exec_command(' + json.dumps({'cmd': command}) + '))'
        return dict(type='custom_tool_call', name='exec', namespace='functions', input=code,
                    id='ctc_1', call_id='call_1', status='completed')
    if 'bash' in names:
        return dict(type='function_call', name='bash', arguments=json.dumps({'command': command}),
                    id='fc_1', call_id='call_1', status='completed')
    raise ValueError('Expected an arithmetic tool')


def tool_names(tools, prefix=''):
    for item in tools:
        name = prefix + item.get('name', item['type'])
        if item['type'] == 'namespace':
            yield from tool_names(item['tools'], name + '.')
        else:
            yield name


def stream(turn, item, usage):
    response = dict(id=f'resp_{turn}', object='response', model=MODEL, created_at=1700000000,
                    status='in_progress', reasoning={'effort': 'medium'}, output=[])
    yield 'response.created', dict(response=response)
    fields = dict(item_id=item['id'], output_index=0)
    if item['type'] == 'custom_tool_call':
        yield 'response.output_item.added', dict(output_index=0, item=dict(item, status='in_progress', input=''))
        yield 'response.custom_tool_call_input.delta', dict(fields, delta=item['input'])
        yield 'response.custom_tool_call_input.done', dict(fields, input=item['input'])
    elif item['type'] == 'function_call':
        yield 'response.output_item.added', dict(output_index=0, item=dict(item, status='in_progress', arguments=''))
        yield 'response.function_call_arguments.delta', dict(fields, delta=item['arguments'])
        yield 'response.function_call_arguments.done', dict(fields, arguments=item['arguments'])
    else:
        yield 'response.output_item.added', dict(output_index=0, item=dict(item, status='in_progress', content=[]))
        fields['content_index'] = 0
        part = item['content'][0]
        yield 'response.content_part.added', dict(fields, part=dict(part, text=''))
        yield 'response.output_text.delta', dict(fields, delta=part['text'])
        yield 'response.output_text.done', dict(fields, text=part['text'])
        yield 'response.content_part.done', dict(fields, part=part)
    yield 'response.output_item.done', dict(output_index=0, item=item)
    yield 'response.completed', dict(response=dict(response, status='completed', output=[item], usage=usage))


class Fixture(BaseHTTPRequestHandler):
    workspace = False
    record = staticmethod(emit)

    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path != '/agent/model-catalog':
            return self.send_error(404)
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(json.dumps(dict(version=1, models=[MODEL_INFO])).encode())

    def do_POST(self):
        if self.path != '/v1/responses':
            return self.send_error(404)
        n = int(self.headers.get('Content-Length', '0'))
        if not 0 < n <= 4_000_000:
            return self.send_error(400)
        data = json.loads(self.rfile.read(n))
        tools = list(data.get('tools', []))
        for entry in data['input']:
            if entry.get('type') == 'additional_tools':
                tools.extend(entry['tools'])
        names = list(tool_names(tools))
        turn = self.server.turn = self.server.turn + 1
        outputs = [i.get('output') for i in data['input']
                   if i.get('type') in ('function_call_output', 'custom_tool_call_output')]
        read_ok = any(MARKER in json.dumps(o) for o in outputs)
        result_bytes = sum(len(json.dumps(o, ensure_ascii=False).encode()) for o in outputs)
        usage = dict(input_tokens=100 * turn, input_tokens_details={'cached_tokens': 20 * turn, 'cache_write_tokens': 0},
                     output_tokens=10, output_tokens_details={'reasoning_tokens': 3}, total_tokens=100 * turn + 10)
        self.record(dict(request_id=f'fixture-{turn}', model=data['model'], effort=data.get('reasoning', {}).get('effort'),
                  tools=names, schema_bytes=len(json.dumps(tools, separators=(',', ':'), ensure_ascii=False).encode()),
                  usage=usage, tool_result_ok=read_ok, tool_result_bytes=result_bytes,
                  kind='tool' if turn == 1 else 'answer'))
        # Keep even fast clients alive for at least one 50 ms RSS sample.
        time.sleep(DELAY_MS / 1000)
        if turn == 1:
            item = tool_request(names, self.workspace)
        else:
            part = dict(type='output_text', text=MARKER if read_ok else 'wrong', annotations=[])
            item = dict(type='message', id='msg_2', status='completed', role='assistant', content=[part])
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for seq, (kind, fields) in enumerate(stream(turn, item, usage)):
            body = json.dumps(dict(type=kind, sequence_number=seq, **fields))
            self.wfile.write(f'event: {kind}\ndata: {body}\n\n'.encode())
        self.wfile.write(b'data: [DONE]\n\n')


if __name__ == '__main__':
    with HTTPServer(('127.0.0.1', 8181), Fixture) as server:
        server.turn = 0
        emit({'ready': True})
        server.serve_forever()
