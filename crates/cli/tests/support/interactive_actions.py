"""Check terminal edits, exports, and a failed prompt save across real CLI opens."""
from acp_client import connect
import errno
import json
import os
from pathlib import Path
import resource
import signal
import subprocess
import sys
import threading
import time
from http.server import ThreadingHTTPServer

from interactive_parent import Provider
from terminal_driver import Terminal


def assert_processes_stopped(pids):
    for pid in pids:
        process = Path(f"/proc/{pid}/stat")
        deadline = time.monotonic() + 2
        while True:
            try:
                state = process.read_text().rsplit(") ", 1)[1][0]
            except FileNotFoundError:
                break
            if state == "Z":
                break
            if time.monotonic() >= deadline:
                os.kill(pid, signal.SIGKILL)
                raise AssertionError(f"stop left the running tool process {pid} behind")
            time.sleep(0.01)


def check(binary, cwd, env, server):
    root = cwd / "sessions"
    args = [binary, "--no-tools", "--no-skills", "--no-context-files"]
    original = [*args, "--resume", "edit-actions"]
    with Terminal([*original, "-i", "before-clear"], cwd, env) as term:
        term.until(b"parent-answer-1")
        term.command("/name session-edits", b"session name: session-edits")
        term.command("/model fixture", b"model: fixture")
        term.command("/thinking high", b"thinking: high")
        term.command("/export before.md", b"exported transcript")
        assert (cwd / "before.md").read_bytes() == (
            b"# Sawyer session transcript\n\n## User\n\nbefore-clear\n\n## Assistant\n\nparent-answer-1\n\n")
        term.command("/resume", b"relaunch sawyer with --resume")
        term.command("/clear", b"context cleared")
        term.command("/export cleared.md", b"exported transcript")
        assert (cwd / "cleared.md").read_bytes() == b"# Sawyer session transcript\n\n"
        term.command("after-clear", b"parent-answer-2")
        assert [m["content"] for m in server.requests[-1]["messages"] if m["role"] != "system"] == ["after-clear"]
        term.command("/new", b"new session")
        term.command("different-session", b"parent-answer-3")
        assert [m["content"] for m in server.requests[-1]["messages"] if m["role"] != "system"] == ["different-session"]
        term.send(b"\x04")
        term.wait_success()

    images = list(root.rglob("*.session"))
    assert len(images) == 2, images
    original_file = next(p for p in images if p.stem == "edit-actions")
    newer_file = next(p for p in images if p != original_file)
    # Remove the global defaults. Reopen must read the session's own settings.
    settings = cwd / "config" / "settings.json"
    source = json.loads(settings.read_text())
    settings.write_text(json.dumps({"providerProfile": source["providerProfile"]}))

    def replay(session):
        with connect(args, cwd, env, session=session.stem) as client:
            messages = [(u["sessionUpdate"], u["content"]["text"]) for u in client.updates
                        if u["sessionUpdate"] in ("user_message_chunk", "agent_message_chunk")]
            options = {o["id"]: o["currentValue"] for o in client.opened["configOptions"]}
            rows = client.call("session/list", cwd=str(cwd))["sessions"]
            title, = [row["title"] for row in rows if row["sessionId"] == session.stem]
            return messages, options, title

    original_messages = [("user_message_chunk", "after-clear"), ("agent_message_chunk", "parent-answer-2")]
    messages, options, title = replay(original_file)
    assert messages == original_messages and title == "session-edits"
    assert (options["model"], options["thinking"]) == ("fixture", "high"), options
    messages, _, title = replay(newer_file)
    assert messages == [("user_message_chunk", "different-session"), ("agent_message_chunk", "parent-answer-3")]
    assert title != "session-edits"

    # The identity lease and idle recovery succeed. No regular-file write
    # can succeed after that. The terminal must display the admission error.
    before = original_file.read_bytes()
    with Terminal([*original, "-i", "must-not-reach-provider"], cwd, env, file_limit=0) as term:
        term.until(b"the session could not be saved. Reopen it before continuing.")
        term.send(b"\x04")
        term.wait_success()
    assert original_file.read_bytes() == before
    assert replay(original_file)[0] == original_messages
    assert len(server.requests) == 3, server.requests

    # Quit after the external tool itself signals it has started. Reopen must
    # preserve the unknown outcome, without executing the shell a second time.
    os.mkfifo(cwd / "wait.fifo")
    args = [binary, "--resume", "quit-tool", "--no-context-files", "--no-skills", "--tools", "bash"]
    marker = cwd / "shell-marker"
    with Terminal([*args, "-i", "start-quit-tool"], cwd, env) as term:
        term.until(b"start-quit-tool")
        deadline = time.monotonic() + 10
        while not marker.exists() or not marker.read_text():
            assert time.monotonic() < deadline, (term.screen[-2400:], [r["messages"][-1] for r in server.requests[-2:]])
            term.read_output()
        shell_pid, child_pid = map(int, marker.read_text().split())
        term.send(b"\x04")
        term.wait_success()
    assert_processes_stopped((shell_pid, child_pid))
    stamp = marker.stat().st_mtime_ns
    before_requests = len(server.requests)
    recovered = subprocess.run([*args, "--json", "inspect interrupted tool"], cwd=cwd, env=env,
                               capture_output=True, timeout=12)
    assert recovered.returncode == 0, recovered.stderr
    calls = server.requests[before_requests:]
    assert len(calls) == 1 and marker.stat().st_mtime_ns == stamp
    results = [m for m in calls[0]["messages"] if m["role"] == "tool"]
    assert len(results) == 1 and results[0]["tool_call_id"] == "blocked-bash", results
    events = [json.loads(line) for line in recovered.stdout.splitlines()]
    assert sum(e.get("type") == "tool_recovery_required" for e in events) == 1, events


