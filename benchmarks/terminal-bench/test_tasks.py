import asyncio
import hashlib
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import AsyncMock, patch
import uuid

from grader_inputs import HTML, PIPELINE, check_execution, inputs
from grader_policy import JAILS, grader_flags
from tasks import inspect_task, run_task, task_digest
from worker import IMAGE, TASK_FLAGS, cleanup, docker, task_network


CONFIG = f'''schema_version = "1.4"
[environment]
docker_image = "{IMAGE}"
network_mode = "no-network"
cpus = 1
memory_mb = 256
[agent]
timeout_sec = 10
[verifier]
timeout_sec = 10
'''
PROMPT = 'Change status to ready.\n'
TEST = '''#!/bin/sh
set -eu
test ! -e /tmp/worker-only
test ! -e /opt/measure
echo "checking $PWD"
reward=0
if [ "$(cat status)" = ready ]; then reward=1; fi
echo "$reward" > /logs/verifier/reward.txt
'''


class LocalTasks(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.task = Path(temp.name) / 'task'
        self.out = Path(temp.name) / 'output'
        (self.task / 'tests').mkdir(parents=True)
        (self.task / 'environment').mkdir()
        (self.task / 'instruction.md').write_text(PROMPT)
        (self.task / 'tests/test.sh').write_text(TEST)
        self.config = self.task / 'task.toml'
        self.config.write_text(CONFIG)

    def rejected(self, digest):
        solve = AsyncMock()
        with self.assertRaises(ValueError):
            asyncio.run(run_task(self.task, self.out, digest, solve))
        solve.assert_not_awaited()

    def test_grader_inputs(self):
        self.assertEqual(inputs('other'), [])
        self.assertEqual(inputs(PIPELINE), ['-e', 'OMP_NUM_THREADS=1', '-e', 'OPENBLAS_NUM_THREADS=1',
                                            '-e', 'MKL_NUM_THREADS=1'])
        path = self.task / 'fixture.zip'
        with patch('grader_inputs.ARCHIVE', path):
            with self.assertRaisesRegex(RuntimeError, 'HTML fixture'):
                inputs(HTML)
            path.write_bytes(b'fixture')
            with self.assertRaisesRegex(RuntimeError, 'HTML fixture'):
                inputs(HTML)
            with patch('grader_inputs.ARCHIVE_SHA256', hashlib.sha256(b'fixture').hexdigest()):
                self.assertIn('PYTHONPATH=/opt/grader-inputs', inputs(HTML))

    def test_browser_results(self):
        output = self.task / 'test-stdout.txt'
        header = 'Total batches to test: 1\n  Creating Chrome driver for test\n'
        for line in ['  No alert detected', '  ALERT DETECTED!']:
            output.write_text(header + line + '\n')
            check_execution(HTML, self.task)
        for text in [header, header + '  Test timed out after 20 seconds', 'Total batches to test: 0',
                     header + '  Failed to create driver', 'Temporary failure in name resolution',
                     header.replace(': 1', ': 2') + '  No alert detected']:
            output.write_text(text)
            with self.assertRaisesRegex(RuntimeError, 'Incomplete HTML'):
                check_execution(HTML, self.task)
        output.write_text('AssertionError: filter.py does not exist')
        check_execution(HTML, self.task)

    def test_zero_batches_after_filter_import_failure(self):
        log = self.task / 'test-stdout.txt'
        reward = self.task / 'reward.txt'
        report = self.task / 'ctrf.json'
        trace = '''E   AssertionError: Filter modified 12 clean HTML files out of 12:
E     Test 1: Filter crashed: Traceback (most recent call last):
E     File "/app/filter.py", line 3, in <module>
E   ModuleNotFoundError: No module named 'synthetic_missing_module'
'''
        tests = [dict(name='test_outputs.py::test_filter_blocks_xss', status='passed'),
                 dict(name='test_outputs.py::test_clean_html_unchanged', status='failed', trace=trace)]
        header = 'Total batches to test: 0\n'
        log.write_text(header)
        reward.write_text('0\n')
        report.write_text(json.dumps({'results': {'tests': tests}}))
        check_execution(HTML, self.task)
        for score, output, error in [('1', header, trace), ('0', header, None), ('0', header, 'Driver error'),
                                     ('0', header + '  Failed to create driver', trace),
                                     ('0', header + '  Test timed out after 20 seconds', trace),
                                     ('0', 'Total batches to test: 1\n', trace)]:
            with self.subTest(score=score, output=output, error=error):
                reward.write_text(score)
                log.write_text(output)
                tests[1]['trace'] = error
                report.write_text(json.dumps({'results': {'tests': tests}}))
                with self.assertRaisesRegex(RuntimeError, 'Incomplete HTML'):
                    check_execution(HTML, self.task)

    def test_pipeline_threads(self):
        output = self.task / 'test-stdout.txt'
        output.write_text('AssertionError: wrong result')
        check_execution(PIPELINE, self.task)
        output.write_text('libgomp: Thread creation failed: Resource temporarily unavailable')
        with self.assertRaisesRegex(RuntimeError, 'thread creation'):
            check_execution(PIPELINE, self.task)
        check_execution('other', self.task)

    def test_grader_permissions(self):
        base = {'RootFS': {'Layers': ['base']}}
        grader = {'RootFS': {'Layers': ['base', 'offline']}, 'Id': 'test-image'}
        with patch('grader_policy.docker') as command:
            flags = grader_flags(IMAGE, 'unrelated', base, grader)
            self.assertIn('--cap-drop=ALL', flags)
            self.assertFalse(any(f.startswith('--cap-add') for f in flags))
            command.assert_not_called()
            for repo, (digest, image) in JAILS.items():
                pin = f'{repo}@{image}'
                with self.assertRaises(ValueError):
                    grader_flags(pin, 'changed', base, grader)
                with self.assertRaises(ValueError):
                    grader_flags(repo + '@sha256:' + '0' * 64, digest, base, grader)
                with self.assertRaises(ValueError):
                    grader_flags(pin, digest, base, {'RootFS': {'Layers': ['unrelated']}})
                command.return_value.stdout = '[]'
                with self.assertRaisesRegex(RuntimeError, 'rootless'):
                    grader_flags(pin, digest, base, grader)
                command.return_value.stdout = '["name=rootless"]'
                isolated = grader_flags(pin, digest, base, grader)
                self.assertEqual(isolated, [*flags, '--cap-add=SYS_CHROOT'])
                self.assertIn('--network=none', isolated)
                self.assertIn('--security-opt=no-new-privileges', isolated)
                self.assertEqual(command.call_args.args[-3:], ('test-image', '/', '/bin/true'))

    @unittest.skipUnless(os.environ.get('CHECK_DOCKER') == '1', 'Set CHECK_DOCKER=1 for offline Docker tests')
    def test_chroot_grader_only(self):
        if 'name=rootless' not in docker('info', '--format', '{{json .SecurityOptions}}').stdout:
            self.skipTest('Requires rootless Docker')
        name = 'sawyer-jail-test-' + uuid.uuid4().hex
        self.addCleanup(cleanup, name)
        script = TEST.replace('echo "checking $PWD"', 'chroot / /bin/true')
        (self.task / 'tests/test.sh').write_text(script)
        digest = task_digest(self.task)
        repo, image = IMAGE.split('@')

        async def solve(spec):
            docker('run', '--name', name, '--network=none', '--cap-drop=ALL', '--pull=never',
                   '--security-opt=no-new-privileges', '-w', spec.workdir, spec.image, 'sh', '-ec',
                   'if chroot / /bin/true 2>/dev/null; then exit 1; fi; echo ready > status')
            return name

        with patch.dict(JAILS, {repo: (digest, image)}):
            self.assertEqual(asyncio.run(run_task(self.task, self.out, digest, solve)), 1)

    def test_task_network(self):
        self.assertFalse(any(flag.startswith(('--pids-limit', '--tmpfs', '--cap-drop')) for flag in TASK_FLAGS))
        with patch('worker.docker') as command:
            with task_network(False) as network:
                self.assertEqual(network, 'none')
            command.assert_not_called()
            command.return_value.stdout = '[]'
            with self.assertRaisesRegex(RuntimeError, 'rootless'):
                with task_network(True):
                    self.fail('Unexpected bridge')
            command.return_value.stdout = '["name=rootless"]'
            with self.assertRaisesRegex(ValueError, 'synthetic'):
                with task_network(True) as network:
                    command.assert_called_with('network', 'create', '--driver=bridge', network)
                    raise ValueError('synthetic')
            command.assert_called_with('network', 'rm', network)

    def test_public_network_and_long_task(self):
        self.config.write_text(CONFIG.replace('no-network', 'public').replace('timeout_sec = 10', 'timeout_sec = 7200'))
        with patch('tasks._image', return_value={'Id': 'local', 'Config': {}}):
            spec = inspect_task(self.task, task_digest(self.task))
            self.assertTrue(spec.internet)
            self.assertEqual(spec.timeout_ms, 7200000)

    def test_config_policy(self):
        for config in [CONFIG.replace('no-network', 'unsupported'), CONFIG.replace(IMAGE, 'ubuntu:latest'),
                       CONFIG + 'env = {TOKEN="${TOKEN}"}', CONFIG + 'network_mode = "public"',
                       CONFIG.replace('cpus = 1', 'mcp_servers = [{ name="helper" }]'),
                       CONFIG.replace('network_mode = "no-network"', 'allow_internet = true'),
                       CONFIG + '[[steps]]\nname = "next"', CONFIG.replace('cpus = 1', 'cpus = 0')]:
            with self.subTest(config=config):
                self.config.write_text(config)
                self.rejected(task_digest(self.task))

    def test_digest_only_tracks_git_mode(self):
        script = self.task / 'tests/test.sh'
        script.chmod(0o644)
        digest = task_digest(self.task)
        script.chmod(0o664)
        self.assertEqual(task_digest(self.task), digest)
        script.chmod(0o755)
        self.assertNotEqual(task_digest(self.task), digest)

    def test_task_drift_and_links(self):
        digest = task_digest(self.task)
        (self.task / 'tests/test.sh').write_text('exit 0')
        self.rejected(digest)
        (self.task / 'tests/linked').symlink_to('test.sh')
        self.rejected(digest)

    @unittest.skipUnless(os.environ.get('CHECK_DOCKER') == '1', 'Set CHECK_DOCKER=1 for offline Docker tests')
    def test_original_grader(self):
        sidecar = 'sawyer-task-sidecar-' + uuid.uuid4().hex
        self.addCleanup(cleanup, sidecar)
        docker('run', '-d', '--name', sidecar, '--network=none', '--cap-drop=ALL', '--pull=never',
               '--security-opt=no-new-privileges', IMAGE, 'sleep', '120')
        cases = [('/work', 'ready', 1), ('/work', 'wrong', 0), ('/app', 'ready', 1),
                 ('/app/personal-site', 'ready', 1)]
        for directory, status, expected in cases:
            with self.subTest(directory=directory, status=status):
                pin = None
                if directory.startswith('/app'):
                    legacy = CONFIG.replace(IMAGE, 'ubuntu:24.04').replace('network_mode = "no-network"',
                        f'allow_internet = true\nworkdir = "{directory}"\nmcp_servers = []')
                    self.config.write_text('artifacts = []\n' + legacy + '\n[verifier.env]\n[environment.env]\n[solution.env]\n')
                    pin = IMAGE.split('@')[1]
                grader_id = docker('image', 'inspect', '--format', '{{.Id}}', IMAGE).stdout.strip()
                digest = task_digest(self.task)
                checked = inspect_task(self.task, digest, pin, grader_id)
                self.assertEqual(checked.internet, directory.startswith('/app'))
                name = 'sawyer-task-test-' + uuid.uuid4().hex
                out = self.out / name

                async def solve(spec):
                    self.assertEqual(spec, checked)
                    self.assertEqual((spec.instruction, spec.workdir, spec.image), (PROMPT, directory, IMAGE))
                    self.assertEqual((spec.timeout_ms, spec.cpus, spec.memory_mb), (10000, 1, 256))
                    docker('run', '--name', name, '--network', f'container:{sidecar}', '--cap-drop=ALL',
                           '--pull=never', '--security-opt=no-new-privileges', '-w', spec.workdir, spec.image, 'sh', '-ec',
                           'test ! -e /tests && touch /tmp/worker-only && echo pending > status && echo "$1" > status',
                           'worker', status)
                    return name

                try:
                    result = asyncio.run(run_task(self.task, out, digest, solve, image=pin, verifier_image=grader_id))
                    self.assertEqual(result, expected)
                    self.assertEqual((out / 'verifier/test-stdout.txt').read_text(), f'checking {directory}\n')
                    self.assertEqual((self.task / 'tests/test.sh').read_text(), TEST)
                finally:
                    cleanup(name)

    @unittest.skipUnless(os.environ.get('CHECK_DOCKER') == '1', 'Set CHECK_DOCKER=1 for offline Docker tests')
    def test_workspace_link_never_reaches_grader(self):
        name = 'sawyer-task-test-' + uuid.uuid4().hex
        self.addCleanup(cleanup, name)

        async def solve(spec):
            docker('run', '--name', name, '--network=none', '--cap-drop=ALL', '--pull=never',
                   '-w', spec.workdir, spec.image, 'ln', '-s', '/tests/test.sh', 'status')
            return name

        with self.assertRaisesRegex(ValueError, 'Unsafe workspace'):
            asyncio.run(run_task(self.task, self.out, task_digest(self.task), solve))
        self.assertEqual(list((self.out / 'verifier').iterdir()), [])

    @unittest.skipUnless(os.environ.get('CHECK_DOCKER') == '1', 'Set CHECK_DOCKER=1 for offline Docker tests')
    def test_zero_reward_requires_ctrf_evidence(self):
        for ctrf in ('', '{"results":{"tests":[]}}', '{"results":{"tests":[{"status":"failed"}]}}'):
            with self.subTest(ctrf=ctrf):
                script = TEST + '# pytest --ctrf /logs/verifier/ctrf.json\n'
                if ctrf:
                    script += f"echo '{ctrf}' > /logs/verifier/ctrf.json\n"
                (self.task / 'tests/test.sh').write_text(script)
                name = 'sawyer-task-test-' + uuid.uuid4().hex

                async def solve(spec):
                    docker('run', '--name', name, '--network=none', '--cap-drop=ALL', '--pull=never',
                           '-w', spec.workdir, spec.image, 'sh', '-ec', 'echo wrong > status')
                    return name

                try:
                    attempt = run_task(self.task, self.out / name, task_digest(self.task), solve)
                    if 'failed' in ctrf:
                        self.assertEqual(asyncio.run(attempt), 0)
                    else:
                        with self.assertRaisesRegex(RuntimeError, 'CTRF'):
                            asyncio.run(attempt)
                finally:
                    cleanup(name)
