"""Drive the real interactive command in a PTY and read its session in JSON mode."""
import errno
import fcntl
import http.server
from acp_client import connect
import json
import os
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import sys
import termios
import threading
import time


class Provider(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if self.path == "/ask-events":
            self.server.ask_reports.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(204)
            self.end_headers()
            return
        assert self.path == "/v1/chat/completions"
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(request)
        answer = f"parent-answer-{len(self.server.requests)}"
        delta = {"role": "assistant", "content": answer}
        reason = "stop"
        last = request["messages"][-1]
        if last["role"] == "user" and has_text(last, "wait-for-terminal-stop"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            chunk = {"id": "waiting", "model": "fixture", "object": "chat.completion.chunk",
                     "created": 10, "choices": [{"index": 0, "finish_reason": None,
                     "delta": {"role": "assistant", "content": "partial-before-stop"}}]}
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.flush()
            # No completion from the provider can start a successor.
            if hasattr(self.server, "foreground_stream"):
                self.server.foreground_stream.set()
            self.server.release_stream.wait(30)
            return
        if last["role"] == "user" and has_text(last, "wait-for-chip-flush"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            def emit(text, finish):
                chunk = {"id": "chips", "model": "fixture", "object": "chat.completion.chunk",
                         "created": 10, "choices": [{"index": 0, "delta": {"role": "assistant", "content": text},
                                                     "finish_reason": finish}]}
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
                self.wfile.flush()
            emit("waiting-for-chips", None)
            assert self.server.release_stream.wait(20), "no release from terminal fixture"
            emit("done", "stop")
            self.wfile.write(b"data: [DONE]\n\n")
            return
        if last["role"] == "user" and has_text(last, "present-test-plan"):
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "plan", "type": "function",
                     "function": {"name": "present_plan", "arguments": json.dumps({"plan": "Inspect the fixtures."})}}]}
            reason = "tool_calls"
        for phase, child_prompt in [("request", "wait-for-terminal-stop"), ("tool", "start-quit-tool")]:
            if last["role"] == "user" and has_text(last, f"stop-foreground-{phase}"):
                args = {"description": "foreground cancellation", "subagent_type": "general-purpose",
                        "prompt": child_prompt}
                delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "foreground", "type": "function",
                         "function": {"name": "Agent", "arguments": json.dumps(args)}}]}
                reason = "tool_calls"
        if last["role"] == "user" and has_text(last, "ask-after-child"):
            args = {"questions": [{"id": "choice", "kind": "single", "prompt": "choose scope",
                    "options": [{"value": "selected", "label": "Selected scope"},
                                {"value": "all", "label": "All scopes"}]}]}
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "fresh-ask", "type": "function",
                     "function": {"name": "ask_user", "arguments": json.dumps(args)}}]}
            reason = "tool_calls"
        if last["role"] == "user" and has_text(last, "start-shell-job"):
            args = {"command": 'echo $$ >> job-marker; read -r -t 20 line <> wait.fifo; echo "result-$line"'}
            if has_text(last, "explicit"):
                args["run_in_background"] = True
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "slow-shell", "type": "function",
                     "function": {"name": "bash", "arguments": json.dumps(args)}}]}
            reason = "tool_calls"
        elif last.get("tool_call_id") == "slow-shell":
            delta = {"role": "assistant", "content": "shell-parent-ready"}
        if last["role"] == "user" and has_text(last, "start-quit-tool"):
            args = {"description": "Wait for test input",
                    "command": '(read -r -t 30 line <> wait.fifo) & pid=$!; printf "%s %s" "$$" "$pid" > shell-marker; wait "$pid"'}
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "blocked-bash", "type": "function",
                     "function": {"name": "bash", "arguments": json.dumps(args)}}]}
            reason = "tool_calls"
        if last["role"] == "user" and has_text(last, "hold-then-write"):
            # The run is live, and the test changes the mode before the answer.
            self.server.mode_hold.set()
            assert self.server.mode_release.wait(20), "no release from the mode fixture"
            args = {"path": "live-write.txt", "content": "written by a live run"}
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "live-write", "type": "function",
                     "function": {"name": "write", "arguments": json.dumps(args)}}]}
            reason = "tool_calls"
        if last["role"] == "user" and has_text(last, "script-through-gate"):
            # The first read waits at a FIFO, so the test finds a live script.
            code = ('const gate = await tools.read({ path: "mode-gate.fifo" });\n'
                    'const note = await tools.read({ path: "mode-note.txt" });\n'
                    'gate + note')
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "live-script", "type": "function",
                     "function": {"name": "exec", "arguments": json.dumps({"code": code})}}]}
            reason = "tool_calls"
        if last["role"] == "user" and has_text(last, "test-child-store-parent"):
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "launch", "type": "function",
                     "function": {"name": "Agent", "arguments": json.dumps({"description": "storage test",
                                  "subagent_type": "general-purpose", "prompt": "child-storage-task"})}}]}
            reason = "tool_calls"
        if last["role"] == "user" and has_text(last, "begin-background-check"):
            args = {"description": "pending background", "subagent_type": "general-purpose",
                    "prompt": "held-child-provider", "run_in_background": True}
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "async-child", "type": "function",
                     "function": {"name": "Agent", "arguments": json.dumps(args)}}]}
            reason = "tool_calls"
        elif last["role"] == "user" and has_text(last, "held-child-provider"):
            self.server.pending_child.set()
            assert self.server.release_child.wait(25), "missing background fixture release"
            delta = {"role": "assistant", "content": "unique-background-outcome"}
        elif last.get("tool_call_id") == "async-child":
            delta = {"role": "assistant", "content": "background-parent-ready"}
        if last["role"] == "user" and has_text(last, "launch-crash-fixture"):
            calls = []
            for i, prompt in enumerate(["completed-child-task", "interrupted-child-task"]):
                args = {"description": prompt, "subagent_type": "general-purpose",
                        "prompt": prompt, "run_in_background": True}
                calls.append({"index": i, "id": f"background-{i}", "type": "function",
                              "function": {"name": "Agent", "arguments": json.dumps(args)}})
            delta = {"role": "assistant", "tool_calls": calls}
            reason = "tool_calls"
        elif last["role"] == "user" and has_text(last, "interrupted-child-task"):
            self.server.pending_child.set()
            self.server.release_child.wait(20)
        elif last["role"] == "user" and has_text(last, "completed-child-task"):
            assert self.server.pending_child.wait(15), "sibling did not start"
            delta = {"role": "assistant", "content": "recover-this-child-answer"}
        chunk = {"id": "result", "model": "fixture", "object": "chat.completion.chunk",
                 "created": 10, "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
        body = f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            if not self.server.release_child.is_set():
                raise


def has_text(message, text):
    content = message.get("content") or []
    if isinstance(content, str):
        return text in content
    return any(text in block.get("text", "") for block in content)


def crash_before_group_delivery(binary, folder, sessions, env, server):
    # A smart group with an unfinished sibling cannot notify the parent yet.
    # Kill only after the finished child has committed and released its lease.
    child_folder = next(sessions.rglob("pty-parent.session")).parent.parent / "subagents" / ".runtime"
    original = set(child_folder.glob("*.session"))
    args = [binary, "--resume", "crash-parent", "--no-skills", "--no-context-files", "--tools", "Agent"]
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(folder)
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 120, 0, 0))
        os.execve(binary, [*args, "-i", "launch-crash-fixture"], env)
    screen = bytearray()
    answered = 0
    deadline = time.monotonic() + 20
    try:
        while time.monotonic() < deadline:
            if select.select([fd], [], [], 0.05)[0]:
                screen.extend(os.read(fd, 32768))
                advance = 0
                for query in re.finditer(rb"\x1b\[(?:6n|0?c)", screen[answered:]):
                    os.write(fd, b"\x1b[1;1R" if query[0].endswith(b"n") else b"\x1b[?1;2c")
                    advance = query.end()
                answered += advance
            finished = False
            if server.pending_child.is_set():
                for path in set(child_folder.glob("*.session")) - original:
                    with path.with_suffix(".lock").open("rb") as lock:
                        try:
                            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        except BlockingIOError:
                            continue
                        finished |= b"recover-this-child-answer" in path.read_bytes()
            if finished:
                break
        else:
            raise AssertionError(("child terminal commit not observed", screen[-1000:]))
    finally:
        os.kill(pid, 9)
        _, status = os.waitpid(pid, 0)
        os.close(fd)
        server.release_child.set()
    assert os.waitstatus_to_exitcode(status) == -9
    parent = next(sessions.rglob("crash-parent.session"))
    assert b"<task-notification>" not in parent.read_bytes()
    before = len(server.requests)
    def reopen():
        with connect(args, folder, env, session="crash-parent"):
            pass
    reopen()
    stable = (parent.read_bytes(), parent.stat().st_mtime_ns)
    reopen()
    assert (parent.read_bytes(), parent.stat().st_mtime_ns) == stable
    assert len(server.requests) == before, "open started a request"
    result = subprocess.run([*args, "--json", "person resumes after crash"], cwd=folder, env=env,
                            capture_output=True, timeout=15)
    assert result.returncode == 0, result.stderr
    assert len(server.requests) == before + 1
    reports = [m for m in server.requests[-1]["messages"] if has_text(m, "<task-notification>")]
    assert len(reports) == 1 and has_text(reports[0], "recover-this-child-answer")
    assert not has_text(reports[0], "interrupted-child-task")
    assert b"this session has 1 pending subagent result" in result.stderr, result.stderr