def check_plan(binary, cwd, env, server):
    args = [binary, "-i", "--no-session", "--no-skills", "--no-context-files", "--tools", "read,write"]
    previous_key = None
    for approve in (False, True):
        first = len(server.requests)
        with Terminal([*args, "ready-for-plan"], cwd, env) as term:
            term.until(f"parent-answer-{first + 1}".encode())
            term.command("/plan", b"research")
            term.command("present-test-plan", b"approve")
            assert len(server.requests) == first + 2, "present_plan must terminate before another model request"
            request = server.requests[-1]
            assert [t["function"]["name"] for t in request["tools"]] == ["read", "present_plan"]
            assert "You are in PLAN MODE." in request["messages"][0]["content"]
            if approve:
                term.send(b"1")
                term.until(f"parent-answer-{first + 3}".encode())
                resumed = server.requests[-1]
                assert resumed["messages"][-1]["content"] == "The plan you presented has been approved. Execute it now."
                assert [t["function"]["name"] for t in resumed["tools"]] == ["read", "write"]
                assert "You are in PLAN MODE." not in resumed["messages"][0]["content"]
                assert any(m.get("tool_call_id") == "plan" for m in resumed["messages"])
            else:
                term.send(b"3")
                term.until(b"feedback")
                term.send(b"follow-up feedback\r")
                term.until(f"parent-answer-{first + 3}".encode())
                resumed = server.requests[-1]
                assert resumed["messages"][-1]["content"] == "follow-up feedback"
                assert "You are in PLAN MODE." in resumed["messages"][0]["content"]
            term.send(b"\x04")
            term.wait_success()
            assert len(server.requests) == first + 3
            key = server.requests[first]["prompt_cache_key"]
            assert key and key != previous_key
            assert all(r["prompt_cache_key"] == key for r in server.requests[first:])
            previous_key = key


def wait_for(term, ready, what):
    deadline = time.monotonic() + 12
    while not ready():
        assert time.monotonic() < deadline, (what, term.screen[-2400:])
        term.read_output()


