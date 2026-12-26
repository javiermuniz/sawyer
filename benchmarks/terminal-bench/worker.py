"""Run measured clients and their loopback endpoint in separate Docker cgroups."""

from contextlib import contextmanager
import json
from pathlib import Path
import shlex
import subprocess
import sys
import time
import uuid

from harbor.environments.base import ExecResult

from fixture import BASE

ROOT = Path(__file__).resolve().parent
TIMEOUT_MS = 30000
MEMORY_MB = 1024
IMAGE = 'ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391'
BOUNDARY = ['--pull=never', '--cap-drop=ALL', '--security-opt=no-new-privileges', '--pids-limit=128',
            '--tmpfs=/tmp:mode=1777,size=64m', '--cgroupns=private']
FLAGS = [*BOUNDARY, '--read-only', '--user=1000:1000', '--cpus=2']
TASK_FLAGS = ['--pull=never', '--cgroupns=private', '--security-opt=no-new-privileges']


def docker(*args, timeout=30):
    return subprocess.run(['docker', *args], capture_output=True, text=True, timeout=timeout, check=True)


def cleanup(name):
    # Remove only the unique container that this trial created.
    result = subprocess.run(['docker', 'rm', '-f', name], capture_output=True, text=True, timeout=20)
    if result.returncode and 'No such container' not in result.stderr:
        raise RuntimeError(result.stderr)


@contextmanager
def task_network(enabled):
    if not enabled:
        yield 'none'
        return
    security = json.loads(docker('info', '--format', '{{json .SecurityOptions}}').stdout)
    if 'name=rootless' not in security:
        raise RuntimeError('Expected the rootless task engine')
    name = 'sawyer-net-' + uuid.uuid4().hex
    # Only the relay joins this bridge. Its worker shares the same network namespace.
    docker('network', 'create', '--driver=bridge', name)
    try:
        yield name
    finally:
        docker('network', 'rm', name)


@contextmanager
def endpoint(socket_path=None, *, network='none'):
    name = 'sawyer-fixture-' + uuid.uuid4().hex
    script, args, mounts = 'fixture.py', [], []
    if socket_path is not None:
        script, args = 'gateway.py', ['relay', '/opt/route.sock']
        mounts = ['-v', f'{socket_path}:/opt/route.sock:ro']
    try:
        docker('run', '-d', '--name', name, *FLAGS, '--memory=128m', '--network='+network,
               '-v', f'{Path(sys.base_prefix).resolve()}:/opt/python:ro', *mounts,
               '-v', f'{ROOT / script}:/opt/endpoint.py:ro', IMAGE,
               '/opt/python/bin/python3', '-I', '-B', '/opt/endpoint.py', *args)
        for _ in range(40):
            if docker('logs', name).stdout.strip() == '{"ready":true}':
                break
            time.sleep(.1)
        else:
            raise RuntimeError('Loopback fixture did not start: ' + docker('logs', name).stderr)
        yield name
    finally:
        cleanup(name)


def requests(name):
    logs = docker('logs', name)
    if logs.stderr:
        raise RuntimeError(logs.stderr)
    return [json.loads(line) for line in logs.stdout.splitlines()[1:]]


def parse_measurement(stderr):
    samples = []
    diagnostics = []
    end = None
    for line in stderr.splitlines():
        if line.startswith('BENCH_RSS '):
            _, ns, rss = line.split()
            samples.append((int(ns), int(rss)))
        elif line.startswith('BENCH_END '):
            if end is not None:
                raise ValueError('Duplicate measurement')
            end = list(map(int, line.split()[1:]))
        else:
            diagnostics.append(line)
    if end is None:
        raise RuntimeError('No PID 1 measurement: ' + stderr[-500:])
    elapsed, peak, initial, oom, code, timeout = end
    return (dict(elapsed_ns=elapsed, peak_bytes=peak, initial_peak_bytes=initial, oom_kills=oom,
                 exit_code=code, timeout=bool(timeout), rss_peak_bytes=max((v for _, v in samples), default=None)),
            samples, '\n'.join(diagnostics))


class Worker:
    def __init__(self, server, settings, timeout_ms=TIMEOUT_MS, memory_mb=MEMORY_MB):
        self.server = server
        self.settings = settings
        self.timeout_ms = timeout_ms
        self.memory_mb = memory_mb
        self.name = 'sawyer-worker-' + uuid.uuid4().hex

    def execute(self, argv, *, task=None):
        """For a task, the caller must remove the stopped container after grading."""
        flags = [*FLAGS, '--tmpfs=/work:uid=1000,gid=1000,size=32m', '-w', '/work']
        image = IMAGE
        if task is not None:
            image = task.image
            flags = [*TASK_FLAGS, '--cpus', str(task.cpus), '-w', task.workdir]
            # Use the outer container as the same isolation boundary for all clients.
            if '.codex/config.toml' in self.settings:
                self.settings = {'.codex/config.toml': 'sandbox_mode = "danger-full-access"\n'
                                 'approval_policy = "never"\n' + self.settings['.codex/config.toml']}
        prelude = ['set -eu', 'mkdir -p "$HOME/pi" "$HOME/.codex"']
        for name, value in self.settings.items():
            if name not in ('pi/models.json', '.codex/config.toml'):
                raise ValueError('Unexpected fixture setting')
            prelude.append(f'printf "%s" {shlex.quote(value)} > "$HOME/{name}"')
        prelude.append('exec /opt/measure "$@"')
        mounts = []
        for file, target in [('.local/sawyer', 'sawyer'), ('.local/measure', 'measure'),
                             ('node_modules', 'node_modules')]:
            source = ROOT / file
            if not source.exists():
                raise FileNotFoundError(source)
            mounts.extend(['-v', f'{source}:/opt/{target}:ro'])
        memory = f'{self.memory_mb}m'
        try:
            result = docker('run', '--name', self.name, *flags, '--memory', memory, '--memory-swap', memory,
                            '--network', f'container:{self.server}' if self.server else 'none',
                            *([] if task else ['--tmpfs=/home/ubuntu:uid=1000,gid=1000,size=32m,mode=1777']),
                            *mounts, '--entrypoint=/usr/bin/env', image, '-i',
                            'PATH=/usr/local/bin:/usr/bin:/bin', 'HOME=/home/ubuntu', 'LANG=C.UTF-8',
                            'PI_SKIP_VERSION_CHECK=1', *([] if task and task.internet else ['PI_OFFLINE=1']),
                            f'SAWYER_MODEL_CATALOG_URL={BASE}/agent/model-catalog',
                            'sh', '-c', '\n'.join(prelude), 'worker', str(self.timeout_ms), *argv,
                            timeout=self.timeout_ms / 1000 + 30)
            self.metrics, self.samples, log = parse_measurement(result.stderr)
            self.result = ExecResult(stdout=result.stdout, stderr=log, return_code=self.metrics['exit_code'])
            return self.result
        finally:
            if task is None:
                cleanup(self.name)
