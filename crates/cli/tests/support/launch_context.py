"""Check each provider request against an isolated launch endpoint."""
import argparse
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

SOURCE = "lattis:branch-brief"
ROUTE = "/agent/launch-context"
FIRST = "brief only at first request"
SECOND = "externally edited brief"


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body=None, mime="application/json"):
        data = b"" if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode())
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        if data:
            self.wfile.write(data)

    def do_GET(self):
        if self.path == "/agent/model-catalog":
            self.reply(200, {"version": 1, "models": [{
                "id": "fixture", "provider": "fixture", "name": "fixture", "api": "openai-completions",
                "baseUrl": self.server.base, "reasoning": False, "input": ["text"],
                "cost": dict.fromkeys(["input", "output", "cacheRead", "cacheWrite"], 0),
                "contextWindow": 32768, "maxTokens": 1024
            }]})
            return
        self.server.reads.append((self.path, self.headers.get("Authorization")))
        case = self.server.case
        if self.path != ROUTE:
            self.reply(404)
        elif case in ("slow", "slow-body"):
            if case == "slow-body":
                self.send_response(200)
                self.send_header("Content-Length", "100")
                self.end_headers()
                self.wfile.write(b"{")
                self.wfile.flush()
            self.server.release.wait(8)
        elif case == "redirect":
            self.send_response(307)
            self.send_header("Location", self.server.base + "/receiver")
            self.end_headers()
        elif case == "failed":
            self.reply(503)
        elif case == "malformed":
            self.reply(200, b"{")
        elif case == "wrong-source":
            self.reply(200, {"source": "other", "text": FIRST})
        elif case == "wrong-type":
            self.reply(200, {"source": SOURCE, "text": [FIRST]})
        elif case == "blank":
            self.reply(200, {"source": SOURCE, "text": " "})
        elif case == "absent":
            self.reply(204)
        else:
            self.reply(200, {"source": SOURCE, "text": self.server.brief})

    def do_POST(self):
        assert self.path == "/v1/chat/completions", self.path
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(body)
        if self.server.case == "refresh" and len(self.server.requests) == 1:
            self.server.brief = SECOND
            call = {"index": 0, "id": "read", "type": "function", "function": {
                "name": "read", "arguments": json.dumps({"path": "file.txt"})}}
            delta, reason = {"role": "assistant", "tool_calls": [call]}, "tool_calls"
        else:
            delta, reason = {"role": "assistant", "content": "done"}, "stop"
        chunk = {"id": "r", "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
        self.reply(200, f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode(), "text/event-stream")


def check(binary, cwd, case):
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.base = f"http://127.0.0.1:{server.server_port}"
        server.case, server.brief, server.reads, server.requests = case, FIRST, [], []
        server.release = threading.Event()
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .02})
        thread.start()
        try:
            env = {"PATH": os.defpath, "HOME": str(cwd), "SAWYER_CONFIG_DIR": str(cwd),
                   "SAWYER_CONTEXT_URL": server.base + ROUTE}
            if case != "unbound":
                env.update(SAWYER_MCP_TOKEN_ENV="TEST_GRANT", TEST_GRANT="fixture-grant")
            (cwd / "settings.json").write_text(json.dumps({"branchBrief": case != "disabled"}))
            (cwd / "file.txt").write_text("read result")
            args = [binary, "--model-catalog-url", server.base + "/agent/model-catalog",
                    "--no-context-files", "--no-skills", "--tools", "read", "--json"]
            args += ["--resume", "context-refresh"] if case == "refresh" else ["--no-session"]

            def run(text):
                r = subprocess.run([*args, text], env=env, cwd=cwd, stdin=subprocess.DEVNULL,
                                   capture_output=True, timeout=10)
                assert r.returncode == 0, r.stderr

            run("first turn")
            if case == "refresh":
                assert len(server.requests) == 2
                server.brief = "resumed brief"
                run("resume turn")
                server.case = "absent"
                run("resume after deletion")
                expected = [FIRST, SECOND, "resumed brief", None]
                users = [m["content"] for m in server.requests[-1]["messages"] if m["role"] == "user"]
                assert users == ["first turn", "resume turn", "resume after deletion"], users
            else:
                expected = [FIRST if case == "present" else None]
            assert len(server.requests) == len(expected)
            for request, active in zip(server.requests, expected):
                prompt = request["messages"][0]["content"]
                assert prompt.count(SOURCE) == int(active is not None), prompt
                for text in [FIRST, SECOND, "resumed brief"]:
                    assert json.dumps(request).count(text) == int(active == text), request
                assert "fixture-grant" not in json.dumps(request)
            count = 0 if case in ("unbound", "disabled") else len(expected)
            assert server.reads == [(ROUTE, "Bearer fixture-grant")] * count, server.reads
        finally:
            server.release.set()
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    for case in ("present", "absent", "unbound", "disabled", "redirect", "slow", "slow-body", "failed",
                 "malformed", "blank", "wrong-type", "wrong-source", "refresh"):
        with tempfile.TemporaryDirectory() as temp:
            check(args.binary.resolve(), Path(temp), case)