def check_live_modes(binary, cwd, env, server):
    """A change of the mode applies at once to a live run, in each direction."""
    args = [binary, "-i", "--no-session", "--no-skills", "--no-context-files"]
    plan_text = "You are in PLAN MODE."

    def names(request):
        return [t["function"]["name"] for t in request["tools"]]

    def system(request):
        return request["messages"][0]["content"]

    def change_mode(term, plan):
        # The shell gives the session the new list before it draws the
        # notice. The list of commands has other words of the notice, so
        # wait for a word that only the notice has.
        term.cursor = len(term.screen)
        term.command("/plan", b"tools)" if plan else b"full")

    target = cwd / "live-write.txt"
    # Plan mode starts while the model of a build run prepares a `write`
    # call. The run refuses the call, and the model gets the reason.
    server.mode_hold, server.mode_release = threading.Event(), threading.Event()
    first = len(server.requests)
    try:
        with Terminal([*args, "--tools", "read,write", "hold-then-write"], cwd, env) as term:
            wait_for(term, server.mode_hold.is_set, "the model request of the build run")
            assert names(server.requests[first]) == ["read", "write"]
            assert plan_text not in system(server.requests[first])
            change_mode(term, True)
            server.mode_release.set()
            term.until(f"parent-answer-{first + 2}".encode())
            after = server.requests[first + 1]
            result = after["messages"][-1]
            assert result["tool_call_id"] == "live-write", result
            assert "Plan mode is active, so the tool `write` is not available" in str(result), result
            assert names(after) == ["read", "present_plan"] and plan_text in system(after)
            assert not target.exists(), "a live run wrote after plan mode started"
            term.send(b"\x04")
            term.wait_success()
        assert len(server.requests) == first + 2
    finally:
        server.mode_release.set()

    # Build mode starts while the model of a plan run prepares a `write`
    # call. The run takes the call, and the next request has the full tools.
    server.mode_hold, server.mode_release = threading.Event(), threading.Event()
    first = len(server.requests)
    try:
        with Terminal([*args, "--tools", "read,write", "ready-for-live-mode"], cwd, env) as term:
            term.until(f"parent-answer-{first + 1}".encode())
            change_mode(term, True)
            term.send(b"hold-then-write\r")
            wait_for(term, server.mode_hold.is_set, "the model request of the plan run")
            held = server.requests[first + 1]
            assert names(held) == ["read", "present_plan"] and plan_text in system(held)
            change_mode(term, False)
            server.mode_release.set()
            term.until(f"parent-answer-{first + 3}".encode())
            after = server.requests[first + 2]
            result = after["messages"][-1]
            assert result["tool_call_id"] == "live-write", result
            assert "Plan mode is" not in str(result), result
            assert target.read_text() == "written by a live run"
            assert names(after) == ["read", "write"] and plan_text not in system(after)
            term.send(b"\x04")
            term.wait_success()
        assert len(server.requests) == first + 3
    finally:
        server.mode_release.set()

    # Plan mode starts during a script. A script of this binary can call
    # only read-only tools, and each list has them. Thus the script runs to
    # its end, and the next request has the list of plan mode.
    gate = cwd / "mode-gate.fifo"
    os.mkfifo(gate)
    (cwd / "mode-note.txt").write_text("note-after-the-change")
    first = len(server.requests)
    writer = []

    def script_reads():
        # The open succeeds only while the `read` call of the script has
        # the FIFO open.
        try:
            writer.append(os.open(gate, os.O_WRONLY | os.O_NONBLOCK))
        except OSError as error:
            if error.errno != errno.ENXIO:
                raise
        return bool(writer)

    with Terminal([*args, "--code-mode", "--tools", "read,write,exec", "script-through-gate"],
                  cwd, env) as term:
        try:
            wait_for(term, script_reads, "the first read of the script")
            assert names(server.requests[first]) == ["read", "write", "exec"]
            change_mode(term, True)
            os.write(writer[0], b"gate-before-the-change\n")
        finally:
            for fd in writer:
                os.close(fd)
        term.until(f"parent-answer-{first + 2}".encode())
        after = server.requests[first + 1]
        result = after["messages"][-1]
        assert result["tool_call_id"] == "live-script", result
        assert "gate-before-the-change" in str(result) and "note-after-the-change" in str(result), result
        assert names(after) == ["read", "exec", "present_plan"] and plan_text in system(after)
        term.send(b"\x04")
        term.wait_success()
    assert len(server.requests) == first + 2


