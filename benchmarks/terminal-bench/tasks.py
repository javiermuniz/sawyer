"""Run the original Harbor verifier on a clean copy of a reviewed workspace."""

import asyncio
from collections.abc import Awaitable, Callable
from contextlib import asynccontextmanager
from dataclasses import dataclass
import hashlib
from importlib.metadata import version
import io
import json
from pathlib import Path, PurePosixPath
import re
import subprocess
import tarfile
from tempfile import TemporaryFile
import tomllib
import uuid

from harbor.environments.base import ExecResult
from harbor.models.task.config import TaskOS
from harbor.models.task.task import Task
from harbor.models.trial.paths import TrialPaths
from harbor.verifier.verifier import Verifier

from grader_inputs import HTML, check_execution, inputs, stage_html
from grader_policy import grader_flags
from worker import cleanup, docker

WORKDIRS = ('/work', '/app', '/app/personal-site', '/workspace')
IMAGE_ENV = {'PATH', 'LANG', 'LC_ALL', 'DEBIAN_FRONTEND', 'TZ', 'PYTHON_VERSION', 'PYTHON_SHA256',
             'PYTHONDONTWRITEBYTECODE', 'PYTHONUNBUFFERED', 'PYTHONPATH', 'VIRTUAL_ENV', 'UV_OFFLINE',
             'UV_CACHE_DIR', 'UV_PYTHON_DOWNLOADS', 'PIP_NO_INDEX'}


@dataclass(frozen=True)
class TaskSpec:
    instruction: str
    image: str
    timeout_ms: int
    memory_mb: int
    cpus: int
    workdir: str = '/work'
    storage_mb: int | None = None
    internet: bool = False


def task_digest(task_dir: Path) -> str:
    """Hash paths, types, Git executable bits and contents, including the original tests."""
    if task_dir.is_symlink() or not task_dir.is_dir():
        raise ValueError('Expected a local task directory')
    digest = hashlib.sha256()
    for path in sorted(task_dir.rglob('*')):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise ValueError('Task links and special files are unsupported')
        if path.is_file() and path.stat().st_nlink != 1:
            raise ValueError('Task hard links are unsupported')
        entry = [str(path.relative_to(task_dir)), 'directory' if path.is_dir() else 'file']
        if path.is_file():
            entry.append(bool(path.stat().st_mode & 0o100))
            with path.open('rb') as f:
                entry.append(hashlib.file_digest(f, 'sha256').hexdigest())
        digest.update(json.dumps(entry).encode() + b'\n')
    return digest.hexdigest()


def _load(task_dir, digest, image):
    if version('harbor') != '0.30.0' or task_digest(task_dir) != digest:
        raise ValueError('Harbor version or reviewed task digest mismatch')
    fields = {
        'environment': {'docker_image', 'workdir', 'cpus', 'memory_mb', 'build_timeout_sec',
                        'network_mode', 'allow_internet', 'os', 'gpus', 'storage_mb'},
        'agent': {'timeout_sec'},
        'verifier': {'timeout_sec'},
    }
    raw = tomllib.loads((task_dir / 'task.toml').read_text())
    if raw.pop('artifacts', []) != [] or raw.pop('solution', {}) not in ({}, {'env': {}}):
        raise ValueError('Artifacts and solution settings are unsupported')
    for name in ('agent', 'environment', 'verifier'):
        if isinstance(raw.get(name), dict) and raw[name].pop('env', {}) != {}:
            raise ValueError('Task environment variables are unsupported')
    if isinstance(raw.get('environment'), dict) and raw['environment'].pop('mcp_servers', []) != []:
        raise ValueError('Task MCP servers are unsupported')
    if raw.keys() - fields.keys() - {'version', 'schema_version', 'metadata', 'task'}:
        raise ValueError('Unsupported task settings')
    for name, allowed in fields.items():
        if not isinstance(raw.get(name), dict) or raw[name].keys() - allowed:
            raise ValueError(f'Unsupported or missing [{name}] settings')
    env = raw['environment']
    legacy = 'allow_internet' in env and 'network_mode' not in env
    if legacy:
        if type(env['allow_internet']) is not bool or (env['allow_internet'] and not image):
            raise ValueError('Legacy internet tasks require an explicit offline image pin')
    elif env.get('network_mode') not in ('no-network', 'public') or 'allow_internet' in env:
        raise ValueError('Unknown network requirement')
    if any('compose' in p.name.lower() for p in (task_dir / 'environment').rglob('*')):
        raise ValueError('Compose tasks are unsupported')
    task = Task(task_dir)
    config = task.config
    if (config.schema_version not in {'1.0', '1.1', '1.2', '1.3', '1.4'} or not task.instruction.strip()
            or config.environment.os != TaskOS.LINUX or config.environment.gpus
            or config.environment.workdir not in (None, *WORKDIRS)):
        raise ValueError('Expected a single Linux filesystem task')
    for phase in ('agent', 'verifier'):
        seconds = raw[phase].get('timeout_sec')
        if type(seconds) not in (float, int) or not 1 <= seconds or seconds != int(seconds):
            raise ValueError('Expected a bounded timeout in whole seconds')
    for field, minimum, maximum in [('cpus', 1, 8), ('memory_mb', 128, 16384), ('storage_mb', 1, 102400)]:
        value = env.get(field, minimum)
        if type(value) is not int or not minimum <= value <= maximum:
            raise ValueError('Invalid resource limits')
    return task


