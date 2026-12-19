"""Run ACP fixture requests over the process pipes."""
from contextlib import contextmanager
import json
from queue import Queue
import subprocess
from threading import Thread


class Client:
    def __init__(self, process, cwd, session, mcp_servers):
        self.process = process
        self.rows = Queue()

        def collect():
            for line in process.stdout:
                self.rows.put(line)
            self.rows.put(None)

        self.reader = Thread(target=collect, daemon=True)
        self.reader.start()
        self.call("initialize", protocolVersion=1, clientCapabilities={"_meta": {"dev.sawyer/host": 1}})
        self.updates = []
        if session is None:
            self.opened = self.call("session/new", cwd=str(cwd), mcpServers=mcp_servers)
            self.session = self.opened["sessionId"]
        else:
            self.session = session
            self.opened = self.call("session/load", sessionId=session, cwd=str(cwd), mcpServers=[])

    def send(self, method, identifier, **params):
        self.write(dict(jsonrpc="2.0", id=identifier, method=method, params=params))

    def write(self, row):
        self.process.stdin.write(json.dumps(row) + "\n")
        self.process.stdin.flush()

    def read(self, timeout=10):
        line = self.rows.get(timeout=timeout)
        assert line, "ACP closed before its response"
        row = json.loads(line)
        assert row["jsonrpc"] == "2.0", row
        return row

    def response(self, identifier):
        while True:
            row = self.read()
            if "id" in row:
                assert row["id"] == identifier, row
                return row
            if row["method"] == "_dev.sawyer/event":
                assert row["params"]["runId"] is None and row["params"]["event"]["type"], row
            else:
                assert row["method"] == "session/update", row
                self.updates.append(row["params"]["update"])

    def call(self, method, **params):
        self.send(method, method, **params)
        row = self.response(method)
        assert "result" in row, row
        return row["result"]

    def prompt(self, text, **params):
        self.send("session/prompt", "p", sessionId=self.session, prompt=[dict(type="text", text=text)], **params)


@contextmanager
def connect(args, cwd, env, session=None, mcp_servers=(), **options):
    with subprocess.Popen([args[0], "acp", *args[1:]], cwd=cwd, env=env, text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, **options) as process:
        try:
            client = Client(process, cwd, session, mcp_servers)
            yield client
            client.call("session/close", sessionId=client.session)
            process.stdin.close()
            assert process.wait(timeout=10) == 0
            client.reader.join(timeout=5)
            assert client.rows.get(timeout=5) is None, "unexpected ACP output after the response"
        finally:
            if process.poll() is None:
                process.kill()