def check_profile_helpers(binary, cwd, env, server):
    settings_file = Path(env["SAWYER_CONFIG_DIR"]) / "settings.json"
    settings = json.loads(settings_file.read_text())
    settings["providerProfile"]["apiKeyEnv"] = "FIXTURE_PROVIDER_KEY"
    settings_file.write_text(json.dumps(settings))
    tools = cwd / "helper-bin"
    tools.mkdir()
    # Real subprocesses exercise the environment selected by the interactive
    # caller. The public marker proves the helpers still inherit other values.
    check_env = ('#!/bin/sh\nset -eu\n'
                 'test "${FIXTURE_PROVIDER_KEY+x}" != x\n'
                 'test "$PUBLIC_MARKER" = inherited\n')
    for name, body in [
        ("xclip", 'cat > "$CLIPBOARD_RECORD"\n'),
        ("edit-plan", 'echo edited-plan-from-helper > "$1"\n'),
    ]:
        helper = tools / name
        helper.write_text(check_env + body)
        helper.chmod(0o755)
    copy = cwd / "copied.txt"
    key = "synthetic-provider-credential"
    env = dict(env, FIXTURE_PROVIDER_KEY=key, PUBLIC_MARKER="inherited",
               PATH=f"{tools}:{env['PATH']}", CLIPBOARD_RECORD=str(copy), EDITOR="edit-plan")
    first = len(server.requests)
    args = [binary, "-i", "--no-session", "--direct-provider", "--no-skills",
            "--no-context-files", "--tools", "read,write", "helper-check"]
    with Terminal(args, cwd, env) as term:
        answer = f"parent-answer-{first + 1}"
        term.until(answer.encode())
        term.command("/copy", b"copied last reply to clipboard")
        assert copy.read_text().strip() == answer
        term.command("/plan", b"research")
        term.command("present-test-plan", b"approve")
        term.send(b"2")
        term.until(b"edited-plan-from-helper")
        term.send(b"1")
        term.until(f"parent-answer-{first + 3}".encode())
        assert "edited-plan-from-helper" in server.requests[-1]["messages"][-1]["content"]
        assert key not in json.dumps(server.requests[first:])
        assert key.encode() not in term.screen
        term.send(b"\x04")
        term.wait_success()


def check_stop(binary, cwd, env, server):
    for key in (b"\x1b", b"\x03"):
        server.release_stream = threading.Event()
        first = len(server.requests)
        args = [binary, "--no-tools", "--no-skills", "--no-context-files", "--no-session",
                "-i", "wait-for-terminal-stop"]
        try:
            with Terminal(args, cwd, env) as term:
                term.until(b"partial-before-stop")
                term.send(b"saved-steer\rfirst-chip\tsecond-chip\t")
                term.until(b"second-chip")
                term.send(key)
                term.until(b":exit")
                assert len(server.requests) == first + 1, "stop released a queued input"
                term.send(b"\r")
                queued = ["saved-steer", "first-chip", "second-chip"]
                for offset in range(1, len(queued) + 1):
                    term.until(f"parent-answer-{first + offset + 1}".encode())
                    messages = server.requests[first + offset]["messages"]
                    assert [m["content"] for m in messages if m["role"] == "user"] == [
                        "wait-for-terminal-stop", *queued[:offset]], messages[1:]
                    assert any(m["role"] == "assistant" and m["content"] == "partial-before-stop"
                               for m in messages), messages[1:]
                term.send(b"\x04")
                term.wait_success()
                assert len(server.requests) == first + 4
        finally:
            server.release_stream.set()


def check_live_steer_save_failure(binary, cwd, env, server):
    args = [binary, "--resume", "refused-live-steer", "--no-skills", "--no-context-files", "--no-tools"]
    server.release_stream = threading.Event()
    first = len(server.requests)
    try:
        with Terminal([*args, "-i", "wait-for-terminal-stop"], cwd, env, file_limit=1 << 30) as term:
            term.until(b"partial-before-stop")
            resource.prlimit(term.pid, resource.RLIMIT_FSIZE, (0, 0))
            term.send(b"steer-never-saved\r")
            for word in b"the session could not be saved. Reopen it before continuing.".split():
                term.until(word)
            term.send(b"\x04")
            term.wait_success()
    finally:
        server.release_stream.set()
    assert len(server.requests) == first + 1


def check_live_steer_refusal(binary, cwd, env, server):
    args = [binary, "--session-dir", str(cwd / "refused-store"), "--resume", "refused-control", "--no-skills", "--no-context-files", "--no-tools"]
    server.release_stream = threading.Event()
    first = len(server.requests)
    try:
        with Terminal([*args, "-i", "wait-for-chip-flush"], cwd, env) as term:
            term.until(b"waiting-for-chips")
            term.send(b"recover-this-draft\r")
            term.until(b"control sequence exhausted")
            # Ctrl-D would exit with an empty editor. Retry the restored draft.
            term.send(b"\x04\r")
            term.until(b"control sequence exhausted")
            server.release_stream.set()
            term.until(b":delete")
            term.send(b"\x15\x04")
            term.wait_success()
    finally:
        server.release_stream.set()
    assert len(server.requests) == first + 1


