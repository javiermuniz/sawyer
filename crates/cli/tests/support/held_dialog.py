"""Exercise the interactive held-input choices with the real terminal and provider."""
from http.server import ThreadingHTTPServer
from acp_client import connect
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading

from interactive_parent import Provider, has_text
from terminal_driver import Terminal


def exercise(binary, cwd, env, server, case):
    draft = "launch-draft" if case != "send-only" else None
    argv = [binary, "--resume", case, "--no-skills", "--no-context-files", "--no-tools", "-i"]
    if draft:
        argv.append(draft)
    previous = len(server.requests)
    with Terminal(argv, cwd, env) as terminal:
        until = terminal.until
        until(b"Held inputs")
        until(rb"held-first\u{1b}")
        until(b"held-second")
        until(b"Keep for later")
        assert len(server.requests) == previous
        if case == "send":
            # Enter on the initial selection keeps the draft; submitting it
            # brings the choice back before any network or storage admission.
            terminal.send(b"\r")
            until(b"launch-draft")
            terminal.send(b"\r")
            until(b"Held inputs")
            assert len(server.requests) == previous
        if case == "drop":
            terminal.send(b"\x1b[D\r")
            until(b"launch-draft")
            assert len(server.requests) == previous
            terminal.send(b"\r")
        else:
            terminal.send(b"\t\r")
        until(f"parent-answer-{previous+1}".encode())
        assert len(server.requests) == previous + 1
        users = [m for m in server.requests[-1]["messages"] if m["role"] == "user"]
        expected = ([] if case == "drop" else ["held-first\x1b", "held-second"]) + ([draft] if draft else [])
        assert len(users) == len(expected) and all(has_text(m, t) for m, t in zip(users, expected)), users
        terminal.send(b"\x04")
        terminal.wait_success()


def check_headless_send(binary, cwd, env, server):
    for mode in ("print", "json"):
        # Keep the same canonical file and source identity for both processes.
        root = cwd / f"headless-{mode}"
        shutil.copytree(cwd / "sessions", root)
        first = len(server.requests)
        result = subprocess.run([binary, "--mode", mode, "--session-dir", str(root),
                                 "--resume", "send-only", "--send-held", "--no-tools", "--no-skills",
                                 "--no-context-files", "new-cli-prompt"], cwd=cwd, env=env,
                                stdin=subprocess.DEVNULL, text=True, capture_output=True, timeout=10)
        assert result.returncode == 0, (result.stdout, result.stderr)
        calls = server.requests[first:]
        assert len(calls) == 1
        users = [m for m in calls[0]["messages"] if m["role"] == "user"]
        ordered = ["held-first\x1b", "held-second", "new-cli-prompt"]
        assert len(users) == 3 and all(has_text(m, t) for m, t in zip(users, ordered)), users


def refused_choice(binary, cwd, env, server, unknown):
    store = cwd / ("unknown-store" if unknown else "mixed-store")
    path, = store.rglob("*.session")
    argv = [binary, "--resume", "composition", "--session-dir", str(store),
            "--no-context-files", "--no-tools", "--no-skills", "-i", "saved-draft"]
    first = len(server.requests)
    # Reopening a clean image for a refusal must preserve both the captured
    # inputs and its timestamp. ACP reports the same choice in its own format.
    before = path.read_bytes(), path.stat().st_mtime_ns
    choice = "drop" if unknown else "send"
    with connect(argv[:-2], cwd, env) as client:
        client.prompt("never admitted", _meta={"dev.sawyer/heldInputs": choice})
        row = client.response("p")
    error = ('held inputs cannot be dropped while a tool result is unknown. Set heldInputs to "send" to continue with the held prompts.'
             if unknown else 'this session has held inputs that this mode cannot send. Set heldInputs to "drop" to remove them.')
    assert row["error"]["message"] == error, row
    assert (path.read_bytes(), path.stat().st_mtime_ns) == before, "ACP changed a refused session"
    for flag in ["--send-held", "--drop-held"]:
        rejected = subprocess.run([binary, "acp", *argv[1:-2], flag], input="", text=True, cwd=cwd, env=env,
                                  capture_output=True, timeout=10)
        assert (rejected.returncode, rejected.stdout, rejected.stderr) == (
            2, "", "sawyer: acp takes prompts over stdio and cannot use another output mode or held-input flag\nRun `sawyer --help`.\n"), rejected
    with Terminal(argv, cwd, env) as terminal:
        terminal.until(b"Keep for later")
        # Navigate the list and dismiss it even when Send is highlighted.
        terminal.send(b"\x1b[B\x1b[6~\x1b[5~\x1b[A\x1b[C")
        terminal.send(b"\x1b")
        terminal.until(b"saved-draft")
        terminal.send(b"\x15\x04")
        terminal.wait_success()
    assert (path.read_bytes(), path.stat().st_mtime_ns) == before
    assert len(server.requests) == first
    with Terminal(argv, cwd, env) as terminal:
        terminal.until(b"Held inputs")
        if not unknown:
            for row in (b"retry", b"prompt", b"follow-up", b"mail"):
                terminal.until(row)
        terminal.until(b"Keep for later")
        before = path.read_bytes()
        terminal.send(b"\x1b[D\r" if unknown else b"\t\r")
        reason = (b"Held inputs cannot be dropped while a tool result is unknown." if unknown
                  else b"This session has held mail or a retry that Sawyer cannot send yet.")
        # The TUI can move the cursor over blank cells between words.
        for word in reason.split():
            terminal.until(word)
        assert len(server.requests) == first and path.read_bytes() == before
        # Stay in the same dialog and choose the allowed action.
        terminal.send(b"\x1b[D\r" if unknown else b"\t\r")
        if not unknown:
            terminal.until(b"saved-draft")
            assert len(server.requests) == first
            terminal.send(b"\r")
        terminal.until(f"parent-answer-{first + 1}".encode())
        messages = server.requests[-1]["messages"]
        assert has_text(messages[-1], "saved-draft"), messages
        if unknown:
            assert sum(m["role"] == "tool" for m in messages) == 1
        else:
            assert all(not has_text(m, "mail-body") for m in messages)
        terminal.send(b"\x04")
        terminal.wait_success()
    assert len(server.requests) == first + 1


if __name__ == "__main__":
    binary, cwd = str(Path(sys.argv[1]).resolve()), Path(sys.argv[2])
    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        server.requests = []
        config = cwd / "config"
        config.mkdir()
        (config / "settings.json").write_text(json.dumps({"providerProfile": {
            "api": "openai-completions", "model": "fixture", "contextWindow": 32768,
            "maxTokens": 512, "baseUrl": f"http://127.0.0.1:{server.server_port}"}}))
        env = {"HOME": str(cwd), "SAWYER_CONFIG_DIR": str(config), "SAWYER_SESSION_DIR": str(cwd / "sessions"),
               "LANG": "C.UTF-8", "TERM": "xterm-256color", "PATH": os.environ["PATH"]}
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            check_headless_send(binary, cwd, env, server)
            for case in ["send", "drop", "send-only"]:
                exercise(binary, cwd, env, server, case)
            for unknown in (False, True):
                refused_choice(binary, cwd, env, server, unknown)
        finally:
            server.shutdown()
            worker.join()