def _clean_env(config):
    # The official Python image includes a public signing key fingerprint.
    return all(v.partition('=')[0] in IMAGE_ENV or re.fullmatch(r'GPG_KEY=[A-F0-9]{40}', v)
               for v in config.get('Env') or [])


def _image(pin, original=None):
    if not re.fullmatch(r'(?:[a-z0-9][a-z0-9._/-]*@)?sha256:[a-f0-9]{64}', pin or ''):
        raise ValueError('Expected a digest-pinned local image')
    if original and pin != original:
        if '@' in original or original.split(':')[0] != pin.split('@')[0]:
            raise ValueError('Image pin does not match the task repository')
    info = json.loads(docker('image', 'inspect', pin).stdout)[0]
    config = info['Config']
    if (info['Os'] != 'linux' or info['Architecture'] != 'amd64'
            or any(config.get(k) for k in ('Entrypoint', 'Healthcheck', 'Volumes'))
            or config.get('WorkingDir') not in (None, '', '/', *WORKDIRS)
            or not _clean_env(config)):
        raise ValueError('Unsupported task image settings')
    return info


@asynccontextmanager
async def _archive(container, directory, limit):
    # Do not extract the worker tree on the host or keep large archives in memory.
    # Docker reads the descriptor directly after tarfile checks the archive.
    with TemporaryFile(buffering=0) as data:
        await _copy(container, directory, limit, data)
        data.seek(0)
        yield data


async def _copy(container, directory, limit, data):
    proc = await asyncio.create_subprocess_exec('docker', 'cp', f'{container}:{directory}', '-',
                                                stdout=asyncio.subprocess.PIPE)
    try:
        async with asyncio.timeout(30):
            while chunk := await proc.stdout.read(65536):
                data.write(chunk)
                if data.tell() > limit:
                    raise ValueError('Archive exceeds the transfer limit')
            if await proc.wait():
                raise RuntimeError('Docker archive transfer failed')
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.communicate()
    root = PurePosixPath(directory).name
    data.seek(0)
    with tarfile.open(fileobj=data, mode='r:', stream=True) as archive:
        for member in archive:
            path = PurePosixPath(member.name)
            if (not path.is_relative_to(root) or '..' in path.parts or member.mode & 0o7000
                    or not (member.isfile() or member.isdir()) or member.issparse()):
                raise ValueError('Unsafe workspace or log archive')


class _Grader:
    """Implement the Harbor 0.30 verifier operations without mounts or network access."""

    os = TaskOS.LINUX

    def __init__(self, digest):
        self.digest = digest
        self.name = 'sawyer-grader-' + uuid.uuid4().hex

    def start(self, spec, image, workspace, root, flags):
        memory = f'{spec.memory_mb}m'
        docker('create', '--name', self.name, *flags,
               '--cpus', str(spec.cpus), '--memory', memory, '--memory-swap', memory, image, 'sleep', 'infinity')
        # Docker client settings can add proxy credentials to a clean image.
        config = json.loads(docker('container', 'inspect', self.name).stdout)[0]['Config']
        if not _clean_env(config):
            raise ValueError('Unexpected grader environment variables')
        docker('start', self.name)
        if self.digest == HTML:
            stage_html(self.name)
        # Replace the workspace, not just changed files. Preserve deletions from the worker.
        docker('exec', self.name, 'rm', '-rf', '--', root, '/tests', '/logs')
        docker('exec', self.name, 'mkdir', '-p', '/logs/verifier', '/tests')
        subprocess.run(['docker', 'cp', '-', f'{self.name}:/'], stdin=workspace, check=True, timeout=30)
        self.workdir = spec.workdir

    def is_path_mounted(self, *args):
        return False

    async def upload_dir(self, source_dir, target_dir):
        # Harbor runs chmod as root. Do not grant CAP_FOWNER or copy host ownership.
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode='w') as archive:
            # Each entry references its archive. A deep copy would duplicate all preceding entries.
            archive.add(source_dir, arcname='.', filter=lambda entry: entry.replace(
                uid=0, gid=0, uname='root', gname='root', deep=False))
        subprocess.run(['docker', 'cp', '-', f'{self.name}:{target_dir}'], input=data.getvalue(),
                       check=True, timeout=30)

    async def exec(self, command, user=None, env=None):
        if env or user not in (None, 'root'):
            raise ValueError('Unsupported verifier environment')
        proc = await asyncio.create_subprocess_exec('docker', 'exec', *inputs(self.digest), '-w', self.workdir,
                                                    self.name, '/bin/bash', '-c', command,
                                                    stdout=asyncio.subprocess.DEVNULL,
                                                    stderr=asyncio.subprocess.DEVNULL)
        try:
            return ExecResult(return_code=await proc.wait())
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()

    async def download_dir(self, source_dir, target_dir):
        async with _archive(self.name, source_dir, 8 << 20) as data:
            self._write_logs(data, target_dir)

    @staticmethod
    def _write_logs(data, target_dir):
        with tarfile.open(fileobj=data, mode='r:') as archive:
            for member in archive:
                if member.isfile():
                    path = target_dir / PurePosixPath(member.name).relative_to('verifier')
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with path.open('xb') as f:
                        f.write(archive.extractfile(member).read())