def check_chip_save_failure(binary, cwd, env, server):
    args = [binary, "--resume", "partial-chip-flush", "--no-skills", "--no-context-files", "--no-tools"]
    server.release_stream = threading.Event()
    first = len(server.requests)
    try:
        with Terminal([*args, "-i", "wait-for-chip-flush"], cwd, env, file_limit=1 << 30) as term:
            term.until(b"waiting-for-chips")
            term.send(b"accepted-first-chip\t")
            term.until(b"accepted-first-chip")
            term.send(b"\x1b[200~large-second-chip " + b"x" * (128 * 1024) + b"\x1b[201~\t")
            term.until(b"large-second-chip")
            image, = (cwd / "sessions").rglob("partial-chip-flush.session")
            limit = image.stat().st_size + 64 * 1024
            resource.prlimit(term.pid, resource.RLIMIT_FSIZE, (limit, limit))
            server.release_stream.set()
            for word in b"the session could not be saved. Reopen it before continuing.".split():
                term.until(word)
            term.send(b"\x04")
            term.wait_success()
    finally:
        server.release_stream.set()
    assert len(server.requests) == first + 1, "a failed flush must not start another run"


def check_shell_jobs(binary, cwd, env, server):
    for case in ("manual", "explicit", "quit"):
        marker = cwd / "job-marker"
        marker.unlink(missing_ok=True)
        first = len(server.requests)
        prompt = "start-shell-job" if case == "manual" else "start-shell-job explicit"
        argv = [binary, "--resume", f"job-{case}", "--no-context-files", "--no-skills",
                "--tools", "bash,manage_job", "-i", prompt]
        with Terminal(argv, cwd, env) as term:
            wait_for(term, lambda: marker.exists() and marker.read_text().strip(), "job start")
            if case == "manual":
                term.send(b"\x02")
            term.until(b"shell-parent-ready")
            assert len(server.requests) == first + 2
            result = server.requests[-1]["messages"][-1]
            assert result["role"] == "tool" and "Started background job" in str(result), result
            term.command("/tasks", b"Esc close")
            term.send(b"\x1b")
            term.until(b":exit")
            assert len(server.requests) == first + 2
            if case != "quit":
                fd = os.open(cwd / "wait.fifo", os.O_WRONLY | os.O_NONBLOCK)
                try:
                    os.write(fd, b"unique-shell-outcome\n")
                finally:
                    os.close(fd)
                term.until(f"parent-answer-{first + 3}".encode())
                messages = server.requests[-1]["messages"]
                assert sum("result-unique-shell-outcome" in str(m) for m in messages) == 1, messages[-3:]
            term.send(b"\x04")
            term.wait_success()
        assert len(marker.read_text().splitlines()) == 1
        assert_processes_stopped([int(marker.read_text())])
        assert len(server.requests) == first + (2 if case == "quit" else 3)


def check_background_delivery(binary, cwd, env, server):
    for case in ("idle", "chips", "plan", "quit"):
        first = len(server.requests)
        server.release_child, server.pending_child = threading.Event(), threading.Event()
        server.release_stream = threading.Event()
        session = f"background-{case}"
        argv = [binary, "--resume", session, "--no-context-files", "--no-skills",
                "--tools", "agent,read,write", "-i", "begin-background-check"]
        try:
            with Terminal(argv, cwd, env) as term:
                term.until(b"background-parent-ready")
                assert server.pending_child.wait(8)
                if case == "quit":
                    term.send(b"\x04")
                    term.wait_success()
                    assert len(server.requests) == first + 3
                    continue
                if case == "chips":
                    term.command("wait-for-terminal-stop", b"partial-before-stop")
                    term.send(b"banked-input\t")
                    term.until(b"banked-input")
                    term.send(b"\x1b")
                    term.until(b":exit")
                if case == "plan":
                    term.command("/plan", b"research")
                    term.command("present-test-plan", b"approve")
                before_delivery = len(server.requests)
                image, = (cwd / "sessions").rglob(f"{session}.session")
                server.release_child.set()
                deadline = time.monotonic() + 10
                while b"unique-background-outcome" not in image.read_bytes():
                    assert time.monotonic() < deadline, (case, term.screen[-1200:])
                    term.read_output()
                if case != "idle":
                    assert len(server.requests) == before_delivery, case
                    term.send(b"\r" if case == "chips" else b"1")
                term.until(f"parent-answer-{before_delivery + 1}".encode())
                term.send(b"\x04")
                term.wait_success()
                followups = server.requests[before_delivery:]
                assert len(followups) == 1, (case, [r["messages"][-1] for r in followups])
                messages = followups[0]["messages"]
                assert sum("unique-background-outcome" in str(m.get("content")) for m in messages) == 1
                if case == "chips":
                    assert any(m.get("content") == "banked-input" for m in messages)
                elif case == "plan":
                    assert any("plan you presented has been approved" in str(m.get("content")) for m in messages)
        finally:
            server.release_stream.set()
            server.release_child.set()


