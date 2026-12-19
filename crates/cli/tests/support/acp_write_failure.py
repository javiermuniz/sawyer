"""Exercise prompt admission, a bound stream, and owner release against real file limits."""
from acp_client import connect
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import resource
import signal
import sys
import threading

from interactive_parent import Provider


def completion(client):
    events = []
    while True:
        row = client.read()
        if row.get("method") == "session/update":
            continue
        if "id" in row:
            assert row["id"] == "p", row
            return events, row
        assert row["method"] == "_dev.sawyer/event", row
        params = row["params"]
        assert params["sessionId"] == client.session and params["requestId"] == "p" and params["runId"], row
        events.append(params["event"])


def check(binary, folder, server):
    sessions = folder / "sessions"
    env = {"PATH": os.environ["PATH"], "HOME": str(folder), "SAWYER_CONFIG_DIR": str(folder),
           "SAWYER_SESSION_DIR": str(sessions)}
    (folder / "settings.json").write_text(json.dumps({"providerProfile": {
        "api": "openai-completions", "model": "fixture", "contextWindow": 32768, "maxTokens": 512,
        "baseUrl": f"http://127.0.0.1:{server.server_port}"}}))
    base = [binary, "--no-skills", "--no-tools", "--no-context-files"]
    # A large seed keeps this short run on the append path. Calibration uses
    # an identical copy and the actual append boundaries of this executable.
    stamp = "2026-01-01T00:00:00Z"
    with connect([*base, "--resume", "probe"], folder, env) as client:
        assert client.session == "probe"
    probe, = sessions.rglob("probe.session")
    source = probe.parent.parent / "seed.jsonl"
    source.write_text("\n".join(map(json.dumps, [
        {"type": "session", "version": 3, "id": "fixture", "cwd": str(folder), "timestamp": stamp},
        {"type": "message", "id": "seed", "parentId": None, "timestamp": stamp,
         "message": {"role": "user", "content": "old " * 5000, "timestamp": 0}},
        {"type": "session_info", "id": "title", "parentId": "seed", "timestamp": stamp,
         "name": "Write failure fixture"},
    ])) + "\n")
    args = [*base, "--resume", "fixture"]
    with connect(args, folder, env) as client:
        assert client.session == "fixture"
    image, = sessions.rglob("fixture.session")
    seed = image.read_bytes()
    with connect(args, folder, env) as client:
        client.prompt("saved prompt")
        _, answer = completion(client)
        assert answer["result"]["stopReason"] == "end_turn", answer
    result = image.read_bytes()
    assert result.startswith(seed)
    frame = b"LATDL011"
    positions = [i for i in range(len(seed), len(result)) if result.startswith(frame, i)]
    assert len(positions) >= 6 and positions[0] == len(seed)
    assert len(server.requests) == 1

    for stage, position in [("claim", positions[1]), ("bound", positions[3]), ("release", positions[-1])]:
        image.write_bytes(seed)
        first = len(server.requests)
        # Keep Python's ignored SIGXFSZ so the write returns EFBIG.
        with connect(args, folder, env, restore_signals=False) as client:
            limit = position + len(frame)
            children = set()
            for entry in Path(f"/proc/{client.process.pid}/task").glob("*/children"):
                children.update(map(int, entry.read_text().split()))
            worker, = children
            resource.prlimit(worker, resource.RLIMIT_FSIZE, (limit, limit))
            client.prompt("saved prompt")
            events, answer = completion(client)
            if stage == "claim":
                assert not events
                assert answer["error"]["message"] == "the prompt was saved, but the run could not start. Reopen the session to continue."
                client.prompt("another input")
                assert client.response("p")["error"]["message"] == "session requires reopen"
                client.send("session/load", "load", cwd=str(folder), mcpServers=[], sessionId=client.session)
                assert client.response("load")["error"]["message"] in ("session requires reopen", "session already open")
            else:
                kinds = [r["type"] for r in events]
                assert kinds[0] == "agent_start" and "agent_end" in kinds, events
                failures = [r["error"] for r in events if r["type"] == "run_error"]
                final_error = "the session could not be saved. Reopen it before continuing."
                assert failures.pop() == final_error
                assert answer["error"]["message"] == final_error
                if stage == "bound":
                    assert len(failures) == 1 and "File too large" in failures[0], failures
                else:
                    assert not failures and "message_end" in kinds
        assert len(server.requests) - first == int(stage == "release")
        if stage == "claim":
            with connect(base, folder, env, session="fixture") as client:
                client.prompt("resume after failure", _meta={"dev.sawyer/heldInputs": "send"})
                _, answer = completion(client)
                assert answer["result"]["stopReason"] == "end_turn", answer
            assert len(server.requests) == first + 1
            users = [m["content"] for m in server.requests[-1]["messages"] if m["role"] == "user"]
            assert users == ["old " * 5000, "saved prompt", "resume after failure"], users


if __name__ == "__main__":
    def timeout(*_):
        raise TimeoutError("ACP file-failure fixture timed out")
    signal.signal(signal.SIGALRM, timeout)
    signal.alarm(30)
    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        server.requests = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            check(str(Path(sys.argv[1]).resolve()), Path(sys.argv[2]).resolve(), server)
        finally:
            server.shutdown()
            thread.join()