def check(binary, folder, server):
    config = folder / "user"
    config.mkdir()
    sessions = folder / "sessions"
    profile = {"api": "openai-completions", "model": "fixture", "contextWindow": 32768,
               "maxTokens": 512, "baseUrl": f"http://127.0.0.1:{server.server_port}"}
    (config / "settings.json").write_text(json.dumps({"providerProfile": profile}))
    env = {"HOME": str(folder), "TERM": "xterm-256color", "PATH": os.environ["PATH"],
           "LANG": "C.UTF-8", "SAWYER_CONFIG_DIR": str(config), "SAWYER_SESSION_DIR": str(sessions)}
    argv = [binary, "--resume", "pty-parent", "--no-tools", "--no-skills", "--no-context-files"]
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(folder)
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 120, 0, 0))
        os.execve(binary, [*argv, "-i", "terminal-input-marker"], env)

    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    deadline = time.monotonic() + 20
    screen = bytearray()
    answered = 0
    quit_sent = False
    status = None
    try:
        while time.monotonic() < deadline:
            child, code = os.waitpid(pid, os.WNOHANG)
            if child:
                status = os.waitstatus_to_exitcode(code)
                break
            if not select.select([fd], [], [], 0.1)[0]:
                continue
            try:
                screen.extend(os.read(fd, 32768))
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
            # Answer complete cursor-position and terminal-attributes queries.
            advance = 0
            for query in re.finditer(rb"\x1b\[(?:6n|0?c)", screen[answered:]):
                os.write(fd, b"\x1b[1;1R" if query[0].endswith(b"n") else b"\x1b[?1;2c")
                advance = query.end()
            answered += advance
            if not quit_sent and b"parent-answer-1" in screen:
                os.write(fd, b"\x04")
                quit_sent = True
        assert quit_sent and status == 0, (status, screen[-2000:])
        assert len(server.requests) == 1
        assert b"pending subagent result" in screen and rb"queued-0\u{1b}-report" in screen, screen
        assert any(has_text(m, "queued-0\x1b-report") for m in server.requests[0]["messages"]), server.requests[0]["messages"][-3:]
        assert len(list(sessions.rglob("*.session"))) == 4
        assert not list(sessions.rglob("*.jsonl"))
        result = subprocess.run([*argv, "--json", "reopen-input-marker"], env=env, cwd=folder,
                                capture_output=True, timeout=15)
        assert result.returncode == 0, result.stderr
        assert len(server.requests) == 2
        tail = server.requests[1]["messages"][-3:]
        assert [(m["role"], m["content"]) for m in tail] == [
            ("user", "terminal-input-marker"), ("assistant", "parent-answer-1"),
            ("user", "reopen-input-marker")], tail
        for mode, count in [("print", 1), ("json", 2)]:
            args = [binary, "--resume", f"{mode}-parent", *argv[3:], f"--{mode}", "explicit run"]
            result = subprocess.run(args, env=env, cwd=folder, capture_output=True, timeout=15)
            assert result.returncode == 0, result.stderr
            line = ("this session has 1 pending subagent result. It goes" if count == 1 else
                    f"this session has {count} pending subagent results. They go")
            assert f"sawyer: {line} to the model with this run.".encode() in result.stderr.splitlines()
            assert b"pending subagent result" not in result.stdout and b"queued-0" not in result.stderr
            for i in range(count):
                assert sum(has_text(m, f"queued-{i}\x1b-report") for m in server.requests[-1]["messages"]) == 1
        with connect([binary, *argv[3:]], folder, env, session="acp-parent"):
            pass
        assert len(server.requests) == 4
        session_folder = next(sessions.rglob("pty-parent.session")).parent.parent
        child_folder = session_folder / "subagents"
        for broken in [True, False]:
            if broken:
                child_folder.write_text("fixture file blocks this directory")
            else:
                child_folder.unlink()
            before = len(server.requests)
            result = subprocess.run([binary, "-p", "--no-session", "--no-skills", "--no-context-files",
                                     "--tools", "Agent", "test-child-store-parent"], env=env, cwd=folder,
                                    capture_output=True, timeout=15)
            assert result.returncode == 0, result.stderr
            new = server.requests[before:]
            child_calls = [r for r in new if has_text(r["messages"][-1], "child-storage-task")
                           and r["messages"][-1]["role"] == "user"]
            assert len(child_calls) == (0 if broken else 1), (broken, len(new), len(child_calls))
            assert len(new) == (2 if broken else 3)
            tool_result = next(m for m in new[-1]["messages"] if m["role"] == "tool")
            if broken:
                assert has_text(tool_result, "could not create subagent session:"), tool_result
            else:
                assert has_text(tool_result, "parent-answer-"), tool_result
                assert len(list(child_folder.rglob("*.session"))) == 1
            assert f"parent-answer-{len(server.requests)}".encode() in result.stdout
        crash_before_group_delivery(binary, folder, sessions, env, server)
    finally:
        if status is None:
            try:
                os.kill(pid, 9)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(fd)
        server.shutdown()
        worker.join()


if __name__ == "__main__":
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        server.requests = []
        server.pending_child = threading.Event()
        server.release_child = threading.Event()
        check(str(Path(sys.argv[1]).resolve()), Path(sys.argv[2]), server)