def _inspect(task_dir, digest, image, verifier_image):
    task = _load(task_dir, digest, image)
    env = task.config.environment
    if not env.docker_image:
        raise ValueError('A prebuilt task image is required')
    pin = image or env.docker_image
    if pin.startswith('sha256:'):
        pin = env.docker_image.split('@')[0].split(':')[0] + '@' + pin
    info = _image(pin, env.docker_image)
    grader = _image(verifier_image) if verifier_image else info
    flags = grader_flags(pin, digest, info, grader)
    if digest == HTML:
        inputs(digest)  # Reject missing data before starting a worker.
        flags.append('--init')  # Reap orphaned browser processes between batches.
        flags[flags.index('--pids-limit=128')] = '--pids-limit=256'  # Allow the previous browser to exit.
    workdir = env.workdir or info['Config'].get('WorkingDir') or '/work'
    if workdir not in WORKDIRS:
        raise ValueError('Unsupported workspace')
    original = tomllib.loads((task_dir / 'task.toml').read_text())['environment']
    online = original.get('allow_internet', original.get('network_mode') == 'public')
    spec = TaskSpec(task.instruction, pin, int(task.config.agent.timeout_sec * 1000),
                    env.memory_mb or 1024, env.cpus or 2, workdir, env.storage_mb, online)
    return spec, task, info['Id'], flags


def inspect_task(task_dir: Path, digest: str, image: str | None = None, verifier_image: str | None = None) -> TaskSpec:
    """Check the reviewed inputs and probe chroot if required. Do not start a worker."""
    return _inspect(task_dir, digest, image, verifier_image)[0]


async def run_task(task_dir: Path, out: Path, digest: str, solve: Callable[[TaskSpec], Awaitable[str]],
                   *, image: str | None = None, verifier_image: str | None = None) -> float:
    """Call solve(spec) for a stopped Docker container name. The caller owns its cleanup.

    Keep spec.workdir in the container layer. Do not mount it on tmpfs.
    For a tagged task image, pass its pinned repository@sha256:... as image.
    Optionally pass a pinned offline derivative as verifier_image.
    """
    spec, task, image_id, flags = _inspect(task_dir, digest, image, verifier_image)
    paths = TrialPaths(out)
    paths.verifier_dir.mkdir(mode=0o700, parents=True, exist_ok=False)
    name = await solve(spec)
    if not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]*', name):
        raise ValueError('Invalid worker name')
    worker = json.loads(docker('container', 'inspect', name).stdout)[0]
    host = worker['HostConfig']
    network = host['NetworkMode']
    root = '/' + PurePosixPath(spec.workdir).parts[1]
    mounts = [m['Destination'] for m in worker['Mounts']] + list(host.get('Tmpfs') or {})
    if (worker['State']['Status'] != 'exited' or worker['Image'] != image_id
            or (network != 'none' and not network.startswith('container:'))
            or any(PurePosixPath(m).is_relative_to(root) for m in mounts)
            or any(m['RW'] and m['Type'] != 'tmpfs' for m in worker['Mounts'])
            or host['Privileged'] or worker['Config']['WorkingDir'] != spec.workdir):
        raise ValueError('Expected a stopped isolated worker with the pinned task image')
    if task_digest(task_dir) != digest:
        raise ValueError('Task changed during execution')
    grader = _Grader(digest)
    try:
        async with _archive(worker['Id'], root, (spec.storage_mb or 10240) << 20) as workspace:
            grader.start(spec, verifier_image or spec.image, workspace, root, flags)
        async with asyncio.timeout(task.config.verifier.timeout_sec):
            result = await Verifier(task, paths, grader).verify()
    finally:
        cleanup(grader.name)
    if result.rewards not in ({'reward': 0}, {'reward': 1}):
        raise ValueError('Expected a binary Harbor reward')
    reward = float(result.rewards['reward'])
    if not reward and '--ctrf' in (task.paths.tests_dir / 'test.sh').read_text():
        # A failed offline bootstrap can otherwise look like a failed task.
        report = paths.verifier_dir / 'ctrf.json'
        try:
            tests = json.loads(report.read_text())['results']['tests']
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise RuntimeError('Missing or invalid pytest CTRF report') from error
        if not isinstance(tests, list) or not tests:
            raise RuntimeError('Zero reward without a nonempty pytest CTRF report')
    check_execution(digest, paths.verifier_dir)
    return reward