def check_foreground_stop(binary, cwd, env, server):
    env = dict(env, SAWYER_ASK_EVENTS_URL=f"http://127.0.0.1:{server.server_port}/ask-events")
    server.ask_reports = []
    for phase in ("request", "tool"):
        marker = cwd / "shell-marker"
        marker.unlink(missing_ok=True)
        server.release_stream = threading.Event()
        server.foreground_stream = threading.Event()
        first = len(server.requests)
        args = [binary, "--resume", f"foreground-{phase}", "--no-context-files", "--no-skills",
                "--tools", "agent,ask_user", "-i", f"stop-foreground-{phase}"]
        try:
            with Terminal(args, cwd, env) as term:
                deadline = time.monotonic() + 15
                while not (
                    len(server.requests) >= first + 3
                    and b"parent-answer-" in term.screen
                    and (server.foreground_stream.is_set() if phase == "request"
                         else marker.exists() and marker.read_text().strip())
                ):
                    assert time.monotonic() < deadline, (phase, term.screen[-1800:])
                    term.read_output()
                term.until(b"parent-answer-")
                term.until(b":exit")
                child = next(
                    r for r in server.requests[first + 1:]
                    if "agent" not in {t["function"]["name"] for t in r["tools"]}
                )
                assert "ask_user" not in {t["function"]["name"] for t in child["tools"]}
                term.cursor = len(term.screen)
                term.command("/tasks", b"Esc close")
                term.send(b"x")
                term.send(b"\x1b")
                term.until(b"Requested cancellation of")
                term.until(b":exit")
                if phase == "tool":
                    assert_processes_stopped(map(int, marker.read_text().split()))
                assert len(server.requests) == first + 3
                # Only this explicit input starts the successor. It must be able
                # to open and complete its own interactive question.
                term.command("ask-after-child", b"Selected")
                term.send(b"\r")
                term.until(f"parent-answer-{first + 5}".encode())
                tool_results = [
                    m for m in server.requests[-1]["messages"]
                    if m.get("tool_call_id") == "fresh-ask"
                ]
                assert len(tool_results) == 1 and "selected" in str(tool_results[0]).lower(), (
                    server.requests[-1]["messages"][-3:]
                )
                term.send(b"\x04")
                term.wait_success()
            assert len(server.requests) == first + 5
            assert server.ask_reports == [], "a provider profile must keep questions local"
            if phase == "tool":
                assert_processes_stopped(map(int, marker.read_text().split()))
        finally:
            server.release_stream.set()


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
            if len(sys.argv) == 4 and sys.argv[3] == "children":
                os.mkfifo(cwd / "wait.fifo")
                check_shell_jobs(binary, cwd, env, server)
                check_foreground_stop(binary, cwd, env, server)
                check_background_delivery(binary, cwd, env, server)
            elif len(sys.argv) == 4 and sys.argv[3] == "modes":
                check_live_modes(binary, cwd, env, server)
            else:
                check(binary, cwd, env, server)
                check_plan(binary, cwd, env, server)
                check_stop(binary, cwd, env, server)
                check_live_steer_save_failure(binary, cwd, env, server)
                check_live_steer_refusal(binary, cwd, env, server)
                check_chip_save_failure(binary, cwd, env, server)
                check_profile_helpers(binary, cwd, env, server)
        finally:
            server.shutdown()
            worker.join()
