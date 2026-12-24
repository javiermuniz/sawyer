"""Local offline backend for the Harbor agent contract. No real task code runs here."""

from contextlib import contextmanager
import json
from pathlib import Path
import shlex
import subprocess
import sys
import time
import uuid

from harbor.environments.base import ExecResult

ROOT = Path(__file__).resolve().parent
TIMEOUT_MS = 30000
MEMORY_MB = 1024
IMAGE = 'ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391'
FLAGS = ['--pull=never', '--read-only', '--cap-drop=ALL', '--security-opt=no-new-privileges',
         '--user=1000:1000', '--cpus=2', '--pids-limit=128', '--tmpfs=/tmp:mode=1777,size=64m']


def docker(*args, timeout=30):
    return subprocess.run(['docker', *args], capture_output=True, text=True, timeout=timeout, check=True)


def cleanup(name):
    # Remove only the unique container that this trial created.
    result = subprocess.run(['docker', 'rm', '-f', name], capture_output=True, text=True, timeout=20)
    if result.returncode and 'No such container' not in result.stderr:
        raise RuntimeError(result.stderr)


@contextmanager
def endpoint():
    name = 'sawyer-fixture-' + uuid.uuid4().hex
    try:
        docker('run', '-d', '--name', name, *FLAGS, '--memory=128m', '--network=none',
               '-v', f'{Path(sys.base_prefix).resolve()}:/opt/python:ro',
               '-v', f'{ROOT / "fixture.py"}:/opt/fixture.py:ro', IMAGE,
               '/opt/python/bin/python3', '-I', '-B', '/opt/fixture.py')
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

    def execute(self, argv):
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
            result = docker('run', '--name', self.name, *FLAGS, '--memory', memory, '--memory-swap', memory,
                            '--network', f'container:{self.server}' if self.server else 'none',
                            '--tmpfs=/home/ubuntu:uid=1000,gid=1000,size=32m',
                            '--tmpfs=/work:uid=1000,gid=1000,size=32m', '-w', '/work',
                            '-e', 'HOME=/home/ubuntu', '-e', 'PI_SKIP_VERSION_CHECK=1', *mounts,
                            IMAGE, 'sh', '-c', '\n'.join(prelude), 'worker', str(self.timeout_ms), *argv,
                            timeout=self.timeout_ms / 1000 + 30)
            self.metrics, self.samples, log = parse_measurement(result.stderr)
            self.result = ExecResult(stdout=result.stdout, stderr=log, return_code=self.metrics['exit_code'])
            return self.result
        finally:
            cleanup(self.name)
